//! The breakpoints of a project: a list per file that follows the edits, survives a restart
//! and, during a session, knows what the adapter made of each one.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ide_dap::{BreakpointStatus, InitialBreakpoints, SourceBreakpoint};
use ide_editor::{BreakpointKind, BreakpointLook};
use serde_json::{json, Value};

use super::built::Built;
use crate::state::AppState;
use crate::tabs::Tabs;

/// A JSON object in app storage: root -> file -> breakpoints. It is a key of its own, so the
/// state of an older version loads, and an older version ignores it.
pub const STORAGE_KEY: &str = "breakpoints";

/// The entry of a root's object that holds the settings, next to the files. No path is empty.
const SETTINGS: &str = "";
/// Rust calls this function for every panic, after it has printed the message.
pub const PANIC_FUNCTION: &str = "rust_panic";
const NOT_BUILT: &str = "The running program does not have this line. Start it again to stop here.";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Breakpoint {
    /// 0-based.
    pub line: usize,
    pub enabled: bool,
    /// Stops only when it holds.
    pub condition: Option<String>,
    /// Stops at the n-th hit.
    pub hit_condition: Option<String>,
    /// Prints instead of stopping.
    pub log_message: Option<String>,
    /// Goes away after its first stop.
    pub once: bool,
    /// What the adapter said in this session; `None` without one.
    pub verified: Option<bool>,
    /// Why the adapter refused it.
    pub message: Option<String>,
    adapter_id: Option<i64>,
    /// Finds it again after its line has changed. Not saved.
    pub key: u64,
}

impl Breakpoint {
    pub fn at(line: usize) -> Breakpoint {
        static KEYS: AtomicU64 = AtomicU64::new(1);
        Breakpoint { line, enabled: true, key: KEYS.fetch_add(1, Ordering::Relaxed), ..Default::default() }
    }

    pub fn look(&self) -> BreakpointLook {
        let kind = match (&self.log_message, self.condition.is_some() || self.hit_condition.is_some()) {
            (Some(_), _) => BreakpointKind::Log,
            (None, true) => BreakpointKind::Conditional,
            (None, false) => BreakpointKind::Plain,
        };
        BreakpointLook { enabled: self.enabled, verified: self.verified, kind }
    }

    /// `line` is the one in the built text.
    fn for_adapter(&self, line: usize) -> SourceBreakpoint {
        SourceBreakpoint { line, condition: self.condition.clone(), hit_condition: self.hit_condition.clone(), log_message: self.log_message.clone() }
    }

    /// `to_now` turns a built line into the one the editor shows.
    fn apply(&mut self, status: &BreakpointStatus, sent: Option<usize>, to_now: &dyn Fn(usize) -> usize) {
        self.verified = Some(status.verified);
        self.message = status.message.clone();
        self.adapter_id = status.id.or(self.adapter_id);
        // A line without code: LLDB takes the next one that has some.
        if let Some(line) = status.line.filter(|l| status.verified && Some(*l) != sent) {
            self.line = to_now(line);
        }
    }

    fn to_json(&self) -> Value {
        let mut v = json!({"line": self.line, "enabled": self.enabled});
        for (key, text) in [("condition", &self.condition), ("hit", &self.hit_condition), ("log", &self.log_message)] {
            if let Some(text) = text {
                v[key] = json!(text);
            }
        }
        if self.once {
            v["once"] = json!(true);
        }
        v
    }

    fn from_json(v: &Value) -> Option<Breakpoint> {
        let text = |key: &str| v[key].as_str().map(str::to_string);
        Some(Breakpoint {
            enabled: v["enabled"].as_bool().unwrap_or(true),
            condition: text("condition"),
            hit_condition: text("hit"),
            log_message: text("log"),
            once: v["once"].as_bool().unwrap_or(false),
            ..Breakpoint::at(v["line"].as_u64()? as usize)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct FileBreakpoints {
    /// Sorted, one per line.
    list: Vec<Breakpoint>,
    /// The document version the lines belong to. `None` while no tab shows the file: then the
    /// lines stay as they are, whatever happens to the file on disk.
    version: Option<u64>,
    /// Changes with every edit of the list, so the answer to an older request is not applied.
    revision: u64,
}

impl FileBreakpoints {
    fn tidy(&mut self) {
        self.list.sort_by_key(|b| b.line);
        self.list.dedup_by_key(|b| b.line);
    }
}

#[derive(Clone, Debug)]
pub struct Breakpoints {
    /// By canonical path.
    files: BTreeMap<PathBuf, FileBreakpoints>,
    /// Mute Breakpoints: the adapter gets none of them.
    pub muted: bool,
    /// Break on panic.
    pub on_panic: bool,
    /// Run to Cursor: a built line that stops once, even with muted breakpoints.
    pub temporary: Option<(PathBuf, usize)>,
}

impl Default for Breakpoints {
    fn default() -> Breakpoints {
        Breakpoints { files: BTreeMap::new(), muted: false, on_panic: true, temporary: None }
    }
}

/// The breakpoints of a file as they went to the adapter, to match its answer.
#[derive(Clone, Debug)]
pub struct Sent {
    pub path: PathBuf,
    /// The lines are those of the built text.
    pub list: Vec<SourceBreakpoint>,
    /// `Breakpoint::key` of each one in `list`. 0 is the line of Run to Cursor.
    keys: Vec<u64>,
    /// Breakpoints on lines that the program does not have.
    not_built: Vec<u64>,
    revision: u64,
}

impl Sent {
    /// The place of Run to Cursor in `list`.
    pub fn temporary(&self) -> Option<usize> {
        self.keys.iter().position(|k| *k == 0)
    }
}

impl Breakpoints {
    pub fn in_file(&self, path: &Path) -> &[Breakpoint] {
        self.files.get(path).map_or(&[], |f| &f.list)
    }

    /// Every breakpoint, by file and line.
    pub fn all(&self) -> impl Iterator<Item = (&Path, &Breakpoint)> {
        self.files.iter().flat_map(|(p, f)| f.list.iter().map(move |b| (p.as_path(), b)))
    }

    /// Changes the list of one file. Every change goes through here.
    pub fn edit(&mut self, path: &Path, change: impl FnOnce(&mut Vec<Breakpoint>)) {
        let file = self.files.entry(path.to_path_buf()).or_default();
        change(&mut file.list);
        file.tidy();
        file.revision += 1;
    }

    /// Adds a breakpoint, or removes the one on that line.
    pub fn toggle(&mut self, path: &Path, line: usize) {
        self.edit(path, |list| match list.iter().position(|b| b.line == line) {
            Some(i) => drop(list.remove(i)),
            None => list.push(Breakpoint::at(line)),
        });
    }

    /// Turns the breakpoint of a line off or on again. False when the line has none.
    pub fn toggle_enabled(&mut self, path: &Path, line: usize) -> bool {
        let Some(i) = self.in_file(path).iter().position(|b| b.line == line) else { return false };
        self.edit(path, |list| list[i].enabled = !list[i].enabled);
        true
    }

    /// What the editor draws.
    pub fn looks(&self, path: &Path) -> Vec<(usize, BreakpointLook)> {
        self.in_file(path).iter().map(|b| (b.line, b.look())).collect()
    }

    /// Moves the lines along with the edits of the open documents. Runs every frame. Returns the
    /// files that lost a breakpoint with its line.
    pub fn follow(&mut self, tabs: &Tabs) -> Vec<PathBuf> {
        let mut lost = Vec::new();
        for (path, file) in &mut self.files {
            let doc = tabs.editors().find(|e| e.path == *path).map(|e| &e.doc);
            if let (Some(doc), Some(version)) = (doc, file.version) {
                let count = file.list.len();
                // Moved lines are the same breakpoints, so an answer on its way still fits.
                doc.shift_lines(version, &mut file.list, |b| &mut b.line);
                if file.list.len() != count {
                    file.revision += 1;
                    lost.push(path.clone());
                }
            }
            file.version = doc.map(|d| d.version());
        }
        lost
    }

    /// The list the adapter should have for a file.
    pub fn for_adapter(&self, path: &Path, built: &Built) -> Sent {
        let file = self.files.get(path);
        let mut sent = Sent { path: path.to_path_buf(), list: Vec::new(), keys: Vec::new(), not_built: Vec::new(), revision: file.map_or(0, |f| f.revision) };
        let stop_here = self.temporary.as_ref().filter(|(p, _)| p == path).map(|(_, line)| *line);
        for b in file.map_or(&[][..], |f| &f.list).iter().filter(|b| b.enabled && !self.muted) {
            match built.to_built(path, b.line) {
                // LLDB has one breakpoint per line, and a condition must not stop Run to Cursor.
                Some(line) if Some(line) == stop_here => {}
                Some(line) => {
                    sent.list.push(b.for_adapter(line));
                    sent.keys.push(b.key);
                }
                None => sent.not_built.push(b.key),
            }
        }
        if let Some(line) = stop_here {
            sent.list.push(SourceBreakpoint::at(line));
            sent.keys.push(0);
        }
        sent
    }

    /// Every file, for the start of a session.
    pub fn initial(&self, built: &Built) -> Vec<Sent> {
        self.files.keys().map(|p| self.for_adapter(p, built)).filter(|s| !s.list.is_empty()).collect()
    }

    /// The function breakpoints the adapter should have.
    pub fn functions(&self) -> Vec<String> {
        (self.on_panic && !self.muted).then(|| PANIC_FUNCTION.to_string()).into_iter().collect()
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.files.keys().cloned().collect()
    }

    /// The adapter's answer to `sent`. Dropped when the user has changed the file's list since:
    /// that change was sent too, and its own answer follows.
    pub fn answered(&mut self, sent: &Sent, answer: &[BreakpointStatus], built: &Built) {
        let Some(file) = self.files.get_mut(&sent.path).filter(|f| f.revision == sent.revision) else { return };
        let to_now = |line| built.to_now(&sent.path, line);
        for b in &mut file.list {
            (b.verified, b.message, b.adapter_id) = (None, None, None);
            if let Some(i) = sent.keys.iter().position(|k| *k == b.key) {
                if let Some(status) = answer.get(i) {
                    b.apply(status, sent.list.get(i).map(|s| s.line), &to_now);
                }
            } else if sent.not_built.contains(&b.key) {
                (b.verified, b.message) = (Some(false), Some(NOT_BUILT.into()));
            }
        }
        file.tidy();
    }

    /// A late change of one breakpoint, e.g. when a library with its code was loaded.
    pub fn changed(&mut self, status: &BreakpointStatus, built: &Built) {
        for (path, file) in &mut self.files {
            if let Some(b) = file.list.iter_mut().find(|b| b.adapter_id.is_some() && b.adapter_id == status.id) {
                let sent = built.to_built(path, b.line);
                b.apply(status, sent, &|line| built.to_now(path, line));
                file.tidy();
                return;
            }
        }
    }

    /// The program stopped at these breakpoints of the adapter. Removes the ones that stop once,
    /// and returns their files.
    pub fn hit(&mut self, ids: &[i64]) -> Vec<PathBuf> {
        let gone = |b: &Breakpoint| b.once && b.adapter_id.is_some_and(|id| ids.contains(&id));
        let paths: Vec<PathBuf> = self.files.iter().filter(|(_, f)| f.list.iter().any(gone)).map(|(p, _)| p.clone()).collect();
        for path in &paths {
            self.edit(path, |list| list.retain(|b| !gone(b)));
        }
        paths
    }

    /// The breakpoint with this key, and its file.
    pub fn by_key(&self, key: u64) -> Option<(&Path, &Breakpoint)> {
        self.all().find(|(_, b)| b.key == key)
    }

    /// The session has ended: what its adapter said no longer counts.
    pub fn forget_session(&mut self) {
        self.temporary = None;
        for b in self.files.values_mut().flat_map(|f| &mut f.list) {
            (b.verified, b.message, b.adapter_id) = (None, None, None);
        }
    }

    fn to_json(&self, watches: &[String]) -> Option<Value> {
        let mut files: serde_json::Map<String, Value> =
            self.files.iter().filter(|(_, f)| !f.list.is_empty()).map(|(p, f)| (p.display().to_string(), f.list.iter().map(Breakpoint::to_json).collect())).collect();
        if !watches.is_empty() || !self.on_panic {
            files.insert(SETTINGS.into(), json!({"watches": watches, "on_panic": self.on_panic}));
        }
        (!files.is_empty()).then_some(Value::Object(files))
    }

    /// The breakpoints and the watches.
    fn from_json(v: &Value) -> (Breakpoints, Vec<String>) {
        let mut out = Breakpoints { on_panic: v[SETTINGS]["on_panic"].as_bool().unwrap_or(true), ..Default::default() };
        for (path, list) in v.as_object().into_iter().flatten() {
            let list: Vec<Breakpoint> = list.as_array().into_iter().flatten().filter_map(Breakpoint::from_json).collect();
            if !list.is_empty() {
                out.edit(Path::new(path), |l| *l = list);
            }
        }
        let watches = v[SETTINGS]["watches"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect();
        (out, watches)
    }
}

/// The files and statuses of a launch in the shape the adapter client wants.
pub fn initial_for(sent: &[Sent], functions: Vec<String>) -> InitialBreakpoints {
    InitialBreakpoints { files: sent.iter().map(|s| (s.path.clone(), s.list.clone())).collect(), functions }
}

/// Saved breakpoints and watches per canonical root, open projects and closed ones.
pub type Saved = HashMap<PathBuf, Value>;

pub fn load_storage(state: &mut AppState, storage: &dyn eframe::Storage) {
    let text = storage.get_string(STORAGE_KEY).unwrap_or_default();
    let Ok(Value::Object(roots)) = serde_json::from_str(&text) else { return };
    state.saved_breakpoints = roots.into_iter().map(|(root, files)| (PathBuf::from(root), files)).collect();
}

pub fn save_storage(state: &mut AppState, storage: &mut dyn eframe::Storage) {
    let open: Vec<(PathBuf, Option<Value>)> = state.all_ws().filter_map(|w| Some((w.project.as_ref()?.root.clone(), w.debug.breakpoints.to_json(&w.debug.watches)))).collect();
    for (root, files) in open {
        remember(&mut state.saved_breakpoints, root, files);
    }
    let roots: serde_json::Map<String, Value> = state.saved_breakpoints.iter().map(|(r, f)| (r.display().to_string(), f.clone())).collect();
    storage.set_string(STORAGE_KEY, Value::Object(roots).to_string());
}

fn remember(saved: &mut Saved, root: PathBuf, files: Option<Value>) {
    match files {
        Some(files) => drop(saved.insert(root, files)),
        None => drop(saved.remove(&root)),
    }
}

/// A project closes: its breakpoints wait for the next time it opens.
pub fn remember_closed(saved: &mut Saved, ws: &crate::workspace::Workspace) {
    if let Some(p) = &ws.project {
        remember(saved, p.root.clone(), ws.debug.breakpoints.to_json(&ws.debug.watches));
    }
}

pub fn restore(saved: &Saved, root: &Path) -> (Breakpoints, Vec<String>) {
    saved.get(root).map(Breakpoints::from_json).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(b: &Breakpoints, path: &Path) -> Vec<usize> {
        b.in_file(path).iter().map(|b| b.line).collect()
    }

    fn status(id: i64, verified: bool, line: usize) -> BreakpointStatus {
        BreakpointStatus { id: Some(id), verified, line: Some(line), message: None }
    }

    #[test]
    fn toggling_keeps_the_list_sorted() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        for line in [9, 2, 5, 2] {
            b.toggle(p, line);
        }
        assert_eq!(lines(&b, p), [5, 9]);
        assert!(b.toggle_enabled(p, 5) && !b.toggle_enabled(p, 6));
        assert!(!b.looks(p)[0].1.enabled);
        assert_eq!(b.for_adapter(p, &Built::default()).list, [SourceBreakpoint::at(9)], "a disabled one is not sent");
        b.muted = true;
        assert!(b.for_adapter(p, &Built::default()).list.is_empty() && b.initial(&Built::default()).is_empty());
    }

    #[test]
    fn json_round_trip_and_bad_input() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        b.toggle(p, 3);
        b.edit(p, |l| l.push(Breakpoint { line: 7, condition: Some("i == 3".into()), log_message: Some("x".into()), once: true, ..Default::default() }));
        b.edit(Path::new("/p/empty.rs"), |_| {});
        let json = b.to_json(&["a.b".into()]).expect("not empty");
        assert!(json.get("/p/empty.rs").is_none());
        let (back, watches) = Breakpoints::from_json(&json);
        // The keys are of this run only.
        let plain = |b: &Breakpoints| b.in_file(p).iter().map(|b| Breakpoint { key: 0, ..b.clone() }).collect::<Vec<_>>();
        assert_eq!((plain(&back), watches, back.on_panic), (plain(&b), vec!["a.b".to_string()], true));
        assert!(Breakpoints::default().to_json(&[]).is_none());
        assert_eq!(Breakpoints::from_json(&json!({"/p/a.rs": [{"line": "x"}, 5], "/p/b.rs": null})).0.all().count(), 0);
    }

    #[test]
    fn answers_of_the_adapter() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        for line in [1, 4, 8] {
            b.toggle(p, line);
        }
        b.toggle_enabled(p, 4);
        let sent = b.for_adapter(p, &Built::default());
        b.answered(&sent, &[status(1, true, 2), status(2, false, 8)], &Built::default());
        assert_eq!(b.in_file(p).iter().map(|b| (b.line, b.verified)).collect::<Vec<_>>(), [(2, Some(true)), (4, None), (8, Some(false))], "the real line, and the disabled one has no answer");
        b.changed(&status(2, true, 8), &Built::default());
        assert_eq!(b.in_file(p)[2].verified, Some(true));
        // A change after the request: the old answer no longer fits.
        let sent = b.for_adapter(p, &Built::default());
        b.toggle(p, 20);
        b.answered(&sent, &[status(5, false, 2), status(6, false, 8)], &Built::default());
        assert_eq!(b.in_file(p)[0].verified, Some(true));
        b.forget_session();
        assert!(b.all().all(|(_, b)| b.verified.is_none() && b.adapter_id.is_none()));
    }

    #[test]
    fn a_hit_removes_the_ones_that_stop_once() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        b.edit(p, |l| l.extend([Breakpoint { once: true, ..Breakpoint::at(1) }, Breakpoint::at(4)]));
        let sent = b.for_adapter(p, &Built::default());
        b.answered(&sent, &[status(1, true, 1), status(2, true, 4)], &Built::default());
        assert!(b.hit(&[2]).is_empty());
        assert_eq!(b.hit(&[1, 2]), [p]);
        assert_eq!(lines(&b, p), [4]);
    }

    #[test]
    fn run_to_cursor_wins_over_a_condition_and_over_mute() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        b.edit(p, |l| l.extend([Breakpoint { condition: Some("x".into()), ..Breakpoint::at(1) }, Breakpoint::at(4)]));
        b.temporary = Some((p.into(), 1));
        let sent = b.for_adapter(p, &Built::default());
        assert_eq!((sent.list.clone(), sent.temporary()), (vec![SourceBreakpoint::at(4), SourceBreakpoint::at(1)], Some(1)));
        b.muted = true;
        assert_eq!(b.for_adapter(p, &Built::default()).list, [SourceBreakpoint::at(1)]);
        assert!(b.functions().is_empty());
        b.forget_session();
        assert!(b.for_adapter(p, &Built::default()).list.is_empty());
    }

    #[test]
    fn two_breakpoints_that_land_on_one_line_become_one() {
        let (mut b, p) = (Breakpoints::default(), Path::new("/p/a.rs"));
        b.toggle(p, 1);
        b.toggle(p, 2);
        let sent = b.for_adapter(p, &Built::default());
        b.answered(&sent, &[status(1, true, 2), status(1, true, 2)], &Built::default());
        assert_eq!(lines(&b, p), [2]);
    }
}
