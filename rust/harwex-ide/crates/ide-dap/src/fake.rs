//! A scripted debug adapter for tests, here and in the app. It debugs nothing.
//!
//! Without a script it plays a program that starts and runs until `disconnect`. A script is a
//! JSON object that replaces the reaction to single commands:
//!
//! ```json
//! {
//!   "log": "/path/requests.jsonl",
//!   "on": {
//!     "threads": [{"respond": {"threads": [{"id": 1, "name": "main"}]}}],
//!     "next": [{"respond": {}}, {"event": "stopped", "body": {"reason": "step", "threadId": 1}}],
//!     "evaluate": [{"fail": "no such name"}],
//!     "stackTrace": {"calls": [["steps of the 1st call"], ["steps of all later calls"]]},
//!     "variables": {"by": "variablesReference", "cases": {"5": ["steps"]}, "else": ["steps"]}
//!   }
//! }
//! ```
//!
//! A case can have `calls` of its own.
//!
//! The steps of a command run in order:
//! - `{"respond": body}` answers it. `"after_ms": n` answers later and lets the script go on, so
//!   answers can arrive out of order. `"to": "launch"` answers an earlier request instead.
//! - `{"fail": "message"}` refuses it (also with `to`).
//! - `{"event": name, "body": body}` sends an event.
//! - `{"default": true}` runs the built-in reaction.
//! - `{"request": name, "arguments": {}}` asks the client for something.
//! - `{"program": ["/bin/sleep", "60"]}` starts a real process in its own group, like a program
//!   under a debugger, and sends its `process` event. `disconnect` ends it only on request.
//! - `{"sleep_ms": n}`, `{"stderr": text}`, `{"exit": code}`.
//!
//! No steps means no answer. In every body the string `"$args.name"` becomes that argument of
//! the request, and `"$pid"` the fake's own process id. A `process` event with another number is
//! an error: the session kills that process.
//!
//! `log` collects every message of the client, one JSON object per line.

use std::collections::HashMap;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use ide_lsp::framing::{frame, read_message};
use ide_lsp::lock;
use serde_json::{json, Value};

/// The name of the executable.
pub const PROGRAM: &str = "ide-dap-fake-adapter";

/// The built fake adapter, for tests of other crates. (The tests of this crate have
/// `CARGO_BIN_EXE_ide-dap-fake-adapter`.) Cargo does not build the binaries of a dependency, so
/// this builds it when it is missing or older than its source.
pub fn adapter_path() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let test = std::env::current_exe().expect("the path of the test");
        // Tests run from `<target>/<profile>/deps`.
        let profile_dir = test.parent().and_then(Path::parent).expect("a cargo target directory");
        let path = profile_dir.join(format!("{PROGRAM}{}", std::env::consts::EXE_SUFFIX));
        let source = Path::new(env!("CARGO_MANIFEST_DIR"));
        let modified = |p: &Path| p.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        if modified(&path) <= modified(&source.join("src/fake.rs")) {
            let mut build = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
            build.args(["build", "--quiet", "--bin", PROGRAM, "--manifest-path"]).arg(source.join("Cargo.toml"));
            build.arg("--target-dir").arg(profile_dir.parent().expect("a cargo target directory"));
            if profile_dir.ends_with("release") {
                build.arg("--release");
            }
            let status = build.status().expect("run cargo");
            assert!(status.success(), "cargo could not build {PROGRAM}");
        }
        assert!(path.is_file(), "{} is missing", path.display());
        path
    })
    .clone()
}

/// Writes `script` and an executable that runs the fake adapter with it into `dir`. The result
/// stands in for `lldb-dap` where only a path can be given.
#[cfg(unix)]
pub fn install(dir: &Path, script: &Value) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let quote = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"));
    let script_file = dir.join("fake-adapter.json");
    std::fs::write(&script_file, script.to_string())?;
    let program = dir.join("lldb-dap");
    std::fs::write(&program, format!("#!/bin/sh\nexec {} {}\n", quote(&adapter_path()), quote(&script_file)))?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;
    Ok(program)
}

/// The `main` of the executable: serves stdin and stdout until `disconnect` or the end of the
/// input. The first argument is the script file.
pub fn main() {
    let script = match std::env::args_os().nth(1) {
        Some(path) => {
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", Path::new(&path).display()));
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", Path::new(&path).display()))
        }
        None => Value::Null,
    };
    let mut fake = Fake { script, out: Out::default(), calls: HashMap::new(), requests: HashMap::new(), next_breakpoint: 1, program: None };
    let mut reader = BufReader::new(io::stdin());
    while let Ok(Some(msg)) = read_message(&mut reader) {
        fake.log(&msg);
        if msg["type"] == "request" {
            fake.request(msg);
        }
    }
}

#[derive(Clone)]
struct Out(Arc<Mutex<(io::Stdout, i64)>>);

impl Default for Out {
    fn default() -> Out {
        Out(Arc::new(Mutex::new((io::stdout(), 0))))
    }
}

impl Out {
    fn send(&self, mut msg: Value) {
        let mut out = lock(&self.0);
        out.1 += 1;
        msg["seq"] = json!(out.1);
        let bytes = frame(&msg);
        let _ = out.0.write_all(&bytes).and_then(|()| out.0.flush());
    }

    fn event(&self, name: &str, body: Value) {
        self.send(json!({"type": "event", "event": name, "body": body}));
    }

    fn respond(&self, request: &Value, body: Value) {
        self.send(json!({
            "type": "response", "request_seq": request["seq"], "command": request["command"], "success": true, "body": body,
        }));
    }

    fn fail(&self, request: &Value, message: &str) {
        self.send(json!({
            "type": "response", "request_seq": request["seq"], "command": request["command"], "success": false, "message": message,
        }));
    }
}

struct Fake {
    script: Value,
    out: Out,
    /// How often each command arrived, for `calls`.
    calls: HashMap<String, usize>,
    /// The last request of each command, for `to`.
    requests: HashMap<String, Value>,
    next_breakpoint: i64,
    program: Option<Arc<Mutex<std::process::Child>>>,
}

impl Fake {
    fn log(&self, msg: &Value) {
        let Some(path) = self.script["log"].as_str() else { return };
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            // One write per line, so a test that reads the file meanwhile sees whole lines.
            let _ = file.write_all(format!("{msg}\n").as_bytes());
        }
    }

    fn request(&mut self, request: Value) {
        let command = request["command"].as_str().unwrap_or_default().to_string();
        self.requests.insert(command.clone(), request.clone());
        let mut steps = match self.script["on"].get(&command) {
            None | Some(Value::Null) => return self.default(&command, &request),
            Some(steps) => steps.clone(),
        };
        // Calls are counted per case, so each case can have answers of its own.
        let mut name = command.clone();
        while let Value::Object(o) = &steps {
            steps = if let Some(calls) = o.get("calls").and_then(Value::as_array) {
                let call = self.calls.entry(name.clone()).or_default();
                *call += 1;
                calls.get(*call - 1).or(calls.last()).cloned().unwrap_or_default()
            } else {
                let key = match &request["arguments"][o["by"].as_str().unwrap_or_default()] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                name = format!("{name}/{key}");
                o["cases"].get(&key).or(o.get("else")).cloned().unwrap_or_default()
            };
        }
        for step in steps.as_array().into_iter().flatten() {
            self.step(step, &command, &request);
        }
    }

    fn step(&mut self, step: &Value, command: &str, request: &Value) {
        let target = step["to"].as_str().and_then(|to| self.requests.get(to)).unwrap_or(request).clone();
        if let Some(body) = step.get("respond") {
            let body = fill(body, &request["arguments"]);
            match step["after_ms"].as_u64() {
                None => self.out.respond(&target, body),
                Some(ms) => {
                    let out = self.out.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(ms));
                        out.respond(&target, body);
                    });
                }
            }
        } else if let Some(message) = step["fail"].as_str() {
            self.out.fail(&target, message);
        } else if let Some(name) = step["event"].as_str() {
            let body = fill(&step["body"], &request["arguments"]);
            if name == "process" && body.get("systemProcessId").is_some_and(|pid| *pid != std::process::id()) {
                eprintln!("the process id of another process: {step}");
                std::process::exit(64);
            }
            self.out.event(name, body);
        } else if let Some(argv) = step["program"].as_array() {
            self.start_program(argv);
        } else if step["default"] == true {
            self.default(command, request);
        } else if let Some(name) = step["request"].as_str() {
            self.out.send(json!({"type": "request", "command": name, "arguments": step["arguments"]}));
        } else if let Some(ms) = step["sleep_ms"].as_u64() {
            std::thread::sleep(Duration::from_millis(ms));
        } else if let Some(text) = step["stderr"].as_str() {
            eprintln!("{text}");
        } else if let Some(code) = step["exit"].as_i64() {
            std::process::exit(code as i32);
        } else {
            // A typo in a script must not look like an adapter that does not answer.
            eprintln!("unknown step of `{command}`: {step}");
            std::process::exit(64);
        }
    }

    fn start_program(&mut self, argv: &[Value]) {
        let mut argv = argv.iter().filter_map(Value::as_str);
        let mut command = std::process::Command::new(argv.next().expect("a program"));
        // Its output must not end up in the protocol, and it must not keep the pipes open.
        let null = std::process::Stdio::null;
        command.args(argv).stdin(null()).stdout(null()).stderr(null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let program = command.spawn().expect("start the program");
        self.out.event("process", json!({"name": "program", "systemProcessId": program.id(), "startMethod": "launch"}));
        // Reaped at once, or a program that a signal ended would look alive as a zombie.
        let program = Arc::new(Mutex::new(program));
        let child = program.clone();
        std::thread::spawn(move || while matches!(lock(&child).try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(20));
        });
        self.program = Some(program);
    }

    fn default(&mut self, command: &str, request: &Value) {
        let out = self.out.clone();
        match command {
            "initialize" => out.respond(request, json!({"supportsConfigurationDoneRequest": true, "supportsSetVariable": true})),
            "launch" => out.event("initialized", Value::Null),
            "setBreakpoints" | "setFunctionBreakpoints" => {
                let answers: Vec<Value> = request["arguments"]["breakpoints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|b| {
                        let id = self.next_breakpoint;
                        self.next_breakpoint += 1;
                        json!({"id": id, "verified": true, "line": b["line"]})
                    })
                    .collect();
                out.respond(request, json!({"breakpoints": answers}));
            }
            "configurationDone" => {
                out.respond(request, json!({}));
                out.event("process", json!({"name": "fake", "systemProcessId": std::process::id(), "startMethod": "launch"}));
                if let Some(launch) = self.requests.get("launch") {
                    out.respond(launch, json!({}));
                }
            }
            "disconnect" => {
                out.respond(request, json!({}));
                if request["arguments"]["terminateDebuggee"] == true {
                    if let Some(program) = self.program.take() {
                        let mut program = lock(&program);
                        let _ = program.kill().and_then(|()| program.wait());
                    }
                    out.event("exited", json!({"exitCode": 9}));
                }
                out.event("terminated", Value::Null);
                std::process::exit(0);
            }
            _ => out.respond(request, json!({})),
        }
    }
}

/// Replaces `"$args.name"` and `"$pid"` in a body.
fn fill(body: &Value, arguments: &Value) -> Value {
    match body {
        Value::String(s) if s == "$pid" => json!(std::process::id()),
        Value::String(s) => match s.strip_prefix("$args.") {
            Some(name) => arguments[name].clone(),
            None => body.clone(),
        },
        Value::Array(items) => items.iter().map(|v| fill(v, arguments)).collect(),
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), fill(v, arguments))).collect::<serde_json::Map<_, _>>().into(),
        other => other.clone(),
    }
}
