//! From a runnable to a program on disk: the cargo command, its messages, the executable, and
//! the environment and arguments cargo would start it with.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::Mode;
use crate::lang::rust::cargo_home;
use crate::lang::{lock, Runnable};

/// The programs of a build. `None` takes the one in the cargo home, else the one on PATH: an
/// IDE started from the Finder has neither rustup nor cargo on its PATH.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub cargo: Option<PathBuf>,
    pub rustc: Option<PathBuf>,
}

fn tool(own: &Option<PathBuf>, name: &str) -> PathBuf {
    let in_home = || cargo_home().map(|h| h.join("bin").join(crate::os::exe(name))).filter(|p| p.is_file());
    own.clone().or_else(in_home).unwrap_or_else(|| PathBuf::from(name))
}

/// Which artifact of the build is the program.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    /// `bin`, `test`, `example`, `bench` or `lib`. `None` takes whatever was built.
    kind: Option<&'static str>,
    name: Option<String>,
    /// A test harness, not the program itself.
    test: bool,
}

impl Target {
    /// The executable of a `compiler-artifact` message, if it is this target.
    fn executable(&self, message: &Value) -> Option<PathBuf> {
        let target = &message["target"];
        let is = |kind: &str| target["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == kind));
        let kind_fits = match self.kind {
            None => true,
            // A library says how it links: lib, rlib, proc-macro...
            Some("lib") => !["bin", "test", "example", "bench", "custom-build"].into_iter().any(is),
            Some(kind) => is(kind),
        };
        let fits = kind_fits && self.name.as_ref().is_none_or(|n| target["name"] == n.as_str()) && message["profile"]["test"] == self.test;
        message["executable"].as_str().filter(|_| fits).map(PathBuf::from)
    }
}

/// The build command of a runnable: `cargo run` becomes `cargo build`, and `cargo test` only
/// builds.
fn build_args(r: &Runnable) -> Result<(Vec<String>, Target), String> {
    let Some((command, rest)) = r.cargo_args.split_first() else { return Err("The server gave no cargo command.".into()) };
    let (command, test) = match command.as_str() {
        "run" => ("build", false),
        "test" | "bench" => (command.as_str(), true),
        other => return Err(format!("`cargo {other}` starts no program.")),
    };
    let mut target = Target { kind: None, name: None, test };
    for (i, arg) in rest.iter().enumerate() {
        let kind = match arg.as_str() {
            "--bin" => "bin",
            "--test" => "test",
            "--example" => "example",
            "--bench" => "bench",
            "--lib" => "lib",
            _ => continue,
        };
        target.kind = Some(kind);
        target.name = if kind == "lib" { None } else { rest.get(i + 1).cloned() };
    }
    let mut args = vec![command.to_string()];
    args.extend(rest.iter().cloned());
    if test {
        args.push("--no-run".into());
    }
    // JSON with the compiler's own colored text in it.
    args.push("--message-format=json-diagnostic-rendered-ansi".into());
    Ok((args, target))
}

fn is_test(r: &Runnable) -> bool {
    r.cargo_args.first().is_some_and(|c| c != "run")
}

/// The program's arguments. A debugged test runs alone on one thread, so a step never lands in
/// another test, and its output goes to the console as it is written.
pub fn program_args(r: &Runnable, mode: Mode) -> Vec<String> {
    let mut args = r.executable_args.clone();
    if is_test(r) {
        let mut add = |arg: &str, known: &str| {
            if !args.iter().any(|a| a.starts_with(known)) {
                args.push(arg.to_string());
            }
        };
        add("--nocapture", "--nocapture");
        if mode == Mode::Debug {
            add("--test-threads=1", "--test-threads");
        }
    }
    args
}

/// What is ready to start.
#[derive(Clone, Debug, Default)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// `rustc --print sysroot`; `None` when rustc did not answer.
    pub sysroot: Option<PathBuf>,
    pub commit_hash: String,
    /// Types of the project that LLDB would mix up.
    pub clashes: ide_dap::TypeClashes,
}

/// The process of a running build, so that Stop and the end of the IDE can end it.
#[derive(Clone, Default)]
pub struct BuildProcess(Arc<Mutex<Option<Child>>>);

impl BuildProcess {
    pub fn pid(&self) -> Option<u32> {
        lock(&self.0).as_ref().map(Child::id)
    }

    /// Kills cargo with the compilers it started. Never waits.
    pub fn kill(&self) {
        // The child is taken out before it is reaped, so the pid is still its own here.
        if let Some(pid) = self.pid() {
            ide_lsp::kill_tree(pid);
        }
    }
}

/// Builds the runnable. Blocking: call it on a worker. `print` gets what cargo and the compiler
/// say. `cancel` ends it.
pub fn build(r: &Runnable, mode: Mode, tools: &Tools, process: &BuildProcess, cancel: &Arc<AtomicBool>, print: &(dyn Fn(&str) + Sync)) -> Result<Program, String> {
    let (args, target) = build_args(r)?;
    let cargo = tool(&tools.cargo, "cargo");
    print(&format!("\x1b[2mcargo {}\x1b[0m\n", args[..args.len() - 1].join(" ")));
    let mut command = Command::new(&cargo);
    command.args(&args).current_dir(&r.workspace_root).envs(r.env.iter().map(|(k, v)| (k, v)));
    command.env("CARGO_TERM_COLOR", "always").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own group, so `kill` reaches the compilers.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    ide_lsp::hide_console(&mut command);
    let mut child = command.spawn().map_err(|e| format!("Cannot start {}: {e}", cargo.display()))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    *lock(&process.0) = Some(child);
    let mut messages = Messages::new(target);
    let done = AtomicBool::new(false);
    let (facts, clashes) = std::thread::scope(|scope| {
        let rustc = scope.spawn(|| rustc_facts(r, tools));
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) {
                    process.kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let sources = (mode == Mode::Debug).then(|| scope.spawn(|| type_clashes(&r.workspace_root)));
        let errors = scope.spawn(move || stderr.map(|s| each_line(s, |line| print(&format!("{line}\n")))));
        if let Some(out) = stdout {
            each_line(out, |line| messages.line(line, print));
        }
        let _ = errors.join();
        done.store(true, Ordering::SeqCst);
        let clashes = sources.and_then(|s| s.join().ok()).unwrap_or_default();
        (rustc.join().unwrap_or_default(), clashes)
    });
    let child = lock(&process.0).take();
    let status = child.and_then(|mut c| c.wait().ok());
    if cancel.load(Ordering::SeqCst) {
        return Err("Stopped".into());
    }
    if !status.is_some_and(|s| s.success()) {
        return Err("Build failed".into());
    }
    let Some(path) = messages.program else { return Err("The build made no program to start.".into()) };
    let (sysroot, commit_hash) = facts;
    let mut env = vec![("CARGO_MANIFEST_DIR".to_string(), messages.manifest_dir.unwrap_or_else(|| r.cwd.clone()).display().to_string())];
    env.push(library_path(&path, &messages.linked, sysroot.as_deref()));
    env.extend(r.env.iter().cloned());
    // cargo runs a test in its package, and a program where the user called cargo.
    let cwd = if is_test(r) { r.cwd.clone() } else { r.workspace_root.clone() };
    Ok(Program { path, args: program_args(r, mode), cwd, env, sysroot, commit_hash, clashes })
}

/// Reads the sources of the workspace for `ide_dap::type_clashes`. Dependencies are left out:
/// there are too many of them to read before every start.
fn type_clashes(root: &Path) -> ide_dap::TypeClashes {
    let (mut files, mut crates) = (Vec::new(), Vec::new());
    for entry in ignore::WalkBuilder::new(root).filter_entry(|e| e.file_name() != "target").build().flatten() {
        let path = entry.into_path();
        if path.extension().is_some_and(|e| e == "rs") {
            files.extend(std::fs::read_to_string(&path).ok().map(|text| (path, text)));
        } else if path.file_name().is_some_and(|n| n == "Cargo.toml") {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            // The package and its `[lib]` and `[[bin]]` can all name a crate.
            crates.extend(text.parse::<toml::Table>().ok().into_iter().flat_map(|t| {
                let bins = t.get("bin").and_then(toml::Value::as_array).cloned().unwrap_or_default();
                let tables = [t.get("package").cloned(), t.get("lib").cloned()].into_iter().flatten().chain(bins);
                tables.filter_map(|t| Some(t.get("name")?.as_str()?.to_string())).collect::<Vec<_>>()
            }));
        }
    }
    // `src/bin/tool.rs` and `examples/tool.rs` are crates of their own.
    let single = files.iter().filter(|(p, _)| p.parent().is_some_and(|d| d.ends_with("bin") || d.ends_with("examples") || d.ends_with("tests")));
    crates.extend(single.filter_map(|(p, _)| Some(p.file_stem()?.to_str()?.to_string())));
    crates.sort();
    crates.dedup();
    ide_dap::type_clashes(&files, &crates)
}

fn each_line(from: impl Read, mut f: impl FnMut(&str)) {
    let mut reader = BufReader::new(from);
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        f(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']));
        line.clear();
    }
}

/// What the JSON lines of a build tell.
struct Messages {
    target: Target,
    program: Option<PathBuf>,
    manifest_dir: Option<PathBuf>,
    /// Folders with native libraries that build scripts made.
    linked: Vec<PathBuf>,
}

impl Messages {
    fn new(target: Target) -> Messages {
        Messages { target, program: None, manifest_dir: None, linked: Vec::new() }
    }

    fn line(&mut self, line: &str, print: &dyn Fn(&str)) {
        let Ok(message @ Value::Object(_)) = serde_json::from_str::<Value>(line) else {
            print(&format!("{line}\n"));
            return;
        };
        match message["reason"].as_str() {
            Some("compiler-message") => {
                if let Some(text) = message["message"]["rendered"].as_str() {
                    print(text);
                }
            }
            Some("compiler-artifact") => {
                if let Some(program) = self.target.executable(&message) {
                    self.program = Some(program);
                    self.manifest_dir = message["manifest_path"].as_str().and_then(|m| Path::new(m).parent()).map(Path::to_path_buf);
                }
            }
            Some("build-script-executed") => {
                // "native=/path", "framework=/path" or a plain path.
                let paths = message["linked_paths"].as_array().into_iter().flatten().filter_map(Value::as_str);
                self.linked.extend(paths.map(|p| PathBuf::from(p.split_once('=').map_or(p, |(_, path)| path))));
            }
            _ => {}
        }
    }
}

/// The sysroot and the commit hash of the project's rustc. It runs in the project folder, so
/// `rust-toolchain.toml` and rustup overrides count.
fn rustc_facts(r: &Runnable, tools: &Tools) -> (Option<PathBuf>, String) {
    let rustc = tool(&tools.rustc, "rustc");
    let run = |args: &[&str]| {
        let mut command = Command::new(&rustc);
        command.args(args).current_dir(&r.workspace_root).envs(r.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null());
        ide_lsp::hide_console(&mut command);
        command.output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let sysroot = run(&["--print", "sysroot"]).map(|s| PathBuf::from(s.trim()));
    let version = run(&["-vV"]).unwrap_or_default();
    (sysroot, version.lines().find_map(|l| l.strip_prefix("commit-hash: ")).unwrap_or_default().trim().to_string())
}

/// The variable with the folders of dynamic libraries, as `cargo run` sets it. Without it a
/// program that links a dylib of its workspace, or std dynamically, does not start.
fn library_path(program: &Path, linked: &[PathBuf], sysroot: Option<&Path>) -> (String, String) {
    let name = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else if cfg!(windows) {
        "PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    let dir = program.parent().unwrap_or(program);
    // Tests and examples lie one folder below the profile's.
    let profile = if dir.ends_with("deps") || dir.ends_with("examples") { dir.parent().unwrap_or(dir) } else { dir };
    let target = profile.parent().unwrap_or(profile);
    let mut paths: Vec<PathBuf> = linked.iter().filter(|p| p.starts_with(target)).cloned().collect();
    paths.extend([profile.join("deps"), profile.to_path_buf()]);
    paths.extend(sysroot.map(|s| if cfg!(windows) { s.join("bin") } else { s.join("lib") }));
    match std::env::var_os(name) {
        Some(own) => paths.extend(std::env::split_paths(&own)),
        // Setting the variable replaces dyld's own list.
        None if cfg!(target_os = "macos") => {
            paths.extend(crate::os::home_dir().map(|h| h.join("lib")));
            paths.extend(["/usr/local/lib".into(), "/usr/lib".into()]);
        }
        None => {}
    }
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| seen.insert(p.clone()));
    (name.to_string(), std::env::join_paths(paths).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn runnable(cargo: &str, exe: &str) -> Runnable {
        let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        Runnable { label: "x y".into(), cargo_args: words(cargo), executable_args: words(exe), cwd: "/w/app".into(), workspace_root: "/w".into(), ..Default::default() }
    }

    #[test]
    fn cargo_commands_only_build() {
        let (args, target) = build_args(&runnable("run --package app --bin server --features x", "")).unwrap();
        assert_eq!(args.join(" "), "build --package app --bin server --features x --message-format=json-diagnostic-rendered-ansi");
        assert_eq!(target, Target { kind: Some("bin"), name: Some("server".into()), test: false });
        let (args, target) = build_args(&runnable("test --package app --lib", "tests::adds --exact")).unwrap();
        assert_eq!(args.join(" "), "test --package app --lib --no-run --message-format=json-diagnostic-rendered-ansi");
        assert_eq!(target, Target { kind: Some("lib"), name: None, test: true });
        assert!(build_args(&runnable("check", "")).is_err() && build_args(&runnable("", "")).is_err());
    }

    #[test]
    fn a_debugged_test_runs_on_one_thread() {
        let r = runnable("test --package app --lib", "tests::adds --exact");
        assert_eq!(program_args(&r, Mode::Debug).join(" "), "tests::adds --exact --nocapture --test-threads=1");
        assert_eq!(program_args(&r, Mode::Run).join(" "), "tests::adds --exact --nocapture");
        let own = runnable("test", "--test-threads 4 --nocapture");
        assert_eq!(program_args(&own, Mode::Debug), own.executable_args);
        assert!(program_args(&runnable("run", ""), Mode::Debug).is_empty());
    }

    #[test]
    fn the_program_is_the_matching_artifact() {
        let artifact = |kind: &str, name: &str, test: bool, exe: Option<&str>| {
            json!({"reason": "compiler-artifact", "manifest_path": "/w/app/Cargo.toml", "target": {"kind": [kind], "name": name}, "profile": {"test": test}, "executable": exe}).to_string()
        };
        let build = [
            artifact("custom-build", "build-script-build", false, Some("/w/target/debug/build/app-1/build-script-build")),
            json!({"reason": "build-script-executed", "linked_paths": ["native=/w/target/debug/build/app-1/out", "/usr/lib"]}).to_string(),
            artifact("lib", "app", false, None),
            artifact("lib", "app", true, Some("/w/target/debug/deps/app-2")),
            artifact("bin", "app", true, Some("/w/target/debug/deps/app-3")),
            artifact("bin", "app", false, Some("/w/target/debug/app")),
            artifact("bin", "other", false, Some("/w/target/debug/other")),
            json!({"reason": "compiler-message", "message": {"rendered": "warning: unused\n"}}).to_string(),
            "plain text".to_string(),
        ];
        let program = |cargo: &str| {
            let mut m = Messages::new(build_args(&runnable(cargo, "")).unwrap().1);
            let printed = std::cell::RefCell::new(String::new());
            for line in &build {
                m.line(line, &|t| printed.borrow_mut().push_str(t));
            }
            assert_eq!(printed.into_inner(), "warning: unused\nplain text\n");
            assert_eq!(m.linked, [PathBuf::from("/w/target/debug/build/app-1/out"), PathBuf::from("/usr/lib")]);
            m.program.map(|p| p.display().to_string())
        };
        assert_eq!(program("run --bin app").as_deref(), Some("/w/target/debug/app"));
        assert_eq!(program("test --bin app").as_deref(), Some("/w/target/debug/deps/app-3"));
        assert_eq!(program("test --lib").as_deref(), Some("/w/target/debug/deps/app-2"));
        assert_eq!(program("run --bin nope"), None);
    }

    #[test]
    fn the_sources_tell_which_types_clash() {
        let dir = std::env::temp_dir().join(format!("harwex-clash-{}", std::process::id()));
        for (path, text) in [
            ("Cargo.toml", "[package]\nname = \"my-app\"\n[[bin]]\nname = \"tool\"\n"),
            ("src/main.rs", "struct Call; enum Expr { Call(Call) }"),
            ("examples/show.rs", ""),
            ("target/debug/build/out.rs", "struct Nil; enum X { Nil(Nil) }"),
        ] {
            std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.join(path), text).unwrap();
        }
        let found = type_clashes(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found.types, ["my_app::Call", "show::Call", "tool::Call"]);
        assert_eq!(found.wrappers, ["Expr::Call"]);
    }

    #[test]
    fn library_folders_like_cargo() {
        let linked = [PathBuf::from("/w/target/debug/build/app-1/out"), PathBuf::from("/opt/lib")];
        let (_, value) = library_path(Path::new("/w/target/debug/deps/app-2"), &linked, Some(Path::new("/sys")));
        let paths: Vec<PathBuf> = std::env::split_paths(&value).take(4).collect();
        let want = ["/w/target/debug/build/app-1/out", "/w/target/debug/deps", "/w/target/debug", if cfg!(windows) { "/sys/bin" } else { "/sys/lib" }];
        assert_eq!(paths, want.map(PathBuf::from), "a folder outside the target directory is left out");
    }
}
