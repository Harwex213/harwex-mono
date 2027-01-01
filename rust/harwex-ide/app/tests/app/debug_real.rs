//! The debugger against real tools: run icons from the pinned rust-analyzer, and a whole
//! session with a real `lldb-dap`. The session test runs only with `HARWEX_TEST_LLDB=1`:
//! it needs a debugger that macOS lets debug without a question, and it takes seconds.

use std::time::{Duration, Instant};

use crate::common::*;
use egui::Key;
use harwex_ide::debug::session::Phase;
use harwex_ide::debug::values::{Children, Node};
use harwex_ide::debug::{runnables, Mode};
use harwex_ide::lang::Runnable;

const SUITE: &str = "debug_real";

const MAIN: &str = r#"use std::collections::HashMap;

struct User {
    name: String,
    age: u8,
}

fn work(user: &User, numbers: &[u32]) -> u32 {
    let sum: u32 = numbers.iter().sum();
    let total = sum + u32::from(user.age);
    println!("{} {}", user.name, total);
    total
}

fn main() {
    let user = User { name: "Боб".to_string(), age: 65 };
    let numbers: Vec<u32> = (0..250).collect();
    let mut ages = HashMap::new();
    ages.insert("a", 1);
    let total = work(&user, &numbers);
    if std::env::args().nth(1).as_deref() == Some("wait") {
        std::thread::sleep(std::time::Duration::from_secs(600));
    }
    println!("total {total}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        let user = User { name: "T".into(), age: 1 };
        assert_eq!(work(&user, &[1, 2]), 4);
    }
}
"#;

fn project(fx: &Fixture) -> Repo {
    let r = Repo::init(fx.path("repo"));
    r.write(".gitignore", "target/\nCargo.lock\n");
    r.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    r.write("src/main.rs", MAIN);
    r.commit_all("A program");
    r
}

fn phase(ide: &Ide) -> Option<Phase> {
    ide.state().ws.debug.phase()
}

/// The run icons of `main` and of a test, with the cargo commands behind them.
#[test]
fn rust_analyzer_gives_the_run_icons() {
    if skip_without_rust_analyzer("rust_analyzer_gives_the_run_icons") {
        return;
    }
    let fx = Fixture::new(SUITE, "runnables");
    let repo = project(&fx);
    let mut ide = Ide::open(SUITE, &repo.dir);
    ide.open_file("src/main.rs");
    let path = ide.root().join("src/main.rs");
    let p = path.clone();
    ide.wait_for("run icons", move |s| s.ws.debug.runnables.in_file(&p).len() >= 3);
    let list: Vec<Runnable> = ide.state().ws.debug.runnables.in_file(&path).to_vec();
    let main = list.iter().find(|r| r.cargo_args[0] == "run").expect("main");
    assert_eq!((runnables::name(main), main.line), ("demo", 14));
    assert_eq!(main.cargo_args, ["run", "--package", "demo", "--bin", "demo"]);
    let test = list.iter().find(|r| runnables::name(r) == "tests::adds").expect("the test");
    assert_eq!(test.cargo_args[0], "test");
    assert!(test.executable_args.iter().any(|a| a == "tests::adds"), "{:?}", test.executable_args);
    assert_eq!((test.workspace_root.clone(), test.line >= 30), (ide.root(), true));
    // An edit above moves the icons at once, before the server answers.
    let caret = ide.caret_pos(0, 0);
    ide.click_at(caret);
    ide.key(Key::Enter);
    assert_eq!(ide.state().ws.debug.runnables.lines(&path)[0], 15);
    ide.state().ws.langs.shutdown();
}

fn variables(ide: &Ide) -> Vec<Node> {
    match &ide.state().ws.debug.session.as_ref().expect("session").stopped.as_ref().expect("a stop").variables {
        Children::Loaded { nodes, .. } => nodes.clone(),
        other => panic!("{other:?}"),
    }
}

fn value(ide: &Ide, name: &str) -> String {
    variables(ide).into_iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name}")).value
}

fn place(ide: &Ide) -> (String, usize) {
    let x = ide.state().ws.debug.session.as_ref().expect("session");
    let f = x.selected_frame().expect("a frame");
    (f.name.clone(), f.line.map_or(0, |l| l + 1))
}

fn wait_phase(ide: &mut Ide, want: Phase) {
    ide.wait_until(&format!("{want:?}"), |ide| phase(ide) == Some(want) || phase(ide) == Some(Phase::Ended));
    let text = ide.state().ws.debug.session.as_ref().map(|x| (x.outcome.clone(), x.terminal.as_ref().map(|t| t.screen_text())));
    assert_eq!(phase(ide), Some(want), "{text:?}");
    ide.settle();
}

fn step(ide: &mut Ide, mods: egui::Modifiers, key: Key) -> Duration {
    let stop = ide.state().ws.debug.session.as_ref().expect("session").stop;
    let start = Instant::now();
    ide.key_mods(mods, key);
    ide.wait_until("the next stop", |ide| ide.state().ws.debug.session.as_ref().is_some_and(|x| x.stop > stop + 1 && x.phase == Phase::Paused));
    start.elapsed()
}

fn screen(ide: &Ide) -> String {
    ide.state().ws.debug.session.as_ref().and_then(|x| x.terminal.as_ref()).map(|t| t.screen_text()).unwrap_or_default()
}

fn gone(pids: &[u32]) -> bool {
    pids.iter().all(|pid| !std::process::Command::new("ps").args(["-p", &pid.to_string()]).stdout(std::process::Stdio::null()).status().is_ok_and(|s| s.success()))
}

fn wait_gone(ide: &mut Ide, pids: Vec<u32>) {
    ide.wait_until(&format!("the end of the processes {pids:?}"), move |_| gone(&pids));
}

/// The window as a PNG, when `HARWEX_TEST_LLDB` names a folder. It has machine paths and timings,
/// so it is for the eye and not a snapshot.
fn save_picture(ide: &mut Ide, name: &str) {
    let dir = std::path::PathBuf::from(std::env::var_os("HARWEX_TEST_LLDB").unwrap_or_default());
    if dir.is_absolute() {
        ide.harness.render().expect("render").save(dir.join(format!("{name}.png"))).expect("save");
    }
}

#[test]
#[ignore = "needs Xcode's lldb-dap: cargo xtask debug-smoke"]
fn a_session_with_lldb() {
    if std::env::var_os("HARWEX_TEST_LLDB").is_none() {
        eprintln!("HARWEX_TEST_LLDB is not set: a_session_with_lldb does nothing");
        return;
    }
    let fx = Fixture::new(SUITE, "lldb");
    let repo = project(&fx);
    let mut ide = Ide::open(SUITE, &repo.dir);
    ide.set_wait_budget(Duration::from_secs(120));
    ide.open_file("src/main.rs");
    let root = ide.root();
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let main = Runnable { label: "run demo".into(), line: 14, end_line: 24, cargo_args: words("run --package demo --bin demo"), cwd: root.clone(), workspace_root: root.clone(), ..Default::default() };

    // A breakpoint by a click on the number of line 9, in `work`.
    let at = ide.editor_geometry().number_center(8);
    ide.click_at(at);
    let started = Instant::now();
    harwex_ide::debug::start(ide.state_mut(), main.clone(), Mode::Debug);
    ide.wait_until("the program starts", |ide| !matches!(phase(ide), Some(Phase::Building)));
    let built = started.elapsed();
    wait_phase(&mut ide, Phase::Paused);
    eprintln!("build {built:?}, launch to first stop {:?}", started.elapsed() - built);
    let pids = ide.state().ws.debug.pids();
    assert_eq!(place(&ide), ("demo::work".into(), 9));
    assert_eq!(value(&ide, "user"), "{name: \"Боб\", age: 65}");
    assert_eq!(value(&ide, "numbers"), "len = 250");
    let all: Vec<String> = variables(&ide).iter().map(|n| format!("{}: {} = {}", n.name, n.type_name, n.value)).collect();
    eprintln!("{all:#?}");
    save_picture(&mut ide, "lldb_paused");

    // Steps.
    let over = step(&mut ide, egui::Modifiers::NONE, Key::F8);
    assert_eq!((place(&ide).1, value(&ide, "sum").as_str()), (10, "31125"));
    step(&mut ide, egui::Modifiers::NONE, Key::F8);
    // Line 11 calls only library code: Step Into goes past it.
    let into = step(&mut ide, egui::Modifiers::NONE, Key::F7);
    let (name, line) = place(&ide);
    // The compiler can give line 12 no code of its own.
    assert!(name == "demo::work" && (12..=13).contains(&line), "{name}:{line}");
    let out = step(&mut ide, egui::Modifiers::SHIFT, Key::F8);
    eprintln!("step over {over:?}, into {into:?}, out {out:?}; {:?}", place(&ide));

    // A page of the vector.
    harwex_ide::debug::inspect::select_frame(ide.state_mut(), 0);
    ide.settle();

    // To the end: the output is in the console, and nothing is left behind.
    ide.key_mods(CMD | egui::Modifiers::ALT, Key::R);
    wait_phase(&mut ide, Phase::Ended);
    assert!(screen(&ide).contains("Боб 31190") && screen(&ide).contains("total 31190"), "{}", screen(&ide));
    ide.assert_text("finished, exit code 0");
    wait_gone(&mut ide, pids);

    // Stop a program that would run for ten minutes; Ctrl+C another one.
    let path = ide.root().join("src/main.rs");
    harwex_ide::debug::toggle_breakpoint(ide.state_mut(), &path, 8);
    let mut waits = main.clone();
    waits.executable_args = words("wait");
    for by_key in [false, true] {
        harwex_ide::debug::start(ide.state_mut(), waits.clone(), Mode::Debug);
        ide.wait_until("output", |ide| screen(ide).contains("Боб 31190"));
        wait_phase(&mut ide, Phase::Running);
        let pids = ide.state().ws.debug.pids();
        assert!(pids.len() >= 2, "adapter and program: {pids:?}");
        if by_key {
            ide.click("Console");
            let r = ide.rect("Console");
            ide.click_at(r.center() + egui::vec2(0.0, 120.0));
            ide.key_mods(egui::Modifiers::CTRL, Key::C);
        } else {
            ide.key_mods(CMD, Key::F2);
        }
        ide.wait_until("the end", |ide| phase(ide) == Some(Phase::Ended));
        eprintln!("ended: {}", ide.state().ws.debug.session.as_ref().unwrap().outcome);
        wait_gone(&mut ide, pids);
    }

    // One test, alone.
    harwex_ide::debug::toggle_breakpoint(ide.state_mut(), &path, 9);
    let test = Runnable { label: "test tests::adds".into(), cargo_args: words("test --package demo --bin demo"), executable_args: words("tests::adds --exact"), ..main.clone() };
    harwex_ide::debug::start(ide.state_mut(), test, Mode::Debug);
    wait_phase(&mut ide, Phase::Paused);
    assert_eq!((place(&ide).1, value(&ide, "sum").as_str()), (10, "3"));
    let pids = ide.state().ws.debug.pids();
    // The end of the IDE ends the program too.
    ide.state_mut().shutdown_all();
    wait_gone(&mut ide, pids);
}

const VALUES: &str = r#"use std::collections::{BTreeMap, HashMap};

struct Wrap(u32, String);

enum Shape {
    Empty,
    Gone,
    Text(String),
}

struct User {
    name: String,
    age: u8,
    tags: Vec<u32>,
}

impl User {
    fn older(&self, by: u8) -> u8 {
        let next = self.age + by;
        let next = next * 2;
        next
    }
}

fn niches(user: &User, text: Option<String>, none: Option<String>, list: Option<Vec<u32>>, boxed: Option<Box<u32>>, borrowed: Option<&User>, nobody: Option<&User>) -> usize {
    let shapes = [Shape::Empty, Shape::Gone, Shape::Text("in".into())];
    let wrap = &Wrap(7, "seven".into());
    let mut count = 3;
    let mut letter = 'a';
    let map = HashMap::from([(1, 2)]);
    let tree = BTreeMap::from([(1, 2), (3, 4)]);
    letter = if letter == 'b' { 'c' } else { letter };
    count += map.len() + tree.len() + shapes.len();
    println!("{count} {letter} {}", wrap.0);
    drop((text, none, list, boxed, borrowed, nobody));
    count + user.tags.len()
}

fn main() {
    let user = User { name: "Bob".into(), age: 21, tags: vec![5, 6, 7] };
    niches(&user, Some("yes".into()), None, Some(vec![1, 2]), Some(Box::new(9)), Some(&user), None);
    let mut sum = 0;
    for i in 0..5u8 {
        sum += user.older(i);
    }
    let pair = (sum, 8u32);
    let index = user.tags.len() + usize::from(pair.0);
    println!("{}", user.tags[index]);
}
"#;

fn line_of(text: &str) -> usize {
    VALUES.lines().position(|l| l.contains(text)).unwrap()
}

/// Evaluates through the field's path and returns the row's value.
fn eval(ide: &mut Ide, text: &str) -> String {
    harwex_ide::debug::watch::evaluate(ide.state_mut(), text);
    ide.settle();
    ide.state().ws.debug.session.as_ref().unwrap().stopped.as_ref().unwrap().evaluated.as_ref().unwrap().value.clone()
}

fn resume(ide: &mut Ide) {
    let stop = ide.state().ws.debug.session.as_ref().unwrap().stop;
    ide.key_mods(CMD | egui::Modifiers::ALT, Key::R);
    ide.wait_until("the next stop", |ide| ide.state().ws.debug.session.as_ref().is_some_and(|x| x.stop > stop + 1 && x.phase == Phase::Paused));
    ide.settle();
}

/// Values, expressions, conditions, Run to Cursor and a panic with a real LLDB. Run it once per
/// toolchain with `RUSTUP_TOOLCHAIN`: each has its own formatters.
#[test]
#[ignore = "needs Xcode's lldb-dap: cargo xtask debug-smoke"]
fn values_with_lldb() {
    use harwex_ide::debug::{breakpoints::Breakpoint, session, stops, watch};
    if std::env::var_os("HARWEX_TEST_LLDB").is_none() {
        eprintln!("HARWEX_TEST_LLDB is not set: values_with_lldb does nothing");
        return;
    }
    let fx = Fixture::new(SUITE, "values");
    let repo = project(&fx);
    repo.write("src/main.rs", VALUES);
    repo.commit_all("Values");
    let mut ide = Ide::open(SUITE, &repo.dir);
    ide.set_wait_budget(Duration::from_secs(120));
    ide.open_file("src/main.rs");
    let path = ide.root().join("src/main.rs");
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let main = Runnable { label: "run demo".into(), line: 42, end_line: 50, cargo_args: words("run --package demo --bin demo"), cwd: ide.root(), workspace_root: ide.root(), ..Default::default() };
    harwex_ide::debug::toggle_breakpoint(ide.state_mut(), &path, line_of("letter = if"));
    let older = line_of("let next = next * 2");
    harwex_ide::debug::toggle_breakpoint(ide.state_mut(), &path, older);
    ide.state_mut().ws.debug.breakpoints.edit(&path, |l| {
        let b = l.iter_mut().find(|b| b.line == older).unwrap();
        b.condition = Some("self.age == 21 && by == 3".into());
    });
    let log = line_of("drop((text");
    let pair = line_of("let index");
    let wrong = line_of("user.tags[index]");
    for (line, condition, message) in [(log, None, Some("wrap {wrap.0}")), (pair, None, Some("pair {pair.1}")), (wrong, Some("nope == 1"), None)] {
        ide.state_mut().ws.debug.breakpoints.edit(&path, |l| {
            let mut b = Breakpoint::at(line);
            (b.condition, b.log_message) = (condition.map(str::to_string), message.map(str::to_string));
            l.push(b);
        });
    }
    ide.state_mut().ws.debug.watches = vec!["user.tags.len()".into()];
    harwex_ide::debug::start(ide.state_mut(), main, Mode::Debug);
    wait_phase(&mut ide, Phase::Paused);
    let all: Vec<String> = variables(&ide).iter().map(|n| format!("{}: {} = {}", n.name, n.type_name, n.value)).collect();
    eprintln!("{all:#?}");
    for (name, want) in [
        ("text", "Some(\"yes\")"),
        ("none", "None"),
        ("list", "Some(len = 2)"),
        ("boxed", "Some(9)"),
        ("nobody", "None"),
        ("shapes", "[Empty, Gone, Text(\"in\")]"),
        ("count", "3"),
        ("letter", "'a'"),
        ("map", "len = 1"),
        ("tree", "len = 2"),
    ] {
        assert_eq!(value(&ide, name), want, "{name}");
    }
    assert!(value(&ide, "borrowed").starts_with("Some({name: \"Bob\", age: 21"), "{}", value(&ide, "borrowed"));
    let types = variables(&ide);
    let type_of = |name: &str| types.iter().find(|n| n.name == name).unwrap().type_name.clone();
    assert_eq!((type_of("user"), type_of("wrap")), ("&demo::User".into(), "&demo::Wrap".into()));
    save_picture(&mut ide, "values_paused");

    // Expressions. `wrap.0` and `user.tags[1]` are the ones that LLDB itself gets wrong.
    let started = Instant::now();
    let cases = [
        ("user.tags.len()", "3"),
        ("user.name.is_empty()", "false"),
        ("text", "Some(\"yes\")"),
        ("wrap.0", "7"),
        ("wrap.1", "\"seven\""),
        ("user.tags[1] + 1", "7"),
        ("user.age == 21 && letter == 'a'", "true"),
        ("tree.len() + map.len()", "3"),
        ("shapes[0]", "Empty"),
        ("shapes[2].0.len()", "2"),
        ("borrowed.0.age", "21"),
        ("user.name.to_uppercase()", "Calling Rust methods is not supported"),
        ("missing", "There is no `missing` here"),
    ];
    for (text, want) in cases {
        assert_eq!(eval(&mut ide, text), want, "{text}");
    }
    eprintln!("{} expressions in {:?}", cases.len(), started.elapsed());
    // Set Value, a char with more than one byte among them.
    watch::set_value(ide.state_mut(), "/letter", "'ж'");
    ide.settle();
    assert_eq!(value(&ide, "letter"), "'ж'");
    assert_eq!(eval(&mut ide, "count = 40 + 1"), "41");
    assert_eq!(value(&ide, "count"), "41");
    let watched = ide.state().ws.debug.session.as_ref().unwrap().stopped.as_ref().unwrap().watches[0].value.clone();
    assert_eq!(watched, "3");

    // Run to Cursor.
    let here = line_of("println!(\"{count}");
    let started = Instant::now();
    stops::run_to_cursor(ide.state_mut(), Some(ide_editor::Position::new(here, 0)));
    ide.wait_until("the cursor's line", |ide| phase(ide) == Some(Phase::Paused) && place(ide).1 == here + 1);
    ide.settle();
    eprintln!("run to cursor {:?}", started.elapsed());
    assert_eq!(value(&ide, "count"), "47");
    assert!(ide.state().ws.debug.breakpoints.temporary.is_none());

    // The condition holds in the fourth call only, and the two `next` keep their own values.
    resume(&mut ide);
    assert_eq!((place(&ide).1, value(&ide, "by").as_str(), value(&ide, "next").as_str()), (older + 1, "3", "24"));
    let hints = ide.state().ws.debug.marks(&path).hints;
    eprintln!("{hints:?}");
    assert!(hints.iter().any(|(l, t)| *l == older - 1 && t.contains("next = 24")), "{hints:?}");
    assert!(eval(&mut ide, "self.tags[2]") == "7");

    // A condition that LLDB cannot read stops, and the IDE says why.
    resume(&mut ide);
    assert_eq!(place(&ide).1, wrong + 1);
    ide.assert_text("The program stopped because a condition is wrong");
    for text in ["wrap 7", "pair 8"] {
        assert!(screen(&ide).contains(text), "{text}: {}", screen(&ide));
    }

    // The panic: the frame of the project, and the message.
    resume(&mut ide);
    ide.wait_until("the message", |ide| ide.state().ws.debug.session.as_ref().unwrap().stopped.as_ref().is_some_and(|st| st.message.is_some()));
    let text = ide.state().ws.debug.session.as_ref().unwrap().stopped.as_ref().unwrap().panic_text().unwrap();
    assert!(text.contains("index out of bounds"), "{text}");
    assert_eq!(place(&ide), ("demo::main".into(), line_of("user.tags[index]") + 1));
    save_picture(&mut ide, "values_panic");
    let pids = ide.state().ws.debug.pids();
    session::resume(ide.state_mut());
    wait_phase(&mut ide, Phase::Ended);
    ide.assert_text("finished, exit code 101");
    wait_gone(&mut ide, pids);
}

/// This IDE under its own debugger: a big program with many dependencies. It stops in `main`
/// before any window exists, and background mode is on in case it ever runs on.
#[test]
#[ignore = "needs Xcode's lldb-dap: cargo xtask debug-smoke"]
fn the_ide_itself_with_lldb() {
    if std::env::var_os("HARWEX_TEST_LLDB").is_none() {
        eprintln!("HARWEX_TEST_LLDB is not set: the_ide_itself_with_lldb does nothing");
        return;
    }
    // The project is a small one: the workspace's own repository is too big to wait for its git status.
    let fx = Fixture::new(SUITE, "itself");
    let repo = project(&fx);
    let mut ide = Ide::open(SUITE, &repo.dir);
    ide.set_wait_budget(Duration::from_secs(300));
    let root = ide_lsp::canonical(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")));
    let path = root.join("app/src/main.rs");
    let text = std::fs::read_to_string(&path).unwrap();
    let line = text.lines().position(|l| l.contains("let background =")).expect("the line in main");
    harwex_ide::debug::toggle_breakpoint(ide.state_mut(), &path, line);
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let main = Runnable {
        label: "run harwex-ide".into(),
        cargo_args: words("run --package harwex-ide --bin harwex-ide"),
        executable_args: words("--first второй"),
        cwd: root.clone(),
        workspace_root: root,
        env: vec![("HARWEX_IDE_BACKGROUND".into(), "1".into())],
        ..Default::default()
    };
    let started = Instant::now();
    harwex_ide::debug::start(ide.state_mut(), main, Mode::Debug);
    ide.wait_until("the program starts", |ide| !matches!(phase(ide), Some(Phase::Building)));
    let built = started.elapsed();
    wait_phase(&mut ide, Phase::Paused);
    eprintln!("the IDE itself: build {built:?}, launch to first stop {:?}", started.elapsed() - built);
    let pids = ide.state().ws.debug.pids();
    assert_eq!(place(&ide), ("harwex_ide::main".into(), line + 1));
    assert_eq!(value(&ide, "args"), "len = 2");
    let over = step(&mut ide, egui::Modifiers::NONE, Key::F8);
    eprintln!("the IDE itself: step over {over:?}");
    assert_eq!(value(&ide, "background"), "true");
    save_picture(&mut ide, "lldb_itself");
    ide.key_mods(CMD, Key::F2);
    wait_phase(&mut ide, Phase::Ended);
    wait_gone(&mut ide, pids);
}
