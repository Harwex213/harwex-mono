//! Background file index and Search Everywhere (Shift Shift, Cmd+Shift+O).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use egui::{text::LayoutJob, FontId, Key, Modal, RichText, ScrollArea, TextEdit, TextFormat};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::state::AppState;
use crate::theme;

/// Every non-ignored file of the project, as `/`-separated paths relative to the root.
///
/// The open project walks the whole tree once (`rebuild_index`). After that a watcher batch only
/// adds and removes its own paths (`update_index`, task 128): with agents churning files in many
/// worktrees, a full walk per batch kept the disk busy all the time and starved Find in Files.
#[derive(Default)]
pub struct FileIndex {
    pub files: Arc<Vec<String>>,
    /// A full walk is running or waits for its turn (`FULL_WALKS`). Find in Files walks the
    /// disk meanwhile.
    pub building: bool,
    /// An incremental update is running. Find in Files reads the list it has.
    updating: bool,
    /// A full walk was asked for while one or an update was running.
    rebuild_queued: bool,
    /// Changed paths that the next incremental update applies.
    pending: HashSet<PathBuf>,
    pub build_ms: Option<f64>,
    /// Full walks and incremental updates finished, for tests.
    pub full_builds: u64,
    pub updates: u64,
    /// Workers hold a `Weak` of it: a closed workspace or another project stops their walk.
    alive: Arc<()>,
    /// The list the running update makes, for readers that must not miss its changes.
    next: Option<Arc<Ready>>,
}

impl FileIndex {
    /// A walk or an update is running; the list may still change.
    pub fn busy(&self) -> bool {
        self.building || self.updating
    }

    /// Changes of a background project wait for its activation (`catch_up`).
    pub fn dirty(&self) -> bool {
        self.rebuild_queued || !self.pending.is_empty()
    }

    /// The list for a reader on a worker. While an update runs, `IndexFiles::get` waits for it,
    /// so a search started right after an activation sees the files created meanwhile.
    pub fn snapshot(&self) -> IndexFiles {
        IndexFiles { base: self.files.clone(), next: if self.updating { self.next.clone() } else { None } }
    }
}

/// The result slot of one incremental update. The worker fills it before its result reaches
/// the UI thread, so a waiting reader never depends on a frame.
#[derive(Default)]
pub struct Ready {
    list: Mutex<Option<Arc<Vec<String>>>>,
    filled: Condvar,
}

impl Ready {
    fn fill(&self, list: Arc<Vec<String>>) {
        let mut slot = crate::lang::lock(&self.list);
        if slot.is_none() {
            *slot = Some(list);
        }
        self.filled.notify_all();
    }
}

/// Fills the slot with the old list when the update ends without one (a panic, a closed project).
struct FillOnDrop(Arc<Ready>, Arc<Vec<String>>);

impl Drop for FillOnDrop {
    fn drop(&mut self) {
        self.0.fill(self.1.clone());
    }
}

/// The file index as a reader on a worker gets it (`FileIndex::snapshot`).
#[derive(Clone)]
pub struct IndexFiles {
    base: Arc<Vec<String>>,
    next: Option<Arc<Ready>>,
}

impl std::fmt::Debug for IndexFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IndexFiles({} files, update pending: {})", self.base.len(), self.next.is_some())
    }
}

impl From<Arc<Vec<String>>> for IndexFiles {
    fn from(base: Arc<Vec<String>>) -> IndexFiles {
        IndexFiles { base, next: None }
    }
}

impl IndexFiles {
    /// The list, after the update that ran when the snapshot was taken. Blocking.
    pub fn get(&self) -> Arc<Vec<String>> {
        let Some(next) = &self.next else { return self.base.clone() };
        let mut slot = crate::lang::lock(&next.list);
        loop {
            if let Some(list) = slot.as_ref() {
                return list.clone();
            }
            slot = next.filled.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Whether the list the snapshot started from is empty.
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.next.is_none()
    }
}

/// More changed paths than this in one update: walk the whole tree instead.
pub const UPDATE_CAP: usize = 5000;

/// Every non-ignored file under `root`, minus the excluded folders in `skip`. `threads` walk in
/// parallel; `background` throttles their CPU and disk (`find::Priority::Background`). `None`
/// when `stop` said so before the walk ended.
pub fn build_file_list(root: &Path, skip: &[PathBuf], threads: usize, background: bool, stop: &(dyn Fn() -> bool + Sync)) -> Option<Vec<String>> {
    let out = Mutex::new(Vec::with_capacity(16 * 1024));
    let stopped = AtomicBool::new(false);
    walk_files(root, skip, threads, background, &|rel| crate::lang::lock(&out).push(rel), &|| {
        let s = stop();
        if s {
            stopped.store(true, Ordering::Relaxed);
        }
        s
    });
    if stopped.load(Ordering::Relaxed) {
        return None;
    }
    let mut v = out.into_inner().unwrap_or_default();
    v.sort_unstable();
    Some(v)
}

/// The walk behind `build_file_list` and the folders of an update: `visit` gets each file under
/// `dir`, relative to `root`. `dir` itself is never filtered; the caller checks it.
fn walk_dir_files(root: &Path, dir: &Path, skip: &[PathBuf], visit: &(dyn Fn(String) + Sync)) {
    let skip = skip.to_vec();
    let walker = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .filter_entry(move |e| e.file_name() != ".git" && !skip.iter().any(|s| e.path() == s))
        .threads(1)
        .build();
    for e in walker.flatten() {
        if e.file_type().is_some_and(|t| t.is_file()) {
            if let Ok(rel) = e.path().strip_prefix(root) {
                visit(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn walk_files(root: &Path, skip: &[PathBuf], threads: usize, background: bool, visit: &(dyn Fn(String) + Sync), stop: &(dyn Fn() -> bool + Sync)) {
    let skip = skip.to_vec();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(move |e| e.file_name() != ".git" && !skip.iter().any(|s| e.path() == s))
        .threads(threads)
        .build_parallel();
    walker.run(|| {
        Box::new(move |entry| {
            if background {
                crate::find::set_priority(crate::find::Priority::Background);
            }
            if stop() {
                return ignore::WalkState::Quit;
            }
            if let Ok(e) = entry {
                if e.file_type().is_some_and(|t| t.is_file()) {
                    if let Ok(rel) = e.path().strip_prefix(root) {
                        visit(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
            ignore::WalkState::Continue
        })
    });
}

/// The threads of one full walk: as many as a search gets (half the cores, at most 8).
fn walk_threads() -> usize {
    crate::find::search_threads()
}

/// Lets one full walk run at a time over all projects of the process. The active project's walk
/// goes first; a background project's walk that is running gives way to it (it stops and waits
/// again), because the user may be waiting for the active one.
struct WalkGate {
    state: Mutex<GateState>,
    freed: Condvar,
}

#[derive(Default)]
struct GateState {
    busy: bool,
    /// Waiting walks in arrival order, with their workspace's `visible` flag.
    waiting: Vec<(u64, Arc<AtomicBool>)>,
    next_ticket: u64,
}

static FULL_WALKS: WalkGate = WalkGate { state: Mutex::new(GateState { busy: false, waiting: Vec::new(), next_ticket: 0 }), freed: Condvar::new() };

/// Holds the gate until dropped.
struct WalkTurn;

impl Drop for WalkTurn {
    fn drop(&mut self) {
        crate::lang::lock(&FULL_WALKS.state).busy = false;
        FULL_WALKS.freed.notify_all();
    }
}

impl WalkGate {
    /// Waits for the turn of a walk of a project with this `visible` flag. `None` when `gone`
    /// says the walk is no longer wanted.
    fn enter(&self, visible: &Arc<AtomicBool>, gone: &dyn Fn() -> bool) -> Option<WalkTurn> {
        let mut st = crate::lang::lock(&self.state);
        let ticket = st.next_ticket;
        st.next_ticket += 1;
        st.waiting.push((ticket, visible.clone()));
        loop {
            if gone() {
                st.waiting.retain(|(t, _)| *t != ticket);
                drop(st);
                self.freed.notify_all();
                return None;
            }
            // The first visible waiter, else the first one.
            let next = st.waiting.iter().find(|(_, v)| v.load(Ordering::Relaxed)).or(st.waiting.first()).map(|(t, _)| *t);
            if !st.busy && next == Some(ticket) {
                st.waiting.retain(|(t, _)| *t != ticket);
                st.busy = true;
                return Some(WalkTurn);
            }
            // Visibility changes without a notify; look again now and then.
            st = self.freed.wait_timeout(st, Duration::from_millis(200)).map_or_else(|e| e.into_inner().0, |r| r.0);
        }
    }

    /// The active project waits for a walk.
    fn visible_waiting(&self) -> bool {
        crate::lang::lock(&self.state).waiting.iter().any(|(_, v)| v.load(Ordering::Relaxed))
    }
}

/// Walks the whole tree again, after the gate gives this project its turn. Called when the
/// project opens, when the excluded folders or a `.gitignore` change, and for a batch over
/// `UPDATE_CAP` paths.
pub fn rebuild_index(state: &mut AppState) {
    let Some(root) = state.ws.project.as_ref().map(|p| p.root.clone()) else { return };
    let visible_now = state.ws.visible.load(Ordering::Relaxed);
    let index = &mut state.ws.index;
    // A background project walks when it is activated (`catch_up`), not before: nothing reads
    // its index meanwhile, and 13 open worktrees of a big repo would keep the disk busy.
    if index.busy() || !visible_now {
        index.rebuild_queued = true;
        index.pending.clear();
        return;
    }
    index.building = true;
    // The walk reads the disk after these changes happened.
    index.pending.clear();
    let alive = Arc::downgrade(&index.alive);
    let generation = state.project_generation();
    let skip = state.ws.tree.excluded.clone();
    let visible = state.ws.visible.clone();
    state.jobs.spawn(
        "Indexing files",
        move || {
            let cancel = crate::jobs::current_cancel();
            let gone = || alive.strong_count() == 0 || cancel.load(Ordering::Relaxed);
            loop {
                let _turn = FULL_WALKS.enter(&visible, &gone)?;
                let started = Instant::now();
                let background = !visible.load(Ordering::Relaxed);
                // A background walk gives way to the active project's walk and waits again.
                // The gate's lock is taken once per 1024 entries, not per entry.
                let seen = std::sync::atomic::AtomicUsize::new(0);
                let stop = || gone() || (background && seen.fetch_add(1, Ordering::Relaxed) % 1024 == 1023 && FULL_WALKS.visible_waiting());
                if let Some(files) = build_file_list(&root, &skip, walk_threads(), background, &stop) {
                    return Some((files, started.elapsed()));
                }
                if gone() {
                    return None;
                }
            }
        },
        move |state, res| {
            if state.project_generation() != generation {
                return;
            }
            let index = &mut state.ws.index;
            index.building = false;
            if let Some((files, took)) = res {
                let ms = took.as_secs_f64() * 1000.0;
                if index.build_ms.is_none() {
                    state.timings.log(format!("file index built in {ms:.1} ms ({} files)", files.len()));
                }
                let index = &mut state.ws.index;
                index.build_ms = Some(ms);
                index.files = Arc::new(files);
                index.full_builds += 1;
                forget_results(state);
            } else {
                // Cancelled from the status bar: the next structure change walks again.
                index.rebuild_queued = true;
                index.pending.clear();
                return;
            }
            next_index_work(state);
        },
    );
}

/// Results computed against the old list may point at deleted files.
fn forget_results(state: &mut AppState) {
    if state.ws.search.open {
        state.ws.search.last_query = None;
    }
}

/// Starts the work that waited for a walk or an update. A background project waits for its
/// activation.
fn next_index_work(state: &mut AppState) {
    if !state.ws.visible.load(Ordering::Relaxed) {
        return;
    }
    if std::mem::take(&mut state.ws.index.rebuild_queued) {
        rebuild_index(state);
    } else if !state.ws.index.pending.is_empty() {
        start_update(state);
    }
}

/// A watcher batch created, removed or renamed something: the index adds and removes these
/// paths on a worker. A changed ignore file, the root itself or more than `UPDATE_CAP` paths
/// walk the whole tree instead.
/// A background project only collects the paths; `catch_up` applies them on activation.
pub fn update_index(state: &mut AppState, paths: &HashSet<PathBuf>) {
    let Some(root) = state.ws.project.as_ref().map(|p| p.root.clone()) else { return };
    let rules_changed = paths.iter().any(|p| *p == root || p.file_name().is_some_and(|n| n == ".gitignore" || n == ".ignore"));
    let visible = state.ws.visible.load(Ordering::Relaxed);
    let index = &mut state.ws.index;
    if index.rebuild_queued && !index.busy() {
        // A full walk is due anyway: at once in the active project (after a cancelled walk),
        // on activation in a background one.
        if visible {
            index.rebuild_queued = false;
            rebuild_index(state);
        }
        return;
    }
    if rules_changed || index.pending.len() + paths.len() > UPDATE_CAP {
        index.pending.clear();
        rebuild_index(state);
        return;
    }
    index.pending.extend(paths.iter().filter(|p| p.starts_with(&root)).cloned());
    if visible && !index.busy() && !index.pending.is_empty() {
        start_update(state);
    }
}

/// The workspace in context became active: its index catches up with the changes it skipped
/// while in the background.
pub fn catch_up(state: &mut AppState) {
    if state.ws.project.is_none() || state.ws.index.busy() {
        return;
    }
    next_index_work(state);
}

fn start_update(state: &mut AppState) {
    let Some(root) = state.ws.project.as_ref().map(|p| p.root.clone()) else { return };
    let index = &mut state.ws.index;
    index.updating = true;
    let paths: Vec<PathBuf> = index.pending.drain().collect();
    let files = index.files.clone();
    let alive = Arc::downgrade(&index.alive);
    let ready = Arc::new(Ready::default());
    index.next = Some(ready.clone());
    let generation = state.project_generation();
    let skip = state.ws.tree.excluded.clone();
    state.jobs.spawn_quiet(
        move || {
            let fill = FillOnDrop(ready, files.clone());
            if alive.strong_count() == 0 {
                return None;
            }
            let changed = apply_changes(&root, &files, &paths, &skip).map(Arc::new);
            if let Some(list) = &changed {
                fill.0.fill(list.clone());
            }
            Some(changed)
        },
        move |state, res| {
            if state.project_generation() != generation {
                return;
            }
            let index = &mut state.ws.index;
            index.updating = false;
            index.next = None;
            index.updates += 1;
            if let Some(Some(files)) = res {
                index.files = files;
                forget_results(state);
            }
            next_index_work(state);
        },
    );
}

/// The index `files` after the changes at `paths`: each path is looked at on disk again. A file
/// that is gone leaves, with everything under it; a file or folder that exists and is not
/// ignored or excluded enters, a folder with all its files. `None` when nothing changed.
/// Blocking: call it on a worker.
pub fn apply_changes(root: &Path, files: &[String], paths: &[PathBuf], skip: &[PathBuf]) -> Option<Vec<String>> {
    let rel_of = |p: &Path| p.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/")).filter(|r| !r.is_empty());
    // Index ranges that leave the list; `add` holds the files that enter.
    let mut drop: Vec<std::ops::Range<usize>> = Vec::new();
    let add: Mutex<Vec<String>> = Mutex::default();
    // The names each folder keeps under the ignore rules, once per folder for this batch.
    let mut listed: HashMap<PathBuf, Option<HashSet<std::ffi::OsString>>> = HashMap::new();
    for path in paths {
        let Some(rel) = rel_of(path) else { continue };
        if rel.split('/').any(|c| c == ".git") || skip.iter().any(|s| path.starts_with(s)) {
            continue;
        }
        let meta = std::fs::symlink_metadata(path).ok();
        let is_file = meta.as_ref().is_some_and(|m| m.is_file());
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let at = files.partition_point(|f| f.as_str() < rel.as_str());
        let indexed = files.get(at) == Some(&rel);
        if is_file && indexed {
            continue;
        }
        // Gone, or now of another kind: the old entries leave. A folder that exists is walked
        // again below, so a rescan of a folder replaces its entries.
        if indexed {
            drop.push(at..at + 1);
        }
        let prefix = format!("{rel}/");
        let lo = files.partition_point(|f| f.as_str() < prefix.as_str());
        let hi = lo + files[lo..].partition_point(|f| f.starts_with(&prefix));
        if lo < hi {
            drop.push(lo..hi);
        }
        if !is_file && !is_dir {
            continue;
        }
        let Some(parent) = path.parent() else { continue };
        let kept = listed.entry(parent.to_path_buf()).or_insert_with(|| kept_names(root, parent, files));
        if !kept.as_ref().is_some_and(|k| path.file_name().is_some_and(|n| k.contains(n))) {
            continue;
        }
        if is_file {
            crate::lang::lock(&add).push(rel);
        } else {
            walk_dir_files(root, path, skip, &|f| crate::lang::lock(&add).push(f));
        }
    }
    let mut add = add.into_inner().unwrap_or_default();
    if drop.is_empty() && add.is_empty() {
        return None;
    }
    add.sort_unstable();
    add.dedup();
    drop.sort_unstable_by_key(|r| r.start);
    // Both lists are sorted: merge them, leaving out the dropped ranges and duplicates.
    let mut out = Vec::with_capacity(files.len() + add.len());
    let mut new = add.into_iter().peekable();
    let mut drops = drop.into_iter().peekable();
    let mut i = 0;
    while i < files.len() {
        if let Some(r) = drops.peek() {
            if r.start <= i {
                i = i.max(r.end);
                drops.next();
                continue;
            }
        }
        let f = &files[i];
        while new.peek().is_some_and(|n| n < f) {
            out.extend(new.next());
        }
        if new.peek() == Some(f) {
            new.next();
        }
        out.push(f.clone());
        i += 1;
    }
    out.extend(new);
    (out.as_slice() != files).then_some(out)
}

/// The names in `dir` that the ignore rules keep, or `None` when `dir` itself is ignored (or
/// gone). A folder that has an entry in the index is known to be kept, so most batches skip
/// the check of the folders above it.
fn kept_names(root: &Path, dir: &Path, files: &[String]) -> Option<HashSet<std::ffi::OsString>> {
    if dir != root {
        let rel = dir.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        let prefix = format!("{rel}/");
        let at = files.partition_point(|f| f.as_str() < prefix.as_str());
        let indexed = files.get(at).is_some_and(|f| f.starts_with(&prefix));
        if !indexed && crate::tree::ignored_below(root, dir).last().copied().unwrap_or(true) {
            return None;
        }
    }
    let walker = ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).filter_entry(|e| e.file_name() != ".git").build();
    Some(walker.flatten().filter(|e| e.depth() == 1).map(|e| e.file_name().to_os_string()).collect())
}

#[derive(Default)]
pub struct SearchEverywhere {
    pub open: bool,
    pub query: String,
    last_query: Option<String>,
    results: Vec<SearchHit>,
    selected: usize,
    generation: u64,
    focus: bool,
    /// Shift Shift detection: when Shift was last released after being pressed alone.
    last_shift_tap: Option<Instant>,
    shift_down_clean: bool,
    shift_was_down: bool,
    /// Cmd+E: the popup lists recently opened files instead of the whole index.
    pub recent_mode: bool,
    /// Opened files, most recent first.
    recent: Vec<PathBuf>,
}

/// How many recent files Cmd+E keeps.
const RECENT_LIMIT: usize = 50;

impl SearchEverywhere {
    /// State for a newly opened project; the generation keeps counting (see `FindInFiles::reset`).
    pub fn reset(&mut self) {
        let generation = self.generation + 1;
        *self = SearchEverywhere { generation, ..Default::default() };
    }
}

#[derive(Clone)]
pub struct SearchHit {
    pub path: String,
    /// Char indices into `path` that matched, for highlighting.
    pub indices: Vec<u32>,
}

const MAX_RESULTS: usize = 60;

/// Ranks files by fuzzy score. The file name gets extra weight, like IDEA's "Files" tab.
pub fn match_files(files: &[String], query: &str) -> Vec<SearchHit> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, usize)> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let Some(score) = pattern.score(Utf32Str::new(f, &mut buf), &mut matcher) else { continue };
        let name = f.rsplit('/').next().unwrap_or(f);
        // Each word that matches the file name itself earns a bonus, like IDEA's "Files" tab.
        // Scoring the whole query against the name would reward names where every word
        // matches with big gaps over names that match one word tightly.
        let name_bonus: u32 = pattern
            .atoms
            .iter()
            .filter_map(|a| a.score(Utf32Str::new(name, &mut buf), &mut matcher))
            .map(|s| s as u32 * 2)
            .sum();
        // Shorter paths win ties: they are usually the "real" file and not a deep copy.
        let total = (score + name_bonus).saturating_mul(4);
        scored.push((total.saturating_sub(f.len() as u32 / 8), i));
    }
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, i)| {
            let path = files[i].clone();
            let mut indices = Vec::new();
            pattern.indices(Utf32Str::new(&path, &mut buf), &mut matcher, &mut indices);
            indices.sort_unstable();
            indices.dedup();
            SearchHit { path, indices }
        })
        .collect()
}

impl SearchEverywhere {
    /// The ranked hits of the last finished query.
    pub fn results(&self) -> &[SearchHit] {
        &self.results
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn open(&mut self) {
        self.open = true;
        self.focus = true;
        self.selected = 0;
        self.last_query = None;
        self.recent_mode = false;
    }

    /// Cmd+E, like IDEA's Recent Files: the previous file is preselected, so Enter goes back.
    pub fn open_recent(&mut self) {
        self.open();
        self.query.clear();
        self.recent_mode = true;
    }

    /// Records `path` as the most recently opened file.
    pub fn touch(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(RECENT_LIMIT);
    }

    pub fn recent(&self) -> &[PathBuf] {
        &self.recent
    }

    /// Detects a double tap of Shift with no other key in between. egui has no key event for
    /// a bare modifier, so this watches the modifier state across frames.
    pub fn detect_double_shift(&mut self, ctx: &egui::Context) -> bool {
        let (shift, other) = ctx.input(|i| {
            let other = i.events.iter().any(|e| matches!(e, egui::Event::Key { .. } | egui::Event::Text(_) | egui::Event::PointerButton { .. }));
            (i.modifiers.shift && !i.modifiers.command && !i.modifiers.alt && !i.modifiers.ctrl, other)
        });
        let mut fire = false;
        if other {
            self.shift_down_clean = false;
            self.last_shift_tap = None;
        }
        if shift && !self.shift_was_down {
            self.shift_down_clean = !other;
        }
        if !shift && self.shift_was_down {
            if self.shift_down_clean {
                let now = Instant::now();
                if self.last_shift_tap.is_some_and(|t| now.duration_since(t).as_millis() < 400) {
                    fire = true;
                    self.last_shift_tap = None;
                } else {
                    self.last_shift_tap = Some(now);
                }
            }
            self.shift_down_clean = false;
        }
        self.shift_was_down = shift;
        fire
    }
}

/// Draws the popup and returns a file to open.
pub fn show(state: &mut AppState, ctx: &egui::Context) -> Option<PathBuf> {
    if !state.ws.search.open {
        return None;
    }
    let root = state.ws.project.as_ref().map(|p| p.root.clone())?;
    if state.ws.search.recent_mode && state.ws.search.last_query.as_deref() != Some(state.ws.search.query.as_str()) {
        // A few dozen paths: matching them is cheaper than a round trip to a worker.
        let s = &mut state.ws.search;
        s.last_query = Some(s.query.clone());
        let rel: Vec<String> = s.recent.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/")).collect();
        s.results = if s.query.trim().is_empty() { rel.into_iter().map(|path| SearchHit { path, indices: Vec::new() }).collect() } else { match_files(&rel, &s.query) };
        s.selected = usize::from(s.query.trim().is_empty() && s.results.len() > 1);
    } else if !state.ws.search.recent_mode && state.ws.search.last_query.as_deref() != Some(state.ws.search.query.as_str()) {
        state.ws.search.last_query = Some(state.ws.search.query.clone());
        state.ws.search.generation += 1;
        let generation = state.ws.search.generation;
        let files = state.ws.index.snapshot();
        let query = state.ws.search.query.clone();
        state.jobs.spawn_quiet(
            move || match_files(&files.get(), &query),
            move |state, hits| {
                if state.ws.search.generation == generation {
                    state.ws.search.results = hits;
                    state.ws.search.selected = 0;
                }
            },
        );
    }

    let mut chosen = None;
    let (up, down, enter) = ctx.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
            i.consume_key(egui::Modifiers::NONE, Key::Enter),
        )
    });
    let s = &mut state.ws.search;
    if up {
        s.selected = s.selected.saturating_sub(1);
    }
    if down && s.selected + 1 < s.results.len() {
        s.selected += 1;
    }
    if enter {
        if let Some(hit) = s.results.get(s.selected) {
            chosen = Some(root.join(&hit.path));
        }
    }
    let indexing = state.ws.index.building;
    let count = state.ws.index.files.len();
    let modal = Modal::new(crate::workspace::wid("search-everywhere"))
        .area(Modal::default_area(crate::workspace::wid("search-everywhere-area")).anchor(egui::Align2::CENTER_TOP, [0.0, 90.0]))
        .show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                if s.recent_mode {
                    ui.label(RichText::new("Recent Files").strong());
                } else {
                    ui.label(RichText::new("Search Everywhere").strong());
                    ui.label(RichText::new(if indexing { "indexing...".to_string() } else { format!("{count} files") }).weak().size(theme::T.font.tiny));
                }
            });
            let hint = if s.recent_mode { "Type to filter recent files" } else { "Type a file name" };
            let edit = ui.add(TextEdit::singleline(&mut s.query).hint_text(hint).desired_width(f32::INFINITY).font(FontId::proportional(theme::T.font.big)));
            if std::mem::take(&mut s.focus) {
                edit.request_focus();
            }
            ui.add_space(4.0);
            // A fixed height: results arrive from a worker, and an auto-sized area would lag one
            // frame behind and clip the list until the next repaint.
            let row_h = theme::T.space.row_h + 2.0;
            let rows_h = (s.results.len().max(1) as f32 * (row_h + ui.spacing().item_spacing.y)).min(420.0);
            ScrollArea::vertical().min_scrolled_height(rows_h).max_height(rows_h).auto_shrink([false, false]).show(ui, |ui| {
                // Rows look like list items, not buttons, until hovered or selected.
                ui.visuals_mut().widgets.inactive.weak_bg_fill = theme::T.clear;
                ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
                for (i, hit) in s.results.iter().enumerate() {
                    let resp = hit_row(ui, hit, i == s.selected, row_h);
                    if i == s.selected && (up || down) {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        chosen = Some(root.join(&hit.path));
                    }
                }
                if s.results.is_empty() && !s.query.trim().is_empty() {
                    ui.label(RichText::new("Nothing found").weak());
                }
            });
        });
    if modal.should_close() || chosen.is_some() {
        s.open = false;
    }
    chosen
}

/// One result row: the file name, then its folder in a smaller dim font. A row that does not
/// fit cuts the folder first; a name that alone does not fit loses its middle (`middle_cut`).
/// While the pointer is over a cut row, an overlay on the tooltip layer repeats the row with
/// more text. The overlay keeps the row's left edge and grows to the right, at most to the
/// screen's right edge, like `util::expandable_row`.
fn hit_row(ui: &mut egui::Ui, hit: &SearchHit, selected: bool, row_h: f32) -> egui::Response {
    let pad = ui.spacing().button_padding;
    let width = ui.available_width();
    let (galley, cut) = fit_galley(ui, hit, width - 2.0 * pad.x);
    let resp = ui.add(egui::Button::new(galley.clone()).selected(selected).min_size(egui::vec2(width, row_h)));
    // The a11y name is the whole row, also when the drawn text is cut.
    let enabled = resp.enabled();
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, selected, row_text(hit)));
    if cut && resp.hovered() {
        paint_overlay(ui, &resp, hit, selected, galley.size());
    }
    resp
}

/// The whole row as one line of text, as the a11y name and the overlay of an uncut row show it.
fn row_text(hit: &SearchHit) -> String {
    match hit.path.rsplit_once('/') {
        Some((dir, name)) => format!("{name}  {dir}"),
        None => hit.path.clone(),
    }
}

/// Lays the row out to fit `width`. Returns the galley and whether its text is cut.
fn fit_galley(ui: &egui::Ui, hit: &SearchHit, width: f32) -> (std::sync::Arc<egui::Galley>, bool) {
    let name_start = hit.path.rfind('/').map_or(0, |i| i + 1);
    let name = &hit.path[name_start..];
    let name_chars = name.chars().count();
    ui.fonts(|f| {
        let full = f.layout_job(hit_job(hit, None, f32::INFINITY));
        if full.size().x <= width {
            return (full, false);
        }
        let name_w = f.layout_job(hit_job(hit, Some((name_chars, 0)), f32::INFINITY)).size().x;
        if name_w <= width {
            // The name fits: the folder is cut at its end with `…`.
            return (f.layout_job(hit_job(hit, None, width)), true);
        }
        let (head, tail) = middle_cut(name, |head, tail| f.layout_job(hit_job(hit, Some((head, tail)), f32::INFINITY)).size().x <= width);
        (f.layout_job(hit_job(hit, Some((head, tail)), f32::INFINITY)), true)
    })
}

/// Splits a name that is too long into the first `head` and the last `tail` chars, with `…`
/// between them. Picks the most chars for which `fits(head, tail)` holds. The tail gets the
/// bigger half and always keeps the extension, so the file type stays visible.
fn middle_cut(name: &str, mut fits: impl FnMut(usize, usize) -> bool) -> (usize, usize) {
    let chars: Vec<char> = name.chars().collect();
    let n = chars.len();
    let ext = chars.iter().rposition(|&c| c == '.').filter(|&i| i > 0).map_or(0, |i| n - i);
    let split = |k: usize| {
        let tail = k.div_ceil(2).max(ext.min(k));
        (k - tail, tail)
    };
    // The widest `k` (kept chars) that fits; the width grows with `k`.
    let (mut lo, mut hi) = (0, n.saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let (h, t) = split(mid);
        if fits(h, t) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    split(lo)
}

/// Paints the hover overlay of a cut row: left-aligned to the row, as wide as the whole text
/// needs, and never past the screen's right edge. Text that still does not fit is cut the same
/// way as the row.
fn paint_overlay(ui: &egui::Ui, resp: &egui::Response, hit: &SearchHit, selected: bool, cut_size: egui::Vec2) {
    let pad = ui.spacing().button_padding;
    let rect = resp.rect;
    // The same frame the button drew (`egui::Button`'s paint code), as `util::expandable_row`.
    let visuals = ui.style().interact(resp);
    let (expansion, radius, fill, stroke) = if selected {
        let s = ui.visuals().selection;
        (egui::Vec2::ZERO, egui::CornerRadius::ZERO, s.bg_fill, s.stroke)
    } else {
        (egui::Vec2::splat(visuals.expansion), visuals.corner_radius, visuals.weak_bg_fill, visuals.bg_stroke)
    };
    let screen = ui.ctx().screen_rect();
    let full_w = ui.fonts(|f| f.layout_job(hit_job(hit, None, f32::INFINITY)).size().x);
    let max_w = screen.max.x - rect.min.x;
    let width = (full_w + 2.0 * pad.x).max(rect.width()).min(max_w);
    let overlay = egui::Rect::from_min_size(rect.min, egui::vec2(width, rect.height()));
    let (galley, _) = fit_galley(ui, hit, width - 2.0 * pad.x);
    // The text sits at the same height as the row's own text.
    let text_y = ui.layout().align_size_within_rect(cut_size, rect.shrink2(pad)).min.y;
    let layer = egui::LayerId::new(egui::Order::Tooltip, resp.id.with("search-expanded"));
    let painter = ui.ctx().layer_painter(layer);
    // A see-through row fill would let the text under the overlay show through it.
    if fill.a() < 255 {
        painter.rect_filled(overlay.expand2(expansion), radius, ui.visuals().window_fill);
    }
    painter.rect(overlay.expand2(expansion), radius, fill, stroke, egui::StrokeKind::Inside);
    // `Galley::text` is the whole job text, also when the galley is elided; the glyphs are what shows.
    let text: String = galley.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr)).collect();
    painter.galley(egui::pos2(overlay.min.x + pad.x, text_y), galley, visuals.text_color());
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx().data_mut(|d| d.insert_temp(expanded_id(), Expanded { pass, rect: overlay, text }));
}

/// The last hover overlay: its rect and its drawn text, for the pass that painted it.
#[derive(Clone)]
struct Expanded {
    pass: u64,
    rect: egui::Rect,
    text: String,
}

fn expanded_id() -> egui::Id {
    egui::Id::new("harwex-search-expanded-row")
}

/// The Search Everywhere hover overlay painted in the last frame: its rect and its drawn text
/// (cut text holds `…`). Tests read it; the overlay is paint only and has no a11y node.
pub fn expanded_row(ctx: &egui::Context) -> Option<(egui::Rect, String)> {
    let row = ctx.data(|d| d.get_temp::<Expanded>(expanded_id()))?;
    (row.pass + 1 == ctx.cumulative_pass_nr()).then_some((row.rect, row.text))
}

/// The row's text. `name_cut` keeps only the first `head` and last `tail` chars of the name,
/// with `…` between them, and drops the folder. A finite `width` cuts the end with `…`.
fn hit_job(hit: &SearchHit, name_cut: Option<(usize, usize)>, width: f32) -> LayoutJob {
    let name_start = hit.path.rfind('/').map_or(0, |i| i + 1);
    let mut job = LayoutJob::default();
    let name_char_start = hit.path[..name_start].chars().count() as u32;
    let name = &hit.path[name_start..];
    let n = name.chars().count();
    let name_fmt = |color| TextFormat { font_id: theme::T.ui_font(), color, ..Default::default() };
    for (idx, c) in name.chars().enumerate() {
        if let Some((head, tail)) = name_cut {
            if idx == head && head + tail < n {
                job.append("…", 0.0, name_fmt(theme::T.text_bright));
            }
            if idx >= head && idx < n - tail {
                continue;
            }
        }
        let matched = hit.indices.binary_search(&(name_char_start + idx as u32)).is_ok();
        let color = if matched { theme::T.match_text } else { theme::T.text_bright };
        let mut buf = [0u8; 4];
        job.append(c.encode_utf8(&mut buf), 0.0, name_fmt(color));
    }
    if name_start > 0 && name_cut.is_none() {
        job.append(&format!("  {}", &hit.path[..name_start - 1]), 0.0, TextFormat {
            font_id: theme::T.small_font(),
            color: theme::T.text_dim,
            ..Default::default()
        });
    }
    if width.is_finite() {
        job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_file_name_matches_first() {
        let files: Vec<String> = [
            "javascript/packages/projects/harwex-notes/harwex-notes-frontend/src/ui/app.tsx",
            "javascript/packages/projects/headless-blender-mcp/vendor/bpy.types.GeometryNodeSetGreasePencilDepth.rst",
            "javascript/packages/prototypes/faenwald/faenwald-server/scripts/assign-default-fortress-supply.ts",
            "javascript/packages/projects/harwex-notes/harwex-notes-frontend/src/store/store.ts",
        ]
        .map(String::from)
        .to_vec();
        let hits = match_files(&files, "appts notes");
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        eprintln!("{paths:#?}");
        assert_eq!(paths[0], files[0]);
        let hits = match_files(&files, "store");
        assert_eq!(hits[0].path, files[3]);
    }

    /// A git repo (the ignore rules need one) with an ignored folder and an excluded one.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        for (rel, text) in [(".gitignore", "build/\n*.log\n"), ("src/a.ts", ""), ("src/b.ts", ""), ("build/out.js", ""), ("skip/s.ts", "")] {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        (tmp, root)
    }

    fn write(root: &Path, rel: &str) -> PathBuf {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "").unwrap();
        p
    }

    #[test]
    fn an_update_adds_and_removes_only_its_paths() {
        let (_tmp, root) = repo();
        let skip = [root.join("skip")];
        let walk = |root: &Path| build_file_list(root, &skip, 2, false, &|| false).unwrap();
        let files = walk(&root);
        assert_eq!(files, [".gitignore", "src/a.ts", "src/b.ts"]);
        let mut paths = vec![
            // A new file, a new folder with files, a file in an ignored folder, an ignored
            // name, an excluded file, a `.git` file.
            write(&root, "src/c.ts"),
            write(&root, "lib/x/y.ts"),
            write(&root, "build/new.js"),
            write(&root, "src/debug.log"),
            write(&root, "skip/t.ts"),
            write(&root, ".git/HEAD"),
        ];
        paths.push(root.join("lib"));
        let after = apply_changes(&root, &files, &paths, &skip).expect("changed");
        assert_eq!(after, walk(&root));
        assert_eq!(after, [".gitignore", "lib/x/y.ts", "src/a.ts", "src/b.ts", "src/c.ts"]);
        // A file and a whole folder deleted; a path that changed nothing.
        std::fs::remove_file(root.join("src/a.ts")).unwrap();
        std::fs::remove_dir_all(root.join("lib")).unwrap();
        let gone = [root.join("src/a.ts"), root.join("lib"), root.join("src/b.ts")];
        let after = apply_changes(&root, &after, &gone, &skip).expect("changed");
        assert_eq!(after, [".gitignore", "src/b.ts", "src/c.ts"]);
        assert_eq!(apply_changes(&root, &after, &[root.join("src/b.ts")], &skip), None, "an indexed file that is still there");
        // A folder renamed: the old prefix leaves, the new folder enters.
        std::fs::rename(root.join("src"), root.join("app")).unwrap();
        let after = apply_changes(&root, &after, &[root.join("src"), root.join("app")], &skip).expect("changed");
        assert_eq!(after, walk(&root));
        assert_eq!(after, [".gitignore", "app/b.ts", "app/c.ts"]);
    }

    #[test]
    fn a_background_walk_stops_when_asked() {
        let (_tmp, root) = repo();
        assert_eq!(build_file_list(&root, &[], 2, true, &|| true), None);
    }

    /// One unit of width per char, `…` included: `h + t + 1 <= width`.
    fn cut(name: &str, width: usize) -> String {
        let (head, tail) = middle_cut(name, |h, t| h + t < width);
        let chars: Vec<char> = name.chars().collect();
        format!("{}…{}", chars[..head].iter().collect::<String>(), chars[chars.len() - tail..].iter().collect::<String>())
    }

    #[test]
    fn middle_cut_keeps_both_ends_and_the_extension() {
        assert_eq!(cut("abcdefghijklmnop.ts", 11), "abcde…op.ts");
        assert_eq!(cut("abcdefghijklmnop.ts", 6), "ab….ts");
        // Too narrow for both ends: the extension wins.
        assert_eq!(cut("abcdefghijklmnop.ts", 4), "….ts");
        assert_eq!(cut("abcdefghijklmnop.ts", 1), "…");
        // No extension: the tail gets the bigger half.
        assert_eq!(cut("abcdefghij", 6), "ab…hij");
        // A leading dot is not an extension.
        assert_eq!(cut(".abcdefghij", 6), ".a…hij");
    }
}
