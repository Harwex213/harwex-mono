//! `Session` against the scripted fake adapter (`src/fake.rs`): the launch in every order the
//! protocol allows, events, requests from many threads, refusals, timeouts, and every way a
//! session can end. No test needs a real debugger.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ide_dap::{
    AdapterConfig, BreakpointStatus, Error, EvalContext, Evaluated, Event, InitialBreakpoints, LaunchConfig, Session, SourceBreakpoint, Thread,
};
use serde_json::{json, Value};

const T: Duration = Duration::from_secs(10);

struct Fixture {
    tmp: tempfile::TempDir,
    session: Arc<Session>,
    events: Receiver<Event>,
}

fn start(script: Value) -> Fixture {
    start_with(script, |_| {})
}

fn start_with(mut script: Value, adjust: impl FnOnce(&mut AdapterConfig)) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    script["log"] = json!(tmp.path().join("log.jsonl"));
    let file = tmp.path().join("script.json");
    std::fs::write(&file, script.to_string()).unwrap();
    let mut config = AdapterConfig::new(env!("CARGO_BIN_EXE_ide-dap-fake-adapter"));
    config.args = vec![file.to_string_lossy().into_owned()];
    config.request_timeout = T;
    config.launch_timeout = T;
    adjust(&mut config);
    let (tx, events) = mpsc::channel();
    let session = Session::start(config, Box::new(move |event| drop(tx.send(event)))).unwrap();
    Fixture { tmp, session: Arc::new(session), events }
}

impl Fixture {
    fn launch(&self) {
        self.session.launch(&launch_config(), &InitialBreakpoints::default()).unwrap();
    }

    fn event(&self) -> Event {
        self.events.recv_timeout(T).expect("an event")
    }

    /// Every remaining event. The handler is dropped with the session's reader, which ends the
    /// channel, so nothing can arrive later.
    fn rest(&self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            match self.events.recv_timeout(T) {
                Ok(event) => out.push(event),
                Err(mpsc::RecvTimeoutError::Disconnected) => return out,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("the event channel stays open; got {out:?}"),
            }
        }
    }

    /// What the adapter received.
    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.tmp.path().join("log.jsonl")).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn commands(&self) -> Vec<String> {
        self.log().iter().map(|m| m["command"].as_str().unwrap().to_string()).collect()
    }

    fn arguments(&self, command: &str) -> Value {
        self.log().iter().rfind(|m| m["command"] == command).unwrap_or_else(|| panic!("no {command}"))["arguments"].clone()
    }

    fn wait_gone(&self) {
        let start = Instant::now();
        while self.session.pid().is_some() {
            assert!(start.elapsed() < T, "the adapter process is still there");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn launch_config() -> LaunchConfig {
    LaunchConfig { program: "/bin/program".into(), ..LaunchConfig::default() }
}

fn status(id: i64, line: usize) -> BreakpointStatus {
    BreakpointStatus { id: Some(id), verified: true, line: Some(line), message: None }
}

/// The launch, one stop, all the reads, a step, and the end of the program.
#[test]
fn full_cycle() {
    let fx = start(json!({"on": {
        "configurationDone": [
            {"default": true},
            {"event": "output", "body": {"category": "stdout", "output": "hello\n"}},
            {"event": "stopped", "body": {"reason": "breakpoint", "threadId": 7, "description": "breakpoint 1.1", "hitBreakpointIds": [1], "allThreadsStopped": true}},
        ],
        "threads": [{"respond": {"threads": [{"id": 7, "name": "main"}, {"id": 8, "name": "worker"}]}}],
        "stackTrace": [{"respond": {"totalFrames": 22, "stackFrames": [
            {"id": 100, "name": "app::main", "line": 9, "column": 5, "source": {"path": "/no/such/main.rs", "name": "main.rs"}},
            {"id": 101, "name": "start", "line": 0, "column": 0},
        ]}}],
        "scopes": [{"respond": {"scopes": [
            {"name": "Locals", "variablesReference": 1, "expensive": false},
            {"name": "Registers", "variablesReference": 3, "expensive": true},
        ]}}],
        "variables": {"by": "variablesReference", "cases": {
            "1": [{"respond": {"variables": [
                {"name": "name", "value": "\"Привет\"", "type": "alloc::string::String", "variablesReference": 4, "indexedVariables": 12, "evaluateName": "name"},
                {"name": "i", "value": "3", "type": "unsigned int", "variablesReference": 0},
            ]}}],
        }, "else": [{"fail": "stale reference"}]},
        "evaluate": [{"respond": {"result": "$args.expression", "type": "int", "variablesReference": 0}}],
        "setVariable": [{"respond": {"value": "$args.value", "variablesReference": 0}}],
        "next": [{"respond": {}}, {"event": "stopped", "body": {"reason": "step", "threadId": "$args.threadId"}}],
        "continue": [
            {"respond": {"allThreadsContinued": true}},
            {"event": "continued", "body": {"threadId": 7}},
            {"event": "exited", "body": {"exitCode": 101}},
            {"event": "terminated"},
        ],
    }}));
    let s = &fx.session;
    assert!(s.is_alive() && s.pid().is_some());
    assert_eq!(s.debuggee_pid(), None);
    assert!(s.capabilities().is_none());

    let main_rs = PathBuf::from("/no/such/main.rs");
    let conditional = SourceBreakpoint { condition: Some("i == 3".into()), ..SourceBreakpoint::at(8) };
    let launch = LaunchConfig {
        program: "/bin/program".into(),
        args: vec!["--port".into(), "80 80".into()],
        env: vec![("RUST_LOG".into(), "debug".into())],
        cwd: Some("/work dir".into()),
        init_commands: vec!["first".into()],
        pre_run_commands: vec!["loaded".into()],
        source_map: vec![("/rustc/abc/library".into(), "/src/library".into())],
        tty: Some("/dev/ttys009".into()),
        stop_on_entry: true,
    };
    let initial = InitialBreakpoints { files: vec![(main_rs.clone(), vec![conditional, SourceBreakpoint::at(20)])], functions: vec!["rust_panic".into()] };
    let set = s.launch(&launch, &initial).unwrap();
    assert_eq!(set.files, [(main_rs.clone(), vec![status(1, 8), status(2, 20)])]);
    assert_eq!(set.functions.len(), 1);
    assert_eq!(s.capabilities().unwrap()["supportsSetVariable"], true);

    assert_eq!(fx.commands(), ["initialize", "launch", "setBreakpoints", "setFunctionBreakpoints", "configurationDone"]);
    assert_eq!(fx.arguments("initialize")["supportsRunInTerminalRequest"], false);
    assert_eq!(
        fx.arguments("launch"),
        json!({
            "program": "/bin/program", "args": ["--port", "80 80"], "env": {"RUST_LOG": "debug"}, "cwd": "/work dir", "stopOnEntry": true,
            "sourceMap": [["/rustc/abc/library", "/src/library"]],
            "preRunCommands": ["loaded"],
            "initCommands": [
                "first",
                "settings set target.input-path \"/dev/ttys009\"",
                "settings set target.output-path \"/dev/ttys009\"",
                "settings set target.error-path \"/dev/ttys009\"",
            ],
        })
    );
    assert_eq!(
        fx.arguments("setBreakpoints"),
        json!({"source": {"path": "/no/such/main.rs", "name": "main.rs"}, "breakpoints": [{"line": 9, "condition": "i == 3"}, {"line": 21}]})
    );
    assert_eq!(fx.arguments("setFunctionBreakpoints"), json!({"breakpoints": [{"name": "rust_panic"}]}));

    let Event::Process { pid } = fx.event() else { panic!("the process event comes first") };
    assert_eq!(s.debuggee_pid(), Some(pid));
    assert_eq!(fx.event(), Event::Output { category: "stdout".into(), text: "hello\n".into() });
    assert_eq!(
        fx.event(),
        Event::Stopped {
            reason: "breakpoint".into(),
            thread: Some(7),
            description: Some("breakpoint 1.1".into()),
            text: None,
            hit_breakpoints: vec![1],
            all_threads: true,
        }
    );

    assert_eq!(s.threads().unwrap(), [Thread { id: 7, name: "main".into() }, Thread { id: 8, name: "worker".into() }]);
    let stack = s.stack_trace(7, 0, 20).unwrap();
    assert_eq!(fx.arguments("stackTrace"), json!({"threadId": 7, "startFrame": 0, "levels": 20}));
    assert_eq!(stack.total, Some(22));
    assert_eq!((stack.frames[0].line, stack.frames[0].column, stack.frames[0].path.clone()), (Some(8), Some(4), Some(main_rs.clone())));
    assert_eq!((stack.frames[1].line, stack.frames[1].column, stack.frames[1].path.clone()), (None, None, None));
    let scopes = s.scopes(100).unwrap();
    assert_eq!((scopes[0].name.as_str(), scopes[0].reference, scopes[1].expensive), ("Locals", 1, true));

    let locals = s.variables(1, 0, 0).unwrap();
    assert_eq!(fx.arguments("variables"), json!({"variablesReference": 1}), "no paging unless asked");
    assert_eq!((locals[0].value.as_str(), locals[0].reference, locals[0].indexed), ("\"Привет\"", 4, Some(12)));
    assert_eq!(locals[1].type_name.as_deref(), Some("unsigned int"));
    s.variables(1, 100, 50).unwrap();
    assert_eq!(fx.arguments("variables"), json!({"variablesReference": 1, "start": 100, "count": 50}));
    assert!(matches!(s.variables(99, 0, 0), Err(Error::Request { .. })));

    let value = s.evaluate("total + 1", Some(100), EvalContext::Watch).unwrap();
    assert_eq!(value, Evaluated { value: "total + 1".into(), type_name: Some("int".into()), ..Evaluated::default() });
    assert_eq!(fx.arguments("evaluate"), json!({"expression": "total + 1", "frameId": 100, "context": "watch"}));
    assert_eq!(s.set_variable(1, "i", "42").unwrap().value, "42");
    assert_eq!(s.set_breakpoints(&main_rs, &[]).unwrap(), []);

    s.next(7).unwrap();
    assert!(matches!(fx.event(), Event::Stopped { reason, thread: Some(7), .. } if reason == "step"));
    s.resume(7).unwrap();
    assert_eq!(fx.event(), Event::Continued);
    assert_eq!(fx.event(), Event::Exited { code: 101 });
    assert_eq!(fx.event(), Event::Terminated);
    assert_eq!(s.debuggee_pid(), None);
    // The adapter waits for the disconnect; its own `terminated` is not repeated.
    assert!(s.is_alive());
    s.disconnect(true).unwrap();
    assert_eq!(s.pid(), None);
    assert_eq!(fx.rest(), []);
    s.disconnect(true).unwrap();
}

#[test]
fn every_control_request_names_the_thread() {
    let fx = start(json!({}));
    fx.launch();
    let s = &fx.session;
    s.resume(5).unwrap();
    s.pause(5).unwrap();
    s.next(5).unwrap();
    s.step_in(5).unwrap();
    s.step_out(5).unwrap();
    let log = fx.log();
    let sent: Vec<&str> = log[3..].iter().map(|m| m["command"].as_str().unwrap()).collect();
    assert_eq!(sent, ["continue", "pause", "next", "stepIn", "stepOut"]);
    assert!(log[3..].iter().all(|m| m["arguments"] == json!({"threadId": 5})));
}

/// The specification leaves the moment of the `launch` response open.
#[test]
fn launch_response_at_any_point() {
    let late = json!([{"respond": {}}, {"event": "stopped", "body": {"reason": "entry"}}, {"sleep_ms": 100}, {"to": "launch", "respond": {}}]);
    for on in [
        // Before the `initialized` event.
        json!({"launch": [{"respond": {}}, {"sleep_ms": 50}, {"event": "initialized"}], "configurationDone": [{"respond": {}}]}),
        // Between the event and the breakpoints.
        json!({"launch": [{"event": "initialized"}, {"respond": {}}], "configurationDone": [{"respond": {}}]}),
        // Before the answer to `configurationDone`.
        json!({"configurationDone": [{"to": "launch", "respond": {}}, {"respond": {}}]}),
        // Long after everything else.
        json!({"configurationDone": late}),
        // The event already after `initialize`, before the launch request.
        json!({"initialize": [{"default": true}, {"event": "initialized"}], "launch": [], "configurationDone": [{"respond": {}}, {"to": "launch", "respond": {}}]}),
    ] {
        let fx = start(json!({"on": on.clone()}));
        let initial = InitialBreakpoints { files: vec![("/a.rs".into(), vec![SourceBreakpoint::at(0)])], functions: vec![] };
        let set = fx.session.launch(&launch_config(), &initial).unwrap_or_else(|e| panic!("{on}: {e}"));
        assert_eq!(set.files[0].1, [status(1, 0)], "{on}");
        assert_eq!(fx.commands(), ["initialize", "launch", "setBreakpoints", "configurationDone"], "{on}");
    }
}

#[test]
fn a_failed_launch_reports_the_reason_and_leaves_no_process() {
    for on in [
        json!({"launch": [{"fail": "'/bin/program' does not exist"}]}),
        // The refusal arrives while the breakpoints are being set, and those then fail too.
        json!({"launch": [{"event": "initialized"}], "configurationDone": [{"to": "launch", "fail": "'/bin/program' does not exist"}, {"fail": "no target"}]}),
        json!({"configurationDone": [{"respond": {}}, {"to": "launch", "fail": "'/bin/program' does not exist"}]}),
    ] {
        let fx = start(json!({"on": on.clone()}));
        let error = fx.session.launch(&launch_config(), &InitialBreakpoints::default()).unwrap_err();
        assert!(matches!(&error, Error::Request { command, .. } if command == "launch"), "{on}: {error:?}");
        assert_eq!(error.to_string(), "'/bin/program' does not exist");
        fx.wait_gone();
        assert_eq!(fx.rest(), [Event::Terminated], "{on}");
    }
}

#[test]
fn a_launch_without_an_answer_times_out() {
    let fx = start_with(json!({"on": {"launch": []}}), |c| c.launch_timeout = Duration::from_millis(400));
    let begin = Instant::now();
    let error = fx.session.launch(&launch_config(), &InitialBreakpoints::default()).unwrap_err();
    assert!(matches!(&error, Error::Timeout { command, .. } if command == "launch"), "{error:?}");
    assert!(begin.elapsed() < Duration::from_secs(5));
    fx.wait_gone();
    assert_eq!(fx.rest(), [Event::Terminated]);
}

#[test]
fn a_session_launches_once() {
    let fx = start(json!({}));
    fx.launch();
    assert!(matches!(fx.session.launch(&launch_config(), &InitialBreakpoints::default()), Err(Error::Request { .. })));
    assert!(fx.session.is_alive(), "the second launch does not hurt the running session");
    fx.session.threads().unwrap();
}

#[test]
fn a_refused_breakpoint_does_not_stop_the_launch() {
    let fx = start(json!({"on": {"setFunctionBreakpoints": [{"fail": "no functions here"}]}}));
    let initial = InitialBreakpoints { files: vec![], functions: vec!["a".into(), "b".into()] };
    let set = fx.session.launch(&launch_config(), &initial).unwrap();
    let refused = BreakpointStatus { message: Some("no functions here".into()), ..BreakpointStatus::default() };
    assert_eq!(set.functions, [refused.clone(), refused]);
}

#[test]
fn a_dead_adapter_fails_waiting_requests_and_reports_its_stderr() {
    let fx = start(json!({"on": {"threads": [{"stderr": "assertion failed: бум"}, {"sleep_ms": 100}, {"exit": 134}], "scopes": []}}));
    fx.launch();
    assert!(matches!(fx.event(), Event::Process { .. }));
    let waiting = {
        let session = fx.session.clone();
        std::thread::spawn(move || session.scopes(1))
    };
    // The unanswered request must be on its way before the crash.
    let begin = Instant::now();
    while !fx.commands().contains(&"scopes".to_string()) {
        assert!(begin.elapsed() < T);
        std::thread::sleep(Duration::from_millis(5));
    }
    for result in [fx.session.threads().map(drop), waiting.join().unwrap().map(drop)] {
        assert!(matches!(&result, Err(Error::Ended { stderr }) if stderr.contains("assertion failed: бум")), "{result:?}");
    }
    assert!(begin.elapsed() < Duration::from_secs(5), "nobody waits for the timeout");
    assert_eq!(fx.rest(), [Event::AdapterDied { stderr: "assertion failed: бум".into() }]);
    fx.wait_gone();
    assert!(!fx.session.is_alive());
    assert_eq!(fx.session.debuggee_pid(), None);
    assert!(matches!(fx.session.threads(), Err(Error::Ended { .. })));
    fx.session.disconnect(true).unwrap();
}

#[test]
fn death_during_the_launch() {
    let fx = start(json!({"on": {"launch": [{"stderr": "dyld: missing library"}, {"exit": 1}]}}));
    let error = fx.session.launch(&launch_config(), &InitialBreakpoints::default()).unwrap_err();
    assert!(matches!(&error, Error::Ended { stderr } if stderr.contains("missing library")), "{error:?}");
    assert_eq!(fx.rest(), [Event::AdapterDied { stderr: "dyld: missing library".into() }]);
}

#[test]
fn a_late_answer_is_dropped() {
    let fx = start_with(
        json!({"on": {
            "evaluate": [{"after_ms": 400, "respond": {"result": "late"}}],
            "threads": [{"respond": {"threads": [{"id": 1, "name": "main"}]}}],
        }}),
        |c| c.request_timeout = Duration::from_millis(150),
    );
    fx.launch();
    let error = fx.session.evaluate("x", None, EvalContext::Hover).unwrap_err();
    assert!(matches!(&error, Error::Timeout { command, .. } if command == "evaluate"), "{error:?}");
    // The late answer arrives between these requests and must not reach any of them.
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_millis(600) {
        assert_eq!(fx.session.threads().unwrap().len(), 1);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(fx.session.is_alive());
}

#[test]
fn a_refused_request_keeps_the_session() {
    let fx = start(json!({"on": {"evaluate": {"calls": [
        [{"fail": "use of undeclared identifier 'zzz'\n"}],
        [{"respond": {"result": "5"}}],
    ]}}}));
    fx.launch();
    let error = fx.session.evaluate("zzz", Some(1), EvalContext::Repl).unwrap_err();
    assert_eq!(error.to_string(), "use of undeclared identifier 'zzz'");
    assert_eq!(fx.session.evaluate("age", Some(1), EvalContext::Repl).unwrap().value, "5");
}

#[test]
fn unknown_events_and_requests_of_the_adapter() {
    let fx = start(json!({"on": {"configurationDone": [
        {"event": "module", "body": {"reason": "new"}},
        {"event": "somethingNew", "body": {"a": 1}},
        {"event": "process", "body": {"name": "no pid"}},
        {"request": "runInTerminal", "arguments": {"args": ["x"]}},
        {"default": true},
        {"event": "breakpoint", "body": {"reason": "changed", "breakpoint": {"id": 1, "verified": true, "line": 12}}},
    ]}}));
    fx.launch();
    assert!(matches!(fx.event(), Event::Process { .. }));
    assert_eq!(fx.event(), Event::Breakpoint(status(1, 11)));
    // The adapter's request got a refusal, so it does not wait forever.
    fx.session.threads().unwrap();
    let log = fx.log();
    let answer = log.iter().find(|m| m["type"] == "response").expect("an answer to runInTerminal");
    assert_eq!((&answer["command"], &answer["success"]), (&json!("runInTerminal"), &json!(false)));
}

/// Answers come back in the reverse order of the requests, and each finds its own waiter.
#[test]
fn concurrent_requests() {
    let cases: serde_json::Map<String, Value> = (0..20)
        .map(|n| (n.to_string(), json!([{"after_ms": 300 - n * 12, "respond": {"variables": [{"name": "n", "value": n.to_string()}]}}])))
        .collect();
    let fx = start(json!({"on": {"variables": {"by": "variablesReference", "cases": cases}}}));
    fx.launch();
    let begin = Instant::now();
    let threads: Vec<_> = (0..20)
        .map(|n| {
            let session = fx.session.clone();
            std::thread::spawn(move || (n, session.variables(n, 0, 0).unwrap()[0].value.clone()))
        })
        .collect();
    for thread in threads {
        let (n, value) = thread.join().unwrap();
        assert_eq!(value, n.to_string());
    }
    assert!(begin.elapsed() < Duration::from_secs(3), "the requests ran one after another");
    let seqs: Vec<i64> = fx.log().iter().map(|m| m["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "sequence numbers grow on the wire: {seqs:?}");
}

#[test]
fn disconnect_ends_a_running_program() {
    let fx = start(json!({}));
    fx.launch();
    assert!(matches!(fx.event(), Event::Process { .. }));
    fx.session.disconnect(true).unwrap();
    assert_eq!(fx.arguments("disconnect"), json!({"terminateDebuggee": true}));
    assert_eq!(fx.session.pid(), None);
    assert_eq!(fx.rest(), [Event::Exited { code: 9 }, Event::Terminated]);
}

#[test]
fn disconnect_can_leave_the_program_alone() {
    let fx = start(json!({}));
    fx.launch();
    fx.session.disconnect(false).unwrap();
    assert_eq!(fx.arguments("disconnect"), json!({"terminateDebuggee": false}));
    assert!(matches!(fx.rest().as_slice(), [Event::Process { .. }, Event::Terminated]));
}

#[cfg(unix)]
#[test]
fn interrupt_reaches_the_program_and_not_the_adapter() {
    let tmp = tempfile::tempdir().unwrap();
    let (ready, seen) = (tmp.path().join("ready"), tmp.path().join("seen"));
    // The short sleeps let the shell run its trap.
    let program = format!("trap 'echo > \"{}\"; exit' INT; echo > \"{}\"; while :; do sleep 0.05; done", seen.display(), ready.display());
    let fx = start(json!({"on": {"configurationDone": [{"respond": {}}, {"program": ["/bin/sh", "-c", program]}, {"to": "launch", "respond": {}}]}}));
    fx.session.interrupt(); // No program yet: nothing to do.
    fx.launch();
    for (file, act) in [(&ready, true), (&seen, false)] {
        let begin = Instant::now();
        while !file.exists() {
            assert!(begin.elapsed() < T, "{} did not appear", file.display());
            std::thread::sleep(Duration::from_millis(5));
        }
        if act {
            fx.session.interrupt();
        }
    }
    assert!(fx.session.is_alive());
    fx.session.disconnect(true).unwrap();
}

/// The adapter answers but never ends, and the program sends no `terminated`.
#[test]
fn disconnect_kills_an_adapter_that_does_not_end() {
    let fx = start(json!({"on": {"disconnect": [{"respond": {}}, {"sleep_ms": 60_000}]}}));
    fx.launch();
    let error = fx.session.disconnect(true).unwrap_err();
    assert!(matches!(error, Error::Timeout { .. }), "{error:?}");
    assert_eq!(fx.session.pid(), None);
    assert!(matches!(fx.rest().as_slice(), [Event::Process { .. }, Event::Terminated]));
}

#[test]
fn kill_returns_at_once_and_wakes_waiters() {
    let fx = start(json!({"on": {"threads": [{"sleep_ms": 60_000}]}}));
    fx.launch();
    let waiting = {
        let session = fx.session.clone();
        std::thread::spawn(move || session.threads())
    };
    let begin = Instant::now();
    while !fx.commands().contains(&"threads".to_string()) {
        assert!(begin.elapsed() < T);
        std::thread::sleep(Duration::from_millis(5));
    }
    let begin = Instant::now();
    fx.session.kill();
    assert!(begin.elapsed() < Duration::from_millis(100), "{:?}", begin.elapsed());
    assert!(matches!(waiting.join().unwrap(), Err(Error::Ended { .. })));
    fx.wait_gone();
    fx.session.kill();
    assert!(matches!(fx.rest().as_slice(), [Event::Process { .. }, Event::Terminated]));
}

#[test]
fn drop_kills_the_adapter() {
    let fx = start(json!({}));
    fx.launch();
    let Fixture { session, events, tmp } = fx;
    drop(Arc::into_inner(session).expect("the only owner"));
    let fx = Fixture { session: start(json!({})).session, events, tmp };
    assert!(matches!(fx.rest().as_slice(), [Event::Process { .. }, Event::Terminated]));
}

/// Whether the process still exists. (`ps` is not allowed in the clean-check sandbox.)
#[cfg(unix)]
fn exists(pid: u32) -> bool {
    let kill = std::process::Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status();
    kill.unwrap().success()
}

/// `debugserver` lets a running program go when the adapter dies, so the session has to end it.
#[cfg(unix)]
#[test]
fn no_end_of_the_adapter_leaves_the_program_behind() {
    type End = fn(&Fixture);
    let ends: [(&str, End, bool); 4] = [
        ("kill", |fx| fx.session.kill(), false),
        ("crash", |fx| drop(fx.session.threads()), false),
        ("disconnect", |fx| fx.session.disconnect(true).unwrap(), false),
        ("detach", |fx| fx.session.disconnect(false).unwrap(), true),
    ];
    for (name, end, survives) in ends {
        let fx = start(json!({"on": {
            "configurationDone": [{"respond": {}}, {"program": ["/bin/sleep", "60"]}, {"to": "launch", "respond": {}}],
            "threads": [{"exit": 1}],
        }}));
        fx.launch();
        let Event::Process { pid } = fx.event() else { panic!("{name}: no process event") };
        assert!(exists(pid), "{name}");
        end(&fx);
        fx.wait_gone();
        if survives {
            // Neither the end of the adapter nor a later kill touches a detached program.
            fx.session.kill();
            std::thread::sleep(Duration::from_millis(100));
            assert!(exists(pid), "{name}");
            ide_lsp::kill_tree(pid);
        }
        let begin = Instant::now();
        while exists(pid) {
            assert!(begin.elapsed() < T, "{name}: the program is still there");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fx.rest().iter().filter(|e| e.is_final()).count(), 1, "{name}");
    }
}

/// `lldb-dap` reports a pause as the signal that LLDB used for it.
#[test]
fn a_pause_is_not_an_exception() {
    let signal = json!({"event": "stopped", "body": {"reason": "exception", "description": "signal SIGSTOP", "threadId": 1}});
    let fx = start(json!({"on": {"pause": [signal.clone(), {"respond": {}}], "next": [{"respond": {}}, signal]}}));
    fx.launch();
    assert!(matches!(fx.event(), Event::Process { .. }));
    fx.session.pause(1).unwrap();
    assert!(matches!(fx.event(), Event::Stopped { reason, .. } if reason == "pause"));
    // A signal that we did not ask for keeps its reason.
    fx.session.next(1).unwrap();
    assert!(matches!(fx.event(), Event::Stopped { reason, .. } if reason == "exception"));
}

#[test]
fn a_missing_adapter_is_a_spawn_error() {
    let error = Session::start(AdapterConfig::new("/no/such/adapter"), Box::new(|_| {})).err().unwrap();
    assert!(matches!(error, Error::Spawn(_)), "{error:?}");
}

/// The app's tests get the adapter through these two.
#[cfg(unix)]
#[test]
fn an_installed_fake_runs_without_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("it's a dir");
    std::fs::create_dir(&dir).unwrap();
    let program = ide_dap::fake::install(&dir, &json!({"on": {"threads": [{"respond": {"threads": [{"id": 3, "name": "t"}]}}]}})).unwrap();
    assert_eq!(ide_dap::find_adapter(Some(&program)).unwrap(), program);
    assert!(ide_dap::fake::adapter_path().starts_with(Path::new(env!("CARGO_BIN_EXE_ide-dap-fake-adapter")).parent().unwrap()));
    let session = Session::start(AdapterConfig::new(program), Box::new(|_| {})).unwrap();
    session.launch(&launch_config(), &InitialBreakpoints::default()).unwrap();
    assert_eq!(session.threads().unwrap()[0].id, 3);
}

#[test]
fn the_api_is_shared_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<Session>();
}
