//! Drives the real `lldb-dap`: stops at a line, prints the locals, steps, runs to the end, and
//! then kills a second session. It checks that no process stays behind.
//!
//! ```sh
//! cargo run -p ide-dap --example smoke -- <program> <source file> <line> [--tty <path>] [--adapter <path>]
//! ```
//!
//! `line` is 1-based, as in an editor. The program must reach it without input and then end.

use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ide_dap::{
    find_adapter, rust_init_commands, rust_type_name, source_map, AdapterConfig, EvalContext, Event, InitialBreakpoints, LaunchConfig, Session,
    SourceBreakpoint,
};

type AnyError = Box<dyn std::error::Error>;

const T: Duration = Duration::from_secs(60);
const STEPS: usize = 8;

fn main() {
    // The program of the "running" scenario.
    if std::env::args().nth(1).as_deref() == Some("--sleep") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if let Err(e) = run() {
        eprintln!("smoke failed: {e}");
        exit(1);
    }
}

struct Options {
    program: PathBuf,
    source: PathBuf,
    line: usize,
    tty: Option<PathBuf>,
    adapter: Option<PathBuf>,
}

fn options() -> Result<Options, AnyError> {
    let (mut free, mut tty, mut adapter) = (Vec::new(), None, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tty" => tty = Some(args.next().ok_or("--tty needs a path")?.into()),
            "--adapter" => adapter = Some(args.next().ok_or("--adapter needs a path")?.into()),
            _ => free.push(arg),
        }
    }
    let [program, source, line] = free.as_slice() else {
        return Err("usage: smoke <program> <source file> <line> [--tty <path>] [--adapter <path>]".into());
    };
    let line = line.parse::<usize>()?.checked_sub(1).ok_or("lines count from 1")?;
    Ok(Options { program: ide_lsp::canonical(Path::new(program)), source: ide_lsp::canonical(Path::new(source)), line, tty, adapter })
}

fn rustc(args: &[&str]) -> Result<String, AnyError> {
    let out = Command::new("rustc").args(args).output()?;
    Ok(String::from_utf8(out.stdout)?)
}

struct Running {
    session: Session,
    events: Receiver<Event>,
    pids: Vec<u32>,
    thread: i64,
}

impl Running {
    /// Waits for the next stop. Prints the output that comes before it.
    fn stopped(&self) -> Result<i64, AnyError> {
        loop {
            match self.events.recv_timeout(T)? {
                Event::Stopped { reason, thread, .. } => {
                    print!("[{reason}] ");
                    return Ok(thread.ok_or("a stop without a thread")?);
                }
                Event::Output { category, text } if category != "console" => print!("  {category}: {text}"),
                event if event.is_final() => return Err(format!("no stop, but {event:?}").into()),
                _ => {}
            }
        }
    }

    fn to_the_end(&self) -> Result<Vec<Event>, AnyError> {
        let mut out = Vec::new();
        while !out.last().is_some_and(Event::is_final) {
            match self.events.recv_timeout(T)? {
                Event::Output { category, text } if category != "console" => print!("  {category}: {text}"),
                Event::Output { .. } => {}
                event => out.push(event),
            }
        }
        Ok(out)
    }
}

fn launch(options: &Options, adapter: &Path) -> Result<Running, AnyError> {
    let sysroot = PathBuf::from(rustc(&["--print", "sysroot"])?.trim());
    let version = rustc(&["-vV"])?;
    let hash = version.lines().find_map(|l| l.strip_prefix("commit-hash: ")).unwrap_or_default();
    let (tx, events) = mpsc::channel();
    let begin = Instant::now();
    let session = Session::start(AdapterConfig::new(adapter), Box::new(move |event| drop(tx.send(event))))?;
    let config = LaunchConfig {
        program: options.program.clone(),
        cwd: options.program.parent().map(Path::to_path_buf),
        init_commands: rust_init_commands(&sysroot),
        source_map: source_map(&sysroot, hash),
        tty: options.tty.clone(),
        ..LaunchConfig::default()
    };
    let breakpoints =
        InitialBreakpoints { files: vec![(options.source.clone(), vec![SourceBreakpoint::at(options.line)])], functions: vec!["rust_panic".into()] };
    let set = session.launch(&config, &breakpoints)?;
    println!("launch: {:.0?}", begin.elapsed());
    for b in set.files.iter().flat_map(|(_, list)| list).chain(&set.functions) {
        println!("  breakpoint {:?}: verified {}, line {:?} {}", b.id, b.verified, b.line.map(|l| l + 1), b.message.as_deref().unwrap_or(""));
    }
    let mut running = Running { session, events, pids: Vec::new(), thread: 0 };
    running.thread = running.stopped()?;
    println!("thread {}, first stop: {:.0?} after the start", running.thread, begin.elapsed());
    running.pids = running.session.pid().into_iter().chain(running.session.debuggee_pid()).collect();
    if running.pids.len() != 2 {
        return Err("the adapter or the program has no pid".into());
    }
    // `debugserver` is a child of the adapter, and only the process table knows it.
    running.pids.extend(children(running.pids[0])?);
    Ok(running)
}

fn children(parent: u32) -> Result<Vec<u32>, AnyError> {
    let out = Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output()?;
    let table = String::from_utf8(out.stdout)?;
    Ok(table
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace().map(str::parse::<u32>);
            let (pid, ppid) = (columns.next()?.ok()?, columns.next()?.ok()?);
            (ppid == parent).then_some(pid)
        })
        .collect())
}

/// Fails when one of `pids` still runs after a grace period.
fn check_gone(pids: &[u32]) -> Result<(), AnyError> {
    let begin = Instant::now();
    loop {
        let left: Vec<u32> = pids
            .iter()
            .copied()
            .filter(|pid| Command::new("/bin/ps").args(["-p", &pid.to_string()]).output().is_ok_and(|o| o.status.success()))
            .collect();
        if left.is_empty() {
            println!("processes {pids:?} are gone after {:.0?}", begin.elapsed());
            return Ok(());
        }
        if begin.elapsed() > Duration::from_secs(5) {
            return Err(format!("processes stay behind: {left:?}").into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The stack and the locals of the innermost frame, as the IDE reads them at every stop.
fn read_stop(session: &Session, thread: i64, print: bool) -> Result<String, AnyError> {
    let stack = session.stack_trace(thread, 0, 20)?;
    let top = stack.frames.first().ok_or("an empty stack")?;
    let locals = session.scopes(top.id)?.into_iter().next().ok_or("no scopes")?;
    let variables = session.variables(locals.reference, 0, 0)?;
    if print {
        for frame in stack.frames.iter().take(4) {
            let path = frame.path.as_deref().map(|p| p.display().to_string()).unwrap_or_default();
            println!("  {} {path}:{:?}:{:?}", frame.name, frame.line.map(|l| l + 1), frame.column.map(|c| c + 1));
        }
        for v in &variables {
            let value: String = v.value.chars().take(80).collect();
            println!("    {}: {} = {value}", v.name, rust_type_name(v.type_name.as_deref().unwrap_or_default()));
        }
    }
    Ok(format!("{}:{}", top.name, top.line.map_or(0, |l| l + 1)))
}

fn run() -> Result<(), AnyError> {
    let options = options()?;
    let begin = Instant::now();
    let adapter = find_adapter(options.adapter.as_deref())?;
    println!("adapter {} found in {:.0?}", adapter.display(), begin.elapsed());

    println!("\n== stop, locals, steps, continue");
    let run = launch(&options, &adapter)?;
    let session = &run.session;
    let thread = run.thread;
    let begin = Instant::now();
    let at = read_stop(session, thread, true)?;
    println!("stopped at {at}, read in {:.1?}", begin.elapsed());
    if !at.ends_with(&format!(":{}", options.line + 1)) {
        return Err(format!("expected line {}", options.line + 1).into());
    }
    let frame = session.stack_trace(thread, 0, 1)?.frames[0].id;
    println!("evaluate 1 + 1 = {}", session.evaluate("1 + 1", Some(frame), EvalContext::Watch)?.value);
    match session.evaluate("no_such_name", Some(frame), EvalContext::Watch) {
        Err(e) => println!("a wrong expression: {}", e.to_string().lines().next().unwrap_or_default()),
        Ok(v) => return Err(format!("no_such_name has a value: {v:?}").into()),
    }
    for _ in 0..STEPS {
        let begin = Instant::now();
        session.next(thread)?;
        run.stopped()?;
        let at = read_stop(session, thread, false)?;
        println!("{at}, step with stack and locals: {:.1?}", begin.elapsed());
    }
    session.set_breakpoints(&options.source, &[])?;
    session.set_function_breakpoints(&[])?;
    session.resume(thread)?;
    println!("end of the program: {:?}", run.to_the_end()?);
    let begin = Instant::now();
    session.disconnect(true)?;
    println!("disconnect: {:.0?}", begin.elapsed());
    check_gone(&run.pids)?;

    println!("\n== stop a paused program");
    let run = launch(&options, &adapter)?;
    let begin = Instant::now();
    run.session.disconnect(true)?;
    println!("disconnect: {:.0?}, events {:?}", begin.elapsed(), run.to_the_end()?);
    check_gone(&run.pids)?;

    println!("\n== kill");
    let run = launch(&options, &adapter)?;
    let begin = Instant::now();
    run.session.kill();
    println!("kill returned in {:.1?}, events {:?}", begin.elapsed(), run.to_the_end()?);
    check_gone(&run.pids)?;

    // `debugserver` ends a paused program with the adapter, but not a running one.
    println!("\n== kill while the program runs");
    let (tx, events) = mpsc::channel();
    let session = Session::start(AdapterConfig::new(&adapter), Box::new(move |event| drop(tx.send(event))))?;
    let config = LaunchConfig { program: std::env::current_exe()?, args: vec!["--sleep".into()], ..LaunchConfig::default() };
    session.launch(&config, &InitialBreakpoints::default())?;
    let adapter_pid = session.pid().ok_or("the adapter has no pid")?;
    let mut pids = vec![adapter_pid, session.debuggee_pid().ok_or("the program has no pid")?];
    pids.extend(children(adapter_pid)?);
    std::thread::sleep(Duration::from_millis(300));
    let thread = session.threads()?.first().ok_or("no threads")?.id;
    let run = Running { session, events, pids, thread };
    let begin = Instant::now();
    run.session.pause(run.thread)?;
    run.stopped()?;
    println!("pause: {:.0?}", begin.elapsed());
    run.session.resume(run.thread)?;
    std::thread::sleep(Duration::from_millis(300));
    let begin = Instant::now();
    run.session.kill();
    println!("kill returned in {:.1?}, events {:?}", begin.elapsed(), run.to_the_end()?);
    check_gone(&run.pids)?;
    println!("\nsmoke passed");
    Ok(())
}
