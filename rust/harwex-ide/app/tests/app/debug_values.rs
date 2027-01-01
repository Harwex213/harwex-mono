//! Values, expressions and special stops of the debugger, on the scripted adapter of `debug`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::Key;
use serde_json::{json, Value};

use crate::common::*;
use crate::debug::*;
use harwex_ide::debug::session::Phase;
use harwex_ide::debug::window::View;

/// `stops_in_work` with the names that LLDB can look up in the frame.
fn with_names(name: &str) -> Value {
    let mut script = stops_in_work(name);
    let value = |v: &str, raw: &str, reference: i64| json!([{"respond": {"result": v, "type": raw, "variablesReference": reference}}]);
    let name_field = &mut script["on"]["variables"]["cases"]["12"][0]["respond"]["variables"][0];
    name_field["indexedVariables"] = json!(3);
    script["on"]["evaluate"] = json!({"by": "expression", "cases": {
        "user": value("0x000000016fdfdc80", "demo::User *", 10),
        "numbers": value("size=250", "&[u32]", 11),
        "sum": {"calls": [value("6", "unsigned int", 0), value("7", "unsigned int", 0)]},
        "`bt": value("(lldb) bt\n* frame #0: demo::work\n", "", 0),
    }, "else": [{"fail": "error: <user expression 0>:1:1: use of undeclared identifier"}]});
    script
}

fn hints(d: &Debugger) -> Vec<(usize, String)> {
    d.ide.state().ws.debug.marks(&d.main).hints.iter().map(|(l, t)| (l + 1, t.clone())).collect()
}

fn stop_number(d: &Debugger) -> u64 {
    d.ide.state().ws.debug.session.as_ref().unwrap().stop
}

/// A step by `F8`, until the new stop is on the screen.
fn step(d: &mut Debugger) {
    let stop = stop_number(d);
    d.ide.key(Key::F8);
    d.ide.wait_for("the next stop", |s| s.ws.debug.session.as_ref().is_some_and(|x| x.stop > stop + 1 && x.phase == Phase::Paused));
    d.ide.settle();
}

fn fill(d: &mut Debugger, label: &str, text: &str) {
    d.ide.click(label);
    d.ide.cmd(Key::A);
    d.ide.type_text(text);
}

#[test]
fn inline_values_live_from_stop_to_edit() {
    let mut d = paused("inline", with_names("inline"));
    let line6 = (6, "user = {name: \"Bob\", age: 65}   numbers = len = 250".to_string());
    assert_eq!(hints(&d), [line6.clone(), (7, "sum = 6   numbers = len = 250".into())]);
    // Frames without news make nothing, and share one list.
    let (made, list) = (d.ide.state().ws.debug.inline.made, d.ide.state().ws.debug.marks(&d.main).hints);
    for i in 0..50 {
        d.ide.move_to(egui::pos2(500.0 + i as f32, 300.0));
    }
    assert_eq!(d.ide.state().ws.debug.inline.made, made);
    assert!(std::sync::Arc::ptr_eq(&list, &d.ide.state().ws.debug.marks(&d.main).hints));
    step(&mut d);
    assert_eq!(hints(&d)[2], (8, "sum = 6   user = {name: \"Bob\", age: 65}".into()));
    // An edit ends them until the next stop.
    let caret = d.ide.caret_pos(8, 9);
    d.ide.click_at(caret);
    d.ide.type_text("x");
    assert!(hints(&d).is_empty());
    step(&mut d);
    assert_eq!(hints(&d)[0], line6);
    d.ide.click("Resume");
    d.wait(Phase::Ended);
    assert!(hints(&d).is_empty());
}

#[test]
fn hover_shows_the_value() {
    let mut d = paused("hover", with_names("hover"));
    // `user.age` in line 8: the path, not the word alone.
    let at = d.ide.char_pos(7, 37);
    d.ide.move_to(at);
    d.ide.wait_until("the value", |ide| ide.has("user.age = 65"));
    d.ide.snapshot_here("hover_value");
    // A method is never called, and a name of another function is not looked up.
    let before = d.requests("evaluate").len();
    for (line, column) in [(6, 29), (12, 9)] {
        let at = d.ide.char_pos(line, column);
        d.ide.move_to(at);
        d.ide.wait_real(Duration::from_millis(650));
        d.ide.settle();
    }
    assert_eq!(d.requests("evaluate").len(), before);
    d.ide.assert_no_text("user.age = 65");
}

#[test]
fn evaluate_and_watches() {
    let mut d = paused("watches", with_names("watches"));
    // ⌥F8 takes the path at the caret.
    let caret = d.ide.caret_pos(7, 17);
    d.ide.click_at(caret);
    d.ide.key_mods(ALT, Key::F8);
    d.ide.settle();
    d.ide.assert_text("sum = 6");
    assert!(d.ide.is_focused("Evaluate expression"));
    for (text, shown) in [("user.age + 1", "user.age + 1 = 66"), ("numbers.len() > 3", "numbers.len() > 3 = true"), ("numbers.iter()", "numbers.iter() = Calling Rust methods is not supported"), ("nope", "nope = There is no `nope` here")] {
        fill(&mut d, "Evaluate expression", text);
        d.ide.key(Key::Enter);
        d.ide.settle();
        d.ide.assert_text(shown);
    }
    for text in ["sum", "user", "user.name.len()"] {
        fill(&mut d, "Evaluate expression", text);
        d.ide.key_mods(CMD_SHIFT, Key::Enter);
        d.ide.settle();
    }
    assert_eq!(d.ide.state().ws.debug.watches, ["sum", "user", "user.name.len()"]);
    d.ide.assert_text("user.name.len() = 3");
    d.ide.snapshot("watches");
    // Every stop reads them again; the result of Evaluate ends with its stop.
    step(&mut d);
    d.ide.assert_text("sum = 7");
    d.ide.assert_no_text("nope = There is no `nope` here");
    // They belong to the project.
    let mut storage = MemoryStorage::default();
    eframe::App::save(d.ide.harness.state_mut(), &mut storage);
    let root = d.ide.root();
    let ide = Ide::with_options(SUITE, test_options(Some(&root)), Some(&storage));
    assert_eq!(ide.state().ws.debug.watches, ["sum", "user", "user.name.len()"]);
    drop(ide);
    d.ide.right_click("sum = 7");
    d.ide.click("Remove Watch");
    d.ide.settle();
    assert_eq!(d.ide.state().ws.debug.watches, ["user", "user.name.len()"]);
}

#[test]
fn set_value_of_a_scalar() {
    let mut script = with_names("set_value");
    let locals = |sum: &str| vars(vec![var("sum", sum, "unsigned int", 0), var("user", "0x000000016fdfdc80", "demo::User *", 10)]);
    script["on"]["variables"]["cases"]["1"] = json!({"calls": [locals("6"), locals("12")]});
    script["on"]["setVariable"] = json!([{"respond": {"value": "12", "type": "unsigned int"}}]);
    let mut d = paused("set_value", script);
    d.ide.double_click("sum = 6");
    d.ide.settle();
    assert!(d.ide.is_focused("New value of sum"));
    d.ide.cmd(Key::A);
    d.ide.type_text("sum * 2");
    d.ide.snapshot("set_value");
    d.ide.key(Key::Enter);
    d.ide.settle();
    let sent = d.requests("setVariable").remove(0);
    assert_eq!((&sent["variablesReference"], &sent["name"], &sent["value"]), (&json!(1), &json!("sum"), &json!("12")));
    d.ide.assert_text("sum = 12");
    assert_eq!(hints(&d)[1].1, "sum = 12");
    // A wrong value stays here, and Esc changes nothing.
    d.ide.double_click("sum = 12");
    d.ide.settle();
    d.ide.cmd(Key::A);
    d.ide.type_text("-1");
    d.ide.key(Key::Enter);
    d.ide.settle();
    d.ide.assert_text("The value is not set");
    d.ide.double_click("sum = 12");
    d.ide.settle();
    d.ide.type_text("5");
    d.ide.key(Key::Escape);
    d.ide.settle();
    d.ide.assert_no_text("New value of sum");
    assert_eq!(d.requests("setVariable").len(), 1);
    // A struct has no such command.
    d.ide.right_click("user = {name: \"Bob\", age: 65}");
    d.ide.settle();
    d.ide.assert_text("Copy Value");
    d.ide.assert_no_text("Set Value…");
}

#[test]
fn breakpoint_properties_and_the_dialog() {
    let mut d = paused("properties", with_names("properties"));
    let right_click = |d: &mut Debugger, line: usize| {
        let at = d.ide.editor_geometry().number_center(line - 1);
        d.ide.right_click_at(at);
        d.ide.settle();
    };
    right_click(&mut d, 7);
    d.ide.assert_text("Breakpoint: main.rs:7");
    fill(&mut d, "Breakpoint condition", "numbers.len() > 2");
    d.ide.click("Done");
    d.ide.settle();
    d.ide.assert_text("Condition: Calling Rust methods is not supported.");
    fill(&mut d, "Breakpoint condition", "user.age == 65");
    fill(&mut d, "Breakpoint hit count", "3");
    d.ide.snapshot("breakpoint_popup");
    d.ide.key(Key::Enter);
    d.wait_requests("setBreakpoints", 2);
    // `user` is a reference, which LLDB reads as a C++ pointer.
    assert_eq!(d.requests("setBreakpoints")[1]["breakpoints"], json!([{"line": 7, "condition": "user->age == 65", "hitCondition": "3"}]));
    // On an empty line Done makes one, and Esc does not.
    right_click(&mut d, 8);
    d.ide.assert_text("New Breakpoint: main.rs:8");
    d.ide.key(Key::Escape);
    d.ide.settle();
    assert_eq!(d.lines(), [7]);
    right_click(&mut d, 8);
    fill(&mut d, "Breakpoint log message", "sum is {sum}");
    d.ide.click("Done");
    d.wait_requests("setBreakpoints", 3);
    assert_eq!(d.lines(), [7, 8]);

    d.ide.key_mods(CMD_SHIFT, Key::F8);
    d.ide.settle();
    d.ide.snapshot("breakpoints_dialog");
    d.ide.click("Enable src/main.rs:7");
    d.wait_requests("setBreakpoints", 4);
    assert_eq!(d.requests("setBreakpoints")[3]["breakpoints"].as_array().unwrap().len(), 1);
    d.ide.click("Remove src/main.rs:7");
    d.ide.settle();
    assert_eq!(d.lines(), [8]);
    assert_eq!(d.requests("setFunctionBreakpoints")[0]["breakpoints"], json!([{"name": "rust_panic"}]));
    d.ide.click("Break on panic");
    d.wait_requests("setFunctionBreakpoints", 2);
    assert_eq!(d.requests("setFunctionBreakpoints")[1]["breakpoints"], json!([]));
    // The pencil opens the properties, and the list comes back after them.
    d.ide.click("Edit src/main.rs:8");
    d.ide.settle();
    d.ide.click("Remove once hit");
    d.ide.click("Done");
    d.ide.settle();
    assert!(d.ide.state().ws.debug.breakpoints.in_file(&d.main)[0].once);
    d.ide.click("src/main.rs:8");
    d.ide.settle();
    assert_eq!(d.ide.cursor().0, 7);
    d.ide.assert_no_text("Break on panic");
}

fn hit(id: i64) -> Value {
    json!({"event": "stopped", "body": {"reason": "breakpoint", "threadId": 1, "allThreadsStopped": true, "hitBreakpointIds": [id]}})
}

#[test]
fn a_breakpoint_that_stops_once() {
    let mut script = with_names("once");
    script["on"]["setBreakpoints"] = json!({"calls": [[{"respond": {"breakpoints": [{"id": 5, "verified": true, "line": 7}]}}], [{"respond": {"breakpoints": []}}]]});
    script["on"]["configurationDone"] = json!([{"default": true}, hit(5)]);
    let mut d = open("once", script);
    write_library(&d.fx);
    d.click_line(7);
    let main = d.main.clone();
    d.ide.state_mut().ws.debug.breakpoints.edit(&main, |l| l[0].once = true);
    d.debug();
    d.wait(Phase::Paused);
    d.wait_requests("setBreakpoints", 2);
    assert!(d.lines().is_empty());
}

#[test]
fn a_panic_shows_its_message_and_the_project_frame() {
    let mut script = with_names("panic");
    let root = Path::new(FIXTURE_ROOT).join(SUITE).join("panic");
    let frame = |id: i64, name: &str, path: PathBuf, line: usize| json!({"id": id, "name": name, "line": line, "column": 5, "source": {"path": path}});
    let std = root.join("sysroot/lib/rustlib/src/rust/library/core/src/rt.rs");
    script["on"]["stackTrace"] = json!([{"respond": {"totalFrames": 3, "stackFrames": [frame(1, "rust_panic", std.clone(), 1), frame(2, "std::panicking::begin", std, 2), frame(3, "demo::work", root.join("repo/src/main.rs"), 8)]}}]);
    script["on"]["setFunctionBreakpoints"] = json!([{"respond": {"breakpoints": [{"id": 50, "verified": true}]}}]);
    script["on"]["configurationDone"] = json!([{"default": true}, hit(50), {"event": "output", "body": {"category": "stdout", "output": "\nthread 'main' (7) panicked at src/main.rs:8:5:\nattempt to add with overflow\nnote: run with `RUST_BACKTRACE=1`\n"}}]);
    let mut d = paused("panic", script);
    d.ide.wait_until("the message", |ide| ide.has("Panic: attempt to add with overflow"));
    d.ide.assert_text("work, main.rs:8");
    d.ide.assert_text("2 library frames");
    assert_eq!(d.ide.cursor().0, 7);
    assert_eq!(d.ide.state().ws.debug.session.as_ref().unwrap().state_text(), "paused: panic");
    d.ide.snapshot("panic");
}

#[test]
fn run_to_cursor() {
    let mut script = with_names("to_cursor");
    let answer = |verified: bool| json!([{"respond": {"breakpoints": [{"id": 1, "verified": true, "line": 7}, {"id": 2, "verified": verified, "line": 9}]}}]);
    let one = json!([{"respond": {"breakpoints": [{"id": 1, "verified": true, "line": 7}]}}]);
    script["on"]["setBreakpoints"] = json!({"calls": [one, answer(false), one, answer(true), one]});
    script["on"]["continue"] = json!([{"respond": {"allThreadsContinued": true}}, hit(2)]);
    let mut d = paused("to_cursor", script);
    let caret = d.ide.caret_pos(8, 6);
    d.ide.click_at(caret);
    // A line without code: the program stays where it is.
    d.ide.key_mods(ALT, Key::F9);
    d.wait_requests("setBreakpoints", 3);
    d.ide.wait_until("the refusal", |ide| ide.has("The program did not go on"));
    assert_eq!((d.phase(), d.requests("continue").len()), (Some(Phase::Paused), 0));
    d.ide.click_at(caret);
    d.ide.key_mods(ALT, Key::F9);
    d.wait_requests("setBreakpoints", 5);
    d.wait(Phase::Paused);
    let lines: Vec<Vec<u64>> = d.requests("setBreakpoints").iter().map(|r| r["breakpoints"].as_array().unwrap().iter().map(|b| b["line"].as_u64().unwrap()).collect()).collect();
    assert_eq!(lines, [vec![7], vec![7, 9], vec![7], vec![7, 9], vec![7]]);
    assert_eq!((d.requests("continue").len(), d.lines()), (1, vec![7]));
}

#[test]
fn raw_commands() {
    let mut d = paused("lldb_tab", with_names("lldb_tab"));
    let locals = |d: &Debugger| d.requests("variables").iter().filter(|v| v["variablesReference"] == 1).count();
    let before = locals(&d);
    d.ide.click("LLDB");
    fill(&mut d, "LLDB command", "bt");
    d.ide.key(Key::Enter);
    d.ide.wait_until("the answer", |ide| ide.has("* frame #0: demo::work"));
    let sent = d.requests("evaluate").pop().unwrap();
    assert_eq!((&sent["expression"], &sent["context"]), (&json!("`bt"), &json!("repl")));
    d.ide.settle();
    assert_eq!(locals(&d), before + 1, "a command can change a variable");
    d.ide.key(Key::ArrowUp);
    assert_eq!(d.ide.state().ws.debug.window.commands.text, "bt");
    d.ide.snapshot("lldb");
    d.ide.key(Key::ArrowDown);
    assert_eq!(d.ide.state().ws.debug.window.commands.text, "");
}

/// The adapter speaks of the text that was built, and the editor shows the new one.
#[test]
fn edits_during_a_session() {
    let mut d = paused("edited", with_names("edited"));
    let caret = d.ide.caret_pos(0, 0);
    d.ide.click_at(caret);
    for _ in 0..2 {
        d.ide.key(Key::Enter);
    }
    d.ide.settle();
    assert_eq!(d.lines(), [9]);
    d.ide.assert_text("work, main.rs:9");
    d.ide.assert_text("main.rs was edited after the build. The program runs the old text.");
    d.ide.snapshot("edited");
    // Line 11 was line 9. Line 1 is new.
    d.click_line(11);
    d.wait_requests("setBreakpoints", 2);
    d.click_line(1);
    d.wait_requests("setBreakpoints", 3);
    let sent: Vec<u64> = d.requests("setBreakpoints")[2]["breakpoints"].as_array().unwrap().iter().map(|b| b["line"].as_u64().unwrap()).collect();
    assert_eq!(sent, [7, 9]);
    d.ide.settle();
    let marks: Vec<_> = d.ide.state().ws.debug.breakpoints.in_file(&d.main).iter().map(|b| (b.line + 1, b.verified)).collect();
    assert_eq!(marks, [(1, Some(false)), (9, Some(true)), (11, Some(true))]);
    // The next stop is on built line 8.
    step(&mut d);
    d.ide.assert_text("work, main.rs:10");
    assert_eq!(d.ide.cursor().0, 9);
    assert_eq!(d.ide.state().ws.debug.marks(&d.main).execution_line.map(|e| e.line), Some(9));
    assert_eq!(d.ide.state().ws.debug.window.view, View::Debugger);
}

#[test]
fn configurations_in_settings() {
    let mut d = open("configurations", json!({}));
    let file = d.ide.root().join(".harwex/ide.toml");
    let text = std::fs::read_to_string(&file).unwrap().replace("name = \"on port 8080\"", "# the server\nname = \"on port 8080\" # main");
    std::fs::write(&file, &text).unwrap();
    d.ide.cmd(Key::Comma);
    d.ide.click("Settings page Debugger");
    d.ide.click("Configuration on port 8080");
    fill(&mut d, "Configuration: Arguments", "--port 9090 \"two words\"");
    fill(&mut d, "Configuration: Environment", "RUST_LOG=debug");
    d.ide.snapshot("settings");
    d.ide.click("Add Configuration");
    d.ide.settle();
    // Without a program there is nothing to start, so OK stays here.
    d.ide.click("OK");
    d.ide.settle();
    d.ide.assert_text("Write the name of the program.");
    d.ide.click("Remove configuration New configuration");
    d.ide.click("OK");
    d.ide.wait_for("the new configuration", |s| s.ws.langs.config.debug.configs[0].args == ["--port", "9090", "two words"]);
    let want = text.replace("[\"--port\", \"8080\"]", "[\"--port\", \"9090\", \"two words\"]\nenv = { RUST_LOG = \"debug\" }");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
    d.ide.settle();
}
