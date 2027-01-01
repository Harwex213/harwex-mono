//! The debugger with a scripted adapter (`ide_dap::fake`), a fake cargo and a fake language
//! server: breakpoints, run icons, the session from build to exit, and every way it can end.
//! No test here needs LLDB or a compiler; `debug_real.rs` does.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::*;
use egui::{Key, Modifiers};
use harwex_ide::debug::runnables;
use harwex_ide::debug::session::Phase;
use harwex_ide::debug::values::{Children, Node};
use harwex_ide::debug::window::View;
use harwex_ide::lang::{HoverInfo, LangId, LanguageServer, Location, Reference, Runnable};
use harwex_ide::layout::ToolWindow;
use harwex_ide::nav::NavKind;
use serde_json::{json, Value};

pub(crate) const SUITE: &str = "debug";
pub(crate) const MAIN: &str = "struct User {\n    name: String,\n    age: u8,\n}\n\nfn work(user: &User, numbers: &[u32]) -> u32 {\n    let sum: u32 = numbers.iter().sum();\n    let total = sum + u32::from(user.age);\n    total\n}\n\nfn main() {\n    let user = User { name: \"Bob\".into(), age: 65 };\n    println!(\"{}\", work(&user, &[1, 2, 3]));\n}\n\n#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n";

/// Finds `fn main` and `fn adds` in the text it was sent last.
#[derive(Default)]
struct Server {
    root: PathBuf,
    text: Mutex<String>,
}

impl LanguageServer for Server {
    fn open(&self, _path: &Path, text: &str) {
        *self.text.lock().unwrap() = text.into();
    }
    fn change(&self, _path: &Path, text: &str) {
        *self.text.lock().unwrap() = text.into();
    }
    fn close(&self, _path: &Path) {}
    fn locations(&self, _kind: NavKind, _path: &Path, _line: usize, _column: usize) -> Result<Vec<Location>, String> {
        Ok(Vec::new())
    }
    fn references(&self, _path: &Path, _line: usize, _column: usize) -> Result<Vec<Reference>, String> {
        Ok(Vec::new())
    }
    fn hover(&self, _path: &Path, _line: usize, _column: usize) -> Result<Option<HoverInfo>, String> {
        Ok(None)
    }
    fn status(&self, _path: &Path) -> Option<String> {
        None
    }
    fn stop_idle(&self, _idle: Duration) -> Vec<String> {
        Vec::new()
    }
    fn running(&self) -> usize {
        1
    }
    fn take_notice(&self) -> Option<(String, String)> {
        None
    }
    fn shutdown(&self) {}
    fn pids(&self) -> Vec<u32> {
        Vec::new()
    }
    fn ready(&self, _path: &Path) -> bool {
        true
    }
    fn runnables(&self, _path: &Path) -> Result<Vec<Runnable>, String> {
        let text = self.text.lock().unwrap().clone();
        let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        let all = [("run demo", "fn main", "run --package demo --bin demo", ""), ("test adds", "fn adds", "test --package demo --bin demo", "adds --exact")];
        let found = all.iter().filter_map(|(label, needle, cargo, exe)| {
            let line = text.lines().position(|l| l.starts_with(needle))?;
            Some(Runnable { label: label.to_string(), line, end_line: line + 2, cargo_args: words(cargo), executable_args: words(exe), cwd: self.root.clone(), workspace_root: self.root.clone(), env: vec![] })
        });
        Ok(found.collect())
    }
}

pub(crate) struct Debugger {
    pub ide: Ide,
    pub main: PathBuf,
    pub log: PathBuf,
    pub fx: Fixture,
}

pub(crate) fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A cargo that says it built `program`, or fails with a compiler error.
fn write_cargo(fx: &Fixture, ok: bool) {
    let message = if ok {
        json!({"reason": "compiler-artifact", "manifest_path": "/w/Cargo.toml", "target": {"kind": ["bin"], "name": "demo"}, "profile": {"test": false}, "executable": fx.path("program")})
    } else {
        json!({"reason": "compiler-message", "message": {"rendered": "error[E0308]: mismatched types\n --> src/main.rs:7:5\n"}})
    };
    let test = message.to_string().replace("\"test\":false", "\"test\":true");
    let end = if ok { 0 } else { 101 };
    let args = fx.path("cargo-args");
    let text = format!("#!/bin/sh\necho \"$@\" >> '{}'\necho '   Compiling demo v0.1.0' >&2\nif [ \"$1\" = test ]; then printf '%s\\n' '{test}'; else printf '%s\\n' '{message}'; fi\nexit {end}\n", args.display());
    executable(&fx.path("cargo"), &text);
}

/// The project, with `script` for the adapter.
pub(crate) fn repo(name: &str, script: Value) -> (Fixture, Repo) {
    let fx = Fixture::new(SUITE, name);
    let repo = Repo::init(fx.path("repo"));
    repo.write(".gitignore", ".harwex/\n");
    repo.write("Cargo.toml", "[package]\nname = \"demo\"\n");
    repo.write("src/main.rs", MAIN);
    repo.write("src/other.rs", "fn other() {}\n");
    repo.commit_all("A program");
    let mut script = script;
    script["log"] = json!(fx.path("adapter.jsonl"));
    let adapter = ide_dap::fake::install(&fx.dir, &script).unwrap();
    repo.write(".harwex/ide.toml", &format!("[debug]\nadapter = \"{}\"\n\n[[debug.config]]\nname = \"on port 8080\"\nbin = \"demo\"\nargs = [\"--port\", \"8080\"]\n", adapter.display()));
    write_cargo(&fx, true);
    executable(&fx.path("rustc"), &format!("#!/bin/sh\nif [ \"$1\" = -vV ]; then echo 'commit-hash: abc'; else echo '{}'; fi\n", fx.path("sysroot").display()));
    executable(&fx.path("program"), "#!/bin/sh\necho \"args $*\"\nexit 3\n");
    (fx, repo)
}

/// Gives the open project the fake tools, and opens `src/main.rs`.
pub(crate) fn equip(ide: &mut Ide, fx: &Fixture) {
    let root = ide.root();
    ide.state_mut().ws.langs.set_server(LangId::Rust, Arc::new(Server { root, text: Mutex::default() }));
    ide.state_mut().ws.debug.tools = harwex_ide::debug::launch::Tools { cargo: Some(fx.path("cargo")), rustc: Some(fx.path("rustc")) };
    ide.open_file("src/main.rs");
}

pub(crate) fn open(name: &str, script: Value) -> Debugger {
    let (fx, repo) = repo(name, script);
    let mut ide = Ide::open(SUITE, &repo.dir);
    equip(&mut ide, &fx);
    let main = ide.root().join("src/main.rs");
    Debugger { ide, main, log: fx.path("adapter.jsonl"), fx }
}

impl Debugger {
    /// Breakpoint lines of `main.rs`, 1-based like the gutter.
    pub fn lines(&self) -> Vec<usize> {
        self.ide.state().ws.debug.breakpoints.in_file(&self.main).iter().map(|b| b.line + 1).collect()
    }

    pub fn click_line(&mut self, line: usize) {
        let at = self.ide.editor_geometry().number_center(line - 1);
        self.ide.click_at(at);
    }

    pub fn phase(&self) -> Option<Phase> {
        self.ide.state().ws.debug.phase()
    }

    pub fn wait(&mut self, want: Phase) {
        self.ide.wait_for(&format!("{want:?}"), |s| s.ws.debug.phase() == Some(want));
        self.ide.settle();
    }

    pub fn debug(&mut self) {
        self.ide.key_mods(Modifiers::CTRL, Key::D);
    }

    pub fn requests(&self, command: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|m| m["command"] == command).map(|m| m["arguments"].clone()).collect()
    }

    pub fn wait_requests(&mut self, command: &str, count: usize) {
        let start = std::time::Instant::now();
        while self.requests(command).len() < count {
            assert!(start.elapsed() < WAIT_BUDGET, "{command}: {:?}", self.requests(command));
            self.ide.step();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.ide.settle();
    }

    /// `wait_requests` for a request that stays without an answer, so nothing settles.
    pub fn wait_requests_running(&mut self, command: &str) {
        let log = self.log.clone();
        let needle = format!("\"{command}\"");
        self.ide.wait_until(command, move |_| std::fs::read_to_string(&log).unwrap_or_default().contains(&needle));
    }

    pub fn screen(&self) -> String {
        self.ide.state().ws.debug.session.as_ref().and_then(|x| x.terminal.as_ref()).map(|t| t.screen_text()).unwrap_or_default()
    }

    pub fn outcome(&self) -> String {
        self.ide.state().ws.debug.session.as_ref().map(|x| x.outcome.clone()).unwrap_or_default()
    }

    pub fn variables(&self) -> Vec<Node> {
        match self.ide.state().ws.debug.session.as_ref().and_then(|x| x.stopped.as_ref()).map(|s| &s.variables) {
            Some(Children::Loaded { nodes, .. }) => nodes.clone(),
            other => panic!("{other:?}"),
        }
    }
}

pub(crate) fn stopped(reason: &str) -> Value {
    json!({"event": "stopped", "body": {"reason": reason, "threadId": 1, "allThreadsStopped": true}})
}

pub(crate) fn var(name: &str, value: &str, raw: &str, reference: i64) -> Value {
    json!({"name": name, "value": value, "type": raw, "variablesReference": reference, "evaluateName": name})
}

pub(crate) fn vars(list: Vec<Value>) -> Value {
    json!([{"respond": {"variables": list}}])
}

/// A program that stops in `work` at line 7, then at line 8 after a step, and ends on resume.
pub(crate) fn stops_in_work(name: &str) -> Value {
    let root = Path::new(FIXTURE_ROOT).join(SUITE).join(name);
    let library = root.join("sysroot/lib/rustlib/src/rust/library/core/src");
    let frames = |line: usize| {
        let frame = |id: i64, name: &str, path: PathBuf, line: usize| json!({"id": id, "name": name, "line": line, "column": 5, "source": {"path": path}});
        let main = root.join("repo/src/main.rs");
        json!([{"respond": {"totalFrames": 6, "stackFrames": [
            frame(100, "demo::work", main.clone(), line),
            frame(101, "demo::main", main, 14),
            frame(102, "core::ops::function::FnOnce::call_once", library.join("function.rs"), 2),
            frame(103, "std::rt::lang_start", library.join("rt.rs"), 1),
            {"id": 104, "name": "main", "line": 0, "column": 0},
            {"id": 105, "name": "start", "line": 0, "column": 0},
        ]}}])
    };
    json!({"on": {
        "configurationDone": [{"default": true}, stopped("breakpoint")],
        "threads": [{"respond": {"threads": [{"id": 1, "name": "main"}]}}],
        "stackTrace": {"calls": [frames(7), frames(8)]},
        "scopes": [{"respond": {"scopes": [
            {"name": "Locals", "variablesReference": 1, "expensive": false},
            {"name": "Registers", "variablesReference": 3, "expensive": false},
        ]}}],
        "variables": {"by": "variablesReference", "cases": {
            "1": vars(vec![
                var("user", "0x000000016fdfdc80", "demo::User *", 10),
                var("numbers", "size=250", "&[u32]", 11),
                var("sum", "6", "unsigned int", 0),
                var("letter", "'A'", "unsigned char", 0),
            ]),
            "3": vars(vec![var("x0", "0x01", "unsigned long", 0)]),
            "10": vars(vec![var("*user", "demo::User @ 0x16fdfdc80", "demo::User", 12)]),
            "12": vars(vec![var("name", "\"Bob\"", "alloc::string::String", 13), var("age", "'A'", "unsigned char", 0)]),
            "11": vars((0..101).map(|i| var(&format!("[{i}]"), &i.to_string(), "unsigned int", 0)).collect()),
        }, "else": [{"fail": "stale reference"}]},
        "next": [{"respond": {}}, stopped("step")],
        "stepIn": [{"respond": {}}, stopped("step")],
        "stepOut": [{"respond": {}}, stopped("step")],
        "continue": [
            {"respond": {"allThreadsContinued": true}},
            {"event": "output", "body": {"category": "stdout", "output": "71\n"}},
            {"event": "exited", "body": {"exitCode": 0}},
            {"event": "terminated"},
        ],
    }})
}

/// The library files the frames of `stops_in_work` name.
pub(crate) fn write_library(fx: &Fixture) {
    let dir = fx.path("sysroot/lib/rustlib/src/rust/library/core/src");
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["function.rs", "rt.rs"] {
        std::fs::write(dir.join(file), "// std\nfn f() {}\n").unwrap();
    }
}

/// Opens the project, sets a breakpoint at line 7 and debugs `main` to its first stop.
pub(crate) fn paused(name: &str, script: Value) -> Debugger {
    let mut d = open(name, script);
    write_library(&d.fx);
    d.click_line(7);
    d.debug();
    d.wait(Phase::Paused);
    d
}

// ---------------------------------------------------------------------------------------------
// Breakpoints

#[test]
fn breakpoints_follow_the_edits_and_survive_a_restart() {
    let mut d = open("breakpoints", json!({}));
    d.click_line(7);
    d.click_line(8);
    assert_eq!(d.lines(), [7, 8]);
    d.click_line(8);
    assert_eq!(d.lines(), [7], "a second click removes it");
    // By key, on the caret's line.
    let caret = d.ide.caret_pos(12, 4);
    d.ide.click_at(caret);
    d.ide.key_mods(CMD, Key::F8);
    assert_eq!(d.lines(), [7, 13]);
    // ⌥ click turns one off.
    let at = d.ide.editor_geometry().number_center(12);
    d.ide.click_button_at(at, egui::PointerButton::Primary, ALT);
    assert_eq!(d.ide.state().ws.debug.breakpoints.in_file(&d.main).iter().map(|b| b.enabled).collect::<Vec<_>>(), [true, false]);
    // A new line above moves both; undo brings them back.
    let caret = d.ide.caret_pos(0, 0);
    d.ide.click_at(caret);
    d.ide.key(Key::Enter);
    assert_eq!(d.lines(), [8, 14]);
    d.ide.cmd(Key::Z);
    assert_eq!(d.lines(), [7, 13]);
    d.ide.settle();
    d.ide.snapshot("breakpoints");

    let mut storage = MemoryStorage::default();
    eframe::App::save(d.ide.harness.state_mut(), &mut storage);
    let Debugger { ide, main, fx, .. } = d;
    let root = ide.root();
    drop(ide);
    // The file changed while the IDE was closed: the lines stay.
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(&main, format!("// new\n{text}")).unwrap();
    let mut ide = Ide::with_options(SUITE, test_options(Some(&root)), Some(&storage));
    equip(&mut ide, &fx);
    let list: Vec<_> = ide.state().ws.debug.breakpoints.in_file(&main).iter().map(|b| (b.line + 1, b.enabled)).collect();
    assert_eq!(list, [(7, true), (13, false)]);
    // Closing and reopening the project in one window keeps them too.
    let id = ide.state().ws.id;
    ide.state_mut().close_workspace_now(id);
    ide.settle();
    assert_eq!(ide.state().ws.debug.breakpoints.all().count(), 0);
    ide.state_mut().open_workspace(root);
    ide.wait_for("the project", |s| s.ws.project.is_some());
    assert_eq!(ide.state().ws.debug.breakpoints.in_file(&main).len(), 2);
}

/// State written before the debugger existed has no breakpoints and loads.
#[test]
fn storage_of_an_older_version_loads() {
    let mut d = open("old_storage", json!({}));
    let mut storage = MemoryStorage::default();
    eframe::App::save(d.ide.harness.state_mut(), &mut storage);
    let root = d.ide.root();
    for broken in [None, Some("not json"), Some("[1]")] {
        match broken {
            None => drop(storage.map.remove(harwex_ide::debug::breakpoints::STORAGE_KEY)),
            Some(text) => drop(storage.map.insert(harwex_ide::debug::breakpoints::STORAGE_KEY.into(), text.into())),
        }
        let ide = Ide::with_options(SUITE, test_options(Some(&root)), Some(&storage));
        assert_eq!(ide.state().ws.debug.breakpoints.all().count(), 0);
        assert_eq!(ide.active_title().as_deref(), Some("main.rs"), "the rest of the state is there");
    }
}

/// A change during a session reaches the adapter at once, and its answer moves the breakpoint
/// to a line with code.
#[test]
fn breakpoints_of_a_running_program() {
    let moved = |id: i64, line: usize| json!([{"respond": {"breakpoints": [{"id": id, "verified": true, "line": 7}, {"id": 9, "verified": false, "line": line, "message": "no code"}]}}]);
    let mut script = stops_in_work("live_breakpoints");
    script["on"]["setBreakpoints"] = json!({"calls": [[{"respond": {"breakpoints": [{"id": 1, "verified": true, "line": 7}]}}], moved(1, 11), [{"respond": {"breakpoints": []}}]]});
    let mut d = paused("live_breakpoints", script);
    let marks = |d: &Debugger| d.ide.state().ws.debug.breakpoints.in_file(&d.main).iter().map(|b| (b.line + 1, b.verified)).collect::<Vec<_>>();
    assert_eq!(marks(&d), [(7, Some(true))]);
    d.click_line(11);
    d.wait_requests("setBreakpoints", 2);
    d.ide.settle();
    assert_eq!(marks(&d), [(7, Some(true)), (11, Some(false))]);
    let sent = d.requests("setBreakpoints");
    let lines: Vec<&Value> = sent[1]["breakpoints"].as_array().unwrap().iter().map(|b| &b["line"]).collect();
    assert_eq!(lines, [7, 11]);
    // Mute sends an empty list and keeps ours.
    d.ide.click("Mute Breakpoints");
    d.wait_requests("setBreakpoints", 3);
    assert_eq!(d.requests("setBreakpoints")[2]["breakpoints"], json!([]));
    assert_eq!(d.lines(), [7, 11]);
    d.ide.click("Unmute Breakpoints");
    d.wait_requests("setBreakpoints", 4);
    assert_eq!(d.requests("setBreakpoints")[3]["breakpoints"].as_array().unwrap().len(), 2);
    // After the session nothing is verified.
    d.ide.key_mods(CMD, Key::F2);
    assert_eq!(marks(&d), [(7, None), (11, None)]);
}

// ---------------------------------------------------------------------------------------------
// The session

#[test]
fn a_whole_session() {
    let mut d = open("session", stops_in_work("session"));
    write_library(&d.fx);
    d.click_line(7);
    // The run icon next to `fn main` opens the menu.
    let main = d.main.clone();
    d.ide.wait_for("run icons", |s| s.ws.debug.runnables.lines(&main) == [11, 17]);
    d.ide.click("Run line 12");
    d.ide.settle();
    d.ide.assert_text("Run 'demo'");
    d.ide.snapshot("run_menu");
    d.ide.click("Debug 'demo'");
    d.wait(Phase::Paused);

    // What the adapter got.
    let launch = d.requests("launch").remove(0);
    assert_eq!(launch["program"], json!(d.fx.path("program")));
    assert_eq!(launch["cwd"], json!(d.ide.root()));
    let text = launch.to_string();
    assert!(text.contains("CARGO_MANIFEST_DIR") && text.contains("LIBRARY_PATH") && text.contains("/rustc/abc"), "{text}");
    assert_eq!(std::fs::read_to_string(d.fx.path("cargo-args")).unwrap().trim(), "build --package demo --bin demo --message-format=json-diagnostic-rendered-ansi");

    // The window opened by itself, with the frame, its variables and the line in the editor.
    assert_eq!(d.ide.state().ws.layout.bottom, Some(ToolWindow::Debug));
    assert_eq!(d.ide.state().ws.debug.window.view, View::Debugger);
    for text in ["work, main.rs:7", "main, main.rs:14", "4 library frames", "user = {name: \"Bob\", age: 65}", "numbers = len = 250", "sum = 6", "letter = 65", "Registers"] {
        d.ide.assert_text(text);
    }
    assert!(d.requests("variables").iter().all(|v| v["variablesReference"] != 3), "registers load only when they open");
    assert_eq!(d.ide.cursor().0, 6);
    d.ide.snapshot("paused");

    // Lazy children, a page of 100, and the next page.
    d.ide.double_click("user = {name: \"Bob\", age: 65}");
    d.ide.settle();
    d.ide.assert_text("name = \"Bob\"");
    d.ide.assert_text("age = 65");
    harwex_ide::debug::inspect::toggle_variable(d.ide.state_mut(), "/numbers");
    d.ide.settle();
    let numbers = |d: &Debugger| match &d.variables()[1].children {
        Children::Loaded { nodes, more } => (nodes.len(), *more),
        other => panic!("{other:?}"),
    };
    assert_eq!(numbers(&d), (100, true));
    harwex_ide::debug::inspect::load_page(d.ide.state_mut(), "/numbers");
    d.ide.settle();
    assert_eq!(numbers(&d).0, 200);
    let page = d.requests("variables").into_iter().rfind(|v| v["variablesReference"] == 11).unwrap();
    assert_eq!(page["start"], 100);
    harwex_ide::debug::inspect::toggle_variable(d.ide.state_mut(), "/numbers");

    // The library frames open; one of them opens its read-only file.
    d.ide.click("4 library frames");
    d.ide.settle();
    d.ide.click("core::ops::function::FnOnce::call_once, function.rs:2");
    d.ide.settle();
    assert_eq!(d.ide.active_title().as_deref(), Some("function.rs"));
    d.ide.snapshot("library_frame");
    // A frame without a source opens nothing.
    d.ide.click("start");
    d.ide.settle();
    assert_eq!(d.ide.active_title().as_deref(), Some("function.rs"));
    d.ide.click("main, main.rs:14");
    d.ide.settle();
    assert_eq!((d.ide.active_title().as_deref(), d.ide.cursor().0), (Some("main.rs"), 13));
    d.ide.snapshot("caller_frame");

    // A step: the next line, and the open node stays open.
    d.ide.key(Key::F8);
    d.ide.wait_for("line 8", |s| s.ws.debug.phase() == Some(Phase::Paused) && s.ws.debug.session.as_ref().unwrap().selected_frame().unwrap().line == Some(7));
    d.ide.settle();
    d.ide.assert_text("work, main.rs:8");
    d.ide.assert_text("name = \"Bob\"");
    assert_eq!(d.ide.cursor().0, 7);

    // To the end.
    d.ide.click("Resume");
    d.wait(Phase::Ended);
    d.ide.wait_until("the output", |ide| ide.state().ws.debug.session.as_ref().unwrap().terminal.as_ref().unwrap().screen_text().contains("71"));
    d.ide.assert_text("finished, exit code 0");
    assert_eq!(d.ide.state().ws.debug.window.view, View::Console);
    assert!(d.screen().contains("Compiling demo") && d.screen().contains("[Process completed]"), "{}", d.screen());
    d.ide.wait_for("the end of the adapter", |s| s.ws.debug.pids().is_empty());

    // The start page lists it.
    d.ide.click("Threads & Variables");
    d.ide.settle();
    d.ide.assert_text("Debug 'demo'");
    d.ide.assert_text("Run 'on port 8080'");
    d.ide.snapshot("start_page");
}

/// The keys of every command, and F7 in front of a diff.
#[test]
fn keys_and_a_diff() {
    let mut d = paused("keys", stops_in_work("keys"));
    for (mods, key, command) in [(Modifiers::NONE, Key::F8, "next"), (Modifiers::NONE, Key::F7, "stepIn"), (ALT | SHIFT, Key::F7, "stepIn"), (SHIFT, Key::F8, "stepOut")] {
        let (before, stop) = (d.requests(command).len(), d.ide.state().ws.debug.session.as_ref().unwrap().stop);
        d.ide.key_mods(mods, key);
        d.ide.wait_for(command, |s| s.ws.debug.phase() == Some(Phase::Paused) && s.ws.debug.session.as_ref().unwrap().stop > stop);
        d.ide.settle();
        assert_eq!(d.requests(command).len(), before + 1, "{command}");
    }
    assert_eq!(d.requests("next").len(), 1, "no key did a second command");
    // ⇧⌘F8 belongs to the breakpoint list, not to Toggle Breakpoint.
    d.ide.key_mods(CMD_SHIFT, Key::F8);
    assert_eq!(d.lines(), [7]);
    // A diff in front keeps F7 and ⇧F7; F8 still steps.
    std::fs::write(&d.main, MAIN.replace("struct", "// one\nstruct").replace("    total\n", "    total + 1\n")).unwrap();
    let main = d.main.clone();
    harwex_ide::git::diff::open_worktree_diff(d.ide.state_mut(), &main);
    d.ide.settle();
    let steps = d.requests("stepIn").len();
    d.ide.key(Key::F7);
    d.ide.key_mods(SHIFT, Key::F7);
    d.ide.settle();
    assert_eq!(d.requests("stepIn").len(), steps);
    assert_eq!(d.phase(), Some(Phase::Paused));
    d.ide.key(Key::F8);
    d.wait_requests("next", 2);
    d.ide.wait_for("the stop", |s| s.ws.debug.phase() == Some(Phase::Paused));
    d.ide.key_mods(CMD | ALT, Key::R);
    d.wait(Phase::Ended);
    // ⌘5 hides and shows the window; ⌃R runs the last program again.
    d.ide.cmd(Key::Num5);
    d.ide.cmd(Key::Num5);
    assert_eq!(d.ide.state().ws.layout.bottom, None);
    d.ide.key_mods(Modifiers::CTRL, Key::R);
    d.wait(Phase::Ended);
    assert_eq!(d.outcome(), "finished, exit code 3");
}

/// Step Into lands in std: the IDE steps out and in again, and shows only the last stop.
#[test]
fn step_into_skips_the_library() {
    let mut script = stops_in_work("step_into");
    let frame = |name: &str, path: PathBuf, line: usize| json!([{"respond": {"totalFrames": 1, "stackFrames": [{"id": 1, "name": name, "line": line, "column": 1, "source": {"path": path}}]}}]);
    let root = Path::new(FIXTURE_ROOT).join(SUITE).join("step_into");
    let main = |line| frame("demo::work", root.join("repo/src/main.rs"), line);
    let std = frame("core::f", root.join("sysroot/lib/rustlib/src/rust/library/core/src/rt.rs"), 2);
    // The first stop; then in std, out on the same line, in std again, out on the next line.
    script["on"]["stackTrace"] = json!({"calls": [main(7), std, main(7), std, main(8), main(8), std]});
    let mut d = paused("step_into", script);
    d.ide.key(Key::F7);
    d.wait_requests("stepOut", 2);
    d.wait(Phase::Paused);
    d.ide.assert_text("work, main.rs:8");
    assert_eq!((d.requests("stepIn").len(), d.requests("stepOut").len()), (2, 2));
    // Force Step Into stays in std.
    d.ide.key_mods(ALT | SHIFT, Key::F7);
    d.wait_requests("stepIn", 3);
    d.ide.wait_until("a library frame", |ide| ide.has("core::f, rt.rs:2"));
    assert_eq!(d.requests("stepOut").len(), 2);
}

/// A slow answer that arrives after the next stop changes nothing.
#[test]
fn late_answers_are_dropped() {
    let mut script = stops_in_work("late");
    script["on"]["variables"] = json!({"calls": [
        vars(vec![var("sum", "1", "unsigned int", 0), var("list", "size=1", "Vec<int>", 5)]),
        [{"after_ms": 400, "respond": {"variables": [var("[0]", "old", "int", 0)]}}],
        vars(vec![var("sum", "2", "unsigned int", 0), var("list", "size=1", "Vec<int>", 6)]),
        vars(vec![var("[0]", "new", "int", 0)]),
    ]});
    let mut d = paused("late", script);
    d.ide.assert_text("sum = 1");
    harwex_ide::debug::inspect::toggle_variable(d.ide.state_mut(), "/list");
    d.ide.key(Key::F8);
    d.ide.wait_until("the second stop", |ide| ide.has("sum = 2"));
    d.ide.wait_real(Duration::from_millis(500));
    d.ide.settle();
    d.ide.assert_text("[0] = new");
    d.ide.assert_no_text("[0] = old");
    assert_eq!(d.variables().len(), 2 + 1, "two locals and the registers");
}

// ---------------------------------------------------------------------------------------------
// Ends

fn program_running(name: &str) -> Debugger {
    let mut d = open(name, json!({"on": {"configurationDone": [{"default": true}, {"program": ["/bin/sleep", "600"]}]}}));
    d.debug();
    d.ide.wait_for("the program", |s| s.ws.debug.pids().len() == 2);
    d.wait(Phase::Running);
    d
}

/// Whether a process runs, or any process of the group with `-pgid`. Not `ps`: the sandbox of
/// clean-check forbids it.
fn alive(pid: i64) -> bool {
    std::process::Command::new("/bin/kill").args(["-0", "--", &pid.to_string()]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
}

fn wait_gone(ide: &mut Ide, pids: Vec<u32>) {
    assert_eq!(pids.len(), 2, "the adapter and the program");
    ide.wait_until("the end of the processes", move |_| !pids.iter().any(|&p| alive(p.into())));
}

#[test]
fn stop_ends_the_program() {
    let mut d = program_running("stop");
    let pids = d.ide.state().ws.debug.pids();
    assert!(pids.iter().all(|p| d.ide.state().ws.owned_pids().contains(p)));
    assert!(d.ide.state().is_idle(), "a running program is not work");
    d.ide.snapshot("running");
    d.ide.click("Stop");
    assert_eq!((d.phase(), d.outcome().as_str()), (Some(Phase::Ended), "stopped"));
    wait_gone(&mut d.ide, pids);
}

#[test]
fn closing_the_project_ends_the_program() {
    let mut d = program_running("close_project");
    let pids = d.ide.state().ws.debug.pids();
    let id = d.ide.state().ws.id;
    d.ide.state_mut().close_workspace_now(id);
    wait_gone(&mut d.ide, pids);
}

#[test]
fn closing_the_window_ends_the_program() {
    let mut d = program_running("close_window");
    let pids = d.ide.state().ws.debug.pids();
    eframe::App::on_exit(d.ide.harness.state_mut());
    wait_gone(&mut d.ide, pids);
}

/// Stop also ends a build, and a start that the adapter never answers.
#[test]
fn stop_before_the_program_runs() {
    let mut d = open("stop_early", json!({"on": {"launch": [], "configurationDone": []}}));
    executable(&d.fx.path("cargo"), "#!/bin/sh\nsleep 600 &\nwait\n");
    d.debug();
    d.ide.wait_for("the build", |s| !s.ws.debug.pids().is_empty());
    assert_eq!(d.phase(), Some(Phase::Building));
    let cargo = d.ide.state().ws.debug.pids();
    assert!(alive(-i64::from(cargo[0])));
    d.ide.click("Stop");
    assert_eq!((d.phase(), d.outcome().as_str()), (Some(Phase::Ended), "stopped"));
    // The whole group: cargo and the "compiler" it started.
    d.ide.wait_until("the end of the build", move |_| !alive(-i64::from(cargo[0])));

    write_cargo(&d.fx, true);
    d.debug();
    d.wait_requests_running("launch");
    assert_eq!(d.phase(), Some(Phase::Starting));
    let adapter = d.ide.state().ws.debug.pids();
    d.ide.key_mods(CMD, Key::F2);
    assert_eq!(d.phase(), Some(Phase::Ended));
    d.ide.wait_until("the end of the adapter", move |_| !adapter.iter().any(|&p| alive(p.into())));
}

/// The second start asks; Cancel keeps the first, the other button replaces it.
#[test]
fn a_second_start_asks_to_stop_the_first() {
    let mut d = program_running("second");
    let pids = d.ide.state().ws.debug.pids();
    d.debug();
    d.ide.settle();
    d.ide.assert_text("Stop 'demo'?");
    d.ide.snapshot("stop_first");
    d.ide.click("Cancel");
    assert_eq!((d.phase(), d.ide.state().ws.debug.pids()), (Some(Phase::Running), pids.clone()));
    d.ide.key_mods(Modifiers::CTRL, Key::R);
    d.ide.settle();
    d.ide.click("Stop and Run");
    d.ide.wait_for("the other program", |s| s.ws.debug.session.as_ref().is_some_and(|x| x.outcome == "finished, exit code 3"));
    wait_gone(&mut d.ide, pids);
}

/// Ctrl+C in the console goes to the program, which the tty cannot reach.
#[test]
fn ctrl_c_interrupts_the_program() {
    let mut d = program_running("ctrl_c");
    let pids = d.ide.state().ws.debug.pids();
    let program = *pids.iter().find(|&&p| d.ide.state().ws.debug.session.as_ref().unwrap().pids()[0] != p).unwrap();
    d.ide.click("Console");
    let tab = d.ide.rect("Console").center();
    d.ide.click_at(tab + egui::vec2(0.0, 100.0));
    assert!(alive(program.into()));
    d.ide.key_mods(Modifiers::CTRL, Key::C);
    d.ide.wait_until("the end of the program", move |_| !alive(program.into()));
    d.ide.key_mods(CMD, Key::F2);
    d.ide.wait_for("the end", |s| s.ws.debug.pids().is_empty());
}

#[test]
fn a_crash_of_the_adapter() {
    let mut script = stops_in_work("crash");
    script["on"]["next"] = json!([{"stderr": "LLVM ERROR: out of luck\n"}, {"exit": 1}]);
    let mut d = paused("crash", script);
    d.ide.key(Key::F8);
    d.wait(Phase::Ended);
    assert_eq!(d.outcome(), "the debugger crashed");
    d.ide.wait_until("the message", |ide| ide.state().ws.debug.session.as_ref().unwrap().terminal.as_ref().unwrap().screen_text().contains("out of luck"));
    assert!(d.ide.state().ws.debug.marks(&d.main).execution_line.is_none());
    // The next start works.
    d.ide.click("Rerun");
    d.wait(Phase::Paused);
}

#[test]
fn a_failed_build() {
    let mut d = open("build_failure", json!({}));
    write_cargo(&d.fx, false);
    d.ide.state_mut().ws.layout.bottom = None;
    d.debug();
    d.wait(Phase::Ended);
    assert_eq!(d.outcome(), "Build failed");
    assert_eq!(d.ide.state().ws.layout.bottom, Some(ToolWindow::Debug));
    d.ide.wait_until("the error", |ide| ide.state().ws.debug.session.as_ref().unwrap().terminal.as_ref().unwrap().screen_text().contains("main.rs:7:5"));
    assert!(d.requests("initialize").is_empty(), "no debugger starts");
    d.ide.snapshot("build_failure");
    // ⌘ click on the place opens it.
    let row = d.screen().lines().position(|l| l.contains("main.rs:7:5")).unwrap();
    let id = harwex_ide::workspace::wid("debug-console");
    let rect = d.ide.ctx().read_response(id).expect("the console").rect;
    let row_h = d.ide.ctx().fonts(|f| f.row_height(&harwex_ide::theme::T.mono_font()));
    let mut opened = false;
    // The row height of the terminal is its own; the rows around the guess are tried too.
    for dy in [0.0, 4.0, -4.0, 8.0, -8.0, 12.0] {
        let at = rect.min + egui::vec2(90.0, (row as f32 + 0.5) * row_h + 4.0 + dy);
        d.ide.click_button_at(at, egui::PointerButton::Primary, CMD);
        d.ide.settle();
        opened = d.ide.cursor() == (6, 4);
        if opened {
            break;
        }
    }
    assert!(opened, "the link opens line 7: {:?}", d.ide.cursor());
}

#[test]
fn no_adapter() {
    let mut d = open("no_adapter", json!({}));
    d.ide.state_mut().ws.langs.config.debug.adapter = Some("/no/such/lldb-dap".into());
    d.debug();
    d.wait(Phase::Ended);
    assert_eq!(d.outcome(), "No debugger");
    d.ide.wait_until("the reason", |ide| ide.state().ws.debug.session.as_ref().unwrap().terminal.as_ref().unwrap().screen_text().contains("/no/such/lldb-dap"));
}

/// Run has no debugger: the program is the terminal's child, and unsaved text is saved first.
#[test]
fn run_without_the_debugger() {
    let mut d = open("run", json!({}));
    let caret = d.ide.caret_pos(0, 0);
    d.ide.click_at(caret);
    d.ide.key(Key::Enter);
    d.ide.key_mods(Modifiers::CTRL, Key::R);
    d.wait(Phase::Ended);
    assert_eq!(d.outcome(), "finished, exit code 3");
    assert!(d.screen().contains("args"), "{}", d.screen());
    assert!(std::fs::read_to_string(&d.main).unwrap().starts_with('\n'), "the file was saved");
    assert!(d.requests("initialize").is_empty());
}

/// A test runs alone, in its package, with the flags that show its output.
#[test]
fn run_icon_of_a_test() {
    let mut d = open("run_test", json!({}));
    let main = d.main.clone();
    d.ide.wait_for("run icons", |s| s.ws.debug.runnables.lines(&main).len() == 2);
    let r = d.ide.state().ws.debug.runnables.at_line(&main, 17).cloned().unwrap();
    assert_eq!(runnables::name(&r), "adds");
    harwex_ide::debug::start(d.ide.state_mut(), r, harwex_ide::debug::Mode::Run);
    d.wait(Phase::Ended);
    assert!(d.screen().contains("args adds --exact --nocapture"), "{}", d.screen());
    assert!(std::fs::read_to_string(d.fx.path("cargo-args")).unwrap().starts_with("test --package demo --bin demo --no-run"));
}
