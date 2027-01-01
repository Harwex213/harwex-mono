//! What can run in the open files: `main`s and tests, from the language server. The gutter
//! shows a run icon for each, and its menu starts it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::lang::config::DebugConfig;
use crate::lang::{is_library_path, Runnable};
use crate::state::AppState;

/// rust-analyzer can answer with nothing in the first moments after it has loaded the project.
const EMPTY_RETRIES: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(3)];

#[derive(Default)]
struct FileRunnables {
    list: Vec<Runnable>,
    /// The document version the lines of `list` belong to.
    version: u64,
    /// The version of the last question, `None` before the first one.
    asked: Option<u64>,
    in_flight: bool,
    /// Empty answers so far, and when to ask again.
    empty: usize,
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub struct Runnables {
    files: HashMap<PathBuf, FileRunnables>,
}

impl Runnables {
    pub fn in_file(&self, path: &Path) -> &[Runnable] {
        self.files.get(path).map_or(&[], |f| &f.list)
    }

    /// The lines with a run icon, sorted, each once.
    pub fn lines(&self, path: &Path) -> Vec<usize> {
        let mut lines: Vec<usize> = self.in_file(path).iter().map(|r| r.line).collect();
        lines.dedup();
        lines
    }

    pub fn at_line(&self, path: &Path, line: usize) -> Option<&Runnable> {
        self.in_file(path).iter().find(|r| r.line == line)
    }

    /// The innermost one around a line: a test wins over its module.
    pub fn around(&self, path: &Path, line: usize) -> Option<&Runnable> {
        self.in_file(path).iter().filter(|r| (r.line..=r.end_line).contains(&line)).max_by_key(|r| r.line)
    }
}

/// Asks the server about the active file, once per synced version. It waits for the server to
/// finish loading, so an open project never counts as busy because of this.
pub fn tick(s: &mut AppState) {
    let open: Vec<(PathBuf, u64, Option<u64>)> = s.ws.tabs.editors().map(|e| (e.path.clone(), e.doc.version(), e.lsp_version)).collect();
    s.ws.debug.runnables.files.retain(|p, _| open.iter().any(|(o, ..)| o == p));
    for e in s.ws.tabs.editors() {
        if let Some(f) = s.ws.debug.runnables.files.get_mut(&e.path) {
            if f.version != e.doc.version() {
                e.doc.shift_lines(f.version, &mut f.list, |r| &mut r.line);
                f.version = e.doc.version();
            }
        }
    }
    let Some(e) = s.ws.tabs.active_editor() else { return };
    let (Some(lang), Some(synced)) = (e.lang, e.lsp_version) else { return };
    let (path, version) = (e.path.clone(), e.doc.version());
    if synced != version || lang != crate::lang::LangId::Rust || is_library_path(&path) {
        return;
    }
    if !s.ws.langs.ready(lang, &path) {
        // A reload of the project can change the answer without an edit.
        if let Some(f) = s.ws.debug.runnables.files.get_mut(&path) {
            f.asked = None;
        }
        return;
    }
    let file = s.ws.debug.runnables.files.entry(path.clone()).or_insert_with(|| FileRunnables { version, ..Default::default() });
    let now = Instant::now();
    let retry = file.retry_at.is_some_and(|at| at <= now);
    if let Some(at) = file.retry_at.filter(|at| *at > now) {
        s.ctx.request_repaint_after(at - now);
    }
    if file.in_flight || (file.asked == Some(version) && !retry) {
        return;
    }
    (file.asked, file.in_flight, file.retry_at) = (Some(version), true, None);
    let jobs = s.jobs.clone();
    s.ws.langs.bridge(lang).run(move |server| {
        let answer = server.runnables(&path);
        jobs.post(move |s| answered(s, &path, version, answer));
    });
}

fn answered(s: &mut AppState, path: &Path, version: u64, answer: Result<Vec<Runnable>, String>) {
    let doc = s.ws.tabs.editors().find(|e| e.path == path).map(|e| &e.doc);
    let (Some(file), Some(doc)) = (s.ws.debug.runnables.files.get_mut(path), doc) else { return };
    file.in_flight = false;
    // A failed request keeps the icons; the next edit asks again.
    let Ok(mut list) = answer else { return };
    if list.is_empty() && file.empty < EMPTY_RETRIES.len() {
        file.retry_at = Some(Instant::now() + EMPTY_RETRIES[file.empty]);
        file.empty += 1;
        return;
    }
    file.empty = 0;
    doc.shift_lines(version, &mut list, |r| &mut r.line);
    (file.list, file.version) = (list, doc.version());
}

/// "app" of "run app", "tests::adds" of "test tests::adds".
pub fn name(r: &Runnable) -> &str {
    r.label.split_once(' ').map_or(r.label.as_str(), |(_, name)| name)
}

/// A configuration of `ide.toml` as if the server had found it.
pub fn from_config(c: &DebugConfig, root: &Path) -> Runnable {
    let mut cargo_args = vec!["run".to_string()];
    if let Some(package) = &c.package {
        cargo_args.extend(["--package".into(), package.clone()]);
    }
    cargo_args.extend(["--bin".into(), c.bin.clone()]);
    if !c.features.is_empty() {
        cargo_args.extend(["--features".into(), c.features.join(",")]);
    }
    Runnable {
        label: format!("run {}", c.name),
        line: 0,
        end_line: 0,
        cargo_args,
        executable_args: c.args.clone(),
        cwd: root.to_path_buf(),
        workspace_root: root.to_path_buf(),
        env: c.env.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runnable(label: &str, line: usize, end_line: usize) -> Runnable {
        Runnable { label: label.into(), line, end_line, ..Default::default() }
    }

    #[test]
    fn the_innermost_runnable_wins() {
        let p = Path::new("/p/a.rs");
        let list = vec![runnable("run app", 0, 3), runnable("test-mod tests", 5, 20), runnable("test tests::adds", 7, 9)];
        let mut r = Runnables::default();
        r.files.insert(p.into(), FileRunnables { list, ..Default::default() });
        assert_eq!(r.around(p, 8).map(name), Some("tests::adds"));
        assert_eq!(r.around(p, 12).map(name), Some("tests"));
        assert_eq!(r.around(p, 4), None);
        assert_eq!(r.lines(p), [0, 5, 7]);
        assert_eq!(r.at_line(p, 0).map(name), Some("app"));
    }

    #[test]
    fn a_configuration_becomes_a_cargo_command() {
        let c = DebugConfig { name: "on 8080".into(), package: Some("app".into()), bin: "server".into(), args: vec!["-v".into()], features: vec!["a".into(), "b".into()], ..Default::default() };
        let r = from_config(&c, Path::new("/p"));
        assert_eq!((name(&r), r.cargo_args.join(" ")), ("on 8080", "run --package app --bin server --features a,b".to_string()));
        assert_eq!((r.executable_args, r.workspace_root), (vec!["-v".to_string()], PathBuf::from("/p")));
    }
}
