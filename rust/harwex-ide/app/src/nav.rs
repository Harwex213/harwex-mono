//! Code navigation through the language servers: Go to Declaration / Source / Type
//! Definition, Find Usages, hover info and back/forward history.
//!
//! Requests go through the language registry (`crate::lang`): TypeScript and JavaScript to
//! `ide-ts`, Rust to rust-analyzer. Each language has one queue thread, so `open`/`change`/
//! `close` and requests reach the server in the order the UI issued them. A request always
//! sees the edits made before it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Context, Frame, Key, LayerId, Pos2, RichText, ScrollArea};
use ide_editor::Position;

use crate::lang::{HoverInfo, LangId, LanguageServer, Loading, Location};
use crate::state::AppState;
use crate::tabs::TabId;
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKind {
    Declaration,
    SourceDefinition,
    TypeDefinition,
    Usages,
    /// Go to Implementation (Cmd+Alt+B): overrides, subclasses, definitions behind a declaration.
    Implementation,
}

impl NavKind {
    pub fn label(self) -> &'static str {
        match self {
            NavKind::Declaration => "Go to Declaration",
            NavKind::SourceDefinition => "Go to Source Definition",
            NavKind::TypeDefinition => "Go to Type Definition",
            NavKind::Usages => "Find Usages",
            NavKind::Implementation => "Go to Implementation",
        }
    }

    pub fn parse(s: &str) -> Option<NavKind> {
        Some(match s {
            "definition" | "declaration" => NavKind::Declaration,
            "source" | "source-definition" => NavKind::SourceDefinition,
            "type" | "type-definition" => NavKind::TypeDefinition,
            "usages" | "references" => NavKind::Usages,
            "implementation" | "implementations" => NavKind::Implementation,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavPoint {
    pub path: PathBuf,
    pub pos: Position,
}

pub struct NavTarget {
    pub location: Location,
    /// The target line, trimmed, for the chooser popup.
    pub preview: String,
}

pub struct NavPopup {
    pub title: String,
    pub anchor: Pos2,
    pub items: Vec<NavTarget>,
    pub selected: usize,
    /// Where the request was made; Back returns here.
    pub from: NavPoint,
    /// Keys taken at the start of the frame by `take_popup_keys`: (esc, up, down, enter).
    keys: (bool, bool, bool, bool),
}

#[derive(Default)]
pub struct HoverState {
    key: Option<(PathBuf, Position, Position)>,
    since: Option<Instant>,
    requested: bool,
    info: Option<HoverInfo>,
    /// The value in the paused program, under its path.
    value: Option<(String, crate::debug::values::Node)>,
    generation: u64,
}

#[derive(Default)]
pub struct Navigation {
    pub back: Vec<NavPoint>,
    pub forward: Vec<NavPoint>,
    pub popup: Option<NavPopup>,
    pub hover: HoverState,
    /// The Rename Symbol dialog (Shift+F6), while open.
    pub rename: Option<crate::rename_symbol::RenameSymbol>,
    generation: u64,
    /// Last latency, for the status bar tooltip and the timings log.
    pub last_ms: Option<f64>,
    /// The package graph of Find Usages, built on the first search.
    pub packages: PackageCache,
}

/// The project's package graph (`ide_ts::PackageGraph`, task 123): built from the `package.json`
/// files of the file index on the first Find Usages or Rename Symbol, never at project open, and
/// dropped when a `package.json` changes. It holds names and folders, no file contents.
#[derive(Default)]
pub struct PackageCache {
    pub graph: Option<Arc<ide_ts::PackageGraph>>,
    /// Counts the drops, so a graph built from older manifests is not stored.
    epoch: u64,
}

impl PackageCache {
    pub fn invalidate(&mut self) {
        self.graph = None;
        self.epoch += 1;
    }
}

const HISTORY_LIMIT: usize = 200;

impl HoverState {
    /// The pointer rests on an identifier and the quick-info request has not been sent yet.
    pub fn is_waiting(&self) -> bool {
        self.key.is_some() && !self.requested
    }

    /// The hover info shown in the tooltip, once the server answered.
    pub fn info(&self) -> Option<&HoverInfo> {
        self.info.as_ref()
    }
}

impl Navigation {
    /// State for a newly opened project; the generation keeps counting, so a late tsserver
    /// reply from the old project is dropped.
    pub fn reset(&mut self) {
        let generation = self.generation + 1;
        let packages = PackageCache { graph: None, epoch: self.packages.epoch + 1 };
        *self = Navigation { generation, packages, ..Default::default() };
    }

    /// The language servers restarted: answers to requests sent before are dropped, and the
    /// hover asks again.
    pub fn cancel_requests(&mut self) {
        self.generation += 1;
        self.popup = None;
        self.hover = HoverState { generation: self.hover.generation + 1, ..Default::default() };
    }

    pub fn push_back(&mut self, p: NavPoint) {
        if self.back.last() != Some(&p) {
            self.back.push(p);
            if self.back.len() > HISTORY_LIMIT {
                self.back.remove(0);
            }
        }
        self.forward.clear();
    }
}

/// Flushes unsent edits of one tab to its language server. Called before every request, so
/// results never refer to stale text even when the debounce has not fired yet.
pub fn flush_lsp(state: &mut AppState, tab: TabId) {
    let Some(e) = state.ws.tabs.editor_mut(tab) else { return };
    let (Some(lang), Some(v)) = (e.lang, e.lsp_version) else { return };
    if v != e.doc.version() {
        e.lsp_version = Some(e.doc.version());
        let text = e.doc.text();
        let path = e.path.clone();
        state.ws.langs.bridge(lang).change(&path, text);
    }
}

/// Sends edits that have rested for 300 ms. Without this, the server would get a full copy of
/// the file on every keystroke.
pub fn sync_lsp_debounced(state: &mut AppState) {
    let mut due = Vec::new();
    let mut wake: Option<Duration> = None;
    for (id, e) in state.ws.tabs.editors_mut() {
        let Some(v) = e.lsp_version else { continue };
        if v == e.doc.version() {
            continue;
        }
        let rest = e.last_edit.elapsed();
        if rest >= Duration::from_millis(300) {
            due.push(id);
        } else {
            let left = Duration::from_millis(300) - rest;
            wake = Some(wake.map_or(left, |w| w.min(left)));
        }
    }
    for id in due {
        flush_lsp(state, id);
    }
    if let Some(w) = wake {
        state.ctx.request_repaint_after(w);
    }
}

/// Starts a navigation request at `pos` in tab `tab`. The result arrives later on the UI thread.
pub fn request(state: &mut AppState, kind: NavKind, tab: TabId, pos: Position, anchor: Pos2) {
    // Stop Language Servers: the status bar says so; a toast per Cmd+B would be noise.
    if state.ws.langs.is_off() {
        return;
    }
    let Some(e) = state.ws.tabs.editor_mut(tab) else { return };
    let lang = match (e.lang, state.ws.langs.lang_for(&e.path)) {
        (Some(lang), _) => lang,
        (None, Err(why)) => {
            state.notifications.warn(kind.label(), why);
            return;
        }
        // Enabled, but the tab was opened before the project settings allowed it.
        (None, Ok(lang)) => lang,
    };
    let path = e.path.clone();
    let word = e.doc.word_at(pos).map(|r| e.doc.slice(e.doc.position_to_char(r.start)..e.doc.position_to_char(r.end))).unwrap_or_default();
    flush_lsp(state, tab);
    state.ws.nav.popup = None;
    if kind == NavKind::Usages {
        usages_with(state, lang, path, pos, word, None);
        return;
    }
    state.ws.nav.generation += 1;
    let generation = state.ws.nav.generation;
    let jobs = state.jobs.clone();
    let from = NavPoint { path: path.clone(), pos };
    state.ws.langs.bridge(lang).run(move |server| {
        let _busy = jobs.busy(format!("{}: {word}", kind.label()));
        let started = Instant::now();
        let result = server.locations(kind, &path, pos.line, pos.column).map(|locs| NavResult::Targets(with_previews(dedup(locs))));
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        jobs.post(move |state| on_result(state, NavReply { kind, generation, from, word, anchor, ms, result }));
    });
}

/// Find Usages of the symbol at `pos` in `path`. The results fill Find window tab `into` (a
/// rerun) or a new tab.
pub fn usages(state: &mut AppState, path: PathBuf, pos: Position, word: String, into: Option<u64>) {
    if state.ws.langs.is_off() {
        return;
    }
    let tab = state.ws.tabs.editor_by_path(&path);
    let lang = match (tab.and_then(|id| state.ws.tabs.editor_mut(id)).and_then(|e| e.lang), state.ws.langs.lang_for(&path)) {
        (Some(lang), _) | (None, Ok(lang)) => lang,
        (None, Err(why)) => {
            state.notifications.warn(NavKind::Usages.label(), why);
            return;
        }
    };
    if let Some(id) = tab {
        flush_lsp(state, id);
    }
    usages_with(state, lang, path, pos, word, into);
}

fn usages_with(state: &mut AppState, lang: LangId, path: PathBuf, pos: Position, word: String, into: Option<u64>) {
    let origin = crate::find_window::UsageOrigin::Symbol { path: path.clone(), pos, word: word.clone() };
    let (tab, generation) = crate::find_window::start_usages(state, origin, into);
    let progress: Progress = Arc::default();
    let cancel = Arc::new(AtomicBool::new(false));
    crate::find_window::track_search(state, tab, progress.clone(), cancel.clone());
    let started = Instant::now();
    // Usages go to the tab as they arrive; the tab dedups and sorts them.
    let jobs = state.jobs.clone();
    let post = Arc::new(move |refs: Vec<crate::lang::Reference>| {
        if !refs.is_empty() {
            jobs.post(move |state| crate::find_window::add_usages(state, tab, generation, refs));
        }
    });
    // Set once the loaded projects answered while the pre-filter ran.
    let asked = Arc::new(AtomicBool::new(false));
    let (p, first_post, first_asked) = (path.clone(), post.clone(), asked.clone());
    let first: First = Box::new(move |server| {
        if let Ok(refs) = server.references(&p, pos.line, pos.column) {
            first_post(refs);
            first_asked.store(true, Ordering::Relaxed);
        }
    });
    let p = path.clone();
    let ask: Ask<()> = Box::new(move |server, candidates, loading| {
        let found = |refs: Vec<crate::lang::Reference>| post(refs);
        let stream = crate::lang::Stream { found: &found, loaded_asked: asked.load(Ordering::Relaxed) };
        server.references_across(&p, pos.line, pos.column, candidates, loading, &stream)
    });
    let label = format!("{}: {word}", NavKind::Usages.label());
    let done: AskDone<()> = Box::new(move |state, result, stats| {
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        state.ws.nav.last_ms = Some(ms);
        let count = state.ws.find_window.tab(tab).map_or(0, |t| t.items.len());
        match &result {
            Ok(()) => state.timings.log(format!("Find Usages `{word}`: {count} reference(s) in {ms:.1} ms ({stats})")),
            Err(e) => state.timings.log(format!("Find Usages `{word}` failed after {ms:.1} ms with {count} reference(s) ({stats}): {e}")),
        }
        if state.test.is_some() {
            crate::testhook::step_done(state);
        }
        if let Err(e) = &result {
            if !crate::progress::is_cancel_text(e) {
                state.notifications.error("Find Usages failed", e.clone());
            }
        }
        crate::find_window::finish_usages(state, tab, generation, result.map(|()| Vec::new()));
    });
    across_projects(state, Across { lang, path, pos, label, progress, cancel, first: Some(first), ask, done });
}

/// A question about the symbol at `pos` that needs the projects of its users loaded.
pub struct Across<T> {
    pub lang: LangId,
    pub path: PathBuf,
    pub pos: Position,
    /// The status bar label of the steps.
    pub label: String,
    pub progress: Progress,
    pub cancel: Arc<AtomicBool>,
    /// Asked on the language queue while the pre-filter runs, when one runs (Find Usages: the
    /// usages in the projects the server has loaded, shown at once).
    pub first: Option<First>,
    pub ask: Ask<T>,
    pub done: AskDone<T>,
}

/// See `Across::first`.
pub type First = Box<dyn FnOnce(&dyn LanguageServer) + Send>;

/// The text the UI shows while a search runs ("3 of 12 packages checked"; the Find tab puts the
/// usage count in front).
pub type Progress = Arc<Mutex<String>>;

/// A question for the server, given the candidate files and the loading control.
pub type Ask<T> = Box<dyn FnOnce(&dyn LanguageServer, &[PathBuf], &Loading) -> Result<T, String> + Send>;
/// The answer on the UI thread, with what the search did before the question.
pub type AskDone<T> = Box<dyn FnOnce(&mut AppState, Result<T, String>, AcrossStats) + Send>;

/// What `across_projects` did before the question, for the timings log.
#[derive(Clone, Copy, Debug, Default)]
pub struct AcrossStats {
    /// Code files read by the pre-filter (0: no pre-filter).
    pub scanned: usize,
    /// Packages the pre-filter read; `None`: every code file.
    pub packages: Option<usize>,
    pub candidates: usize,
    /// Candidate projects checked, the declaring one included.
    pub projects: usize,
    /// The pre-filter's time, package graph included.
    pub scan_ms: f64,
}

impl std::fmt::Display for AcrossStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scope = self.packages.map_or("all packages".to_string(), |p| format!("{p} packages"));
        write!(f, "{} candidate files of {} read in {scope} in {:.0} ms, {} projects checked", self.candidates, self.scanned, self.scan_ms, self.projects)
    }
}

/// The error text of a search stopped by the user; `progress::is_cancel_text` knows it.
pub fn cancel_text() -> String {
    format!("Search {}", ide_lsp::CANCELLED)
}

fn set_progress(progress: &Progress, ctx: &Context, text: String) {
    *progress.lock().unwrap_or_else(|e| e.into_inner()) = text;
    ctx.request_repaint();
}

/// Asks `ask` with the projects of every file that may use the symbol loaded (Find Usages,
/// Rename Symbol). A server answers only for the projects it has loaded, and in a monorepo the
/// users of an exported symbol sit in packages nobody opened.
///
/// 1. On the language queue: `symbol_scope` (where the symbol is declared, whether it is
///    exported). A local symbol, or a language without scopes, goes to `ask` right there.
/// 2. On a worker: `ide_ts::symbol_candidates` over the file index, scoped by the package
///    graph (`PackageCache`), on at most `find::search_threads()` threads at normal priority:
///    the user waits for this answer. Meanwhile `first` runs on the queue.
/// 3. On the queue again: `ask` with the candidates. It loads their projects and reports
///    `(checked, total)` through `Loading`.
///
/// `cancel` (the Find tab's close and ⟳, the dialog's Cancel) and the status bar × of each step
/// stop the search; `done` then gets `cancel_text()`.
pub fn across_projects<T: Send + 'static>(state: &mut AppState, request: Across<T>) {
    let Across { lang, path, pos, label, progress, cancel, first, ask, done } = request;
    let jobs = state.jobs.clone();
    let ctx = state.ctx.clone();
    let root = state.ws.project.as_ref().map(|p| p.root.clone());
    let index = state.ws.index.snapshot();
    let cached = state.ws.nav.packages.graph.clone();
    let epoch = state.ws.nav.packages.epoch;
    state.ws.langs.bridge(lang).run(move |server| {
        let busy = jobs.busy(label.clone());
        let job = crate::jobs::current_cancel();
        let stats = AcrossStats::default();
        if cancel.load(Ordering::Relaxed) || job.load(Ordering::Relaxed) {
            jobs.post(move |state| done(state, Err(cancel_text()), stats));
            return;
        }
        set_progress(&progress, &ctx, "Looking for the declaration...".into());
        let scope = server.symbol_scope(&path, pos.line, pos.column).filter(|s| s.exported);
        let (Some(scope), Some(root)) = (scope, root) else {
            let result = ask_with(server, ask, &[], &progress, &ctx, &cancel, &job, &AtomicUsize::new(0));
            jobs.post(move |state| done(state, result, stats));
            return;
        };
        let name = scope.name.clone();
        let (p, c, x) = (progress.clone(), cancel.clone(), ctx.clone());
        let first_cancel = cancel.clone();
        jobs.spawn(
            format!("Scanning for usages of {name}"),
            move || {
                let started = Instant::now();
                set_progress(&p, &x, format!("Scanning for usages of {name}..."));
                let index = index.get();
                let files = crate::tree_menu::code_files(&root, &index);
                let built = cached.is_none();
                let graph = cached.unwrap_or_else(|| Arc::new(package_graph(&root, &index)));
                let job = crate::jobs::current_cancel();
                let stopped = || c.load(Ordering::Relaxed) || job.load(Ordering::Relaxed);
                // Normal priority on purpose: the user waits for this scan. Find in Files, which
                // runs while the user types, keeps its lowered priority.
                let options = ide_ts::ScanOptions { threads: crate::find::search_threads(), prepare_thread: &|| {}, cancelled: &stopped };
                let found = ide_ts::symbol_candidates(&files, &scope, &graph, &options);
                let scan_ms = started.elapsed().as_secs_f64() * 1000.0;
                (found, scan_ms, stopped(), built.then_some(graph))
            },
            move |state, (found, scan_ms, stopped, built)| {
                if let Some(graph) = built.filter(|_| state.ws.nav.packages.epoch == epoch) {
                    state.ws.nav.packages.graph = Some(graph);
                }
                let mut stats = AcrossStats { scanned: found.scanned, packages: found.packages, candidates: found.files.len(), projects: 0, scan_ms };
                if stopped {
                    done(state, Err(cancel_text()), stats);
                    return;
                }
                let jobs = state.jobs.clone();
                let ctx = state.ctx.clone();
                state.ws.langs.bridge(lang).run(move |server| {
                    let _busy = jobs.busy(label);
                    let job = crate::jobs::current_cancel();
                    let projects = AtomicUsize::new(0);
                    let result = ask_with(server, ask, &found.files, &progress, &ctx, &cancel, &job, &projects);
                    stats.projects = projects.load(Ordering::Relaxed);
                    jobs.post(move |state| done(state, result, stats));
                });
            },
        );
        if let Some(first) = first {
            if !first_cancel.load(Ordering::Relaxed) && !job.load(Ordering::Relaxed) {
                first(server);
            }
        }
        drop(busy);
    });
}

/// The package graph of the `package.json` files in the file index.
fn package_graph(root: &Path, index: &[String]) -> ide_ts::PackageGraph {
    ide_ts::PackageGraph::build(index.iter().filter(|f| Path::new(f.as_str()).file_name().is_some_and(|n| n == "package.json")).map(|f| root.join(f)))
}

/// Runs `ask` with a `Loading` that watches both cancel flags and turns the project count into
/// progress text.
#[allow(clippy::too_many_arguments)]
fn ask_with<T>(server: &dyn LanguageServer, ask: Ask<T>, candidates: &[PathBuf], progress: &Progress, ctx: &Context, cancel: &AtomicBool, job: &AtomicBool, projects: &AtomicUsize) -> Result<T, String> {
    let cancelled = || cancel.load(Ordering::Relaxed) || job.load(Ordering::Relaxed);
    let report = |loaded: usize, total: usize| {
        projects.store(total, Ordering::Relaxed);
        set_progress(progress, ctx, format!("{loaded} of {total} packages checked"));
    };
    if candidates.is_empty() {
        set_progress(progress, ctx, "Asking the language server...".into());
    }
    let loading = Loading { cancelled: &cancelled, progress: &report };
    let result = ask(server, candidates, &loading);
    if cancelled() {
        return Err(cancel_text());
    }
    result
}

enum NavResult {
    Targets(Vec<NavTarget>),
}

struct NavReply {
    kind: NavKind,
    generation: u64,
    from: NavPoint,
    word: String,
    anchor: Pos2,
    ms: f64,
    result: Result<NavResult, String>,
}

fn dedup(locs: Vec<Location>) -> Vec<Location> {
    let mut seen = HashSet::new();
    locs.into_iter().filter(|l| seen.insert(l.clone())).collect()
}

fn with_previews(locs: Vec<Location>) -> Vec<NavTarget> {
    locs.into_iter()
        .map(|location| {
            let preview = std::fs::read_to_string(&location.path)
                .ok()
                .and_then(|t| t.lines().nth(location.line).map(|l| l.trim().chars().take(160).collect()))
                .unwrap_or_default();
            NavTarget { location, preview }
        })
        .collect()
}

fn on_result(state: &mut AppState, reply: NavReply) {
    let NavReply { kind, generation, from, word, anchor, ms, result } = reply;
    state.ws.nav.last_ms = Some(ms);
    let test = state.test.is_some();
    match &result {
        Ok(NavResult::Targets(t)) => {
            let list: Vec<String> = t.iter().map(|t| format!("{}:{}:{}", t.location.path.display(), t.location.line + 1, t.location.column + 1)).collect();
            state.timings.log(format!("{} `{word}` at {}:{}: {} result(s) in {ms:.1} ms {list:?}", kind.label(), from.pos.line + 1, from.pos.column + 1, t.len()));
        }
        Err(e) => state.timings.log(format!("{} `{word}` failed after {ms:.1} ms: {e}", kind.label())),
    }
    if test {
        crate::testhook::step_done(state);
    }
    if generation != state.ws.nav.generation {
        // A newer request replaced this one.
        return;
    }
    match result {
        Err(e) => state.notifications.error(format!("{} failed", kind.label()), e),
        Ok(NavResult::Targets(mut targets)) => match targets.len() {
            0 => state.notifications.info(
                match kind {
                    NavKind::Declaration => "Cannot find declaration to go to",
                    NavKind::SourceDefinition => "Cannot find source definition",
                    NavKind::TypeDefinition => "Cannot find type definition",
                    NavKind::Usages => "No usages found",
                    NavKind::Implementation => "No implementations found",
                },
                word,
            ),
            1 => {
                let t = targets.remove(0);
                jump_from(state, from, &t);
            }
            _ => {
                state.ws.nav.popup = Some(NavPopup { title: format!("{} of {word}", if kind == NavKind::Implementation { "Choose implementation" } else { "Choose declaration" }), anchor, items: targets, selected: 0, from, keys: Default::default() });
            }
        },
    }
}

pub fn go_back(state: &mut AppState) {
    let Some(p) = state.ws.nav.back.pop() else { return };
    if let Some(cur) = state.current_point() {
        state.ws.nav.forward.push(cur);
    }
    state.open_location(&p.path, Some(p.pos), false);
}

pub fn go_forward(state: &mut AppState) {
    let Some(p) = state.ws.nav.forward.pop() else { return };
    if let Some(cur) = state.current_point() {
        state.ws.nav.back.push(cur);
    }
    state.open_location(&p.path, Some(p.pos), false);
}

/// Mouse buttons 4 and 5 (Back and Forward on a mouse's side) are Navigate Back and Forward,
/// from anywhere in the window. The terminal reports only buttons 1-3 to its program, so a
/// focused terminal does not lose them. Each press counts, also two in one late frame.
pub fn mouse_buttons(state: &mut AppState, ctx: &egui::Context) {
    let presses: Vec<bool> = ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::PointerButton { button: egui::PointerButton::Extra1, pressed: true, .. } => Some(false),
                egui::Event::PointerButton { button: egui::PointerButton::Extra2, pressed: true, .. } => Some(true),
                _ => None,
            })
            .collect()
    });
    for forward in presses {
        if forward {
            go_forward(state);
        } else {
            go_back(state);
        }
    }
}

/// Records the place a jump left (the request's origin, not wherever the user is when the
/// reply lands) and opens the target.
fn jump_from(state: &mut AppState, from: NavPoint, t: &NavTarget) {
    let pos = Position::new(t.location.line, t.location.column);
    if from.path != t.location.path || from.pos != pos {
        state.ws.nav.push_back(from);
    }
    state.open_location(&t.location.path, Some(pos), false);
}

/// Takes the chooser's keys before any widget runs. The editor or terminal keeps keyboard
/// focus behind the popup, and it would otherwise also get Enter and the arrows.
pub fn take_popup_keys(state: &mut AppState, ctx: &Context) {
    let Some(popup) = &mut state.ws.nav.popup else { return };
    popup.keys = ctx.input_mut(|i| {
        (
            i.consume_key(egui::Modifiers::NONE, Key::Escape),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
            i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
            i.consume_key(egui::Modifiers::NONE, Key::Enter),
        )
    });
}

/// The chooser shown when a request has several results.
pub fn show_popup(state: &mut AppState, ctx: &Context) {
    let Some(popup) = &mut state.ws.nav.popup else { return };
    let root = state.ws.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
    let (esc, up, down, enter) = std::mem::take(&mut popup.keys);
    if up {
        popup.selected = popup.selected.saturating_sub(1);
    }
    if down && popup.selected + 1 < popup.items.len() {
        popup.selected += 1;
    }
    let mut chosen = if enter { Some(popup.selected) } else { None };
    let resp = egui::Area::new(crate::workspace::wid("nav-popup")).fixed_pos(popup.anchor).order(egui::Order::Foreground).constrain(true).show(ctx, |ui| {
        Frame::popup(ui.style()).fill(theme::T.popup_bg).show(ui, |ui| {
            ui.set_max_width(720.0);
            ui.label(RichText::new(&popup.title).strong());
            ui.separator();
            ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                // Rows look like list items, not buttons, until hovered or selected.
                ui.visuals_mut().widgets.inactive.weak_bg_fill = theme::T.clear;
                ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
                for (i, t) in popup.items.iter().enumerate() {
                    let rel = display_path(&root, &t.location.path);
                    let text = format!("{}:{}   {}", rel, t.location.line + 1, t.preview);
                    let r = crate::util::expandable_row(ui, RichText::new(text).monospace(), i == popup.selected, egui::Vec2::ZERO);
                    if r.clicked() {
                        chosen = Some(i);
                    }
                }
            });
        });
    });
    let clicked_outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer();
    if let Some(i) = chosen {
        let t = popup.items.swap_remove(i);
        let from = popup.from.clone();
        state.ws.nav.popup = None;
        jump_from(state, from, &t);
    } else if esc || clicked_outside {
        state.ws.nav.popup = None;
    }
}

/// Paths inside the project are shown relative. Dependency paths start at `node_modules`,
/// at the crate directory of a Cargo registry source (`egui-0.31.1/src/ui.rs`), or at the
/// standard library (`library/core/src/option.rs`).
pub fn display_path(root: &Path, path: &Path) -> String {
    // Callers group and split the result on `/` (Find window folders, preview headers), so a
    // Windows path is shown with `/` too.
    let slashes = |s: String| if cfg!(windows) { s.replace('\\', "/") } else { s };
    if let Ok(rel) = path.strip_prefix(root) {
        return slashes(rel.display().to_string());
    }
    // A server-generated document lives in a temp dir; its path means nothing to the user.
    if let Some(kind) = crate::lang::virtual_kind(path) {
        return format!("[{kind}] {}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
    }
    let s = slashes(path.display().to_string());
    if let Some(i) = s.find("node_modules/") {
        return s[i..].to_string();
    }
    if let Some(i) = s.find("/registry/src/") {
        // Skip the index directory (`index.crates.io-<hash>/`).
        let rest = &s[i + "/registry/src/".len()..];
        if let Some(j) = rest.find('/') {
            return rest[j + 1..].to_string();
        }
    }
    if let Some(i) = s.find("/lib/rustlib/src/rust/") {
        return s[i + "/lib/rustlib/src/rust/".len()..].to_string();
    }
    s
}

/// Hover handling for the active editor: 500 ms on one identifier asks the server for hover info.
pub fn hover(state: &mut AppState, tab: TabId, hover: Option<Position>, layer: LayerId, problems: &[(ide_editor::ProblemSeverity, String, String)]) {
    let ctx = state.ctx.clone();
    // Problems under the pointer show at once; quick info joins below once it arrives.
    let h = &state.ws.nav.hover;
    let info_shown = (h.info.is_some() || h.value.is_some()) && h.requested;
    if !problems.is_empty() && !info_shown {
        egui::show_tooltip_at_pointer(&ctx, layer, crate::workspace::wid("ts-quick-info"), |ui| {
            ui.set_max_width(640.0);
            crate::diagnostics::problems::hover_ui(ui, problems);
        });
    }
    let off = state.ws.langs.is_off();
    let Some(e) = state.ws.tabs.editor_mut(tab) else { return };
    let modifiers = ctx.input(|i| i.modifiers);
    let lang = e.lang;
    let paused = state.ws.debug.phase() == Some(crate::debug::session::Phase::Paused);
    let debug_path = hover.filter(|_| paused && !modifiers.command).and_then(|p| state.ws.debug.inline.path_at(&e.path, p));
    let served = lang.is_some() && !off;
    let word = hover.filter(|_| (served || debug_path.is_some()) && !modifiers.command).and_then(|p| e.doc.word_at(p));
    let Some(word) = word else {
        state.ws.nav.hover = HoverState { generation: state.ws.nav.hover.generation, ..Default::default() };
        return;
    };
    let key = (e.path.clone(), word.start, word.end);
    let h = &mut state.ws.nav.hover;
    if h.key.as_ref() != Some(&key) {
        h.generation += 1;
        *h = HoverState { key: Some(key), since: Some(Instant::now()), generation: h.generation, ..Default::default() };
    }
    let since = h.since.unwrap_or_else(Instant::now);
    let wait = Duration::from_millis(500);
    if !h.requested {
        if since.elapsed() < wait {
            ctx.request_repaint_after(wait - since.elapsed());
            return;
        }
        h.requested = true;
        let generation = h.generation;
        let path = e.path.clone();
        let pos = word.start;
        if let Some(name) = debug_path {
            let shown = name.clone();
            crate::debug::watch::hover(state, &name, move |state, value| {
                if state.ws.nav.hover.generation == generation {
                    state.ws.nav.hover.value = value.map(|v| (shown, v));
                }
            });
        }
        let Some(lang) = lang.filter(|_| served) else { return };
        flush_lsp(state, tab);
        let jobs = state.jobs.clone();
        state.ws.langs.bridge(lang).run(move |server| {
            let info = server.hover(&path, pos.line, pos.column);
            jobs.post(move |state| {
                if state.ws.nav.hover.generation == generation {
                    state.ws.nav.hover.info = info.ok().flatten();
                }
            });
        });
        return;
    }
    let h = &state.ws.nav.hover;
    // A value of an older stop says nothing.
    let value = h.value.as_ref().filter(|_| paused);
    if h.info.is_some() || value.is_some() {
        egui::show_tooltip_at_pointer(&ctx, layer, crate::workspace::wid("ts-quick-info"), |ui| {
            ui.set_max_width(640.0);
            if !problems.is_empty() {
                crate::diagnostics::problems::hover_ui(ui, problems);
                ui.separator();
            }
            if let Some((name, n)) = value {
                crate::debug::variables::hover_ui(ui, name, n);
                if h.info.is_some() {
                    ui.separator();
                }
            }
            let Some(info) = &h.info else { return };
            ui.label(RichText::new(&info.display).monospace().color(theme::T.text_bright));
            if !info.documentation.is_empty() {
                ui.separator();
                ui.label(&info.documentation);
            }
            for (name, text) in info.tags.iter().take(8) {
                ui.label(RichText::new(format!("@{name} {text}")).weak());
            }
        });
    }
}

/// Screen position of the caret, for anchoring the chooser popup after a keyboard shortcut.
pub fn anchor_for(ctx: &Context, editor_rect: egui::Rect) -> Pos2 {
    match ctx.input(|i| i.pointer.hover_pos()) {
        Some(p) if editor_rect.contains(p) => p + egui::vec2(4.0, 12.0),
        _ => editor_rect.left_top() + egui::vec2(80.0, 40.0),
    }
}

#[cfg(test)]
mod tests {
    use super::display_path;
    use std::path::Path;

    #[test]
    fn dependency_paths_are_short() {
        let root = Path::new("/p/repo");
        assert_eq!(display_path(root, Path::new("/p/repo/src/main.rs")), "src/main.rs");
        assert_eq!(display_path(root, Path::new("/p/repo/node_modules/x/index.d.ts")), "node_modules/x/index.d.ts");
        assert_eq!(display_path(root, Path::new("/h/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/egui-0.31.1/src/ui.rs")), "egui-0.31.1/src/ui.rs");
        assert_eq!(display_path(root, Path::new("/r/toolchains/stable/lib/rustlib/src/rust/library/core/src/option.rs")), "library/core/src/option.rs");
        assert_eq!(display_path(root, Path::new("/elsewhere/a.rs")), "/elsewhere/a.rs");
    }
}
