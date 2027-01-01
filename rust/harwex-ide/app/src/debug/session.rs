//! One run of a program, with or without the debugger: the states, the calls to the adapter
//! and the events from it.
//!
//! `Building → Starting → Running ⇄ Paused → Ended`. Everything that blocks runs elsewhere: the
//! build is a job, and every adapter call goes through the session's own queue thread
//! (`Link`), in the order of the user's actions. Results come back with the session's id and
//! the number of the stop they belong to, and late ones are dropped.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ide_dap::{AdapterConfig, Event, LaunchConfig, Thread};
use ide_editor::{Position, Rope};
use ide_term::{Printer, SpawnOptions, Terminal};

use super::breakpoints::{initial_for, Sent};
use super::built::Built;
use super::inspect::{frame, read_frames, read_scopes};
use super::launch::{self, BuildProcess, Program};
use super::values::{Children, Node};
use super::window::View;
pub use super::send::{send_breakpoints, send_functions};
use super::send::prepare;
use super::{runnables, stops, watch, Mode};
use crate::jobs::{Cancel, Jobs};
use crate::lang::{lock, Runnable};
use crate::layout::ToolWindow;
use crate::state::AppState;

/// Frames of one request. A recursion can have thousands.
pub const FRAMES: usize = 50;
/// How often Step Into leaves library code and tries the next call of the line.
const LIBRARY_STEPS: u8 = 5;
/// A step is over in a few milliseconds. The old data stays on screen that long, so a fast
/// step does not flicker.
pub const STEP_GRACE: Duration = Duration::from_millis(200);
/// The adapter's own messages kept for the LLDB console.
const LOG_LINES: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Building,
    Starting,
    Running,
    Paused,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Over,
    Into,
    /// Step Into that also stops in library code.
    ForceInto,
    Out,
}

/// A frame with what the window needs to know about its source.
#[derive(Clone, Debug)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    /// Canonical. `None` when the source is not on this machine.
    pub path: Option<PathBuf>,
    /// The line in the built text. `Session::line_now` gives the editor's.
    pub line: Option<usize>,
    /// Code of std, of a dependency, or without a source.
    pub library: bool,
}

/// What the program looks like at a stop.
#[derive(Debug)]
pub struct Stopped {
    pub thread: i64,
    pub reason: String,
    /// "signal SIGABRT", "breakpoint 1.1".
    pub description: Option<String>,
    pub threads: Vec<Thread>,
    pub frames: Vec<Frame>,
    /// There are more frames than the loaded ones.
    pub more_frames: bool,
    /// Index of the chosen frame.
    pub frame: usize,
    /// The locals of the chosen frame, then the other scopes as closed groups.
    pub variables: Children,
    /// The watches with their values, and the result of Evaluate.
    pub watches: Vec<Node>,
    pub evaluated: Option<Node>,
    /// Changes with every new value above, for what is made from them (`inline`).
    pub revision: u64,
    /// Break on panic, and the panic's message once it is known.
    pub panic: bool,
    pub message: Option<String>,
    /// When the wait for the message began.
    pub(super) since: Option<Instant>,
    /// The adapter's breakpoints that stopped the program.
    hits: Vec<i64>,
}

impl Stopped {
    /// A row of the variables, of the watches or of the result.
    pub fn node(&mut self, key: &str) -> Option<&mut Node> {
        let own = match &mut self.variables {
            Children::Loaded { nodes, .. } => Node::find(nodes, key),
            _ => None,
        };
        own.or_else(|| Node::find(&mut self.watches, key)).or_else(|| Node::find(self.evaluated.as_mut_slice(), key))
    }
}

/// The line the editor marks. It follows the edits like a breakpoint does.
#[derive(Clone, Debug)]
pub struct Mark {
    pub path: PathBuf,
    pub line: usize,
    pub top_frame: bool,
    version: Option<u64>,
}

pub struct Session {
    pub id: u64,
    pub mode: Mode,
    pub target: Runnable,
    pub phase: Phase,
    /// How it ended: "Finished, exit code 0", "Build failed".
    pub outcome: String,
    pub failed: bool,
    /// The program's terminal. Before the program starts it shows the build.
    pub terminal: Option<Terminal>,
    tty: Option<PathBuf>,
    /// The program waits for the editors to be saved.
    saving: bool,
    build: BuildProcess,
    build_job: Cancel,
    pub(super) link: Option<Link>,
    /// Counts the stops and the resumes. An answer for another number is late.
    pub stop: u64,
    pub stopped: Option<Stopped>,
    pub mark: Option<Mark>,
    resumed_at: Option<Instant>,
    exit_code: Option<i64>,
    /// When the terminal of a run without the debugger went silent.
    silent_since: Option<Instant>,
    /// What LLDB printed, for its tab.
    pub log_lines: VecDeque<String>,
    /// The texts the program was built from.
    pub built: Built,
}

impl Session {
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Ended
    }

    pub fn name(&self) -> &str {
        runnables::name(&self.target)
    }

    /// The header's text after the name.
    pub fn state_text(&self) -> String {
        match self.phase {
            Phase::Building => "building".into(),
            Phase::Starting => "starting".into(),
            Phase::Running => "running".into(),
            Phase::Paused => match self.stopped.as_ref().map(|s| (s.reason.as_str(), &s.description)) {
                _ if self.stopped.as_ref().is_some_and(|s| s.panic) => "paused: panic".into(),
                Some(("exception", Some(why))) => format!("paused: {why}"),
                _ => "paused".into(),
            },
            Phase::Ended => self.outcome.clone(),
        }
    }

    /// The data of the last stop: while paused, and for a moment after a resume.
    pub fn view(&self) -> Option<&Stopped> {
        let fresh = self.resumed_at.is_none_or(|at| at.elapsed() < STEP_GRACE);
        self.stopped.as_ref().filter(|_| self.phase == Phase::Paused || (self.phase == Phase::Running && fresh))
    }

    pub fn selected_frame(&self) -> Option<&Frame> {
        self.stopped.as_ref().and_then(|s| s.frames.get(s.frame))
    }

    /// The editor's line of a frame.
    pub fn line_now(&self, f: &Frame) -> Option<usize> {
        Some(self.built.to_now(f.path.as_ref()?, f.line?))
    }

    /// Adds to the text of the LLDB tab.
    pub fn log(&mut self, text: &str) {
        self.log_lines.extend(text.trim_end_matches('\n').lines().map(str::to_string));
        let extra = self.log_lines.len().saturating_sub(LOG_LINES);
        self.log_lines.drain(..extra);
    }

    /// The program can be paused and resumed.
    pub fn has_debugger(&self) -> bool {
        self.link.is_some()
    }

    pub fn pids(&self) -> Vec<u32> {
        let adapter = self.link.as_ref().map(|l| &l.adapter);
        let mut pids: Vec<u32> = self.build.pid().into_iter().chain(adapter.and_then(|a| a.pid())).chain(adapter.and_then(|a| a.debuggee_pid())).collect();
        pids.extend(self.terminal.as_ref().filter(|t| t.is_alive()).and_then(Terminal::process_id));
        pids
    }

    /// Requests in flight, or a start that waits. A running program is not work.
    pub fn is_busy(&self) -> bool {
        self.saving || self.link.as_ref().is_some_and(|l| l.pending.load(Ordering::SeqCst) > 0)
    }

    fn printer(&self) -> Option<Printer> {
        self.terminal.as_ref().map(Terminal::printer)
    }

    fn print(&self, text: &str) {
        if let Some(p) = self.printer() {
            p.print(text);
        }
    }

    /// Ends the processes without waiting: the project or the window closes. Dropping the
    /// adapter client kills the adapter and the program.
    pub fn kill(&mut self) {
        self.build_job.cancel_quietly();
        self.build.kill();
        if let Some(link) = self.link.take() {
            link.adapter.kill();
        }
        self.kill_program();
    }

    /// A run without the debugger: the program is the terminal's child.
    fn kill_program(&self) {
        // Once the exit code is known the pid may belong to another process.
        if let Some(t) = self.terminal.as_ref().filter(|t| t.exit_code().is_none()) {
            if let Some(pid) = t.process_id() {
                ide_lsp::kill_tree(pid);
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}

type Call = Box<dyn FnOnce(&ide_dap::Session) + Send>;

/// The way to the adapter: its client and the thread that makes the calls. One thread keeps
/// the order: a breakpoint set before F8 is there when the step begins.
pub(super) struct Link {
    adapter: Arc<ide_dap::Session>,
    queue: Sender<Call>,
    /// Calls that have not delivered their result yet.
    pending: Arc<AtomicUsize>,
    /// The current `Session::stop`, for the queue thread: it drops a load nobody waits for.
    pub current: Arc<AtomicU64>,
    /// The state of a Step Into. Shared, because the next stop can arrive before the answer to
    /// the step that leads to it.
    into: Arc<Mutex<Option<StepInto>>>,
    /// The adapter's id of Break on panic, 0 without one.
    pub(super) panic: Arc<AtomicI64>,
    jobs: Jobs,
}

impl Link {
    fn new(adapter: Arc<ide_dap::Session>, jobs: Jobs) -> Link {
        let (queue, calls) = channel::<Call>();
        let worker = adapter.clone();
        let _ = std::thread::Builder::new().name("debug calls".into()).spawn(move || {
            for call in calls {
                call(&worker);
            }
        });
        Link { adapter, queue, pending: Arc::default(), current: Arc::default(), into: Arc::default(), panic: Arc::default(), jobs }
    }

    pub fn call<R: Send + 'static>(&self, work: impl FnOnce(&ide_dap::Session) -> R + Send + 'static, done: impl FnOnce(&mut AppState, R) + Send + 'static) {
        let (jobs, pending) = (self.jobs.clone(), self.pending.clone());
        pending.fetch_add(1, Ordering::SeqCst);
        let sent = self.queue.send(Box::new(move |adapter| {
            let result = work(adapter);
            // The callback counts as work before the call stops counting.
            jobs.post(move |s| done(s, result));
            pending.fetch_sub(1, Ordering::SeqCst);
        }));
        if sent.is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Step Into without library code: a step that lands there goes out again and into the next
/// call of the line.
#[derive(Clone, Debug)]
pub(super) struct StepInto {
    /// The line the user stepped from. Out of the library on another line, the line is done.
    from: (Option<PathBuf>, Option<usize>),
    tries: u8,
    /// The last step went out of library code, so the program is back in the caller.
    went_out: bool,
}

// ---------------------------------------------------------------------------------------------
// Start

/// The current session, if `id` is still it.
pub(super) fn session(s: &mut AppState, id: u64) -> Option<&mut Session> {
    s.ws.debug.session.as_mut().filter(|x| x.id == id && x.is_active())
}

/// Starts a runnable. The caller has made sure that no session is active.
pub fn start(s: &mut AppState, target: Runnable, mode: Mode) {
    s.ws.debug.next_id += 1;
    let id = s.ws.debug.next_id;
    let mut options = SpawnOptions::new(&target.workspace_root);
    options.link_dirs = vec![target.workspace_root.clone()];
    let (terminal, tty) = match Terminal::open_pty(options, s.ctx.clone()) {
        Ok((t, tty)) => (Some(t), Some(tty)),
        Err(e) => {
            s.notifications.error("Cannot start the program", e.to_string());
            return;
        }
    };
    s.ws.debug.session = Some(Session {
        id,
        mode,
        target,
        phase: Phase::Building,
        outcome: String::new(),
        failed: false,
        terminal,
        tty,
        saving: true,
        build: BuildProcess::default(),
        build_job: Cancel::default(),
        link: None,
        stop: 0,
        stopped: None,
        mark: None,
        resumed_at: None,
        exit_code: None,
        silent_since: None,
        log_lines: VecDeque::new(),
        built: Built::default(),
    });
    s.ws.debug.window.view = View::Console;
    s.ws.layout.show(ToolWindow::Debug);
    // The build reads the files, so it waits for the unsaved ones (`tick`).
    crate::save::save_all(s, crate::save::Reason::Explicit);
}

/// Per-frame work of the session: starts the build once the files are saved, and notices the
/// end of a program without the debugger.
pub fn tick(s: &mut AppState) {
    let writing = s.ws.tabs.editors().any(|e| e.saving) || s.ws.format.any_in_flight();
    let Some(x) = s.ws.debug.session.as_mut().filter(|x| x.is_active()) else { return };
    if x.saving && !writing {
        x.saving = false;
        build(s);
        return;
    }
    if x.phase == Phase::Running && x.mode == Mode::Run {
        let Some(t) = &x.terminal else { return };
        if t.is_alive() {
            return;
        }
        // The output can end a moment before the exit code is there.
        let since = *x.silent_since.get_or_insert_with(Instant::now);
        match t.exit_code() {
            Some(code) => {
                x.exit_code = Some(code.into());
                let id = x.id;
                end(s, id, None);
            }
            None if since.elapsed() > Duration::from_secs(2) => {
                let id = x.id;
                end(s, id, None);
            }
            None => s.ctx.request_repaint_after(Duration::from_millis(20)),
        }
    }
}

fn build(s: &mut AppState) {
    let tools = s.ws.debug.tools.clone();
    let jobs = s.jobs.clone();
    let Some(x) = s.ws.debug.session.as_mut() else { return };
    if x.mode == Mode::Debug {
        x.built.start(&s.ws.tabs);
    }
    let (id, mode, target, process) = (x.id, x.mode, x.target.clone(), x.build.clone());
    let printer = x.printer();
    let work = move || {
        let cancel = crate::jobs::current_cancel();
        let print = |text: &str| {
            if let Some(p) = &printer {
                p.print(text);
            }
        };
        launch::build(&target, mode, &tools, &process, &cancel, &print)
    };
    x.build_job = jobs.spawn_cancellable(format!("Building {}", x.name()), work, move |s, built| {
        if session(s, id).is_none() {
            return;
        }
        match (built, mode) {
            (Err(why), _) => fail(s, id, &why, None),
            (Ok(program), Mode::Run) => run(s, id, program),
            (Ok(program), Mode::Debug) => start_adapter(s, id, program),
        }
    });
}

fn command_line(p: &Program) -> String {
    format!("\x1b[2m{} {}\x1b[0m\n", p.path.display(), p.args.join(" "))
}

/// Starts the program as the child of a terminal, where Ctrl+C and job control work.
fn run(s: &mut AppState, id: u64, program: Program) {
    let ctx = s.ctx.clone();
    let Some(x) = session(s, id) else { return };
    let mut options = SpawnOptions::new(&program.cwd);
    options.command = Some(std::iter::once(program.path.display().to_string()).chain(program.args.iter().cloned()).collect());
    options.env = program.env.clone();
    options.link_dirs = vec![x.target.workspace_root.clone()];
    match Terminal::spawn_with(options, ctx) {
        Ok(t) => {
            t.printer().print(&command_line(&program));
            x.terminal = Some(t);
            x.phase = Phase::Running;
        }
        Err(e) => fail(s, id, "Cannot start the program", Some(&e.to_string())),
    }
}

fn start_adapter(s: &mut AppState, id: u64, program: Program) {
    let configured = s.ws.langs.config.debug.adapter.clone();
    let jobs = s.jobs.clone();
    let Some(x) = session(s, id) else { return };
    x.phase = Phase::Starting;
    x.print(&command_line(&program));
    let events = jobs.clone();
    jobs.spawn_quiet(
        move || {
            let adapter = ide_dap::find_adapter(configured.as_deref())?;
            let on_event = move |event| events.post(move |s| on_event(s, id, event));
            ide_dap::Session::start(AdapterConfig::new(adapter), Box::new(on_event)).map(Arc::new).map_err(|e| e.to_string())
        },
        move |s, started| match started {
            Ok(adapter) => launch_program(s, id, adapter, program),
            Err(e) => fail(s, id, "No debugger", Some(&e)),
        },
    );
}

fn launch_program(s: &mut AppState, id: u64, adapter: Arc<ide_dap::Session>, program: Program) {
    let jobs = s.jobs.clone();
    // Stopped meanwhile: dropping the client ends the adapter.
    let breakpoints = &s.ws.debug.breakpoints;
    let Some(x) = s.ws.debug.session.as_ref().filter(|x| x.id == id && x.is_active()) else { return };
    let functions = breakpoints.functions();
    let sent: Vec<(Sent, Option<Rope>)> = breakpoints.initial(&x.built).into_iter().map(|sent| (sent.clone(), x.built.text(&sent.path).cloned())).collect();
    let mut env = program.env;
    env.extend([("TERM".to_string(), "xterm-256color".to_string()), ("COLORTERM".into(), "truecolor".into())]);
    let mut init_commands = vec![ide_dap::PASS_INTERRUPT.to_string()];
    let mut source_map = Vec::new();
    match &program.sysroot {
        Some(sysroot) => {
            init_commands.extend(ide_dap::rust_init_commands(sysroot));
            source_map = ide_dap::source_map(sysroot, &program.commit_hash);
        }
        None => x.print("rustc did not answer, so String and Vec show without their content.\n"),
    }
    let pre_run_commands = ide_dap::read_types_command(&program.clashes).into_iter().collect();
    let config = LaunchConfig { program: program.path, args: program.args, env, cwd: Some(program.cwd), init_commands, pre_run_commands, source_map, tty: x.tty.clone(), stop_on_entry: false };
    let link = Link::new(adapter, jobs);
    let panic = link.panic.clone();
    link.call(
        move |a| {
            let prepared = |(mut sent, text): (Sent, Option<Rope>)| {
                sent.list = prepare(&sent, text.as_ref());
                sent
            };
            let prepared: Vec<Sent> = sent.into_iter().map(prepared).collect();
            let answer = a.launch(&config, &initial_for(&prepared, functions)).map_err(|e| e.to_string())?;
            panic.store(answer.functions.first().and_then(|f| f.id).unwrap_or(0), Ordering::SeqCst);
            Ok::<_, String>((prepared, answer))
        },
        move |s, launched| match launched {
            Ok((sent, answer)) => {
                let Some(x) = s.ws.debug.session.as_ref().filter(|x| x.id == id && x.is_active()) else { return };
                for sent in &sent {
                    if let Some((_, statuses)) = answer.files.iter().find(|(p, _)| *p == sent.path) {
                        s.ws.debug.breakpoints.answered(sent, statuses, &x.built);
                    }
                }
                if let Some(x) = session(s, id).filter(|x| x.phase == Phase::Starting) {
                    x.phase = Phase::Running;
                }
            }
            Err(e) => {
                let hint = e.contains("Not allowed to attach") || e.contains("attach failed") || e.contains("DevToolsSecurity");
                let hint = if hint { "\nmacOS did not let the debugger in. Run `sudo DevToolsSecurity -enable` once, then try again." } else { "" };
                fail(s, id, "The debugger could not start the program", Some(&format!("{e}{hint}")));
            }
        },
    );
    if let Some(x) = session(s, id) {
        x.link = Some(link);
    }
}

// ---------------------------------------------------------------------------------------------
// End

/// Ends the session with an error: its text goes to the console, which opens.
fn fail(s: &mut AppState, id: u64, outcome: &str, details: Option<&str>) {
    let Some(x) = session(s, id) else { return };
    if let Some(text) = details {
        x.print(&format!("\x1b[31m{outcome}\x1b[0m\n{text}\n"));
    }
    let stopped_by_user = outcome == "Stopped";
    end(s, id, Some(outcome));
    if let Some(x) = s.ws.debug.session.as_mut() {
        x.failed = !stopped_by_user;
    }
    if !stopped_by_user {
        s.ws.layout.show(ToolWindow::Debug);
    }
}

/// The session is over. `outcome` is the reason, or `None` for the exit code.
fn end(s: &mut AppState, id: u64, outcome: Option<&str>) {
    let Some(x) = session(s, id) else { return };
    x.phase = Phase::Ended;
    x.stop += 1;
    x.outcome = match (outcome, x.exit_code) {
        (Some(text), _) => text.to_string(),
        (None, Some(code)) => format!("finished, exit code {code}"),
        (None, None) => "finished".into(),
    };
    x.failed = outcome.is_none() && x.exit_code.is_some_and(|c| c != 0);
    (x.stopped, x.mark, x.saving) = (None, None, false);
    x.build_job.cancel_quietly();
    x.build.kill();
    x.kill_program();
    if x.mode == Mode::Debug && x.link.is_some() {
        // The output still in the tty arrives before the terminal ends.
        if let Some(t) = &x.terminal {
            t.finish();
        }
    }
    let link = x.link.take();
    s.ws.debug.breakpoints.forget_session();
    s.ws.debug.window.view = View::Console;
    if let Some(link) = link {
        // After its program the adapter still runs, and its polite end takes 0.3 s.
        link.current.store(u64::MAX, Ordering::SeqCst);
        let adapter = link.adapter.clone();
        s.jobs.spawn_quiet(move || drop(adapter.disconnect(true)), |_, ()| {});
    }
}

/// Stop, in any phase.
pub fn stop(s: &mut AppState) {
    let Some(id) = s.ws.debug.session.as_ref().filter(|x| x.is_active()).map(|x| x.id) else { return };
    end(s, id, Some("stopped"));
}

// ---------------------------------------------------------------------------------------------
// Events

fn on_event(s: &mut AppState, id: u64, event: Event) {
    let logs = s.ws.debug.breakpoints.all().any(|(_, b)| b.log_message.is_some());
    let Some(x) = session(s, id) else { return };
    match event {
        Event::Stopped { reason, thread, description, hit_breakpoints, .. } => {
            let expanded = s.ws.debug.window.expanded.clone();
            if let Some(x) = session(s, id) {
                on_stopped(x, expanded, Stop { reason, thread, description, hits: hit_breakpoints });
            }
        }
        // The program runs again without a command of ours.
        Event::Continued if x.phase == Phase::Paused => resumed(x),
        Event::Continued | Event::Process { .. } => {}
        Event::Output { category, text } => match category.as_str() {
            "stdout" => x.print(&text),
            "stderr" => {
                x.print(&text);
                x.log(&text);
                // LLDB stops at a breakpoint whose condition it cannot evaluate.
                if let Some((_, condition)) = text.split_once("evaluating condition of breakpoint ") {
                    let condition = condition.split_once(": ").map_or(condition, |(_, c)| c).trim();
                    s.notifications.warn("The program stopped because a condition is wrong", format!("LLDB cannot evaluate {condition}. The Console says why."));
                }
            }
            _ => {
                x.log(&text);
                // The text of a log message comes with LLDB's own reports.
                if logs && !["Process ", "Running ", "(lldb)", "Executing "].iter().any(|own| text.starts_with(own)) {
                    x.print(&text);
                }
            }
        },
        Event::Breakpoint(status) => {
            if let Some(x) = &s.ws.debug.session {
                s.ws.debug.breakpoints.changed(&status, &x.built);
            }
        }
        Event::Exited { code } => x.exit_code = Some(code),
        Event::Terminated => end(s, id, None),
        Event::AdapterDied { stderr } => fail(s, id, "the debugger crashed", Some(stderr.trim())),
    }
}

/// What a stop needs on screen, read on the queue thread.
enum StopData {
    /// A Step Into went on. Another stop follows.
    GoesOn,
    View(Box<Stopped>),
    Failed(String),
}

/// The adapter's `stopped` event.
struct Stop {
    reason: String,
    thread: Option<i64>,
    description: Option<String>,
    hits: Vec<i64>,
}

fn on_stopped(x: &mut Session, expanded: HashSet<String>, event: Stop) {
    let Some(link) = &x.link else { return };
    x.stop += 1;
    link.current.store(x.stop, Ordering::SeqCst);
    let (id, stop) = (x.id, x.stop);
    let (into, current, panic) = (link.into.clone(), link.current.clone(), link.panic.clone());
    link.call(
        move |a| {
            let stale = || current.load(Ordering::SeqCst) != stop;
            let panic = event.hits.contains(&panic.load(Ordering::SeqCst));
            read_stop(a, event, panic, &into, &expanded, &stale)
        },
        move |s, data| {
            if session(s, id).is_none_or(|x| x.stop != stop) {
                return;
            }
            match data {
                StopData::GoesOn => {}
                StopData::View(view) => show_stop(s, id, *view),
                StopData::Failed(e) => {
                    // Paused all the same: the user can resume or stop.
                    s.notifications.warn("The debugger did not describe the stop", e);
                    if let Some(x) = session(s, id) {
                        x.phase = Phase::Paused;
                        x.stopped = None;
                    }
                }
            }
        },
    );
}

fn read_stop(a: &ide_dap::Session, event: Stop, panic: bool, into: &Mutex<Option<StepInto>>, expanded: &HashSet<String>, stale: &dyn Fn() -> bool) -> StopData {
    let Stop { reason, thread, description, hits } = event;
    let into_state = lock(into).take();
    let mut threads = Vec::new();
    let thread = match thread {
        Some(t) => t,
        None => {
            threads = a.threads().unwrap_or_default();
            match threads.first() {
                Some(t) => t.id,
                None => return StopData::Failed("There is no thread.".into()),
            }
        }
    };
    if let Some(state) = into_state.filter(|_| reason == "step") {
        if step_on(a, thread, state, into) {
            return StopData::GoesOn;
        }
    }
    if threads.is_empty() {
        threads = a.threads().unwrap_or_default();
    }
    let (frames, more_frames) = match read_frames(a, thread, 0) {
        Ok(f) => f,
        Err(e) => return StopData::Failed(e),
    };
    let frame = stops::first_frame(&frames, panic);
    let variables = frames.get(frame).map_or(Children::NotLoaded, |f| read_scopes(a, f.id, expanded, stale));
    let mut view = Stopped { thread, reason, description, threads, frames, more_frames, frame, variables, watches: Vec::new(), evaluated: None, revision: 0, panic, message: None, since: None, hits };
    view.starts_waiting();
    StopData::View(Box::new(view))
}

/// Keeps a Step Into out of library code. Returns true when the program runs again.
fn step_on(a: &ide_dap::Session, thread: i64, state: StepInto, into: &Mutex<Option<StepInto>>) -> bool {
    let Some(top) = a.stack_trace(thread, 0, 1).ok().and_then(|t| t.frames.into_iter().next()) else { return false };
    let top = frame(top);
    let next = if top.library && state.tries < LIBRARY_STEPS {
        StepInto { tries: state.tries + 1, went_out: true, ..state }
    } else if !top.library && state.went_out && (&top.path, top.line) == (&state.from.0, state.from.1) {
        StepInto { went_out: false, ..state }
    } else {
        return false;
    };
    // Before the step: its stop can arrive first.
    let out = next.went_out;
    *lock(into) = Some(next);
    let stepped = if out { a.step_out(thread) } else { a.step_in(thread) };
    if stepped.is_err() {
        *lock(into) = None;
    }
    stepped.is_ok()
}

fn show_stop(s: &mut AppState, id: u64, view: Stopped) {
    let Some(x) = session(s, id) else { return };
    x.phase = Phase::Paused;
    x.resumed_at = None;
    let hits = view.hits.clone();
    // The values of the last stop stay until the new ones are there.
    let watches = x.stopped.take().map(|old| old.watches).unwrap_or_default();
    x.stopped = Some(Stopped { watches: watches.into_iter().map(Node::closed).collect(), ..view });
    stops::after_stop(s, &hits);
    s.ws.debug.window.view = View::Debugger;
    s.ws.debug.window.on_stop();
    s.ws.layout.show(ToolWindow::Debug);
    go_to_frame(s);
    watch::reload_watches(s);
}

/// Opens the chosen frame's file at its line. A frame without a source opens nothing.
pub(super) fn go_to_frame(s: &mut AppState) {
    let Some(x) = s.ws.debug.session.as_mut() else { return };
    let top_frame = x.stopped.as_ref().is_some_and(|st| st.frame == 0);
    let place = x.selected_frame().and_then(|f| Some((f.path.clone()?, x.line_now(f)?)));
    x.mark = place.clone().map(|(path, line)| Mark { path, line, top_frame, version: None });
    if let Some((path, line)) = place {
        s.open_location(&path, Some(Position::new(line, 0)), false);
    }
}

/// Moves the execution line along with the edits, like `Breakpoints::follow`.
pub fn follow(s: &mut AppState) {
    let Some(x) = &mut s.ws.debug.session else { return };
    let Some(mark) = &mut x.mark else { return };
    let doc = s.ws.tabs.editors().find(|e| e.path == mark.path).map(|e| &e.doc);
    if let (Some(doc), Some(version)) = (doc, mark.version) {
        let mut line = vec![mark.line];
        doc.shift_lines(version, &mut line, |l| l);
        // A deleted line: the mark stays where the line was.
        mark.line = line.first().copied().unwrap_or(mark.line).min(doc.line_count().saturating_sub(1));
    }
    mark.version = doc.map(|d| d.version());
}

// ---------------------------------------------------------------------------------------------
// Commands

/// The program runs again: what belongs to the stop is out of date.
fn resumed(x: &mut Session) {
    x.phase = Phase::Running;
    x.stop += 1;
    x.resumed_at = Some(Instant::now());
    if let Some(link) = &x.link {
        link.current.store(x.stop, Ordering::SeqCst);
    }
}

pub(super) fn paused(s: &mut AppState) -> Option<&mut Session> {
    s.ws.debug.session.as_mut().filter(|x| x.phase == Phase::Paused)
}

/// Runs a command that lets the paused program go on.
pub(super) fn go_on(s: &mut AppState, into: Option<StepInto>, command: impl FnOnce(&ide_dap::Session, i64) -> ide_dap::Result<()> + Send + 'static) {
    let ctx = s.ctx.clone();
    let Some(x) = paused(s) else { return };
    let Some(link) = &x.link else { return };
    // Without the data of the stop any thread does: LLDB resumes all of them.
    let thread = x.stopped.as_ref().map_or(0, |st| st.thread);
    let (id, state) = (x.id, link.into.clone());
    link.call(
        move |a| {
            *lock(&state) = into;
            command(a, thread).map_err(|e| e.to_string())
        },
        move |s, result| {
            let Err(e) = result else { return };
            if let Some(x) = session(s, id).filter(|x| x.phase == Phase::Running) {
                // It never ran, so the stop is still valid.
                x.phase = Phase::Paused;
                x.resumed_at = None;
                s.notifications.warn("The program did not go on", e);
                stops::forget_temporary(s);
            }
        },
    );
    resumed(x);
    ctx.request_repaint_after(STEP_GRACE);
}

pub fn resume(s: &mut AppState) {
    go_on(s, None, |a, thread| a.resume(thread));
}

pub fn step(s: &mut AppState, step: Step) {
    // Who steps from library code is there on purpose.
    let from = s.ws.debug.session.as_ref().and_then(|x| x.stopped.as_ref()?.frames.first()).filter(|f| !f.library && step == Step::Into);
    let into = from.map(|f| StepInto { from: (f.path.clone(), f.line), tries: 0, went_out: false });
    go_on(s, into, move |a, thread| match step {
        Step::Over => a.next(thread),
        Step::Into | Step::ForceInto => a.step_in(thread),
        Step::Out => a.step_out(thread),
    });
}

pub fn pause(s: &mut AppState) {
    let Some(x) = s.ws.debug.session.as_mut().filter(|x| x.phase == Phase::Running) else { return };
    let Some(link) = &x.link else { return };
    link.call(
        |a| a.threads().and_then(|t| a.pause(t.first().map_or(0, |t| t.id))).map_err(|e| e.to_string()),
        |s, result| {
            if let Err(e) = result {
                s.notifications.warn("Cannot pause the program", e);
            }
        },
    );
}

/// Ctrl+C in the console of a debugged program. True when there was a program to interrupt.
pub fn interrupt(s: &mut AppState) -> bool {
    let Some(link) = s.ws.debug.session.as_ref().filter(|x| x.phase == Phase::Running).and_then(|x| x.link.as_ref()) else { return false };
    link.adapter.interrupt();
    true
}
