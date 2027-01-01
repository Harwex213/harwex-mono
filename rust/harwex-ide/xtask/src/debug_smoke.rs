//! `cargo xtask debug-smoke`: the debugger against the real `lldb-dap`, once per installed
//! release toolchain.
//!
//! The suites use a fake adapter, because Xcode's version cannot be pinned. The formatters that
//! turn LLDB's output into Rust values come with each toolchain and differ between them, so the
//! same test binary runs once per toolchain. Run it after an update of Xcode or Rust.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn run(root: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("debug-smoke needs macOS and Xcode's lldb-dap".into());
    }
    let list = output(Command::new("rustup").args(["toolchain", "list"]))?;
    let toolchains = release_toolchains(&list);
    if toolchains.is_empty() {
        return Err(format!("rustup lists no release toolchain:\n{list}"));
    }
    // Built once with the default toolchain; RUSTUP_TOOLCHAIN below reaches only the debugged programs.
    let messages = output(Command::new("cargo").args(["test", "-p", "harwex-ide", "--test", "app", "--no-run", "--message-format=json"]).current_dir(root).stderr(Stdio::inherit()))?;
    let bin = test_binary(&messages).ok_or("cargo named no test binary `app`")?;
    let mut failed = Vec::new();
    for toolchain in &toolchains {
        println!("== {toolchain}");
        // One at a time: each debugger of the IDE itself takes about 2 GB.
        let status = Command::new(&bin)
            .args(["debug_real::", "--include-ignored", "--nocapture", "--test-threads=1"])
            .current_dir(root.join("app"))
            .env("HARWEX_TEST_LLDB", "1")
            .env("RUSTUP_TOOLCHAIN", toolchain)
            .status()
            .map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
        if !status.success() {
            failed.push(toolchain.as_str());
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(format!("the debugger failed with: {}", failed.join(", "))) }
}

fn output(command: &mut Command) -> Result<String, String> {
    let out = command.output().map_err(|e| format!("cannot start {command:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{command:?}: {}\n{}", out.status, String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Names without rustup's "(active, default)". Nightly formatters change daily and are left out.
fn release_toolchains(list: &str) -> Vec<String> {
    let names = list.lines().filter_map(|l| l.split_whitespace().next());
    names.filter(|n| n.starts_with("stable") || n.starts_with(|c: char| c.is_ascii_digit())).map(str::to_string).collect()
}

/// The executable of the test target `app` in cargo's JSON messages. xtask has no JSON parser;
/// cargo writes one message per line and without spaces.
fn test_binary(messages: &str) -> Option<PathBuf> {
    let line = messages.lines().find(|l| l.contains(r#""kind":["test"]"#) && l.contains(r#""name":"app""#) && l.contains(r#""executable":""#))?;
    let rest = line.split(r#""executable":""#).nth(1)?;
    Some(PathBuf::from(rest.split('"').next()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolchains_without_marks_and_nightlies() {
        let list = "stable-aarch64-apple-darwin (active, default)\nnightly-aarch64-apple-darwin\n1.100.1-aarch64-apple-darwin\n";
        assert_eq!(release_toolchains(list), ["stable-aarch64-apple-darwin", "1.100.1-aarch64-apple-darwin"]);
        assert!(release_toolchains("no installed toolchains\n").is_empty());
    }

    #[test]
    fn the_binary_of_the_app_tests() {
        let messages = concat!(
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"app"},"executable":"/t/wrong"}"#, "\n",
            r#"{"reason":"compiler-artifact","target":{"kind":["test"],"name":"app"},"executable":"/t/deps/app-1"}"#, "\n",
        );
        assert_eq!(test_binary(messages), Some(PathBuf::from("/t/deps/app-1")));
        assert_eq!(test_binary("{}"), None);
    }
}
