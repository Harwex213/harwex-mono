//! One adapter process, from the start to its end.
//!
//! A reader thread routes responses to their waiters by `request_seq`, passes events on, and
//! answers the adapter's own requests. It also reaps the process, so nobody else waits for it.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use ide_lsp::framing::{frame, read_message};
use ide_lsp::{interrupt_group, keep_stderr_tail, kill_tree, lock};
use serde_json::{json, Map, Value};

use crate::rust::lldb_quote;
use crate::wire::{self, items};
use crate::{
    AdapterConfig, BreakpointStatus, Error, EvalContext, Evaluated, Event, InitialBreakpoints, LaunchConfig, LaunchedBreakpoints, Result,
    Scope, SourceBreakpoint, StackTrace, Thread, Variable,
};

/// How long `disconnect` waits for the answer, and then for the process to end. A stop of a
/// real program took 0.3 s.
const DISCONNECT_LIMIT: Duration = Duration::from_secs(5);
const EXIT_LIMIT: Duration = Duration::from_secs(3);
/// How long the end of the error output of a crashed adapter may take.
const STDERR_LIMIT: Duration = Duration::from_millis(500);

/// How long `debugserver` gets to end a paused program after the adapter died. It needs 30 ms,
/// or up to 1 s when the program was just being started.
const DEBUGSERVER_LIMIT: Duration = Duration::from_millis(1500);

/// Called on the reader thread. It must not block and must not call the session: a request
/// made there would wait for a response that only this thread can read.
type EventHandler = Box<dyn Fn(Event) + Send>;

/// A debug session: one adapter process and one program. See the crate docs.
pub struct Session {
    shared: Arc<Shared>,
    config: AdapterConfig,
    /// The channel of the launch: the `initialized` event and the `launch` response both arrive
    /// there, in any order. `launch` takes it, so a session launches once.
    startup: Mutex<Option<(Sender<Value>, Receiver<Value>)>>,
    capabilities: OnceLock<Value>,
}

struct Shared {
    /// Sequence numbers must grow in the order of the writes, so they share the lock.
    writer: Mutex<Writer>,
    pending: Mutex<HashMap<i64, Sender<Value>>>,
    /// Changes under the `pending` lock, so no request can wait on a reader that has ended.
    alive: AtomicBool,
    /// We ended the session, so the end of the process is not a crash.
    closing: AtomicBool,
    child: Mutex<Child>,
    /// 0 once the process is reaped: the number may belong to another process then.
    pid: AtomicU32,
    /// 0 while there is no program.
    debuggee: AtomicU32,
    /// The program runs, as far as we know: a resume was sent, or no stop has come yet.
    running: AtomicBool,
    /// The program was let go on purpose and must survive the adapter.
    detached: AtomicBool,
    /// A pause was requested and no stop has come since.
    pausing: AtomicBool,
    stderr: Arc<Mutex<String>>,
    /// Set when the process is reaped.
    gone: (Mutex<bool>, Condvar),
}

struct Writer {
    stdin: ChildStdin,
    seq: i64,
}

impl Writer {
    fn send(&mut self, msg: &Value) -> std::io::Result<()> {
        self.stdin.write_all(&frame(msg))?;
        self.stdin.flush()
    }
}

impl Session {
    /// Starts the adapter process. The program starts with [`Session::launch`].
    pub fn start(config: AdapterConfig, on_event: EventHandler) -> Result<Session> {
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.envs(config.env.iter().map(|(k, v)| (k, v)));
        // Its own process group, so `kill` reaches the helpers of the adapter.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        ide_lsp::hide_console(&mut cmd);
        let mut child = cmd.spawn().map_err(Error::Spawn)?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            return Err(Error::Spawn(std::io::Error::other("the adapter has no stdio")));
        };
        let pid = child.id();
        let shared = Arc::new(Shared {
            writer: Mutex::new(Writer { stdin, seq: 0 }),
            pending: Mutex::default(),
            alive: AtomicBool::new(true),
            closing: AtomicBool::new(false),
            child: Mutex::new(child),
            pid: AtomicU32::new(pid),
            debuggee: AtomicU32::new(0),
            running: AtomicBool::new(false),
            detached: AtomicBool::new(false),
            pausing: AtomicBool::new(false),
            stderr: Arc::default(),
            gone: (Mutex::new(false), Condvar::new()),
        });
        let (stderr_open, stderr_closed) = mpsc::channel();
        keep_stderr_tail(Watched { inner: stderr, _open: stderr_open }, shared.stderr.clone(), "dap-stderr");
        let (startup_tx, startup_rx) = mpsc::channel();
        let reader = Reader { shared: shared.clone(), on_event, startup: startup_tx.clone(), stderr_closed, ended: false };
        if let Err(e) = thread::Builder::new().name("dap-reader".into()).spawn(move || reader.run(stdout)) {
            shared.kill();
            let _ = lock(&shared.child).wait();
            return Err(Error::Spawn(e));
        }
        Ok(Session { shared, config, startup: Mutex::new(Some((startup_tx, startup_rx))), capabilities: OnceLock::new() })
    }

    /// Starts the program with its breakpoints in place. Returns when the program runs, or has
    /// already stopped: [`Event::Stopped`] can arrive before this call returns.
    ///
    /// A refused breakpoint does not stop the launch; it comes back unverified, with the reason.
    /// After any other error the adapter is killed, because half a session is of no use.
    pub fn launch(&self, launch: &LaunchConfig, breakpoints: &InitialBreakpoints) -> Result<LaunchedBreakpoints> {
        let Some((startup_tx, startup_rx)) = lock(&self.startup).take() else {
            return Err(Error::Request { command: "launch".into(), message: "The session was already launched.".into() });
        };
        let result = self.handshake(launch, breakpoints, startup_tx, &startup_rx);
        if result.is_err() {
            self.kill();
        }
        result
    }

    fn handshake(
        &self,
        launch: &LaunchConfig,
        breakpoints: &InitialBreakpoints,
        startup_tx: Sender<Value>,
        startup: &Receiver<Value>,
    ) -> Result<LaunchedBreakpoints> {
        let limit = self.config.launch_timeout;
        let deadline = Instant::now() + limit;
        let left = || deadline.saturating_duration_since(Instant::now());
        let capabilities = self.request_within("initialize", initialize_arguments(), left())?;
        let _ = self.capabilities.set(capabilities);
        self.shared.send("launch", launch_arguments(launch), startup_tx)?;

        let mut launched = false;
        // The next message of the startup channel: `true` for the `initialized` event.
        let next = || match startup.recv_timeout(left()) {
            Ok(msg) if msg["type"] == "event" => Ok(true),
            Ok(response) => response_body("launch", response).map(|_| false),
            Err(RecvTimeoutError::Timeout) => Err(Error::Timeout { command: "launch".into(), after: limit }),
            Err(RecvTimeoutError::Disconnected) => Err(self.shared.ended()),
        };
        while !next()? {
            launched = true;
        }
        let configured = self.configure(breakpoints, &left);
        if configured.is_err() && !launched {
            // The launch has often failed first, and its message is the useful one.
            if let Ok(response) = startup.try_recv() {
                response_body("launch", response)?;
            }
        }
        let configured = configured?;
        while !launched {
            launched = !next()?;
        }
        Ok(configured)
    }

    fn configure(&self, breakpoints: &InitialBreakpoints, left: &dyn Fn() -> Duration) -> Result<LaunchedBreakpoints> {
        let mut out = LaunchedBreakpoints::default();
        for (path, list) in &breakpoints.files {
            let answer = self.breakpoints_within("setBreakpoints", source_breakpoints_arguments(path, list), left());
            out.files.push((path.clone(), unverified_when_refused(answer, list.len())?));
        }
        if !breakpoints.functions.is_empty() {
            let answer = self.breakpoints_within("setFunctionBreakpoints", function_breakpoints_arguments(&breakpoints.functions), left());
            out.functions = unverified_when_refused(answer, breakpoints.functions.len())?;
        }
        // From here on the program runs until the first stop.
        self.shared.running.store(true, Ordering::SeqCst);
        self.request_within("configurationDone", json!({}), left())?;
        Ok(out)
    }

    /// Replaces all breakpoints of a file. The answers come in the order of `breakpoints`.
    pub fn set_breakpoints(&self, path: &Path, breakpoints: &[SourceBreakpoint]) -> Result<Vec<BreakpointStatus>> {
        self.breakpoints_within("setBreakpoints", source_breakpoints_arguments(path, breakpoints), self.config.request_timeout)
    }

    /// Replaces all function breakpoints. The answers come in the order of `names`.
    pub fn set_function_breakpoints(&self, names: &[String]) -> Result<Vec<BreakpointStatus>> {
        self.breakpoints_within("setFunctionBreakpoints", function_breakpoints_arguments(names), self.config.request_timeout)
    }

    fn breakpoints_within(&self, command: &str, arguments: Value, limit: Duration) -> Result<Vec<BreakpointStatus>> {
        let body = self.request_within(command, arguments, limit)?;
        Ok(items(&body["breakpoints"], wire::breakpoint_status))
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        let body = self.request("threads", json!({}))?;
        Ok(items(&body["threads"], wire::thread))
    }

    /// `levels` frames from frame `start`, the innermost first. `levels == 0` asks for all.
    pub fn stack_trace(&self, thread: i64, start: usize, levels: usize) -> Result<StackTrace> {
        let body = self.request("stackTrace", json!({"threadId": thread, "startFrame": start, "levels": levels}))?;
        let mut sources = wire::Sources::default();
        Ok(StackTrace {
            frames: items(&body["stackFrames"], |f| wire::stack_frame(f, &mut sources)),
            total: body["totalFrames"].as_u64().map(|n| n as usize),
        })
    }

    pub fn scopes(&self, frame: i64) -> Result<Vec<Scope>> {
        let body = self.request("scopes", json!({"frameId": frame}))?;
        Ok(items(&body["scopes"], wire::scope))
    }

    /// `count` children of a scope or a value, from child `start`. `count == 0` asks for all.
    ///
    /// References end when the program runs. `lldb-dap` answers an old one with an empty list
    /// or with another value, not with an error. The caller has to drop such answers.
    pub fn variables(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>> {
        let mut arguments = json!({"variablesReference": reference});
        if start > 0 || count > 0 {
            arguments["start"] = json!(start);
            arguments["count"] = json!(count);
        }
        let body = self.request("variables", arguments)?;
        Ok(items(&body["variables"], wire::variable))
    }

    /// Evaluates an expression. Without a frame it sees only globals.
    pub fn evaluate(&self, expression: &str, frame: Option<i64>, context: EvalContext) -> Result<Evaluated> {
        let context = match context {
            EvalContext::Watch => "watch",
            EvalContext::Hover => "hover",
            EvalContext::Repl => "repl",
        };
        let mut arguments = json!({"expression": expression, "context": context});
        if let Some(frame) = frame {
            arguments["frameId"] = json!(frame);
        }
        Ok(wire::evaluated(&self.request("evaluate", arguments)?, "result"))
    }

    /// Changes the child `name` of the scope or value `container`.
    pub fn set_variable(&self, container: i64, name: &str, value: &str) -> Result<Evaluated> {
        let body = self.request("setVariable", json!({"variablesReference": container, "name": name, "value": value}))?;
        Ok(wire::evaluated(&body, "value"))
    }

    pub fn resume(&self, thread: i64) -> Result<()> {
        self.run("continue", thread)
    }

    /// Asks the program to stop. [`Event::Stopped`] with the reason `pause` follows, unless
    /// the program stops for another reason first.
    pub fn pause(&self, thread: i64) -> Result<()> {
        // Before the request, because the stop can arrive before the answer.
        self.shared.pausing.store(true, Ordering::SeqCst);
        let result = self.control("pause", thread);
        if result.is_err() {
            self.shared.pausing.store(false, Ordering::SeqCst);
        }
        result
    }

    /// Step Over. `Ok` means the step began; [`Event::Stopped`] ends it.
    pub fn next(&self, thread: i64) -> Result<()> {
        self.run("next", thread)
    }

    pub fn step_in(&self, thread: i64) -> Result<()> {
        self.run("stepIn", thread)
    }

    pub fn step_out(&self, thread: i64) -> Result<()> {
        self.run("stepOut", thread)
    }

    /// A request that makes a paused program run.
    fn run(&self, command: &str, thread: i64) -> Result<()> {
        // Before the request, because the next stop can arrive before the answer.
        self.shared.running.store(true, Ordering::SeqCst);
        let result = self.control(command, thread);
        if matches!(result, Err(Error::Request { .. })) {
            self.shared.running.store(false, Ordering::SeqCst);
        }
        result
    }

    fn control(&self, command: &str, thread: i64) -> Result<()> {
        self.request(command, json!({"threadId": thread})).map(drop)
    }

    /// Ends the session and waits until the adapter process is gone. `terminate` also ends the
    /// program; otherwise the program keeps running without the debugger.
    ///
    /// An adapter that does not end in time is killed, and the result is the reason. A session
    /// that has already ended is `Ok`.
    pub fn disconnect(&self, terminate: bool) -> Result<()> {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.detached.store(!terminate, Ordering::SeqCst);
        let answer = self.request_within("disconnect", json!({"terminateDebuggee": terminate}), DISCONNECT_LIMIT);
        let answer = match answer {
            // It ended instead of answering, or before we asked.
            Err(Error::Ended { .. }) => Ok(()),
            other => other.map(drop),
        };
        if answer.is_ok() && self.shared.wait_gone(EXIT_LIMIT) {
            return Ok(());
        }
        self.kill();
        self.shared.wait_gone(EXIT_LIMIT);
        answer.and(Err(Error::Timeout { command: "disconnect".into(), after: EXIT_LIMIT }))
    }

    /// Kills the adapter and the program, and returns at once. Waiting requests fail with
    /// [`Error::Ended`]. After `disconnect(false)` the program is left alone.
    pub fn kill(&self) {
        self.shared.kill();
    }

    /// Ctrl+C in the program's terminal: SIGINT to the program and its children. That tty is not
    /// the program's controlling terminal, so the key itself sends nothing. What follows is up
    /// to LLDB: it stops the program, unless the launch ran [`crate::PASS_INTERRUPT`].
    pub fn interrupt(&self) {
        if let Some(pid) = self.debuggee_pid() {
            interrupt_group(pid);
        }
    }

    /// The adapter's process id, `None` once it is gone. Takes no lock.
    pub fn pid(&self) -> Option<u32> {
        Some(self.shared.pid.load(Ordering::SeqCst)).filter(|&pid| pid != 0)
    }

    /// The program's process id while it exists. Takes no lock. The program is in its own
    /// process group, not in the adapter's.
    pub fn debuggee_pid(&self) -> Option<u32> {
        Some(self.shared.debuggee.load(Ordering::SeqCst)).filter(|&pid| pid != 0)
    }

    /// False once the adapter has ended.
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::SeqCst)
    }

    /// What the adapter supports: the answer to `initialize`. `None` before the launch.
    pub fn capabilities(&self) -> Option<&Value> {
        self.capabilities.get()
    }

    fn request(&self, command: &str, arguments: Value) -> Result<Value> {
        self.request_within(command, arguments, self.config.request_timeout)
    }

    fn request_within(&self, command: &str, arguments: Value, limit: Duration) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        let seq = self.shared.send(command, arguments, tx)?;
        match rx.recv_timeout(limit) {
            Ok(response) => response_body(command, response),
            Err(RecvTimeoutError::Timeout) => {
                // A late answer finds no waiter and is dropped.
                lock(&self.shared.pending).remove(&seq);
                Err(Error::Timeout { command: command.into(), after: limit })
            }
            Err(RecvTimeoutError::Disconnected) => Err(self.shared.ended()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Never waits, because a session can drop on the UI thread.
        self.kill();
    }
}

impl Shared {
    fn send(&self, command: &str, arguments: Value, reply: Sender<Value>) -> Result<i64> {
        let mut writer = lock(&self.writer);
        writer.seq += 1;
        let seq = writer.seq;
        {
            let mut pending = lock(&self.pending);
            if !self.alive.load(Ordering::SeqCst) {
                return Err(self.ended());
            }
            pending.insert(seq, reply);
        }
        let msg = json!({"seq": seq, "type": "request", "command": command, "arguments": arguments});
        if writer.send(&msg).is_err() {
            lock(&self.pending).remove(&seq);
            return Err(self.ended());
        }
        Ok(seq)
    }

    fn ended(&self) -> Error {
        // The error output of an adapter that we stopped ourselves explains nothing.
        let stderr = if self.closing.load(Ordering::SeqCst) { String::new() } else { lock(&self.stderr).clone() };
        Error::Ended { stderr }
    }

    fn kill(&self) {
        self.closing.store(true, Ordering::SeqCst);
        // `debugserver` lets a running program go when the adapter dies, so it needs its own
        // signal. A paused program must not get one: `debugserver` kills it, and a second
        // signal at that moment leaves a zombie that nobody reaps. `sweep` is the safety net.
        if self.running.load(Ordering::SeqCst) {
            self.kill_debuggee();
        }
        // The lock is only ever held for a moment, and it keeps the reader from reaping the
        // process between the check and the signal.
        let mut child = lock(&self.child);
        if matches!(child.try_wait(), Ok(None)) {
            kill_tree(child.id());
        }
    }

    /// The program leads its own process group, so its children die too.
    fn kill_debuggee(&self) {
        let pid = self.take_debuggee();
        if pid != 0 {
            kill_tree(pid);
        }
    }

    /// The program that the session still has to end, 0 for none.
    fn take_debuggee(&self) -> u32 {
        let pid = self.debuggee.swap(0, Ordering::SeqCst);
        if self.detached.load(Ordering::SeqCst) {
            0
        } else {
            pid
        }
    }

    /// Ends a program that outlived the adapter: the adapter crashed while the program ran, or
    /// it was killed before we heard of the program.
    fn sweep(&self, debuggee: u32) {
        if debuggee == 0 {
            return;
        }
        if !self.running.load(Ordering::SeqCst) {
            thread::sleep(DEBUGSERVER_LIMIT);
        }
        kill_tree(debuggee);
    }

    fn wait_gone(&self, limit: Duration) -> bool {
        let (gone, changed) = &self.gone;
        let (gone, _) = changed.wait_timeout_while(lock(gone), limit, |gone| !*gone).unwrap_or_else(|e| e.into_inner());
        *gone
    }

    /// Waits for the process after its output has closed. It gets a moment to end by itself.
    fn reap(&self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut killed = false;
        loop {
            {
                let mut child = lock(&self.child);
                if !matches!(child.try_wait(), Ok(None)) {
                    self.pid.store(0, Ordering::SeqCst);
                    break;
                }
                if !killed && Instant::now() >= deadline {
                    kill_tree(child.id());
                    killed = true;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        *lock(&self.gone.0) = true;
        self.gone.1.notify_all();
    }
}

/// Passes reads through and drops its sender with the stream, so the reader thread knows when
/// the whole error output has arrived.
struct Watched<R> {
    inner: R,
    _open: Sender<()>,
}

impl<R: Read> Read for Watched<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

struct Reader {
    shared: Arc<Shared>,
    on_event: EventHandler,
    startup: Sender<Value>,
    stderr_closed: Receiver<()>,
    /// The final event was sent. Nothing may follow it.
    ended: bool,
}

impl Reader {
    fn run(mut self, stdout: ChildStdout) {
        let mut reader = BufReader::with_capacity(1 << 16, stdout);
        while let Ok(Some(msg)) = read_message(&mut reader) {
            match msg["type"].as_str() {
                Some("response") => {
                    let waiter = msg["request_seq"].as_i64().and_then(|seq| lock(&self.shared.pending).remove(&seq));
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(msg);
                    }
                }
                Some("event") if msg["event"] == "initialized" => {
                    let _ = self.startup.send(msg);
                }
                Some("event") => {
                    if let Some(event) = wire::event(msg["event"].as_str().unwrap_or_default(), &msg["body"]) {
                        self.emit(event);
                    }
                }
                Some("request") => self.refuse(&msg),
                _ => {}
            }
        }
        let crashed = !self.ended && !self.shared.closing.load(Ordering::SeqCst);
        if crashed {
            let _ = self.stderr_closed.recv_timeout(STDERR_LIMIT);
        }
        {
            let mut pending = lock(&self.shared.pending);
            self.shared.alive.store(false, Ordering::SeqCst);
            // Dropping the senders wakes every waiter right away.
            pending.clear();
        }
        let debuggee = self.shared.take_debuggee();
        self.emit(if crashed {
            Event::AdapterDied { stderr: lock(&self.shared.stderr).trim().to_string() }
        } else {
            Event::Terminated
        });
        let shared = self.shared.clone();
        // Ends the startup channel and the caller's handler before the waits.
        drop(self);
        shared.reap();
        shared.sweep(debuggee);
    }

    fn emit(&mut self, mut event: Event) {
        if self.ended {
            return;
        }
        match &mut event {
            Event::Stopped { reason, description, .. } => {
                self.shared.running.store(false, Ordering::SeqCst);
                // LLDB pauses with a signal, and `lldb-dap` reports the signal.
                let paused = self.shared.pausing.swap(false, Ordering::SeqCst);
                if paused && reason == "exception" && description.as_deref().is_some_and(|d| d.contains("SIGSTOP")) {
                    *reason = "pause".into();
                }
            }
            Event::Continued => self.shared.running.store(true, Ordering::SeqCst),
            Event::Process { pid } => self.shared.debuggee.store(*pid, Ordering::SeqCst),
            Event::Exited { .. } => self.shared.debuggee.store(0, Ordering::SeqCst),
            Event::Terminated | Event::AdapterDied { .. } => {
                self.shared.debuggee.store(0, Ordering::SeqCst);
                self.ended = true;
            }
            _ => {}
        }
        (self.on_event)(event);
    }

    /// The adapter asks us to do something, e.g. `runInTerminal`. We announced no such support,
    /// but an adapter without an answer would wait forever.
    fn refuse(&self, request: &Value) {
        let mut writer = lock(&self.shared.writer);
        writer.seq += 1;
        let msg = json!({
            "seq": writer.seq,
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": false,
            "message": "not supported",
        });
        let _ = writer.send(&msg);
    }
}

fn response_body(command: &str, mut response: Value) -> Result<Value> {
    if response["success"].as_bool() == Some(true) {
        return Ok(response.get_mut("body").map(Value::take).unwrap_or(Value::Null));
    }
    // `message` is a short code by the specification, and `body.error.format` the full text.
    // `lldb-dap` puts the reason of a refused `setVariable` into `body.message`.
    let message = [&response["body"]["error"]["format"], &response["message"], &response["body"]["message"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|m| !m.trim().is_empty())
        .map_or_else(|| format!("the debug adapter refused `{command}`"), str::to_string);
    Err(Error::Request { command: command.into(), message })
}

fn unverified_when_refused(answer: Result<Vec<BreakpointStatus>>, count: usize) -> Result<Vec<BreakpointStatus>> {
    match answer {
        Err(Error::Request { message, .. }) => {
            Ok(vec![BreakpointStatus { message: Some(message), ..BreakpointStatus::default() }; count])
        }
        other => other,
    }
}

fn initialize_arguments() -> Value {
    json!({
        "clientID": "harwex-ide",
        "clientName": "harwex-ide",
        "adapterID": "lldb-dap",
        "locale": "en",
        "linesStartAt1": true,
        "columnsStartAt1": true,
        "pathFormat": "path",
        "supportsVariableType": true,
        "supportsVariablePaging": true,
        // macOS does not let the debugger attach to a program that somebody else started, and
        // the launch hangs. The `tty` of the launch does the job instead.
        "supportsRunInTerminalRequest": false,
    })
}

fn launch_arguments(launch: &LaunchConfig) -> Value {
    let mut commands = launch.init_commands.clone();
    if let Some(tty) = &launch.tty {
        let tty = lldb_quote(tty);
        commands.extend(["input", "output", "error"].map(|stream| format!("settings set target.{stream}-path {tty}")));
    }
    let env: Map<String, Value> = launch.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let mut out = json!({
        "program": launch.program.to_string_lossy(),
        "args": launch.args,
        "env": env,
        "stopOnEntry": launch.stop_on_entry,
        "initCommands": commands,
        "preRunCommands": launch.pre_run_commands,
    });
    if let Some(cwd) = &launch.cwd {
        out["cwd"] = json!(cwd.to_string_lossy());
    }
    if !launch.source_map.is_empty() {
        out["sourceMap"] = launch.source_map.iter().map(|(from, to)| json!([from, to.to_string_lossy()])).collect();
    }
    out
}

fn source_breakpoints_arguments(path: &Path, breakpoints: &[SourceBreakpoint]) -> Value {
    json!({
        "source": {"path": path.to_string_lossy(), "name": path.file_name().map(|n| n.to_string_lossy())},
        "breakpoints": breakpoints.iter().map(wire::source_breakpoint).collect::<Vec<_>>(),
    })
}

fn function_breakpoints_arguments(names: &[String]) -> Value {
    json!({"breakpoints": names.iter().map(|name| json!({"name": name})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_of_a_refusal() {
        let text = |response: Value| response_body("setVariable", response).unwrap_err().to_string();
        assert_eq!(text(json!({"success": false, "message": null, "body": {"message": "'abc' is not a valid integer"}})), "'abc' is not a valid integer");
        assert_eq!(text(json!({"success": false, "message": "short", "body": {"error": {"format": "long"}}})), "long");
        assert_eq!(text(json!({"success": false})), "the debug adapter refused `setVariable`");
    }
}
