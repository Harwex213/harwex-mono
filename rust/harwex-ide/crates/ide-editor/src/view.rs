use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use egui::text::{LayoutJob, LayoutSection};
use egui::{
    Align, Align2, Button, CursorIcon, Event, EventFilter, FontId, Galley, Id, ImeEvent, Key,
    Layout, Modifiers, Pos2, Rect, ScrollArea, Sense, Stroke, TextFormat, Ui, UiBuilder, Vec2,
    ViewportCommand,
};

use crate::carets::{self, Carets};
use crate::debug_marks::{self, BreakpointLook, DebugMarks, ExecutionLine, GutterColumns, GutterIcon, GutterIconKind, GutterZone};
use crate::document::{Document, EditKind, Position, Selection};
use crate::editing::{self, col_from_display, display_col};
use crate::find::{FindState, MAX_MATCHES};
use crate::find_bar::{self, BarCmd, BarEnv, BarIds, HISTORY_LEN};
use crate::search::{FindOptions, Matcher};
use crate::highlight::{HlKind, Span};
use crate::keys::{self, Reach, Vertical};
use crate::layout::{valid_folds, CaretMoves, Fold, FoldMap, LineMoves, NoWrap, RowLayout};
use crate::occurrences::Occurrences;
use crate::theme::EditorTheme;
use crate::wrap::{DrawnRow, LineRows, RowMoves, SoftWrap, WrapMap};

/// Extra per-line marks drawn in the gutter (git change bars).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GutterMark {
    Added,
    Modified,
    /// Lines were deleted just above this line.
    Deleted,
}

/// How a problem is drawn: a red, orange or grey wave, or a grey dotted line for unused code
/// and hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProblemSeverity {
    Error,
    Warning,
    /// IDEA's "weak warning" (LSP information).
    Weak,
    /// Unused code and hints.
    Unused,
}

impl ProblemSeverity {
    pub const ALL: [ProblemSeverity; 4] = [ProblemSeverity::Error, ProblemSeverity::Warning, ProblemSeverity::Weak, ProblemSeverity::Unused];
}

/// A problem underline in char indices of the current text. The app keeps the list sorted by
/// `start` and shifts it through edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProblemMark {
    pub start: usize,
    pub end: usize,
    pub severity: ProblemSeverity,
}

/// A background behind whole lines (a merge chunk). An empty `lines` range draws a thin bar at
/// the top of line `lines.start` instead: the place where the other side has lines.
#[derive(Clone, Debug, PartialEq)]
pub struct LineBand {
    pub lines: Range<usize>,
    pub fill: egui::Color32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorAction {
    /// Context menu, Cmd+B, Cmd+click.
    GoToDeclaration(Position),
    /// Context menu "Go to Source Definition" (real .js in node_modules).
    GoToSourceDefinition(Position),
    /// Context menu, Cmd+Shift+B.
    GoToTypeDefinition(Position),
    /// Context menu, Alt+F7.
    FindUsages(Position),
    /// Context menu, Cmd+Alt+B.
    GoToImplementation(Position),
    /// Context menu "Rename Symbol…", Shift+F6. Never sent from a read-only editor.
    RenameSymbol(Position),
    /// Context menu "Git > Annotate with Git Blame".
    GitAnnotate,
    /// Context menu "Git > Show History".
    GitShowHistory,
    /// Context menu "Git > Rollback Lines" (only if lines changed).
    GitRollbackLines,
    /// Context menu of a `debuggable` editor. The app owns the shortcuts.
    ToggleBreakpoint(Position),
    RunToCursor(Position),
    EvaluateExpression(Position),
}

pub struct EditorResponse {
    pub changed: bool,
    /// Set when the user picked an item in the editor context menu or used its shortcut.
    pub action: Option<EditorAction>,
    /// The document position under the mouse, for hover info.
    pub hover: Option<Position>,
    /// A click on a git change bar (or a few points beside it), with the line it hit. The line
    /// above a deletion counts too: the mark sits between the two.
    pub gutter_clicked: Option<usize>,
    /// A click on a line number, a breakpoint or the free gutter beside them.
    pub line_number_clicked: Option<(usize, Modifiers)>,
    /// A right click there.
    pub line_number_secondary: Option<usize>,
    /// A click on a run icon.
    pub run_clicked: Option<usize>,
    /// A click on the annotation (blame) column, with the line it hit.
    pub annotation_clicked: Option<usize>,
    /// Caret position after this frame, for the status bar.
    pub cursor: Position,
    pub has_focus: bool,
    /// The text area's response; lets the app attach tooltips or its own popups.
    pub response: egui::Response,
    /// The fold this frame opened: a press on its row, or a caret that moved into it. The view
    /// already dropped it from `EditorState::folds`.
    pub unfolded: Option<Fold>,
}

struct HighlightCache {
    version: (u64, u64),
    lines: Range<usize>,
    spans: Vec<Vec<Span>>,
}

static NEXT_STATE_ID: AtomicU64 = AtomicU64::new(1);

/// Per-tab view state: carets, scroll and render caches.
pub struct EditorState {
    id: u64,
    carets: Carets,
    /// Display column per caret that Up/Down try to keep, so moving through a short line does not
    /// lose it. Empty when no vertical move ran last.
    preferred_cols: Vec<usize>,
    /// Alt+Shift+drag or middle drag: the anchor line and display column of the column selection.
    column_drag: Option<(usize, f32)>,
    /// Alt pressed twice and held: Up and Down clone the caret (IDEA's Clone Caret Above/Below).
    alt_tap: AltTap,
    /// The selections Ctrl+G added, in order, so Ctrl+Shift+G removes the last one.
    occurrences: Vec<Selection>,
    /// The Ctrl+G run started from a word under the caret, so it matches whole words only.
    occurrence_words: bool,
    /// Select All Occurrences waits for the find bar's search to finish.
    select_all_pending: bool,
    /// Scrollbar marks of the carets: the key they were built for and their y fractions.
    caret_marks: (u64, Vec<f32>),
    /// Lines Ctrl+Up/Down asked to scroll by (off macOS), applied on the next layout.
    scroll_lines: isize,
    scroll: Vec2,
    /// The scroll offset the text was drawn with last frame. The scroll area reports its offset
    /// after this frame's wheel input, so during a scroll `scroll` is already one step ahead of
    /// the pixels on screen. Hit tests and the gutter use this one.
    drawn_scroll: Vec2,
    /// The horizontal scrollbar's track as drawn last frame.
    hbar: Option<Rect>,
    viewport: Vec2,
    pending_reveal: Option<Position>,
    /// A scroll position to restore on the next frame (`restore_view`).
    pending_view: Option<ViewState>,
    pending_selection: Option<(Position, Position)>,
    pending_focus: bool,
    dragging: bool,
    /// What the running drag extends by.
    drag_unit: DragUnit,
    /// The presses of the running multi-click.
    click_chain: ClickChain,
    /// A line selection from a third or later press keeps its caret where the user clicked.
    inner: Option<InnerCaret>,
    menu_pos: Position,
    cursor_pos: Position,
    highlight: Option<HighlightCache>,
    /// Line galleys keyed by a hash of their text, spans and style. Keying by content instead of
    /// line number keeps entries valid when lines above are inserted or deleted.
    galleys: HashMap<u64, (Arc<Galley>, u64)>,
    frame: u64,
    geometry: Option<EditorGeometry>,
    /// Measured column advance, keyed by (font size, pixels per point).
    advance: Option<(u32, u32, f32)>,
    /// The galleys drawn last frame, for hit-testing this frame's pointer input against the
    /// glyphs the user actually sees. The vector is reused across frames.
    drawn: Vec<DrawnLine>,
    find: FindState,
    /// A match to scroll into view on the next frame.
    find_scroll: Option<Range<usize>>,
    /// Scrollbar marks of the matches: the key they were built for and their y fractions.
    find_marks: (u64, Vec<f32>),
    /// Scrollbar marks of the problems, per severity, with the key they were built for.
    problem_marks: (u64, Vec<(ProblemSeverity, f32)>),
    /// The layout strategy: soft wrap (plain text, Markdown) or one row per line.
    soft_wrap: bool,
    /// Visual rows per line while soft wrap is on.
    wrap: WrapMap,
    /// The rows drawn last frame while soft wrap is on, for hit tests.
    drawn_rows: Vec<DrawnRow>,
    /// The top line on screen last frame, so a re-wrap or a toggle keeps it in place.
    anchor: Option<Anchor>,
    /// Whether last frame drew wrapped rows.
    drawn_wrap: bool,
    /// Soft wrap: caret heads on a row boundary that sit at the end of the upper row (IDEA's
    /// affinity), with the doc version they were set for.
    lean: (Vec<usize>, u64),
    /// The primary caret as drawn last frame, in screen points. `None` when it was off screen.
    caret_rect: Option<Rect>,
    /// The rect last frame handed to the OS for the input-source indicator and IME windows.
    ime_rect: Option<Rect>,
    /// The IME's uncommitted text (a dead key, a CJK composition), drawn at the caret.
    preedit: String,
    /// The other occurrences of the identifier at the caret (IDEA's identifier under caret).
    usages: Occurrences,
    /// Scrollbar marks of the occurrences: the key they were built for and their y fractions.
    occurrence_marks: (u64, Vec<f32>),
    /// Folded line runs of the unwrapped layout (`set_folds`).
    folds: Vec<Fold>,
    /// The fold placeholder rows drawn last frame: fold index and screen rect.
    fold_rects: Vec<(usize, Rect)>,
    /// The breakpoints and run icons drawn last frame.
    gutter_icons: Vec<(GutterIcon, Rect)>,
}

/// Where an editor is scrolled, in text terms, so a reopened tab lands on the same text even at
/// another width (`EditorState::view_state`, `restore_view`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewState {
    /// The logical line at the top of the viewport, 0-based.
    pub line: usize,
    /// The char column where the top visual row starts. 0 without soft wrap.
    pub column: usize,
    /// Points scrolled past the top of that row.
    pub offset: f32,
    /// Horizontal scroll in points. 0 with soft wrap.
    pub x: f32,
}

/// The line at the top of the viewport: the line, the visual row inside it, the row it had in
/// the content, and the pixels scrolled past that row's top.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    line: usize,
    k: usize,
    row: usize,
    off: f32,
}

#[derive(Clone, Copy)]
struct AltTap {
    held: bool,
    last_press: f64,
    armed: bool,
}

impl Default for AltTap {
    fn default() -> Self {
        AltTap { held: false, last_press: f64::NEG_INFINITY, armed: false }
    }
}

/// A caret drawn inside its selection instead of at its head: the line that a third (or later)
/// press selected, with the caret at the press. `sel` stays the plain selection, so edits, copy,
/// undo and the caret set see a normal line selection. The caret counts only while `sel` is
/// still in the caret set and the text has not changed since (`version`).
#[derive(Clone, Copy, Debug)]
struct InnerCaret {
    sel: Selection,
    at: usize,
    version: u64,
}

/// A drag after a single press extends by chars, after a double press by words, after a triple
/// press by lines. Word and Line hold the range the chain selected on its last press.
#[derive(Clone, Debug)]
enum DragUnit {
    Char,
    Word(Range<usize>),
    Line(Range<usize>),
}

/// The presses of one multi-click (IDEA's model): each press within the double-click interval
/// of the one before and near it. egui's own click count is not used: it counts on release,
/// ignores the position and calls a click "triple" up to twice the interval after the first.
/// The app counts the double clicks of all its widgets with it too (`clicks.rs`).
#[derive(Clone, Copy, Debug)]
pub struct ClickChain {
    count: u32,
    time: f64,
    pos: Pos2,
}

impl Default for ClickChain {
    fn default() -> Self {
        ClickChain { count: 0, time: f64::NEG_INFINITY, pos: Pos2::ZERO }
    }
}

impl ClickChain {
    /// Counts a plain press at `pos` and returns its place in the chain (1, 2, 3, ...).
    pub fn press(&mut self, time: f64, pos: Pos2, delay: f64, max_dist: f32) -> u32 {
        let goes_on = self.count > 0 && time - self.time <= delay && self.pos.distance(pos) <= max_dist;
        self.count = if goes_on { self.count + 1 } else { 1 };
        self.time = time;
        self.pos = pos;
        self.count
    }

    /// A modified press (Shift, Alt, Cmd, middle) ends the chain.
    pub fn reset(&mut self) {
        *self = ClickChain::default();
    }
}

/// The longest distance between two presses of one multi-click, in points.
pub const CHAIN_DIST: f32 = 6.0;

/// The longest pause between the two Alt presses of a double tap.
const ALT_DOUBLE_TAP: f64 = 0.4;

/// The last search of the session, shared by every tab through egui's memory. A bar opened
/// without a selection starts from it, like IDEA.
#[derive(Clone, Default)]
struct LastFind {
    query: String,
    opts: FindOptions,
}

/// Past replacements of the session, newest first, shared by every tab.
#[derive(Clone, Default)]
struct ReplaceHistory(Vec<String>);

fn session_id() -> Id {
    Id::new("ide-editor-find-session")
}

/// One line as drawn last frame.
pub(crate) struct DrawnLine {
    line: usize,
    /// First display column in the galley (non-zero for windows of very long lines).
    window_start: usize,
    galley: Arc<Galley>,
}

/// Where the last frame put things on screen. Tests aim pointer events with it; a popup can
/// anchor at a character.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorGeometry {
    pub text_rect: Rect,
    pub gutter_rect: Rect,
    /// Screen position of line 0, display column 0 (scroll applied).
    pub origin: Pos2,
    pub char_w: f32,
    pub line_h: f32,
    /// Width of the annotation (blame) column at the left of the gutter; 0 when hidden.
    pub annotation_w: f32,
    /// Right end of the line numbers. The run column, when there is one, follows.
    pub numbers_right: f32,
    /// Left edge of the change-mark bars.
    pub mark_x: f32,
    /// Pixels per point the rows were snapped with.
    pub ppp: f32,
}

impl EditorGeometry {
    /// Center of the character cell at `pos` (tabs expanded like the renderer does), for the
    /// unwrapped layout. `EditorState::char_center` works in both layouts.
    pub fn char_center(&self, doc: &Document, pos: Position) -> Pos2 {
        let col = display_col(&doc.line(pos.line), pos.column) as f32;
        Pos2::new(self.origin.x + (col + 0.5) * self.char_w, self.row_center(pos.line))
    }

    /// Screen y of the top of visual row `row`, as drawn. Without soft wrap a row is a line;
    /// with it, `EditorState::visual_row` gives the row of a position.
    pub fn row_top(&self, row: usize) -> f32 {
        row_top(self.origin.y, self.line_h, self.ppp, row as isize)
    }

    /// The visual row whose drawn band holds `y` (the line without soft wrap). Negative above
    /// row 0; past the end is not clamped.
    pub fn line_at(&self, y: f32) -> isize {
        line_at_y(self.origin.y, self.line_h, self.ppp, y)
    }

    fn row_center(&self, line: usize) -> f32 {
        (self.row_top(line) + self.row_top(line + 1)) / 2.0
    }

    /// A point on the change-mark bar of `line`.
    pub fn mark_center(&self, line: usize) -> Pos2 {
        Pos2::new(self.mark_x + MARK_W / 2.0, self.row_center(line))
    }

    /// A point on the line number (or the breakpoint) of `line`.
    pub fn number_center(&self, line: usize) -> Pos2 {
        Pos2::new(self.numbers_right - self.char_w * 1.5, self.row_center(line))
    }

    /// A point inside the annotation column of `line`.
    pub fn annotation_center(&self, line: usize) -> Pos2 {
        Pos2::new(self.gutter_rect.min.x + self.annotation_w / 2.0, self.row_center(line))
    }
}

impl Default for EditorState {
    fn default() -> Self {
        EditorState::new()
    }
}

impl EditorState {
    pub fn new() -> EditorState {
        EditorState {
            id: NEXT_STATE_ID.fetch_add(1, Ordering::Relaxed),
            carets: Carets::default(),
            preferred_cols: Vec::new(),
            column_drag: None,
            alt_tap: AltTap::default(),
            occurrences: Vec::new(),
            occurrence_words: false,
            select_all_pending: false,
            caret_marks: (0, Vec::new()),
            scroll_lines: 0,
            scroll: Vec2::ZERO,
            drawn_scroll: Vec2::ZERO,
            hbar: None,
            viewport: Vec2::new(800.0, 600.0),
            pending_reveal: None,
            pending_view: None,
            pending_selection: None,
            pending_focus: false,
            dragging: false,
            drag_unit: DragUnit::Char,
            click_chain: ClickChain::default(),
            inner: None,
            menu_pos: Position::default(),
            cursor_pos: Position::default(),
            highlight: None,
            galleys: HashMap::new(),
            frame: 0,
            geometry: None,
            advance: None,
            drawn: Vec::new(),
            find: FindState::default(),
            find_scroll: None,
            find_marks: (0, Vec::new()),
            problem_marks: (0, Vec::new()),
            soft_wrap: false,
            wrap: WrapMap::default(),
            drawn_rows: Vec::new(),
            anchor: None,
            drawn_wrap: false,
            lean: (Vec::new(), 0),
            caret_rect: None,
            ime_rect: None,
            preedit: String::new(),
            usages: Occurrences::default(),
            occurrence_marks: (0, Vec::new()),
            folds: Vec::new(),
            fold_rects: Vec::new(),
            gutter_icons: Vec::new(),
        }
    }

    fn editor_id(&self) -> Id {
        Id::new(("ide-editor", self.id))
    }

    /// True when the keyboard focus is on this editor or its find bar.
    pub fn owns_focus(&self, ctx: &egui::Context) -> bool {
        let ids = BarIds::new(self.editor_id());
        ctx.memory(|m| m.focused()).is_some_and(|f| f == self.editor_id() || f == ids.query || f == ids.replace)
    }

    pub fn find(&self) -> &FindState {
        &self.find
    }

    pub fn find_mut(&mut self) -> &mut FindState {
        &mut self.find
    }

    /// Cmd+F (`replace == false`) and Cmd+R: opens the find bar and focuses the query.
    pub fn open_find(&mut self, doc: &Document, replace: bool) {
        self.find.open(doc, self.carets.primary(), replace);
    }

    /// Like `open_find`, with the selection set first (tests and callers without a frame in
    /// between).
    pub fn open_find_with_selection(&mut self, doc: &Document, sel: Selection, replace: bool) {
        let len = doc.len_chars();
        self.carets = Carets::single(Selection::new(sel.anchor.min(len), sel.head.min(len)));
        self.find.open(doc, self.carets.primary(), replace);
    }

    /// Esc: closes the bar and gives the focus back to the text.
    pub fn close_find(&mut self) {
        self.find.close();
        self.pending_focus = true;
    }

    /// Cmd+G, Enter: the next match. Works with the bar closed, with the last query.
    pub fn find_next(&mut self) {
        if self.find.query().is_empty() {
            self.find.seed = true;
        }
        self.find.go_next(self.carets.primary());
    }

    /// Shift+Cmd+G, Shift+Enter: the previous match.
    pub fn find_previous(&mut self) {
        if self.find.query().is_empty() {
            self.find.seed = true;
        }
        self.find.go_prev(self.carets.primary());
    }

    /// Replaces the current match and selects the next one.
    pub fn find_replace(&mut self, doc: &mut Document) {
        self.find.sync_selection(self.carets.primary());
        if let Some(sel) = self.find.replace(doc, self.carets.primary()) {
            self.carets = Carets::single(sel);
        }
        self.apply_find_reveal();
    }

    /// Replaces every match that is not excluded, as one undo step.
    pub fn find_replace_all(&mut self, doc: &mut Document) {
        if let Some(sel) = self.find.replace_all(doc, self.carets.primary()) {
            self.carets = Carets::single(sel);
        }
    }

    /// Excludes the current match from Replace and the counter, and moves on.
    pub fn find_exclude(&mut self, doc: &mut Document) {
        self.find.sync_selection(self.carets.primary());
        self.find.exclude(self.carets.primary());
        self.find.refresh(doc, false);
        self.apply_find_reveal();
    }

    /// Brings the matches up to date (blocking on a worker when `block`) and applies the
    /// navigation that resolved. The view does this every frame; tests call it directly.
    pub fn find_refresh(&mut self, doc: &mut Document, block: bool) {
        self.find.sync_selection(self.carets.primary());
        self.find.refresh(doc, block);
        self.apply_find_reveal();
        if self.select_all_pending && self.find.is_fresh(doc) {
            self.select_all_pending = false;
            self.select_find_matches();
        }
    }

    /// Selects the match the find state wants revealed and returns it for scrolling. With In
    /// Selection on, the selection stays and only the view moves.
    fn apply_find_reveal(&mut self) -> Option<Range<usize>> {
        let r = self.find.reveal.take()?;
        if !self.find.in_selection() {
            self.carets = Carets::single(Selection::new(r.start, r.end));
            self.preferred_cols.clear();
        }
        self.find_scroll = Some(r.clone());
        Some(r)
    }

    /// Screen geometry of the last frame; `None` before the first frame.
    pub fn geometry(&self) -> Option<EditorGeometry> {
        self.geometry
    }

    /// Move the cursor and scroll it to the center.
    pub fn reveal(&mut self, pos: Position) {
        self.pending_reveal = Some(pos);
        self.pending_selection = None;
    }

    /// Caret position as of the last frame.
    pub fn cursor(&self) -> Position {
        self.cursor_pos
    }

    /// The char index of the primary caret as drawn. It differs from `selection().head` only
    /// for a line selection made by a third click, where the caret stays at the click.
    pub fn caret_char(&self, doc: &Document) -> usize {
        let p = self.carets.primary();
        self.shown_head(self.live_inner(doc), &p)
    }

    /// The inner caret, if it still applies to the current text and caret set.
    fn live_inner(&self, doc: &Document) -> Option<(Selection, usize)> {
        let ic = self.inner?;
        if ic.version != doc.version() || ic.at > doc.len_chars() {
            return None;
        }
        self.carets.touching(ic.sel.range()).contains(&ic.sel).then_some((ic.sel, ic.at))
    }

    /// Where the caret of `s` is drawn and where moves start from.
    fn shown_head(&self, inner: Option<(Selection, usize)>, s: &Selection) -> usize {
        match inner {
            Some((sel, at)) if sel == *s => at,
            _ => s.head,
        }
    }

    /// Raw selection of the primary caret in char indices, as of the last frame.
    pub fn selection(&self) -> Selection {
        self.carets.primary()
    }

    /// Every caret and selection, sorted by position.
    pub fn carets(&self) -> &Carets {
        &self.carets
    }

    /// Replaces every caret (tests, scripted edits). Out-of-range selections are clamped on
    /// the next frame.
    pub fn set_carets(&mut self, carets: Carets) {
        self.carets = carets;
        self.lean.0.clear();
        self.inner = None;
        self.preferred_cols.clear();
        self.occurrences.clear();
    }

    /// Ctrl+G (IDEA's Add Selection for Next Occurrence). A bare caret selects its word first;
    /// then each press adds the next occurrence of the primary selection, wrapping at the end.
    pub fn add_next_occurrence(&mut self, doc: &Document) {
        let p = self.carets.primary();
        if p.is_empty() {
            let Some(w) = doc.word_at(doc.char_to_position(p.head)) else { return };
            let r = doc.position_to_char(w.start)..doc.position_to_char(w.end);
            self.carets.set_primary(Selection::new(r.start, r.end));
            self.occurrences = vec![self.carets.primary()];
            self.occurrence_words = true;
            self.preferred_cols.clear();
            return;
        }
        if self.occurrences.last() != Some(&p) {
            // A new run: the selection was made by hand.
            self.occurrences = vec![p];
            self.occurrence_words = false;
        }
        let query = doc.slice(p.range());
        let Some(matcher) = occurrence_matcher(&query, self.occurrence_words) else { return };
        let taken = |r: &Range<usize>| self.carets.all().iter().any(|s| s.range() == *r);
        let Some(r) = next_occurrence(doc, &matcher, p.end(), &taken) else { return };
        let sel = Selection::new(r.start, r.end);
        self.carets.push(sel);
        self.occurrences.push(sel);
        self.preferred_cols.clear();
        self.find_scroll = Some(r);
    }

    /// Ctrl+Shift+G: removes the occurrence Ctrl+G added last.
    pub fn remove_last_occurrence(&mut self) {
        if !self.carets.is_multi() {
            return;
        }
        let p = self.carets.primary();
        self.carets.remove(self.carets.primary_index());
        if self.occurrences.last() == Some(&p) {
            self.occurrences.pop();
        }
        // The primary goes back to the occurrence added before it.
        if let Some(prev) = self.occurrences.last() {
            if let Some(i) = self.carets.all().iter().position(|s| s == prev) {
                let mut v = self.carets.all().to_vec();
                let sel = v.remove(i);
                v.push(sel);
                let n = v.len();
                self.carets = Carets::from_vec(v, n - 1);
            }
        }
        self.preferred_cols.clear();
        self.find_scroll = Some(self.carets.primary().range());
    }

    /// Ctrl+Cmd+G (IDEA's Select All Occurrences). With the find bar open it selects every match
    /// of the query that is not excluded and closes the bar. Otherwise it selects every
    /// occurrence of the word under the caret or of the selection.
    pub fn select_all_occurrences(&mut self, doc: &mut Document) {
        self.pending_focus = true;
        if self.find.is_open() && !self.find.query().is_empty() {
            self.find.refresh(doc, false);
            if self.find.is_fresh(doc) {
                self.select_find_matches();
            } else {
                self.select_all_pending = true;
            }
            return;
        }
        let p = self.carets.primary();
        let (range, words) = if p.is_empty() {
            let Some(w) = doc.word_at(doc.char_to_position(p.head)) else { return };
            (doc.position_to_char(w.start)..doc.position_to_char(w.end), true)
        } else {
            (p.range(), false)
        };
        let query = doc.slice(range.clone());
        let Some(matcher) = occurrence_matcher(&query, words) else { return };
        let (found, _) = matcher.find(&doc.text(), 0, MAX_MATCHES);
        let primary = found.iter().position(|r| *r == range).unwrap_or(0);
        let sels = found.into_iter().map(|r| Selection::new(r.start, r.end)).collect();
        self.carets = Carets::from_vec(sels, primary);
        self.occurrences.clear();
        self.preferred_cols.clear();
    }

    fn select_find_matches(&mut self) {
        let caret = self.carets.primary().start();
        let sels: Vec<Selection> =
            self.find.matches().iter().filter(|m| !m.excluded).map(|m| Selection::new(m.range.start, m.range.end)).collect();
        if sels.is_empty() {
            return;
        }
        let primary = sels.iter().position(|s| s.start() >= caret).unwrap_or(0);
        self.carets = Carets::from_vec(sels, primary);
        self.occurrences.clear();
        self.preferred_cols.clear();
        self.close_find();
    }

    /// Double Alt + Up/Down (IDEA's Clone Caret Above/Below): a new primary caret one line
    /// above or below the primary, at the same display column.
    pub fn clone_caret(&mut self, doc: &Document, up: bool) {
        let head = self.caret_char(doc);
        let pos = doc.char_to_position(head);
        if (up && pos.line == 0) || (!up && pos.line + 1 >= doc.line_count()) {
            return;
        }
        let want = self.preferred_cols.get(self.carets.primary_index()).copied().unwrap_or_else(|| display_col(&doc.line(pos.line), pos.column));
        let to = editing::vertical(doc, head, if up { -1 } else { 1 }, want);
        self.carets.push(Selection::caret(to));
        // Every caret keeps the column, so the next clone lines up.
        self.preferred_cols = vec![want; self.carets.len()];
        self.find_scroll = Some(to..to);
    }

    /// Selects from `anchor` to `head` on the next frame, without scrolling.
    pub fn set_selection(&mut self, anchor: Position, head: Position) {
        self.pending_selection = Some((anchor, head));
    }

    /// Gives the editor keyboard focus on the next frame (e.g. after opening a tab).
    pub fn request_focus(&mut self) {
        self.pending_focus = true;
    }

    /// The horizontal scrollbar's track as drawn last frame; `None` while every line fits.
    /// The primary caret as drawn last frame, in screen points; `None` when it was off screen.
    pub fn caret_rect(&self) -> Option<Rect> {
        self.caret_rect
    }

    /// The rect last frame passed to `PlatformOutput::ime` (the caret, or the nearest text-area
    /// edge while the caret is scrolled away); `None` while the editor had no focus.
    pub fn ime_rect(&self) -> Option<Rect> {
        self.ime_rect
    }

    /// The occurrences of the identifier at the caret or in the selection, sorted char ranges,
    /// as of the last frame. Empty when nothing is highlighted (no identifier, or it occurs
    /// only once). The identifier's own range is in the list but is not painted.
    pub fn occurrences(&self) -> &[Range<usize>] {
        self.usages.shown()
    }

    /// The occurrence search stopped at `MAX_OCCURRENCES`.
    pub fn occurrences_capped(&self) -> bool {
        self.usages.is_capped()
    }

    /// The scrollbar marks of the occurrences drawn last frame, as y offsets from the top of
    /// the text area.
    pub fn occurrence_marks(&self) -> &[f32] {
        if self.usages.shown().is_empty() {
            &[]
        } else {
            &self.occurrence_marks.1
        }
    }

    /// The IME's uncommitted text, drawn at the caret until the IME commits or drops it.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    pub fn hbar_rect(&self) -> Option<Rect> {
        self.hbar
    }

    pub fn scroll_offset(&self) -> Vec2 {
        self.scroll
    }

    /// The scroll position as drawn last frame; `None` before the first frame. The app keeps
    /// it for a closed tab. `doc` must be the text this view drew.
    pub fn view_state(&self, doc: &Document) -> Option<ViewState> {
        let a = self.anchor?;
        let line = a.line.min(doc.line_count().saturating_sub(1));
        let column = if self.drawn_wrap && a.k > 0 && self.wrap.cols() > 0 {
            // Computed here, not per frame: closing a tab is rare, drawing is the hot path.
            let rows = LineRows::new(&doc.line(line), self.wrap.cols());
            rows.starts[a.k.min(rows.count() - 1)].char
        } else {
            0
        };
        Some(ViewState { line, column, offset: a.off, x: if self.drawn_wrap { 0.0 } else { self.drawn_scroll.x } })
    }

    /// Scrolls to `v` on the next frame, before anything is drawn, so the view never shows
    /// another offset first. It wins over `reveal`'s scroll; the caret still moves.
    pub fn restore_view(&mut self, v: ViewState) {
        self.pending_view = Some(v);
    }

    /// Drops render caches, e.g. after changing fonts.
    pub fn clear_caches(&mut self) {
        self.highlight = None;
        self.galleys.clear();
        self.advance = None;
        self.drawn.clear();
        self.drawn_rows.clear();
        self.wrap.reset();
    }

    /// Soft wrap: long lines break into visual rows at the editor's width. The app turns it
    /// on for plain text and Markdown (`Language::soft_wraps`); the context menu toggles it.
    /// It takes effect on the next frame, with the top line kept in place.
    pub fn set_soft_wrap(&mut self, on: bool) {
        if self.soft_wrap != on {
            self.soft_wrap = on;
            self.wrap.reset();
        }
    }

    pub fn soft_wrap(&self) -> bool {
        self.soft_wrap
    }

    /// False while a sweep still counts the rows of lines off screen (a big file just opened,
    /// toggled or resized). The view asks for frames until it is done.
    pub fn wrap_settled(&self) -> bool {
        !self.wrap.sweeping()
    }

    /// The row width in display columns that the last frame wrapped at; `None` when it drew
    /// one row per line.
    pub fn wrap_cols(&self) -> Option<usize> {
        self.drawn_wrap.then(|| self.wrap.cols())
    }

    /// The visual row of `pos` as drawn last frame. Without soft wrap it is the line.
    pub fn visual_row(&self, doc: &Document, pos: Position) -> usize {
        if !self.drawn_wrap {
            return FoldMap { folds: &self.folds }.row_of_line(pos.line);
        }
        let text = doc.line(pos.line);
        let rows = LineRows::new(&text, self.wrap.cols());
        self.wrap.row_of_line(pos.line) + rows.row_of(pos.column)
    }

    /// Center of the character cell at `pos` as drawn last frame, in both layouts. `None`
    /// before the first frame.
    pub fn char_center(&self, doc: &Document, pos: Position) -> Option<Pos2> {
        let g = self.geometry?;
        if !self.drawn_wrap {
            let c = g.char_center(doc, pos);
            return Some(Pos2::new(c.x, g.row_center(FoldMap { folds: &self.folds }.row_of_line(pos.line))));
        }
        let text = doc.line(pos.line);
        let rows = LineRows::new(&text, self.wrap.cols());
        let k = rows.row_of(pos.column);
        let d = rows.display_col(&text, k, pos.column) - rows.starts[k].col;
        let row = self.wrap.row_of_line(pos.line) + k;
        let x = match self.drawn_rows.iter().find(|r| r.line == pos.line && r.row == k) {
            Some(r) => g.origin.x + r.x + galley_col_x(&r.galley, d, g.char_w, g.ppp),
            None => g.origin.x + (rows.x_offset(k) + d) as f32 * g.char_w,
        };
        Some(Pos2::new(x + g.char_w / 2.0, g.row_center(row)))
    }

    /// Folds line runs: each hides behind one row that shows its label (the merge window's
    /// unchanged lines). Only the unwrapped layout folds; soft wrap ignores the list. The view
    /// keeps the folds that fit the text, sorted and not overlapping.
    pub fn set_folds(&mut self, folds: Vec<Fold>) {
        if self.folds != folds {
            self.folds = folds;
        }
    }

    pub fn folds(&self) -> &[Fold] {
        &self.folds
    }

    /// The fold placeholder rows drawn last frame, as (index into `folds()`, screen rect).
    pub fn fold_rects(&self) -> &[(usize, Rect)] {
        &self.fold_rects
    }

    /// The breakpoints and run icons drawn last frame with their screen rects, e.g. to open a
    /// menu at one.
    pub fn gutter_icons(&self) -> &[(GutterIcon, Rect)] {
        &self.gutter_icons
    }

    /// Screen y of the top and the bottom of the row that holds `line`, as drawn last frame
    /// (a folded line gives its fold's row). `None` before the first frame. Unwrapped layout.
    pub fn line_span(&self, line: usize) -> Option<(f32, f32)> {
        let g = self.geometry?;
        let row = FoldMap { folds: &self.folds }.row_of_line(line);
        Some((g.row_top(row), g.row_top(row + 1)))
    }

    /// Moves the primary caret and drops the others (a plain click).
    fn set_head(&mut self, idx: usize, extend: bool) {
        let mut p = self.carets.primary();
        p.head = idx;
        if !extend {
            p.anchor = idx;
        }
        self.carets = Carets::single(p);
    }
}

pub struct EditorView<'a> {
    doc: &'a mut Document,
    state: &'a mut EditorState,
    marks: &'a [(usize, GutterMark)],
    annotations: &'a [String],
    problems: &'a [ProblemMark],
    theme: Option<&'a EditorTheme>,
    font_size: f32,
    read_only: bool,
    bands: &'a [LineBand],
    name: Option<&'a str>,
    debug: DebugMarks<'a>,
    debuggable: bool,
    debug_paused: bool,
}

const MARK_W: f32 = 5.0;
/// Height of the horizontal scrollbar at the bottom of the text area.
const HBAR_H: f32 = 9.0;
/// Room left for egui's floating vertical bar at the right end of the horizontal one.
const VBAR_W: f32 = 10.0;
const HBAR_MIN_THUMB: f32 = 24.0;

#[derive(Clone, Copy)]
struct HBar {
    track: Rect,
    thumb: Rect,
}

/// The horizontal scrollbar, or `None` when the text fits the view (or soft wrap is on, which
/// passes `max_x == 0`).
fn hbar_geometry(text_rect: Rect, view_w: f32, content_w: f32, sx: f32, max_x: f32) -> Option<HBar> {
    if max_x <= 0.0 {
        return None;
    }
    let track = Rect::from_min_max(Pos2::new(text_rect.left(), text_rect.bottom() - HBAR_H), Pos2::new(text_rect.right() - VBAR_W, text_rect.bottom()));
    let thumb_w = (track.width() * view_w / content_w).clamp(HBAR_MIN_THUMB.min(track.width()), track.width());
    let x = track.left() + (track.width() - thumb_w) * (sx / max_x).clamp(0.0, 1.0);
    Some(HBar { track, thumb: Rect::from_min_size(Pos2::new(x, track.top()), Vec2::new(thumb_w, HBAR_H)) })
}
const TEXT_PAD: f32 = 6.0;
/// Lines longer than this (in display columns) are laid out in windows around the visible part.
const LONG_LINE: usize = 2000;
const LONG_LINE_WINDOW: usize = 1024;

enum MenuCmd {
    Action(EditorAction),
    Cut,
    Copy,
    Paste,
    Comment,
    SoftWrap,
}

impl<'a> EditorView<'a> {
    pub fn new(doc: &'a mut Document, state: &'a mut EditorState) -> Self {
        EditorView { doc, state, marks: &[], annotations: &[], problems: &[], theme: None, font_size: 13.0, read_only: false, bands: &[], name: None, debug: DebugMarks::default(), debuggable: false, debug_paused: false }
    }

    /// Problems to underline and to mark on the scrollbar, sorted by `start`.
    pub fn problems(mut self, problems: &'a [ProblemMark]) -> Self {
        self.problems = problems;
        self
    }

    pub fn gutter_marks(mut self, marks: &'a [(usize, GutterMark)]) -> Self {
        self.marks = marks;
        self
    }

    /// Per-line text for an annotation column (git blame), indexed by line. Empty hides it.
    pub fn annotations(mut self, annotations: &'a [String]) -> Self {
        self.annotations = annotations;
        self
    }

    pub fn theme(mut self, theme: &'a EditorTheme) -> Self {
        self.theme = Some(theme);
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    /// Ignores every edit (typing, paste, cut, undo, Git rollback stays the app's business).
    /// Navigation, selection, copy and the context-menu actions keep working.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Backgrounds behind whole lines, sorted by `lines.start` (unwrapped layout only).
    pub fn line_bands(mut self, bands: &'a [LineBand]) -> Self {
        self.bands = bands;
        self
    }

    /// The name in the accessibility labels (`Editor <name>`) instead of the file name, for
    /// views that show the same file side by side.
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }

    /// Breakpoints, sorted by line, one per line. A dot takes the place of the line number.
    pub fn breakpoints(mut self, breakpoints: &'a [(usize, BreakpointLook)]) -> Self {
        self.debug.breakpoints = breakpoints;
        self
    }

    /// Mute Breakpoints: all of them are drawn grey.
    pub fn breakpoints_muted(mut self, muted: bool) -> Self {
        self.debug.muted = muted;
        self
    }

    /// The lines with a run icon, sorted. The icons have a column of their own, which is there
    /// only while the slice has a line.
    pub fn run_lines(mut self, lines: &'a [usize]) -> Self {
        self.debug.run_lines = lines;
        self
    }

    /// The line the program stands at. The app scrolls to it with `EditorState::reveal`.
    pub fn execution_line(mut self, line: Option<ExecutionLine>) -> Self {
        self.debug.execution = line;
        self
    }

    /// Text after the end of lines (values of variables), sorted by line, one per line. It is
    /// only painted: carets, clicks, copy and the scroll range do not know it.
    pub fn line_hints(mut self, hints: &'a [(usize, String)]) -> Self {
        self.debug.hints = hints;
        self
    }

    /// Adds the debugger's items to the context menu, also in a read-only editor.
    pub fn debuggable(mut self, debuggable: bool) -> Self {
        self.debuggable = debuggable;
        self
    }

    /// A debugged program is paused. "Run to Cursor" and "Evaluate Expression…" need one, so
    /// they are disabled otherwise.
    pub fn debug_paused(mut self, paused: bool) -> Self {
        self.debug_paused = paused;
        self
    }

    pub fn show(self, ui: &mut Ui) -> EditorResponse {
        let EditorView { doc, state, marks, annotations, problems, theme, font_size, read_only, bands, name: name_override, debug, debuggable, debug_paused } = self;
        let default_theme;
        let theme = match theme {
            Some(t) => t,
            None => {
                default_theme = EditorTheme::default();
                &default_theme
            }
        };
        state.frame += 1;

        let font = FontId::monospace(font_size);
        let ppp = ui.ctx().pixels_per_point();
        let char_w = match state.advance {
            Some((size, p, w)) if size == font_size.to_bits() && p == ppp.to_bits() => w,
            _ => {
                let w = ui.fonts(|f| column_advance(f, &font));
                state.advance = Some((font_size.to_bits(), ppp.to_bits(), w));
                w
            }
        };
        let row_h = ui.fonts(|f| f.row_height(&font));
        let line_h = (row_h * 1.25).round();

        // External edits (rollback, reload) can shrink the text under a stale selection.
        state.carets.clamp(doc.len_chars());
        if state.pending_selection.is_some() || state.pending_reveal.is_some() {
            state.lean.0.clear();
        }
        if let Some((a, h)) = state.pending_selection.take() {
            state.carets = Carets::single(Selection::new(doc.position_to_char(a), doc.position_to_char(h)));
            state.inner = None;
        }

        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let id = state.editor_id();
        let version_before = doc.version();

        // The find bar takes the top of the editor. Its actions run before the text handles
        // input, so a Replace shows in this frame.
        let bar_ids = BarIds::new(id);
        if state.find.seed {
            let last = ui.data(|d| d.get_temp::<LastFind>(session_id())).unwrap_or_default();
            state.find.seed_from(&last.query, &last.opts);
        }
        state.find.sync_selection(state.carets.primary());
        let mut rect = full;
        if state.find.is_open() {
            let fresh = state.find.is_fresh(doc);
            let history = ui.data(|d| d.get_temp::<ReplaceHistory>(session_id())).unwrap_or_default();
            let h = find_bar::height(&state.find, read_only).min(full.height());
            let bar_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), h));
            rect.min.y += h;
            let env = BarEnv { theme, read_only, fresh, history: &history.0 };
            let cmds = find_bar::show(ui, bar_rect, &mut state.find, &bar_ids, &env);
            for cmd in cmds {
                match cmd {
                    BarCmd::Next => state.find.go_next(state.carets.primary()),
                    BarCmd::Prev => state.find.go_prev(state.carets.primary()),
                    BarCmd::SelectAll => state.select_all_occurrences(doc),
                    BarCmd::Replace if !read_only => state.find_replace(doc),
                    BarCmd::ReplaceAll if !read_only => state.find_replace_all(doc),
                    BarCmd::Exclude => state.find_exclude(doc),
                    BarCmd::Close => state.close_find(),
                    BarCmd::Replace | BarCmd::ReplaceAll => {}
                }
            }
        }
        if let Some(r) = state.find.used_replacement.take().filter(|r| !r.is_empty()) {
            ui.data_mut(|d| {
                let h = d.get_temp_mut_or_default::<ReplaceHistory>(session_id());
                h.0.retain(|x| x != &r);
                h.0.insert(0, r);
                h.0.truncate(HISTORY_LEN);
            });
        }
        if state.find.is_open() && !state.find.query().is_empty() {
            ui.data_mut(|d| {
                let last = d.get_temp_mut_or_default::<LastFind>(session_id());
                if last.query != state.find.query() || &last.opts != state.find.options() {
                    *last = LastFind { query: state.find.query().to_string(), opts: state.find.options().clone() };
                }
            });
        }
        ui.painter().rect_filled(rect, 0.0, theme.background);

        let line_count = doc.line_count();
        let digits = line_count.to_string().len().max(2) as f32;
        let ann_chars = annotations.iter().map(|a| a.chars().count()).max().unwrap_or(0).min(40);
        let ann_w = if ann_chars > 0 { (ann_chars as f32 + 2.0) * char_w } else { 0.0 };
        let numbers_w = (digits + 2.0) * char_w;
        let run_w = debug_marks::run_column(&debug, font_size);
        let gutter_w = ann_w + numbers_w + run_w + MARK_W + 6.0;
        let gutter_rect = Rect::from_min_size(rect.min, Vec2::new(gutter_w, rect.height()));
        let numbers_right = gutter_rect.min.x + ann_w + numbers_w;
        let columns = GutterColumns { numbers_left: gutter_rect.min.x + ann_w, numbers_right, mark_x: numbers_right + run_w + 1.0 };
        let text_rect = Rect::from_min_max(Pos2::new(rect.min.x + gutter_w, rect.min.y), rect.max);

        let resp = ui.interact(text_rect, id, Sense::click_and_drag());
        let gutter_resp = ui.interact(gutter_rect, id.with("gutter"), Sense::click());
        // Accessibility names, which UI tests also use to find the editor.
        let name = match name_override {
            Some(n) => n.to_string(),
            None => doc.path().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, format!("Editor {name}")));
        gutter_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, format!("Gutter {name}")));

        let mut out_action = None;
        let mut gutter_clicked = None;
        let mut annotation_clicked = None;
        let mut line_number_clicked = None;
        let mut line_number_secondary = None;
        let mut run_clicked = None;
        let mut caret_moved = false;

        if std::mem::take(&mut state.pending_focus) {
            resp.request_focus();
        }

        let modifiers = ui.input(|i| i.modifiers);
        let origin = text_rect.min + Vec2::new(TEXT_PAD, 0.0) - state.drawn_scroll;
        let drawn = std::mem::take(&mut state.drawn);
        let drawn_rows = std::mem::take(&mut state.drawn_rows);
        let wrappable = crate::wrap::allowed(doc.language());
        let wrap_on = state.soft_wrap && wrappable;
        let wrap_map = RefCell::new(std::mem::take(&mut state.wrap));
        let wrap_cols = wrap_cols(text_rect.width(), char_w);
        // Folds belong to the unwrapped layout; soft wrap keeps them for later.
        let mut folds = std::mem::take(&mut state.folds);
        let kept_folds = if wrap_on {
            std::mem::take(&mut folds)
        } else {
            valid_folds(&mut folds, line_count);
            Vec::new()
        };
        let fold_map = FoldMap { folds: &folds };
        let mut unfold: Option<usize> = None;
        // Hit tests aim at what the last frame drew, in the layout it drew with.
        let no_wrap = NoWrap { origin, line_h, ppp, char_w, line_count, drawn: &drawn, folds: fold_map };
        let soft = SoftWrap { map: &wrap_map, drawn: &drawn_rows, origin, line_h, ppp, char_w, lean: Cell::new(false) };
        let layout: &dyn RowLayout = if state.drawn_wrap { &soft } else { &no_wrap };
        let line_moves = LineMoves { folds: fold_map };
        let lean_in = if wrap_on && state.lean.1 == doc.version() { std::mem::take(&mut state.lean.0) } else { Vec::new() };
        let row_moves = RowMoves { cols: wrap_cols, map: &wrap_map, lean_in: RefCell::new(lean_in), lean_out: RefCell::new(Vec::new()) };
        let moves: &dyn CaretMoves = if wrap_on { &row_moves } else { &line_moves };
        let hit = |doc: &Document, p: Pos2| -> usize { layout.hit(doc, p) };

        // Mouse. The caret moves on press, not on release, so drag-select starts where the
        // button went down.
        // A late frame can carry several presses (both clicks of a fast double click), so
        // every press of the frame counts, in order, at its own position.
        let (presses, down, middle_down, pointer, now) = ui.input(|i| {
            // (position, middle button)
            let presses: Vec<(Pos2, bool)> = i
                .events
                .iter()
                .filter_map(|e| match e {
                    Event::PointerButton { pos, button: b @ (egui::PointerButton::Primary | egui::PointerButton::Middle), pressed: true, .. } => {
                        Some((*pos, *b == egui::PointerButton::Middle))
                    }
                    _ => None,
                })
                .collect();
            (presses, i.pointer.primary_down(), i.pointer.button_down(egui::PointerButton::Middle), i.pointer.interact_pos(), i.time)
        });
        let delay = ui.ctx().options(|o| o.input_options.max_double_click_delay);
        for (p, middle_pressed) in presses {
            if resp.hovered() && text_rect.contains(p) {
                resp.request_focus();
                // A press on a fold's row opens the fold and places no caret.
                if let Some(i) = (!state.drawn_wrap).then(|| no_wrap.fold_at(p.y)).flatten() {
                    unfold = Some(i);
                    state.click_chain.reset();
                    continue;
                }
                let idx = hit(doc, p);
                // A press past the end of a wrapped row keeps the caret at that row's end.
                let leans = layout.leans();
                let plain = !middle_pressed && !modifiers.shift && !modifiers.alt && !modifiers.command;
                let count = if plain {
                    state.click_chain.press(now, p, delay, CHAIN_DIST)
                } else {
                    state.click_chain.reset();
                    1
                };
                if middle_pressed || (modifiers.alt && modifiers.shift) {
                    state.column_drag = Some(layout.cell(doc, p));
                    state.dragging = false;
                } else if modifiers.alt && !modifiers.command {
                    state.carets.toggle(idx);
                    state.dragging = false;
                    if leans {
                        row_moves.lean_in.borrow_mut().push(idx);
                    }
                } else if count == 1 {
                    state.set_head(idx, modifiers.shift);
                    *row_moves.lean_in.borrow_mut() = if leans { vec![idx] } else { Vec::new() };
                    state.inner = None;
                    state.drag_unit = DragUnit::Char;
                    state.dragging = !modifiers.command;
                } else {
                    // IDEA: the second press selects the word, every later press of the same
                    // chain the whole line. Acting on the press keeps the selection while the
                    // button is down, so the chain never shows a bare caret in between.
                    let r = if count == 2 { editing::word_range(doc, idx) } else { line_range(doc, layout.line_under(doc, p.y)) };
                    let sel = Selection::new(r.start, r.end);
                    state.carets = Carets::single(sel);
                    // The line keeps its caret at the click, so each later press of the chain
                    // moves only the caret.
                    state.inner = (count > 2).then_some(InnerCaret { sel, at: idx, version: doc.version() });
                    state.drag_unit = if count == 2 { DragUnit::Word(r) } else { DragUnit::Line(r) };
                    state.dragging = true;
                }
                state.preferred_cols.clear();
                state.occurrences.clear();
                doc.seal_undo_group();
            }
        }
        if let Some((line0, col0)) = state.column_drag {
            if down || middle_down {
                if let Some(p) = pointer {
                    let (line1, col1) = layout.cell(doc, p);
                    state.carets = column_selection(doc, line0, col0, line1, col1);
                    if !text_rect.contains(p) {
                        caret_moved = true;
                        ui.ctx().request_repaint();
                    }
                }
            } else {
                state.column_drag = None;
            }
        }
        if state.dragging {
            if down {
                if let Some(p) = pointer {
                    let idx = hit(doc, p);
                    let old = state.carets.primary();
                    let sel = match &state.drag_unit {
                        DragUnit::Char => Selection::new(old.anchor, idx),
                        DragUnit::Word(r0) => span_units(r0, editing::word_range(doc, idx)),
                        DragUnit::Line(r0) => span_units(r0, line_range(doc, layout.line_under(doc, p.y))),
                    };
                    if sel != old {
                        state.carets = Carets::single(sel);
                        state.inner = None;
                    }
                    if !text_rect.contains(p) {
                        caret_moved = true;
                        ui.ctx().request_repaint();
                    }
                }
            } else {
                state.dragging = false;
            }
        }
        if resp.clicked() && modifiers.command {
            if let Some(p) = resp.interact_pointer_pos() {
                let idx = hit(doc, p);
                state.carets = Carets::single(Selection::caret(idx));
                state.inner = None;
                out_action = Some(EditorAction::GoToDeclaration(doc.char_to_position(idx)));
            }
        }
        if resp.secondary_clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                resp.request_focus();
                let idx = hit(doc, p);
                // Like IDEA: keep the selections when right-clicking inside one, so "Copy" works.
                let inside = state.carets.all().iter().any(|s| !s.is_empty() && s.start() <= idx && idx <= s.end());
                if !inside {
                    state.carets = Carets::single(Selection::caret(idx));
                    state.inner = None;
                }
                state.menu_pos = doc.char_to_position(idx);
                state.preferred_cols.clear();
            }
        }
        let gutter_secondary = gutter_resp.secondary_clicked();
        if gutter_resp.clicked() || gutter_secondary {
            if let Some((p, line)) = gutter_resp.interact_pointer_pos().and_then(|p| Some((p, layout.gutter_line(doc, p.y)?))) {
                // A fold's row stands for many lines, so it has no number, bar or icon to hit.
                let folded = !state.drawn_wrap && no_wrap.fold_at(p.y).is_some();
                let has_bar = marks.iter().any(|&(l, m)| l == line || (m == GutterMark::Deleted && l == line + 1));
                match columns.zone(p.x, has_bar, debug.runs(line)) {
                    GutterZone::Annotation if !gutter_secondary => annotation_clicked = Some(line),
                    GutterZone::Annotation => {}
                    _ if folded => {}
                    GutterZone::ChangeBar if !gutter_secondary => gutter_clicked = Some(line),
                    GutterZone::ChangeBar => {}
                    GutterZone::Number | GutterZone::Run if gutter_secondary => line_number_secondary = Some(line),
                    GutterZone::Number => line_number_clicked = Some((line, modifiers)),
                    GutterZone::Run => run_clicked = Some(line),
                }
            }
        }

        // Keyboard.
        let has_focus = resp.has_focus();
        if has_focus {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                )
            });
            let page = ((state.viewport.y / line_h) as usize).saturating_sub(1).max(1);
            // Alt pressed twice and held arms Clone Caret Above/Below.
            let now = ui.input(|i| i.time);
            let tap = &mut state.alt_tap;
            if modifiers.alt && !tap.held {
                tap.armed = now - tap.last_press < ALT_DOUBLE_TAP;
                tap.last_press = now;
            } else if !modifiers.alt {
                tap.armed = false;
            }
            tap.held = modifiers.alt;
            let events = ui.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    Event::Key { key: Key::Escape, pressed: true, .. } if state.find.is_open() => {
                        state.close_find();
                    }
                    Event::Key { key: key @ (Key::ArrowUp | Key::ArrowDown), pressed: true, modifiers: m, .. }
                        if state.alt_tap.armed && m.alt && !m.shift && !m.command =>
                    {
                        state.clone_caret(doc, key == Key::ArrowUp);
                        // Alt stays armed while held; a later press starts a new double tap.
                        state.alt_tap.last_press = f64::NEG_INFINITY;
                        caret_moved = true;
                    }
                    Event::Text(t) => {
                        if read_only || modifiers.command || modifiers.ctrl || t.is_empty() {
                            continue;
                        }
                        let single = t.chars().count() == 1;
                        row_moves.lean_in.borrow_mut().clear();
                        carets::edit_each(doc, &mut state.carets, |doc, sel, _| {
                            if single {
                                editing::type_char(doc, sel, &t);
                            } else {
                                insert_other(doc, sel, &t);
                            }
                        });
                        state.preferred_cols.clear();
                        caret_moved = true;
                    }
                    // macOS sends a dead key or a CJK composition as preedit text and the result
                    // as one commit; plain typing still arrives as `Event::Text`.
                    Event::Ime(ImeEvent::Preedit(t)) if !read_only => {
                        state.preedit = t;
                    }
                    Event::Ime(ImeEvent::Commit(t)) => {
                        state.preedit.clear();
                        if read_only || t.is_empty() || t == "\n" || t == "\r" {
                            continue;
                        }
                        row_moves.lean_in.borrow_mut().clear();
                        // A dead key's one char types like a key; a composition is one step.
                        let single = t.chars().count() == 1;
                        carets::edit_each(doc, &mut state.carets, |doc, sel, _| {
                            if single {
                                editing::type_char(doc, sel, &t);
                            } else {
                                insert_other(doc, sel, &t);
                            }
                        });
                        state.preferred_cols.clear();
                        caret_moved = true;
                    }
                    Event::Ime(ImeEvent::Disabled) => state.preedit.clear(),
                    Event::Copy => {
                        ui.ctx().copy_text(carets::copy_text(doc, &state.carets));
                    }
                    Event::Cut if read_only => {
                        ui.ctx().copy_text(carets::copy_text(doc, &state.carets));
                    }
                    Event::Cut => {
                        ui.ctx().copy_text(carets::cut(doc, &mut state.carets));
                        caret_moved = true;
                    }
                    Event::Paste(_) if read_only => {}
                    Event::Paste(t) => {
                        row_moves.lean_in.borrow_mut().clear();
                        carets::paste(doc, &mut state.carets, &t);
                        caret_moved = true;
                    }
                    Event::Key { key, pressed: true, modifiers: m, .. } => {
                        // Any other key between the two Alt taps cancels the double tap.
                        state.alt_tap.last_press = f64::NEG_INFINITY;
                        if read_only && is_edit_key(key, m) {
                            continue;
                        }
                        let before = state.carets.clone();
                        if let Some(action) = on_key(doc, state, key, m, page, moves) {
                            out_action = Some(action);
                        }
                        // A key that moved the carets sets their side anew.
                        let out = std::mem::take(&mut *row_moves.lean_out.borrow_mut());
                        if state.carets != before {
                            *row_moves.lean_in.borrow_mut() = out;
                        }
                        caret_moved = true;
                    }
                    _ => {}
                }
            }
        }

        // Context menu. Commands are collected first and applied after the closure, which keeps
        // the borrow of `doc` simple.
        let mut menu_cmd = None;
        let menu_pos = state.menu_pos;
        let sel_lines = editing::selected_lines(doc, &state.carets.primary());
        let lines_changed = marks.iter().any(|(l, _)| sel_lines.contains(l));
        let has_comment = doc.language().comment_tokens().is_some();
        let soft_wrap = state.soft_wrap;
        resp.context_menu(|ui| {
            ui.set_min_width(220.0);
            let mut item = |ui: &mut Ui, label: &str, shortcut: &str, enabled: bool, cmd: MenuCmd| {
                let b = Button::new(label).shortcut_text(keys::shortcut_label(shortcut).as_ref());
                if ui.add_enabled(enabled, b).clicked() {
                    menu_cmd = Some(cmd);
                    ui.close_menu();
                }
            };
            item(ui, "Go to Declaration", "⌘B", true, MenuCmd::Action(EditorAction::GoToDeclaration(menu_pos)));
            item(ui, "Go to Source Definition", "", true, MenuCmd::Action(EditorAction::GoToSourceDefinition(menu_pos)));
            item(ui, "Go to Type Definition", "⇧⌘B", true, MenuCmd::Action(EditorAction::GoToTypeDefinition(menu_pos)));
            item(ui, "Go to Implementation", "⌥⌘B", true, MenuCmd::Action(EditorAction::GoToImplementation(menu_pos)));
            item(ui, "Find Usages", "⌥F7", true, MenuCmd::Action(EditorAction::FindUsages(menu_pos)));
            item(ui, "Rename Symbol…", "⇧F6", !read_only, MenuCmd::Action(EditorAction::RenameSymbol(menu_pos)));
            ui.separator();
            item(ui, "Cut", "⌘X", !read_only, MenuCmd::Cut);
            item(ui, "Copy", "⌘C", true, MenuCmd::Copy);
            item(ui, "Paste", "⌘V", !read_only, MenuCmd::Paste);
            ui.separator();
            item(ui, "Comment with Line Comment", "⌘/", has_comment && !read_only, MenuCmd::Comment);
            if debuggable {
                ui.separator();
                item(ui, "Toggle Breakpoint", "⌘F8", true, MenuCmd::Action(EditorAction::ToggleBreakpoint(menu_pos)));
                item(ui, "Run to Cursor", "⌥F9", debug_paused, MenuCmd::Action(EditorAction::RunToCursor(menu_pos)));
                item(ui, "Evaluate Expression…", "⌥F8", debug_paused, MenuCmd::Action(EditorAction::EvaluateExpression(menu_pos)));
            }
            ui.separator();
            ui.menu_button("Git", |ui| {
                ui.set_min_width(200.0);
                let mut git = |ui: &mut Ui, label: &str, enabled: bool, a: EditorAction| {
                    if ui.add_enabled(enabled, Button::new(label)).clicked() {
                        menu_cmd = Some(MenuCmd::Action(a));
                        ui.close_menu();
                    }
                };
                git(ui, "Annotate with Git Blame", true, EditorAction::GitAnnotate);
                git(ui, "Show History", true, EditorAction::GitShowHistory);
                git(ui, "Rollback Lines", lines_changed && !read_only, EditorAction::GitRollbackLines);
            });
            if wrappable {
                ui.separator();
                let mut on = soft_wrap;
                if ui.checkbox(&mut on, "Soft-Wrap").clicked() {
                    menu_cmd = Some(MenuCmd::SoftWrap);
                    ui.close_menu();
                }
            }
        });
        // The press on a menu item took the focus away from the editor. Every item hands it
        // back, so Cmd+Z and typing act on the editor at once. The app may move it on (a new
        // tab, a popup) later in the same frame.
        if menu_cmd.is_some() {
            resp.request_focus();
        }
        match menu_cmd {
            Some(MenuCmd::Action(a)) => out_action = Some(a),
            Some(MenuCmd::Cut) => {
                ui.ctx().copy_text(carets::cut(doc, &mut state.carets));
                caret_moved = true;
            }
            Some(MenuCmd::Copy) => ui.ctx().copy_text(carets::copy_text(doc, &state.carets)),
            // egui cannot read the clipboard directly; this makes the integration send a Paste
            // event next frame, which the keyboard path above handles. The focus from above
            // makes sure of that.
            Some(MenuCmd::Paste) => {
                ui.ctx().send_viewport_cmd(ViewportCommand::RequestPaste);
            }
            Some(MenuCmd::Comment) => {
                carets::toggle_comment(doc, &mut state.carets);
                caret_moved = true;
            }
            // The strategy changes on the next frame; this one keeps the layout it hit-tested.
            Some(MenuCmd::SoftWrap) => {
                state.set_soft_wrap(!soft_wrap);
                ui.ctx().request_repaint();
            }
            None => {}
        }

        state.find_refresh(doc, false);
        if state.find.is_searching() {
            // The worker answers without an input event, so poll until it lands.
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }

        let changed = doc.version() != version_before;
        let line_count = doc.line_count();
        if wrap_on {
            wrap_map.borrow_mut().sync(doc, wrap_cols);
        }
        let wrap_gen = if wrap_on { wrap_map.borrow().gen() } else { 0 };

        // Scrolling target for this frame.
        let view = text_rect.size();
        state.viewport = view;
        let content = if wrap_on {
            // No horizontal scroll: rows end at the viewport.
            Vec2::new(view.x, wrap_map.borrow().total() as f32 * line_h + (view.y - 3.0 * line_h).max(0.0))
        } else {
            Vec2::new(
                (doc.max_line_chars() as f32 + 8.0) * char_w + TEXT_PAD * 2.0,
                fold_map.rows(line_count) as f32 * line_h + (view.y - 3.0 * line_h).max(0.0),
            )
        };
        // Horizontal scroll is ours, not the ScrollArea's: the vertical ScrollArea keeps its
        // floating bar, and the horizontal bar is drawn below so it shows whenever the text is
        // wider than the view (IDEA), not only while the pointer hovers.
        // The range keeps a few columns of slack past the longest line, but a file whose lines
        // all fit gets no scroll and no bar.
        let needs_x = !wrap_on && doc.max_line_chars() as f32 * char_w + TEXT_PAD * 2.0 > view.x;
        let max_x = if needs_x { (content.x - view.x).max(0.0) } else { 0.0 };
        let hbar = hbar_geometry(text_rect, view.x, content.x, state.scroll.x.min(max_x), max_x);
        let hbar_resp = hbar.map(|bar| {
            let r = ui.interact(bar.track, id.with("hbar"), Sense::click_and_drag());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, format!("Horizontal scrollbar {name}")));
            r
        });
        let mut sx = state.scroll.x;
        if max_x > 0.0 && ui.rect_contains_pointer(rect) {
            // egui turns Shift+wheel into a horizontal delta, so this also covers a plain mouse.
            let dx = ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.x));
            sx -= dx;
        }
        if let (Some(bar), Some(r)) = (hbar, &hbar_resp) {
            let travel = (bar.track.width() - bar.thumb.width()).max(1.0);
            let pressed = r.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed());
            match r.interact_pointer_pos() {
                // A press on the track centers the thumb under the pointer.
                Some(p) if pressed && !bar.thumb.contains(p) => sx = (p.x - bar.track.left() - bar.thumb.width() / 2.0) / travel * max_x,
                _ if r.dragged() => sx += r.drag_delta().x / travel * max_x,
                _ => {}
            }
        }
        state.scroll.x = sx.clamp(0.0, max_x);
        // A caret that a key, a reveal or a find moved into a fold opens it, like IDEA.
        let check_fold = caret_moved || state.pending_reveal.is_some() || state.find_scroll.is_some();
        let mut new_scroll = None;
        if let Some(pos) = state.pending_reveal.take() {
            let idx = doc.position_to_char(pos);
            state.carets = Carets::single(Selection::caret(idx));
            state.preferred_cols.clear();
            let (col, row) = moves.place(doc, idx);
            let x = col as f32 * char_w;
            let y = row as f32 * line_h - view.y / 2.0 + line_h / 2.0;
            let sx = if x > view.x - 4.0 * char_w { x - view.x / 2.0 } else { 0.0 };
            new_scroll = Some(Vec2::new(sx.max(0.0), y.max(0.0)));
            doc.seal_undo_group();
        } else if let Some(r) = state.find_scroll.take() {
            // A match off screen is centered, like IDEA; one on screen does not move the view.
            let (p_col, p_row) = moves.place(doc, r.start);
            let (e_col, e_row) = moves.place(doc, r.end);
            let x0 = p_col as f32 * char_w;
            let x1 = e_col as f32 * char_w + TEXT_PAD;
            let y0 = p_row as f32 * line_h;
            let y1 = (e_row + 1) as f32 * line_h;
            let mut s = state.scroll;
            if y0 < s.y || y1 > s.y + view.y {
                s.y = (y0 - view.y / 2.0 + line_h / 2.0).clamp(0.0, (content.y - view.y).max(0.0));
            }
            if x0 < s.x || x1 > s.x + view.x - 4.0 * char_w {
                s.x = (x0 - view.x / 2.0).clamp(0.0, (content.x - view.x).max(0.0));
            }
            if s != state.scroll {
                new_scroll = Some(s);
            }
            doc.seal_undo_group();
        } else if state.scroll_lines != 0 {
            // Ctrl+Up/Down: the view moves and the caret may leave it, like in IDEA.
            let n = std::mem::take(&mut state.scroll_lines);
            let mut s = state.scroll;
            s.y = (s.y + n as f32 * line_h).clamp(0.0, (content.y - view.y).max(0.0));
            if s != state.scroll {
                new_scroll = Some(s);
            }
        } else if caret_moved {
            let (col, row) = moves.place(doc, state.caret_char(doc));
            let x = col as f32 * char_w + TEXT_PAD;
            let y = row as f32 * line_h;
            let mut s = state.scroll;
            let margin_y = line_h;
            if y < s.y + margin_y * 0.0 {
                s.y = y;
            } else if y + line_h > s.y + view.y - margin_y {
                s.y = y + line_h - view.y + margin_y;
            }
            let margin_x = 4.0 * char_w;
            if x < s.x + margin_x {
                s.x = (x - margin_x * 4.0).max(0.0);
            } else if x > s.x + view.x - margin_x {
                s.x = x - view.x + margin_x * 4.0;
            }
            s.y = s.y.clamp(0.0, (content.y - view.y).max(0.0));
            s.x = s.x.clamp(0.0, (content.x - view.x).max(0.0));
            if s != state.scroll {
                new_scroll = Some(s);
            }
        }
        if let Some(v) = state.pending_view.take() {
            let row = if wrap_on {
                let line = v.line.min(line_count.saturating_sub(1));
                let col = v.column.min(doc.line_len(line));
                moves.place(doc, doc.line_start(line) + col).1
            } else {
                fold_map.row_of_line(v.line.min(line_count.saturating_sub(1)))
            };
            let y = (row as f32 * line_h + v.offset.clamp(0.0, line_h)).clamp(0.0, (content.y - view.y).max(0.0));
            new_scroll = Some(Vec2::new(v.x.clamp(0.0, max_x), y));
        }
        if wrap_on {
            // Soft-wrapped rows never scroll sideways.
            if let Some(s) = &mut new_scroll {
                s.x = 0.0;
            }
        }
        if new_scroll.is_none() {
            // A toggle or a re-wrap above the viewport keeps the top line in place.
            if let Some(a) = state.anchor {
                let row = if wrap_on {
                    let m = wrap_map.borrow();
                    let line = a.line.min(m.line_count().saturating_sub(1));
                    m.row_of_line(line) + a.k.min(m.rows(line) - 1)
                } else {
                    fold_map.row_of_line(a.line.min(line_count.saturating_sub(1)))
                };
                if wrap_on != state.drawn_wrap || (wrap_on && row != a.row) {
                    let y = (row as f32 * line_h + a.off).clamp(0.0, (content.y - view.y).max(0.0));
                    new_scroll = Some(Vec2::new(if wrap_on { 0.0 } else { state.scroll.x }, y));
                }
            }
        }

        if check_fold && unfold.is_none() && !fold_map.is_empty() {
            let line = doc.char_to_position(state.carets.primary().head).line;
            unfold = fold_map.fold_of_line(line);
        }

        // The sides that still belong to a caret head.
        let mut lean = row_moves.lean_in.take();
        lean.retain(|h| state.carets.touching(*h..*h).iter().any(|s| s.head == *h));
        state.lean = (lean, doc.version());

        let inner = state.live_inner(doc);
        if inner.is_none() {
            state.inner = None;
        }
        let caret_pos = doc.char_to_position(state.shown_head(inner, &state.carets.primary()));
        state.cursor_pos = caret_pos;
        state.usages.update(doc, &state.carets);
        if state.usages.is_searching() {
            // The worker answers without an input event, so poll until it lands.
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }

        // Text area.
        let theme_fp = theme.fingerprint();
        let mut child = ui.new_child(UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
        let mut area = ScrollArea::vertical()
            .id_salt(id.with("scroll"))
            .auto_shrink([false, false])
            .drag_to_scroll(false);
        if let Some(s) = new_scroll {
            state.scroll.x = s.x.clamp(0.0, max_x);
            area = area.vertical_scroll_offset(s.y);
        }
        let sx = state.scroll.x;
        let hover_word = if modifiers.command && resp.hovered() {
            resp.hover_pos().map(|p| hit(doc, p)).and_then(|i| doc.word_at(doc.char_to_position(i)))
        } else {
            None
        };

        let mut drawn_buf = drawn;
        let mut rows_buf = drawn_rows;
        let find = &state.find;
        let find_matches = if find.is_open() { find.matches() } else { &[] };
        let find_in_selection = find.in_selection();
        let find_current = if find_in_selection { find.current() } else { None };
        let primary_head = state.shown_head(inner, &state.carets.primary());
        let occurrences = state.usages.shown();
        let occurrence_current = state.usages.current();
        let output = area.show_viewport(&mut child, |ui, viewport| {
            // The content is as wide as the view; rows are drawn shifted by `sx` and clipped.
            ui.set_min_size(Vec2::new(view.x, content.y));
            // A vertical ScrollArea does not clip sideways; rows shifted by `sx` must not paint
            // over the gutter. The margin is the one egui's ScrollArea clips with.
            let margin = ui.visuals().clip_rect_margin;
            let clip = ui.clip_rect();
            ui.set_clip_rect(Rect::from_x_y_ranges(text_rect.left() - margin..=text_rect.right() + margin, clip.y_range()).intersect(clip));
            let viewport = viewport.translate(Vec2::new(sx, 0.0));
            let drawn_scroll = text_rect.min - ui.max_rect().min + Vec2::new(sx, 0.0);
            let origin = ui.max_rect().min + Vec2::new(TEXT_PAD - sx, 0.0);
            if wrap_on {
                rows_buf.clear();
                let caret = WrapPaint {
                    doc: &mut *doc,
                    map: &mut wrap_map.borrow_mut(),
                    highlight: &mut state.highlight,
                    galleys: &mut state.galleys,
                    frame: state.frame,
                    carets: &state.carets,
                    lean: &state.lean.0,
                    inner,
                    find_matches,
                    find_in_selection,
                    find_current: find_current.clone(),
                    problems,
                    hover_word: hover_word.clone(),
                    style: RowStyle { theme, font: &font, font_size, theme_fp, line_h, row_h, char_w, ppp, has_focus },
                    drawn: &mut rows_buf,
                    primary: primary_head,
                    occurrences,
                    occurrence_current: occurrence_current.clone(),
                    debug,
                }
                .paint(ui, viewport, origin);
                state.fold_rects.clear();
                return (Vec::new(), drawn_scroll, caret);
            }
            // Rows, which are lines unless a fold hides some.
            let total_rows = fold_map.rows(line_count);
            let first = ((viewport.min.y / line_h).floor().max(0.0) as usize).min(total_rows);
            let last = ((viewport.max.y / line_h).ceil().max(0.0) as usize + 1).min(total_rows);
            let visible = first..last;
            let row_line = |row: usize| if row >= total_rows { line_count } else { fold_map.line_of_row(row).0 };
            let (first, last) = (row_line(first), row_line(last));

            let version = doc.highlight_version();
            let cached = state
                .highlight
                .as_ref()
                .is_some_and(|c| c.version == version && c.lines.start <= first && c.lines.end >= last);
            if !cached {
                let margin = visible.len().max(60);
                let lines = first.saturating_sub(margin)..(last + margin).min(line_count);
                let spans = doc.highlight(lines.clone());
                state.highlight = Some(HighlightCache { version: doc.highlight_version(), lines, spans });
            }
            let hl = state.highlight.as_ref().expect("filled above");

            let painter = ui.painter().clone();
            let round = |v: f32| (v * ppp).round() / ppp;
            let full_left = ui.clip_rect().left();
            let full_right = ui.clip_rect().right();
            let text_y = ((line_h - row_h) / 2.0).round();
            let first_col = ((viewport.min.x - TEXT_PAD) / char_w).floor().max(0.0) as usize;
            let visible_cols = (viewport.width() / char_w).ceil() as usize + 2;
            let all_carets = &state.carets;
            let shown = |s: &Selection| -> usize {
                match inner {
                    Some((sel, at)) if sel == *s => at,
                    _ => s.head,
                }
            };
            // The problems that touch the visible lines: one pass over a short list, so each
            // line below only walks its own.
            let (vis_start, vis_end) = (doc.line_start(first), if last >= line_count { doc.len_chars() } else { doc.line_start(last) });
            let visible_problems: Vec<&ProblemMark> = problems[..problems.partition_point(|m| m.start <= vis_end)].iter().filter(|m| m.end >= vis_start).collect();

            let mut drawn_now = std::mem::take(&mut drawn_buf);
            drawn_now.clear();
            let mut caret = None;
            let mut fold_rects = Vec::new();
            for row in visible {
                let y = row_top(origin.y, line_h, ppp, row as isize);
                let y_end = row_top(origin.y, line_h, ppp, row as isize + 1);
                let (line, fold) = fold_map.line_of_row(row);
                // Folds were checked against the text before this frame's edits.
                if line >= line_count {
                    break;
                }
                if let Some(i) = fold {
                    let r = Rect::from_min_max(Pos2::new(full_left + TEXT_PAD, y + 2.0), Pos2::new(full_right - TEXT_PAD, y_end - 2.0));
                    painter.rect_filled(r, 3.0, theme.gutter_background);
                    painter.rect_stroke(r, 3.0, Stroke::new(1.0_f32, theme.gutter_separator), egui::StrokeKind::Inside);
                    painter.text(r.center(), Align2::CENTER_CENTER, &folds[i].label, FontId::proportional(font_size - 1.0), theme.line_number_current);
                    fold_rects.push((i, r));
                    continue;
                }
                let text = doc.line(line);
                let line_start = doc.line_start(line);
                let line_chars = text.chars().count();

                // The galley first: selection, underline and caret take their x from its glyphs.
                let spans: &[Span] = line
                    .checked_sub(hl.lines.start)
                    .and_then(|i| hl.spans.get(i))
                    .map_or(&[], |v| v.as_slice());
                let width_cols = if line_chars > LONG_LINE / 4 { display_col(&text, line_chars) } else { line_chars };
                let window = if width_cols > LONG_LINE {
                    let s = first_col.saturating_sub(LONG_LINE_WINDOW / 2) / LONG_LINE_WINDOW * LONG_LINE_WINDOW;
                    s..s + visible_cols + LONG_LINE_WINDOW * 2
                } else {
                    0..usize::MAX
                };
                let galley = if !text.is_empty() && window.start < width_cols {
                    let key = {
                        let mut h = DefaultHasher::new();
                        text.hash(&mut h);
                        spans.hash(&mut h);
                        window.start.hash(&mut h);
                        font_size.to_bits().hash(&mut h);
                        theme_fp.hash(&mut h);
                        h.finish()
                    };
                    let frame = state.frame;
                    Some(match state.galleys.get_mut(&key) {
                        Some((g, used)) => {
                            *used = frame;
                            g.clone()
                        }
                        None => {
                            let job = line_job(&text, spans, window.clone(), &font, theme);
                            let g = ui.fonts(|f| f.layout_job(job));
                            state.galleys.insert(key, (g.clone(), frame));
                            g
                        }
                    })
                } else {
                    None
                };
                // Screen x of the galley's left edge; the galley is drawn there, snapped to pixels.
                let galley_x = round(origin.x + window.start as f32 * char_w);
                let col_x = |d: usize| -> f32 {
                    match &galley {
                        Some(g) if d >= window.start => galley_x + galley_col_x(g, d - window.start, char_w, ppp),
                        _ => origin.x + d as f32 * char_w,
                    }
                };

                let ls = line_start;
                let le = line_start + line_chars;
                // The carets and selections on this line: a binary search, so 10k carets cost
                // nothing on lines without them.
                let here = all_carets.touching(ls..le);
                if here.iter().any(|s| s.is_empty() && s.head >= ls && s.head <= le) {
                    painter.rect_filled(
                        Rect::from_min_max(Pos2::new(full_left, y), Pos2::new(full_right, y_end)),
                        0.0,
                        theme.current_line,
                    );
                }
                // Merge chunks over the caret line: a band behind the lines, or a bar where the
                // other side has lines.
                let bi = bands.partition_point(|b| b.lines.start <= line);
                for b in bands[..bi].iter().rev().take_while(|b| b.lines.start == line || b.lines.contains(&line)) {
                    if b.lines.is_empty() {
                        painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y - 1.0), Pos2::new(full_right, y + 1.0)), 0.0, b.fill);
                    } else {
                        painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y), Pos2::new(full_right, y_end)), 0.0, b.fill);
                    }
                }

                if let Some(fill) = debug.execution_fill(line, theme) {
                    painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y), Pos2::new(full_right, y_end)), 0.0, fill);
                }

                // Under the selection and the find matches.
                let mut i = occurrences.partition_point(|r| r.end <= ls);
                while let Some(r) = occurrences.get(i) {
                    i += 1;
                    if r.start > le {
                        break;
                    }
                    if occurrence_current.as_ref() == Some(r) || here.iter().any(|s| !s.is_empty() && s.start() <= r.start && r.end <= s.end()) {
                        continue;
                    }
                    let x0 = col_x(display_col(&text, r.start.max(ls) - ls));
                    let x1 = col_x(display_col(&text, r.end.min(le) - ls));
                    painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y_end)), 0.0, theme.occurrence);
                }

                for sel in here.iter().filter(|s| !s.is_empty()) {
                    let sel_range = sel.range();
                    let a = sel_range.start.max(ls);
                    let b = sel_range.end.min(le);
                    let covers_newline = sel_range.start <= le && sel_range.end > le;
                    if a < b || covers_newline && a <= le {
                        let x0 = col_x(display_col(&text, a - ls));
                        let mut x1 = col_x(display_col(&text, b.max(a) - ls));
                        if covers_newline {
                            x1 += char_w;
                        }
                        painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y_end)), 0.0, theme.selection);
                    }
                }

                // Matches paint over the selection, so In Selection still shows them.
                if !find_matches.is_empty() {
                    let le = line_start + line_chars;
                    let mut i = find_matches.partition_point(|m| m.range.end <= line_start);
                    while let Some(m) = find_matches.get(i) {
                        if m.range.start > le {
                            break;
                        }
                        let a = m.range.start.max(line_start);
                        let b = m.range.end.min(le);
                        let x0 = col_x(display_col(&text, a - line_start));
                        let mut x1 = col_x(display_col(&text, b.max(a) - line_start));
                        if m.range.end > le {
                            x1 += char_w;
                        }
                        if !find_in_selection && here.iter().any(|s| s.range() == m.range) {
                            // The current match is the selection; it keeps the selection color.
                            i += 1;
                            continue;
                        }
                        let r = Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1.max(x0 + 1.0), y_end));
                        if m.excluded {
                            painter.rect_stroke(r, 0.0, Stroke::new(1.0_f32, theme.find_excluded), egui::StrokeKind::Inside);
                        } else if find_current.as_ref() == Some(&m.range) {
                            painter.rect_filled(r, 0.0, theme.find_current);
                        } else {
                            painter.rect_filled(r, 0.0, theme.find_match);
                        }
                        i += 1;
                    }
                }

                if let Some(g) = &galley {
                    painter.galley(Pos2::new(galley_x, y + text_y), g.clone(), theme.foreground);
                }
                debug.paint_hint(&painter, theme, line, y + text_y, (&font, char_w), || {
                    // `width_cols` counts chars, not columns, unless the line is long.
                    col_x(if line_chars > LONG_LINE / 4 { width_cols } else { display_col(&text, line_chars) })
                });

                for m in visible_problems.iter().filter(|m| m.start <= le && m.end >= ls && !(m.end == ls && m.start < ls)) {
                    let a = m.start.max(ls) - ls;
                    let b = m.end.min(le) - ls;
                    let x0 = col_x(display_col(&text, a));
                    // An empty range (a missing token) still gets one char of underline.
                    let x1 = if b > a { col_x(display_col(&text, b)) } else { x0 + char_w };
                    let uy = y + text_y + row_h + 1.0;
                    let color = theme.problem(m.severity);
                    if m.severity == ProblemSeverity::Unused {
                        dotted(&painter, x0, x1, uy, color);
                    } else {
                        wave(&painter, x0, x1, uy, color);
                    }
                }

                if let Some(w) = &hover_word {
                    if w.start.line == line {
                        let x0 = col_x(display_col(&text, w.start.column));
                        let x1 = col_x(display_col(&text, w.end.column));
                        let uy = y + text_y + row_h;
                        painter.line_segment([Pos2::new(x0, uy), Pos2::new(x1, uy)], Stroke::new(1.0_f32, theme.link));
                    }
                }

                for head in here.iter().map(shown).filter(|&h| h >= ls && h <= le) {
                    let x = round(col_x(display_col(&text, head - ls)));
                    let color = if has_focus { theme.caret } else { theme.caret_unfocused() };
                    let r = Rect::from_min_max(Pos2::new(x - 1.0, y), Pos2::new(x + 1.0, y_end));
                    painter.rect_filled(r, 0.0, color);
                    if head == primary_head {
                        caret = Some(r);
                    }
                }
                if let Some(galley) = galley {
                    drawn_now.push(DrawnLine { line, window_start: window.start, galley });
                }
            }
            // A bar after the last line: the other side has lines past the end.
            if last >= line_count {
                let y = row_top(origin.y, line_h, ppp, total_rows as isize);
                for b in bands.iter().filter(|b| b.lines.is_empty() && b.lines.start >= line_count) {
                    painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y - 1.0), Pos2::new(full_right, y + 1.0)), 0.0, b.fill);
                }
            }
            state.fold_rects = fold_rects;
            (drawn_now, drawn_scroll, caret)
        });
        let drawn_caret;
        (state.drawn, state.drawn_scroll, drawn_caret) = output.inner;
        // Only the visible part counts: a caret under the find bar or past the edge is not shown.
        state.caret_rect = drawn_caret.filter(|r| text_rect.contains(r.center()));
        state.drawn_rows = rows_buf;
        state.scroll = Vec2::new(sx, output.state.offset.y);
        let bar_now = hbar_geometry(text_rect, view.x, content.x, sx, max_x);
        state.hbar = bar_now.map(|b| b.track);
        if let Some(bar) = bar_now {
            let active = hbar_resp.as_ref().is_some_and(|r| r.hovered() || r.dragged());
            let color = if active { theme.scrollbar_thumb_active } else { theme.scrollbar_thumb };
            let thumb = bar.thumb.shrink2(Vec2::new(0.0, 1.5));
            ui.painter_at(text_rect).rect_filled(thumb, thumb.height() / 2.0, color);
        }
        if wrap_on && wrap_map.borrow().sweeping() {
            ui.ctx().request_repaint();
        }

        // Occurrence marks go first: carets, find matches and problems draw over them.
        if !state.usages.shown().is_empty() {
            let key = {
                let mut h = DefaultHasher::new();
                (state.usages.gen, line_count, text_rect.height().to_bits(), line_h.to_bits(), wrap_gen).hash(&mut h);
                h.finish()
            };
            if state.occurrence_marks.0 != key {
                let occ = state.usages.shown();
                let marks = if wrap_on {
                    wrap_scroll_marks(doc, &wrap_map.borrow(), occ, |r| r.start, text_rect.height(), content.y, line_h)
                } else {
                    scroll_marks(doc, fold_map, occ, |r| r.start, text_rect.height(), content.y, line_h)
                };
                state.occurrence_marks = (key, marks);
            }
            let painter = ui.painter_at(text_rect);
            for &y in &state.occurrence_marks.1 {
                let r = Rect::from_min_size(Pos2::new(text_rect.right() - 7.0, text_rect.top() + y), Vec2::new(6.0, 2.0));
                painter.rect_filled(r, 0.0, theme.occurrence_scroll_mark);
            }
        }
        if state.carets.is_multi() {
            let key = {
                let mut h = DefaultHasher::new();
                (state.carets.all(), inner.map(|i| i.1), line_count, text_rect.height().to_bits(), line_h.to_bits(), wrap_gen).hash(&mut h);
                h.finish()
            };
            if state.caret_marks.0 != key {
                let marks = if wrap_on {
                    wrap_scroll_marks(doc, &wrap_map.borrow(), state.carets.all(), |s| state.shown_head(inner, s), text_rect.height(), content.y, line_h)
                } else {
                    scroll_marks(doc, fold_map, state.carets.all(), |s| state.shown_head(inner, s), text_rect.height(), content.y, line_h)
                };
                state.caret_marks = (key, marks);
            }
            let painter = ui.painter_at(text_rect);
            for &y in &state.caret_marks.1 {
                let r = Rect::from_min_size(Pos2::new(text_rect.right() - 7.0, text_rect.top() + y), Vec2::new(6.0, 2.0));
                painter.rect_filled(r, 0.0, theme.caret_scroll_mark);
            }
        }
        if state.find.is_open() && !state.find.matches().is_empty() {
            let key = {
                let mut h = DefaultHasher::new();
                (state.find.gen, doc.version(), line_count, text_rect.height().to_bits(), line_h.to_bits(), wrap_gen).hash(&mut h);
                h.finish()
            };
            if state.find_marks.0 != key {
                let marks = if wrap_on {
                    wrap_scroll_marks(doc, &wrap_map.borrow(), state.find.matches(), |m| m.range.start, text_rect.height(), content.y, line_h)
                } else {
                    scroll_marks(doc, fold_map, state.find.matches(), |m| m.range.start, text_rect.height(), content.y, line_h)
                };
                state.find_marks = (key, marks);
            }
            let painter = ui.painter_at(text_rect);
            for &y in &state.find_marks.1 {
                let r = Rect::from_min_size(Pos2::new(text_rect.right() - 7.0, text_rect.top() + y), Vec2::new(6.0, 2.0));
                painter.rect_filled(r, 0.0, theme.find_scroll_mark);
            }
        }

        if !problems.is_empty() {
            let key = {
                let mut h = DefaultHasher::new();
                (problems, line_count, text_rect.height().to_bits(), line_h.to_bits(), wrap_gen).hash(&mut h);
                h.finish()
            };
            if state.problem_marks.0 != key {
                let mut out = Vec::new();
                // Weaker first, so an error band is drawn over a warning at the same y.
                for sev in ProblemSeverity::ALL.into_iter().rev() {
                    let starts: Vec<usize> = problems.iter().filter(|m| m.severity == sev).map(|m| m.start).collect();
                    let ys = if wrap_on {
                        wrap_scroll_marks(doc, &wrap_map.borrow(), &starts, |s| *s, text_rect.height(), content.y, line_h)
                    } else {
                        scroll_marks(doc, fold_map, &starts, |s| *s, text_rect.height(), content.y, line_h)
                    };
                    out.extend(ys.into_iter().map(|y| (sev, y)));
                }
                state.problem_marks = (key, out);
            }
            let painter = ui.painter_at(text_rect);
            for &(sev, y) in &state.problem_marks.1 {
                let r = Rect::from_min_size(Pos2::new(text_rect.right() - 7.0, text_rect.top() + y), Vec2::new(6.0, 2.0));
                painter.rect_filled(r, 0.0, theme.problem(sev));
            }
        }

        // macOS places the input-source indicator and the IME windows at this rect. Without it
        // winit keeps the last rect any text field set, and IME input stays off.
        let focused = ui.ctx().memory(|m| m.has_focus(id));
        state.ime_rect = None;
        if focused {
            let r = state.caret_rect.unwrap_or_else(|| {
                // The caret is scrolled away: the nearest point of the text area.
                let (col, row) = moves.place(doc, state.caret_char(doc));
                let x = text_rect.left() + TEXT_PAD + col as f32 * char_w - state.scroll.x;
                let y = text_rect.top() + row as f32 * line_h - state.scroll.y;
                let x = x.clamp(text_rect.left(), (text_rect.right() - 2.0).max(text_rect.left()));
                let y = y.clamp(text_rect.top(), (text_rect.bottom() - line_h).max(text_rect.top()));
                Rect::from_min_size(Pos2::new(x - 1.0, y), Vec2::new(2.0, line_h))
            });
            state.ime_rect = Some(r);
            if !state.preedit.is_empty() {
                // Drawn over the text at the caret, underlined, like a native text view.
                let g = ui.fonts(|f| f.layout_no_wrap(state.preedit.clone(), font.clone(), theme.foreground));
                let text_y = ((line_h - row_h) / 2.0).round();
                let pos = Pos2::new(r.center().x, r.top());
                let bg = Rect::from_min_size(pos, Vec2::new(g.size().x, line_h));
                let painter = ui.painter_at(text_rect);
                painter.rect_filled(bg, 0.0, theme.background);
                painter.galley(Pos2::new(pos.x, pos.y + text_y), g, theme.foreground);
                let uy = pos.y + text_y + row_h;
                painter.line_segment([Pos2::new(bg.left(), uy), Pos2::new(bg.right(), uy)], Stroke::new(1.0_f32, theme.foreground));
            }
            let to_global = ui.ctx().layer_transform_to_global(ui.layer_id()).unwrap_or_default();
            let r = to_global * r;
            ui.ctx().output_mut(|o| o.ime = Some(egui::output::IMEOutput { rect: r, cursor_rect: r }));
        } else {
            state.preedit.clear();
        }

        // Evict galleys not drawn recently, but only once the cache is clearly larger than a
        // screenful, so normal scrolling never pays for it.
        if state.galleys.len() > 3000 {
            let keep_after = state.frame.saturating_sub(30);
            state.galleys.retain(|_, (_, used)| *used >= keep_after);
        }

        // Gutter, painted after the scroll area so it uses this frame's offset.
        let painter = ui.painter_at(gutter_rect);
        painter.rect_filled(gutter_rect, 0.0, theme.gutter_background);
        painter.line_segment(
            [Pos2::new(gutter_rect.right() - 0.5, gutter_rect.top()), Pos2::new(gutter_rect.right() - 0.5, gutter_rect.bottom())],
            Stroke::new(1.0_f32, theme.gutter_separator),
        );
        let top = text_rect.top() - state.drawn_scroll.y;
        let first = ((state.drawn_scroll.y / line_h).floor().max(0.0) as usize).min(line_count);
        let last = (((state.drawn_scroll.y + view.y) / line_h).ceil() as usize + 1).min(line_count);
        let text_y = ((line_h - row_h) / 2.0).round();
        let mark_x = columns.mark_x;
        let gutter = GutterStyle { theme, font: &font, top, line_h, ppp, text_y, char_w, numbers_right, mark_x, rect: gutter_rect, debug };
        let mut icons = std::mem::take(&mut state.gutter_icons);
        icons.clear();
        if !wrap_on && !fold_map.is_empty() {
            let total_rows = fold_map.rows(line_count);
            let (first_row, last_row) = (first.min(total_rows), last.min(total_rows));
            let line_of = |row: usize| if row >= total_rows { line_count } else { fold_map.line_of_row(row).0 };
            let (l0, l1) = (line_of(first_row), line_of(last_row));
            let caret_lines: Vec<usize> = state.carets.touching(doc.line_start(l0)..doc.line_start(l1.min(line_count.saturating_sub(1)))).iter().map(|s| doc.char_to_position(state.shown_head(inner, s)).line).collect();
            for row in first_row..last_row {
                let (line, fold) = fold_map.line_of_row(row);
                if fold.is_some() {
                    continue;
                }
                gutter.number(&painter, line, row..row + 1, caret_lines.contains(&line), &mut icons);
            }
        } else if !wrap_on {
            // Lines with a caret, among the visible ones.
            let mut caret_rows = vec![false; last.saturating_sub(first)];
            for s in state.carets.touching(doc.line_start(first)..doc.line_start(last)) {
                let l = doc.char_to_position(state.shown_head(inner, s)).line;
                if let Some(row) = l.checked_sub(first).and_then(|i| caret_rows.get_mut(i)) {
                    *row = true;
                }
            }
            for line in first..last {
                let y = row_top(top, line_h, ppp, line as isize);
                let current = caret_rows.get(line - first).copied().unwrap_or(false);
                gutter.number(&painter, line, line..line + 1, current, &mut icons);
                if let Some(a) = annotations.get(line) {
                    if !a.is_empty() {
                        let a: String = a.chars().take(40).collect();
                        painter.text(Pos2::new(gutter_rect.min.x + char_w * 0.5, y + text_y), Align2::LEFT_TOP, a, font.clone(), theme.annotation);
                    }
                }
            }
        }
        state.geometry = Some(EditorGeometry {
            text_rect,
            gutter_rect,
            origin: Pos2::new(text_rect.min.x + TEXT_PAD - state.drawn_scroll.x, top),
            char_w,
            line_h,
            annotation_w: ann_w,
            numbers_right,
            mark_x,
            ppp,
        });
        if wrap_on {
            let carets = (&state.carets, inner);
            wrap_gutter(&painter, &gutter, doc, &wrap_map.borrow(), carets, (state.drawn_scroll.y, view.y), annotations, marks, &mut icons);
        } else {
            for &(line, mark) in marks {
                if fold_map.fold_of_line(line).is_some() {
                    continue;
                }
                let row = fold_map.row_of_line(line);
                if row < first || row > last {
                    continue;
                }
                let y = row_top(top, line_h, ppp, row as isize);
                let y_end = row_top(top, line_h, ppp, row as isize + 1);
                match mark {
                    GutterMark::Added | GutterMark::Modified => {
                        let color = if mark == GutterMark::Added { theme.mark_added } else { theme.mark_modified };
                        painter.rect_filled(
                            Rect::from_min_max(Pos2::new(mark_x, y), Pos2::new(mark_x + MARK_W, y_end)),
                            0.0,
                            color,
                        );
                    }
                    GutterMark::Deleted => {
                        let tip = Pos2::new(mark_x + MARK_W + 2.0, y);
                        painter.add(egui::Shape::convex_polygon(
                            vec![Pos2::new(mark_x, y - 4.0), tip, Pos2::new(mark_x, y + 4.0)],
                            theme.mark_deleted,
                            Stroke::NONE,
                        ));
                    }
                }
            }
        }

        // Names for the icons. They sense only the hover, so a click still reaches the gutter.
        for (icon, r) in &icons {
            let (key, label, value) = match icon.kind {
                GutterIconKind::Breakpoint(look) => ("breakpoint", format!("Breakpoint line {}", icon.line + 1), Some(look.state())),
                GutterIconKind::Run => ("run", format!("Run line {}", icon.line + 1), None),
            };
            ui.interact(r.intersect(gutter_rect), id.with((key, icon.line)), Sense::hover()).widget_info(|| {
                let mut info = egui::WidgetInfo::labeled(egui::WidgetType::Other, true, &label);
                info.current_text_value = value.map(str::to_string);
                info
            });
        }
        state.gutter_icons = icons;

        let hover = if resp.hovered() && wrap_on {
            // The rows this frame drew, at the offset it drew them with.
            let origin = Pos2::new(text_rect.min.x + TEXT_PAD - state.drawn_scroll.x, top);
            let soft = SoftWrap { map: &wrap_map, drawn: &state.drawn_rows, origin, line_h, ppp, char_w, lean: Cell::new(false) };
            resp.hover_pos().and_then(|p| soft.hover(doc, p))
        } else if resp.hovered() {
            resp.hover_pos().and_then(|p| {
                let row = line_at_y(origin.y, line_h, ppp, p.y);
                if row < 0 {
                    return None;
                }
                let (line, fold) = fold_map.line_of_row(row as usize);
                if fold.is_some() || line >= line_count {
                    return None;
                }
                let text = doc.line(line);
                // The char under the pointer, not the nearest boundary.
                let d = display_col_at(&state.drawn, line, p.x - origin.x, char_w);
                let col = col_from_display(&text, d - 0.5);
                (col < text.chars().count()).then_some(Position::new(line, col))
            })
        } else {
            None
        };
        // The top line, so a re-wrap or a toggle next frame keeps it in place.
        let top_row = (state.drawn_scroll.y / line_h).floor().max(0.0) as usize;
        let (line, k) = if wrap_on { wrap_map.borrow().line_of_row(top_row) } else { (fold_map.line_of_row(top_row).0, 0) };
        state.anchor = Some(Anchor { line, k, row: top_row, off: state.drawn_scroll.y - top_row as f32 * line_h });
        state.drawn_wrap = wrap_on;
        // An editor without soft wrap keeps no row table.
        state.wrap = if wrap_on { wrap_map.into_inner() } else { WrapMap::default() };
        if resp.hovered() {
            let icon = if hover_word.is_some() { CursorIcon::PointingHand } else { CursorIcon::Text };
            ui.ctx().set_cursor_icon(icon);
        }
        if !doc.syntax_ready() {
            // A background parse finishes without any input event, so poll until it lands.
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }

        let unfolded = unfold.map(|i| {
            ui.ctx().request_repaint();
            folds.remove(i)
        });
        state.folds = if wrap_on { kept_folds } else { folds };

        EditorResponse {
            changed,
            action: out_action,
            hover,
            gutter_clicked,
            line_number_clicked,
            line_number_secondary,
            run_clicked,
            annotation_clicked,
            cursor: caret_pos,
            has_focus,
            response: resp,
            unfolded,
        }
    }
}

/// Where the gutter draws.
struct GutterStyle<'a> {
    theme: &'a EditorTheme,
    font: &'a FontId,
    /// Screen y of row 0.
    top: f32,
    line_h: f32,
    ppp: f32,
    text_y: f32,
    char_w: f32,
    numbers_right: f32,
    mark_x: f32,
    rect: Rect,
    debug: DebugMarks<'a>,
}

impl GutterStyle<'_> {
    /// The number of `line`, or its breakpoint, and its run icon on the first of the line's
    /// visual `rows`. The execution line's background spans all of them.
    fn number(&self, painter: &egui::Painter, line: usize, rows: Range<usize>, current: bool, icons: &mut Vec<(GutterIcon, Rect)>) {
        let g = self;
        let y_of = |row: usize| row_top(g.top, g.line_h, g.ppp, row as isize);
        let y = y_of(rows.start);
        let execution = g.debug.execution_fill(line, g.theme);
        if let Some(fill) = execution {
            // Over the separator too, so the band has no gap before the text.
            let r = Rect::from_min_max(Pos2::new(g.rect.left(), y), Pos2::new(g.rect.right(), y_of(rows.end)));
            painter.rect_filled(r, 0.0, fill);
        }
        let right = g.numbers_right - g.char_w;
        let row_y = y..y_of(rows.start + 1);
        if let Some(look) = g.debug.breakpoint(line) {
            let r = debug_marks::paint_breakpoint(painter, g.theme, look, g.debug.muted, right, row_y.clone(), g.font.size);
            icons.push((GutterIcon { line, kind: GutterIconKind::Breakpoint(look) }, r));
        } else {
            let color = if current || execution.is_some() { g.theme.line_number_current } else { g.theme.line_number };
            painter.text(Pos2::new(right, y + g.text_y), Align2::RIGHT_TOP, (line + 1).to_string(), g.font.clone(), color);
        }
        if g.debug.runs(line) {
            let r = debug_marks::paint_run(painter, g.theme, g.numbers_right..g.mark_x - 1.0, row_y, g.font.size);
            icons.push((GutterIcon { line, kind: GutterIconKind::Run }, r));
        }
    }
}

/// The gutter of the soft-wrap strategy: a line number, annotation and caret highlight on the
/// first visual row of a line; change marks span all its rows.
#[allow(clippy::too_many_arguments)]
fn wrap_gutter(
    painter: &egui::Painter,
    g: &GutterStyle,
    doc: &Document,
    map: &WrapMap,
    (carets, inner): (&Carets, Option<(Selection, usize)>),
    (scroll_y, view_h): (f32, f32),
    annotations: &[String],
    marks: &[(usize, GutterMark)],
    icons: &mut Vec<(GutterIcon, Rect)>,
) {
    let theme = g.theme;
    let line_count = doc.line_count().min(map.line_count());
    let first_row = (scroll_y / g.line_h).floor().max(0.0) as usize;
    let last_row = ((scroll_y + view_h) / g.line_h).ceil() as usize + 1;
    let (first, _) = map.line_of_row(first_row.min(map.total() - 1));
    let mut last = first;
    while last < line_count && map.row_of_line(last) < last_row {
        last += 1;
    }
    let mut caret_lines = vec![false; last - first];
    for s in carets.touching(doc.line_start(first)..doc.line_start(last)) {
        let head = match inner {
            Some((sel, at)) if sel == *s => at,
            _ => s.head,
        };
        if let Some(c) = doc.char_to_position(head).line.checked_sub(first).and_then(|i| caret_lines.get_mut(i)) {
            *c = true;
        }
    }
    let y_of = |row: usize| row_top(g.top, g.line_h, g.ppp, row as isize);
    for line in first..last {
        let row = map.row_of_line(line);
        let y = y_of(row);
        g.number(painter, line, row..row + map.rows(line), caret_lines[line - first], icons);
        if let Some(a) = annotations.get(line).filter(|a| !a.is_empty()) {
            let a: String = a.chars().take(40).collect();
            painter.text(Pos2::new(g.rect.left() + g.char_w * 0.5, y + g.text_y), Align2::LEFT_TOP, a, g.font.clone(), theme.annotation);
        }
    }
    for &(line, mark) in marks {
        if line < first || line > last || line >= line_count {
            continue;
        }
        let row = map.row_of_line(line);
        let (y, y_end) = (y_of(row), y_of(row + map.rows(line)));
        match mark {
            GutterMark::Added | GutterMark::Modified => {
                let color = if mark == GutterMark::Added { theme.mark_added } else { theme.mark_modified };
                painter.rect_filled(Rect::from_min_max(Pos2::new(g.mark_x, y), Pos2::new(g.mark_x + MARK_W, y_end)), 0.0, color);
            }
            GutterMark::Deleted => {
                let tip = Pos2::new(g.mark_x + MARK_W + 2.0, y);
                painter.add(egui::Shape::convex_polygon(vec![Pos2::new(g.mark_x, y - 4.0), tip, Pos2::new(g.mark_x, y + 4.0)], theme.mark_deleted, Stroke::NONE));
            }
        }
    }
}

/// `scroll_marks` for soft-wrapped rows: the track maps to visual rows, each band to the lines
/// of its rows.
fn wrap_scroll_marks<T>(doc: &Document, map: &WrapMap, items: &[T], start: impl Fn(&T) -> usize, track_h: f32, content_h: f32, line_h: f32) -> Vec<f32> {
    let mut out = Vec::new();
    let line_count = doc.line_count().min(map.line_count());
    if track_h <= 0.0 || content_h <= 0.0 {
        return out;
    }
    let total = map.total();
    let per_px = content_h / track_h / line_h;
    let mut y = 0.0;
    while y < track_h {
        let r0 = (y * per_px).floor() as usize;
        if r0 >= total {
            break;
        }
        let r1 = (((y + 2.0) * per_px).ceil() as usize).max(r0 + 1).min(total);
        let l0 = map.line_of_row(r0).0;
        let l1 = (map.line_of_row(r1 - 1).0 + 1).min(line_count);
        let c0 = doc.line_start(l0);
        let c1 = if l1 >= line_count { doc.len_chars() + 1 } else { doc.line_start(l1) };
        let i = items.partition_point(|m| start(m) < c0);
        if items.get(i).is_some_and(|m| start(m) < c1) {
            out.push(y);
        }
        y += 2.0;
    }
    out
}

/// What a row of text is drawn with.
struct RowStyle<'a> {
    theme: &'a EditorTheme,
    font: &'a FontId,
    font_size: f32,
    theme_fp: u64,
    line_h: f32,
    row_h: f32,
    char_w: f32,
    ppp: f32,
    has_focus: bool,
}

/// The paint pass of the soft-wrap strategy: the visible visual rows, each a display-column
/// window of its line. The unwrapped layout keeps its own loop in `show`.
struct WrapPaint<'a> {
    doc: &'a mut Document,
    map: &'a mut WrapMap,
    highlight: &'a mut Option<HighlightCache>,
    galleys: &'a mut HashMap<u64, (Arc<Galley>, u64)>,
    frame: u64,
    carets: &'a Carets,
    lean: &'a [usize],
    inner: Option<(Selection, usize)>,
    find_matches: &'a [crate::find::Match],
    find_in_selection: bool,
    find_current: Option<Range<usize>>,
    problems: &'a [ProblemMark],
    hover_word: Option<Range<Position>>,
    style: RowStyle<'a>,
    drawn: &'a mut Vec<DrawnRow>,
    /// The primary caret's shown head; `paint` returns where it drew it.
    primary: usize,
    occurrences: &'a [Range<usize>],
    /// The identifier's own range, never painted.
    occurrence_current: Option<Range<usize>>,
    debug: DebugMarks<'a>,
}

impl WrapPaint<'_> {
    fn paint(self, ui: &mut Ui, viewport: Rect, origin: Pos2) -> Option<Rect> {
        let WrapPaint { doc, map, highlight, galleys, frame, carets, lean, inner, find_matches, find_in_selection, find_current, problems, hover_word, style, drawn, primary, occurrences, occurrence_current, debug } = self;
        let mut caret = None;
        let RowStyle { theme, font, font_size, theme_fp, line_h, row_h, char_w, ppp, has_focus } = style;
        let line_count = doc.line_count();
        let cols = map.cols();
        let first_row = (viewport.min.y / line_h).floor().max(0.0) as usize;
        let last_row = (viewport.max.y / line_h).ceil().max(0.0) as usize + 1;
        let (first_line, _) = map.line_of_row(first_row.min(map.total() - 1));
        // Every line has at least one row, so this many lines cover the viewport.
        let last_line = (first_line + (last_row - first_row) + 1).min(line_count);

        let version = doc.highlight_version();
        let cached = highlight.as_ref().is_some_and(|c| c.version == version && c.lines.start <= first_line && c.lines.end >= last_line);
        if !cached {
            let margin = (last_line - first_line).max(60);
            let lines = first_line.saturating_sub(margin)..(last_line + margin).min(line_count);
            let spans = doc.highlight(lines.clone());
            *highlight = Some(HighlightCache { version: doc.highlight_version(), lines, spans });
        }
        let hl = highlight.as_ref().expect("filled above");

        let painter = ui.painter().clone();
        let round = |v: f32| (v * ppp).round() / ppp;
        let full_left = ui.clip_rect().left();
        let full_right = ui.clip_rect().right();
        let text_y = ((line_h - row_h) / 2.0).round();
        let shown = |s: &Selection| -> usize {
            match inner {
                Some((sel, at)) if sel == *s => at,
                _ => s.head,
            }
        };
        let (vis_start, vis_end) = (doc.line_start(first_line), if last_line >= line_count { doc.len_chars() } else { doc.line_start(last_line) });
        let visible_problems: Vec<&ProblemMark> = problems[..problems.partition_point(|m| m.start <= vis_end)].iter().filter(|m| m.end >= vis_start).collect();
        let caret_color = if has_focus { theme.caret } else { theme.caret_unfocused() };

        let mut counts = Vec::new();
        let mut row = map.row_of_line(first_line);
        let mut line = first_line;
        while line < line_count && row < last_row {
            let text = doc.line(line);
            let rows = map.line_rows(doc.version(), line, &text, cols);
            if rows.count() != map.rows(line) {
                counts.push((line, rows.count()));
            }
            let spans: &[Span] = line.checked_sub(hl.lines.start).and_then(|i| hl.spans.get(i)).map_or(&[], |v| v.as_slice());
            let ls = doc.line_start(line);
            let le = ls + rows.len;
            let here = carets.touching(ls..le);
            for k in 0..rows.count() {
                let r = row + k;
                if r < first_row {
                    continue;
                }
                if r >= last_row {
                    break;
                }
                let y = row_top(origin.y, line_h, ppp, r as isize);
                let y_end = row_top(origin.y, line_h, ppp, r as isize + 1);
                let last = k + 1 == rows.count();
                let chars = rows.chars(k);
                let (rs, re) = (ls + chars.start, ls + chars.end);
                let window = rows.starts[k].col..if last { usize::MAX } else { rows.starts[k + 1].col };
                // A boundary index belongs to the next row; the line end to the last row.
                let in_row = |i: usize| i >= rs && (i < re || (last && i == re));
                // A caret that leans back is drawn at the end of the upper row.
                let caret_in = |h: usize| if lean.contains(&h) { (h == re && !last) || (in_row(h) && h != rs) } else { in_row(h) };

                let galley = if chars.is_empty() {
                    None
                } else {
                    // The row's own text and spans: hashing the whole line per row would cost
                    // a giant line once per visible row.
                    let bytes = rows.bytes(k, text.len());
                    let key = {
                        let mut h = DefaultHasher::new();
                        text[bytes.clone()].hash(&mut h);
                        spans.iter().filter(|s| (s.start as usize) < bytes.end && s.end as usize > bytes.start).for_each(|s| s.hash(&mut h));
                        window.start.hash(&mut h);
                        window.end.hash(&mut h);
                        font_size.to_bits().hash(&mut h);
                        theme_fp.hash(&mut h);
                        h.finish()
                    };
                    Some(match galleys.get_mut(&key) {
                        Some((g, used)) => {
                            *used = frame;
                            g.clone()
                        }
                        None => {
                            let job = row_job(&text[bytes.clone()], spans, bytes.start, window.start, font, theme);
                            let g = ui.fonts(|f| f.layout_job(job));
                            galleys.insert(key, (g.clone(), frame));
                            g
                        }
                    })
                };
                let galley_x = round(origin.x + rows.x_offset(k) as f32 * char_w);
                // Screen x of char index `i` of this row.
                let x_of = |i: usize| -> f32 {
                    let d = rows.display_col(&text, k, i - ls) - window.start;
                    match &galley {
                        Some(g) => galley_x + galley_col_x(g, d, char_w, ppp),
                        None => galley_x + d as f32 * char_w,
                    }
                };

                if here.iter().any(|s| s.is_empty() && caret_in(s.head)) {
                    painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y), Pos2::new(full_right, y_end)), 0.0, theme.current_line);
                }
                if let Some(fill) = debug.execution_fill(line, theme) {
                    painter.rect_filled(Rect::from_min_max(Pos2::new(full_left, y), Pos2::new(full_right, y_end)), 0.0, fill);
                }

                // Under the selection and the find matches.
                let mut i = occurrences.partition_point(|r| r.end <= rs);
                while let Some(r) = occurrences.get(i) {
                    i += 1;
                    if r.start > re || (!last && r.start == re) {
                        break;
                    }
                    if occurrence_current.as_ref() == Some(r) || here.iter().any(|s| !s.is_empty() && s.start() <= r.start && r.end <= s.end()) {
                        continue;
                    }
                    let (a, b) = (r.start.max(rs), r.end.min(re));
                    if a < b {
                        painter.rect_filled(Rect::from_min_max(Pos2::new(x_of(a), y), Pos2::new(x_of(b), y_end)), 0.0, theme.occurrence);
                    }
                }

                for sel in here.iter().filter(|s| !s.is_empty()) {
                    let sr = sel.range();
                    let a = sr.start.max(rs);
                    let b = sr.end.min(re);
                    let covers_newline = last && sr.start <= re && sr.end > re;
                    if a < b || covers_newline && a <= re {
                        let x0 = x_of(a);
                        let mut x1 = x_of(b.max(a));
                        if covers_newline {
                            x1 += char_w;
                        }
                        painter.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y_end)), 0.0, theme.selection);
                    }
                }

                if !find_matches.is_empty() {
                    let mut i = find_matches.partition_point(|m| m.range.end <= rs);
                    while let Some(m) = find_matches.get(i) {
                        i += 1;
                        if m.range.start > re || (!last && m.range.start == re) {
                            break;
                        }
                        if !find_in_selection && here.iter().any(|s| s.range() == m.range) {
                            continue;
                        }
                        let a = m.range.start.max(rs);
                        let b = m.range.end.min(re);
                        let x0 = x_of(a);
                        let mut x1 = x_of(b.max(a));
                        if last && m.range.end > re {
                            x1 += char_w;
                        }
                        let r = Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1.max(x0 + 1.0), y_end));
                        if m.excluded {
                            painter.rect_stroke(r, 0.0, Stroke::new(1.0_f32, theme.find_excluded), egui::StrokeKind::Inside);
                        } else if find_current.as_ref() == Some(&m.range) {
                            painter.rect_filled(r, 0.0, theme.find_current);
                        } else {
                            painter.rect_filled(r, 0.0, theme.find_match);
                        }
                    }
                }

                if let Some(g) = &galley {
                    painter.galley(Pos2::new(galley_x, y + text_y), g.clone(), theme.foreground);
                }
                if last {
                    debug.paint_hint(&painter, theme, line, y + text_y, (font, char_w), || x_of(re));
                }

                let uy = y + text_y + row_h + 1.0;
                for m in visible_problems.iter().filter(|m| m.start <= re && m.end >= rs && !(m.end == rs && m.start < rs) && (last || m.start < re)) {
                    let a = m.start.max(rs);
                    let b = m.end.min(re);
                    let x0 = x_of(a);
                    // An empty range (a missing token) still gets one char of underline.
                    let x1 = if b > a { x_of(b) } else { x0 + char_w };
                    let color = theme.problem(m.severity);
                    if m.severity == ProblemSeverity::Unused {
                        dotted(&painter, x0, x1, uy, color);
                    } else {
                        wave(&painter, x0, x1, uy, color);
                    }
                }

                if let Some(w) = hover_word.as_ref().filter(|w| w.start.line == line) {
                    let a = (ls + w.start.column).max(rs);
                    let b = (ls + w.end.column).min(re);
                    if a < b {
                        let uy = y + text_y + row_h;
                        painter.line_segment([Pos2::new(x_of(a), uy), Pos2::new(x_of(b), uy)], Stroke::new(1.0_f32, theme.link));
                    }
                }

                for head in here.iter().map(shown).filter(|&h| caret_in(h)) {
                    let x = round(x_of(head));
                    let r = Rect::from_min_max(Pos2::new(x - 1.0, y), Pos2::new(x + 1.0, y_end));
                    painter.rect_filled(r, 0.0, caret_color);
                    if head == primary {
                        caret = Some(r);
                    }
                }
                if let Some(galley) = galley {
                    drawn.push(DrawnRow { line, row: k, x: galley_x - origin.x, galley });
                }
            }
            row += rows.count();
            line += 1;
        }
        for (line, n) in counts {
            map.set(line, n);
        }
        map.fix();
        caret
    }
}

/// Width of a soft-wrapped row in display columns: the text area minus the left pad and a
/// right margin for the caret and the scrollbar.
fn wrap_cols(text_w: f32, char_w: f32) -> usize {
    ((text_w - TEXT_PAD - WRAP_MARGIN) / char_w).floor().max(8.0) as usize
}

/// Space right of a soft-wrapped row: the scrollbar and its marks.
const WRAP_MARGIN: f32 = 16.0;

/// IDEA's error underline: a wave with a 4 px period under the text.
fn wave(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: egui::Color32) {
    let mut points = Vec::with_capacity(((x1 - x0) / 2.0) as usize + 2);
    let mut x = x0;
    let mut up = false;
    while x < x1 {
        points.push(Pos2::new(x, if up { y - 1.0 } else { y + 1.0 }));
        x += 2.0;
        up = !up;
    }
    points.push(Pos2::new(x1, if up { y - 1.0 } else { y + 1.0 }));
    painter.add(egui::Shape::line(points, Stroke::new(1.0_f32, color)));
}

/// A dotted underline for unused code and hints.
fn dotted(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: egui::Color32) {
    let mut x = x0;
    while x < x1 {
        painter.rect_filled(Rect::from_min_size(Pos2::new(x, y), Vec2::new(1.0, 1.0)), 0.0, color);
        x += 3.0;
    }
}

/// Y offsets (from the track top) of the 2-px bands of the scrollbar that hold a match. The
/// cost depends on the track height, not on the number of matches.
/// Screen y of the top of `line`'s row. Rows are snapped to physical pixels like everything
/// egui draws; drawing and every hit test go through this one function, so each pixel belongs
/// to exactly one line.
pub(crate) fn row_top(origin_y: f32, line_h: f32, ppp: f32, line: isize) -> f32 {
    ((origin_y + line as f32 * line_h) * ppp).round() / ppp
}

/// The line whose row (from `row_top(line)` up to `row_top(line + 1)`) holds `y`.
pub(crate) fn line_at_y(origin_y: f32, line_h: f32, ppp: f32, y: f32) -> isize {
    // Snapping moves a boundary by at most half a pixel, so the unsnapped guess is off by one
    // at most.
    let mut line = ((y - origin_y) / line_h).floor() as isize;
    if y < row_top(origin_y, line_h, ppp, line) {
        line -= 1;
    } else if y >= row_top(origin_y, line_h, ppp, line + 1) {
        line += 1;
    }
    line
}

/// The chars of `line` plus its line break.
fn line_range(doc: &Document, line: usize) -> Range<usize> {
    let end = if line + 1 < doc.line_count() { doc.line_start(line + 1) } else { doc.len_chars() };
    doc.line_start(line)..end
}

/// A drag by words or lines: from the unit the chain selected to the unit under the pointer.
/// The selection keeps the first unit whole, like IDEA.
fn span_units(first: &Range<usize>, under: Range<usize>) -> Selection {
    if under.start < first.start {
        Selection::new(first.end, under.start)
    } else {
        Selection::new(first.start, under.end.max(first.end))
    }
}

fn scroll_marks<T>(doc: &Document, folds: FoldMap, items: &[T], start: impl Fn(&T) -> usize, track_h: f32, content_h: f32, line_h: f32) -> Vec<f32> {
    let mut out = Vec::new();
    let line_count = doc.line_count();
    if track_h <= 0.0 || content_h <= 0.0 {
        return out;
    }
    let rows = folds.rows(line_count);
    let line_of = |row: usize| if row >= rows { line_count } else { folds.line_of_row(row).0 };
    let per_px = content_h / track_h / line_h;
    let mut y = 0.0;
    while y < track_h {
        let r0 = ((y * per_px).floor() as usize).min(rows);
        let r1 = (((y + 2.0) * per_px).ceil() as usize).max(r0 + 1).min(rows);
        if r0 >= rows {
            break;
        }
        let (l0, l1) = (line_of(r0), line_of(r1));
        let c0 = doc.line_start(l0);
        let c1 = if l1 >= line_count { doc.len_chars() + 1 } else { doc.line_start(l1) };
        let i = items.partition_point(|m| start(m) < c0);
        if items.get(i).is_some_and(|m| start(m) < c1) {
            out.push(y);
        }
        y += 2.0;
    }
    out
}

fn insert_other(doc: &mut Document, sel: &mut Selection, text: &str) {
    let r = sel.range();
    let after = Selection::caret(r.start + text.chars().count());
    doc.edit(r, text, *sel, after, EditKind::Other);
    *sel = after;
}

/// Keys that change the text. A read-only view drops them before `on_key`.
fn is_edit_key(key: Key, m: Modifiers) -> bool {
    match key {
        Key::Backspace | Key::Delete | Key::Enter | Key::Tab => true,
        Key::Z | Key::D | Key::Slash => m.command,
        // Redo (⌃Y) on macOS, Delete Line (Ctrl+Y) elsewhere.
        Key::Y => keys::is_extra_redo(key, m) || keys::is_delete_line(key, m),
        // Rename Symbol edits files.
        Key::F6 => m.shift,
        _ => false,
    }
}

fn on_key(doc: &mut Document, state: &mut EditorState, key: Key, m: Modifiers, page: usize, moves: &dyn CaretMoves) -> Option<EditorAction> {
    let shift = m.shift;
    let before = state.carets.clone();
    let inner = state.live_inner(doc);
    let head = state.shown_head(inner, &before.primary());
    let mut keep_col = false;
    let mut action = None;
    // A move starts from the drawn caret. For the line selection with an inner caret, a plain
    // move starts from a bare caret there. Shift keeps the line end that lies against the move
    // direction as the anchor: the line start for a move forward, the line end for a move back.
    let forward = match key {
        Key::ArrowRight | Key::ArrowDown | Key::PageDown | Key::End => true,
        Key::ArrowLeft | Key::ArrowUp | Key::PageUp | Key::Home => false,
        _ => true,
    };
    let from = move |s: Selection| -> Selection {
        match inner {
            Some((sel, at)) if sel == s => {
                if shift {
                    Selection::new(if forward { sel.start() } else { sel.end() }, at)
                } else {
                    Selection::caret(at)
                }
            }
            _ => s,
        }
    };
    // Moves every caret's head; without Shift the selection collapses to it.
    let move_heads = |state: &mut EditorState, f: &dyn Fn(Selection) -> usize| {
        state.carets.map(|_, s| {
            let s = from(s);
            let to = f(s);
            if shift { Selection::new(s.anchor, to) } else { Selection::caret(to) }
        });
    };
    let reach = keys::arrow_reach(m);
    let word = keys::word_modifier(m);
    match key {
        Key::ArrowLeft => move_heads(state, &|s: Selection| match reach {
            Reach::Line | Reach::Document => moves.home(doc, s.head),
            Reach::Word => editing::word_left(doc, s.head),
            Reach::Char if !s.is_empty() && !shift => s.start(),
            Reach::Char => s.head.saturating_sub(1),
        }),
        Key::ArrowRight => move_heads(state, &|s: Selection| match reach {
            Reach::Line | Reach::Document => moves.end(doc, s.head),
            Reach::Word => editing::word_right(doc, s.head),
            Reach::Char if !s.is_empty() && !shift => s.end(),
            Reach::Char => (s.head + 1).min(doc.len_chars()),
        }),
        Key::ArrowUp | Key::ArrowDown if keys::vertical(m) == Vertical::Scroll => {
            // The caret stays; the view moves one line (IDEA's Scroll Up/Down off macOS).
            state.scroll_lines += if key == Key::ArrowUp { -1 } else { 1 };
            keep_col = true;
        }
        Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown => {
            let up = matches!(key, Key::ArrowUp | Key::PageUp);
            if keys::vertical(m) == Vertical::DocumentEdge && matches!(key, Key::ArrowUp | Key::ArrowDown) {
                let to = if up { 0 } else { doc.len_chars() };
                move_heads(state, &|_| to);
            } else {
                let n = if matches!(key, Key::PageUp | Key::PageDown) { page } else { 1 } as isize;
                let lines = if up { -n } else { n };
                let kept = std::mem::take(&mut state.preferred_cols);
                let fresh = kept.len() != state.carets.len();
                let mut wants = Vec::with_capacity(state.carets.len());
                for (i, s) in state.carets.all().iter().enumerate() {
                    wants.push(if fresh {
                        moves.x_col(doc, from(*s).head)
                    } else {
                        kept[i]
                    });
                }
                state.carets.map(|i, s| {
                    let s = from(s);
                    let to = moves.vertical(doc, s.head, lines, wants[i]);
                    if shift { Selection::new(s.anchor, to) } else { Selection::caret(to) }
                });
                if state.carets.len() == wants.len() {
                    state.preferred_cols = wants;
                }
                keep_col = true;
            }
        }
        Key::Home if keys::home_end_reach(m) == Reach::Document => move_heads(state, &|_| 0),
        Key::End if keys::home_end_reach(m) == Reach::Document => move_heads(state, &|_| doc.len_chars()),
        Key::Home => move_heads(state, &|s: Selection| moves.home(doc, s.head)),
        Key::End => move_heads(state, &|s: Selection| moves.end(doc, s.head)),
        _ if keys::is_delete_line(key, m) => carets::edit_each(doc, &mut state.carets, |doc, sel, _| editing::delete_line(doc, sel)),
        Key::Backspace => carets::edit_each(doc, &mut state.carets, |doc, sel, _| editing::backspace(doc, sel, word)),
        Key::Delete => carets::edit_each(doc, &mut state.carets, |doc, sel, _| editing::delete_forward(doc, sel, word)),
        Key::Enter => carets::edit_each(doc, &mut state.carets, |doc, sel, _| {
            if shift {
                *sel = Selection::caret(editing::line_end_of(doc, sel.head));
            }
            editing::newline(doc, sel);
        }),
        Key::Tab => {
            if shift {
                carets::dedent(doc, &mut state.carets);
            } else {
                carets::tab(doc, &mut state.carets);
            }
        }
        Key::Escape => {
            if state.carets.is_multi() {
                state.carets.collapse();
            } else {
                state.carets = Carets::single(Selection::caret(head));
            }
            state.occurrences.clear();
        }
        Key::A if m.command => state.carets = Carets::single(Selection::new(0, doc.len_chars())),
        Key::Z if m.command => {
            let restored = if shift { doc.redo_carets() } else { doc.undo_carets() };
            if let Some(mut c) = restored {
                c.clamp(doc.len_chars());
                state.carets = c;
            }
        }
        _ if keys::is_extra_redo(key, m) => {
            if let Some(mut c) = doc.redo_carets() {
                c.clamp(doc.len_chars());
                state.carets = c;
            }
        }
        Key::D if m.command => carets::edit_each(doc, &mut state.carets, |doc, sel, _| editing::duplicate(doc, sel)),
        Key::Slash if m.command => carets::toggle_comment(doc, &mut state.carets),
        _ if keys::is_next_occurrence(key, m) => {
            if shift {
                state.remove_last_occurrence();
            } else {
                state.add_next_occurrence(doc);
            }
            keep_col = true;
        }
        Key::B if m.command => {
            let p = doc.char_to_position(head);
            action = Some(if m.alt {
                EditorAction::GoToImplementation(p)
            } else if shift {
                EditorAction::GoToTypeDefinition(p)
            } else {
                EditorAction::GoToDeclaration(p)
            });
        }
        Key::F6 if shift && !m.command && !m.alt => action = Some(EditorAction::RenameSymbol(doc.char_to_position(head))),
        Key::F7 if m.alt => action = Some(EditorAction::FindUsages(doc.char_to_position(head))),
        _ => {}
    }
    if !keep_col {
        state.preferred_cols.clear();
    }
    if state.carets != before {
        doc.seal_undo_group();
        // A key that changed the carets ends the inner caret, even when the new selection
        // happens to equal the old line.
        state.inner = None;
    }
    action
}

/// One selection per line from `line0` to `line1`, between two display columns. Lines shorter
/// than the columns get a caret at their end.
fn column_selection(doc: &Document, line0: usize, col0: f32, line1: usize, col1: f32) -> Carets {
    let lines: Vec<usize> = if line0 <= line1 { (line0..=line1).collect() } else { (line1..=line0).rev().collect() };
    let mut sels = Vec::with_capacity(lines.len());
    for &l in &lines {
        let text = doc.line(l);
        let s = doc.line_start(l);
        sels.push(Selection::new(s + col_from_display(&text, col0), s + col_from_display(&text, col1)));
    }
    // The primary is the line under the pointer.
    let n = sels.len();
    Carets::from_vec(sels, n - 1)
}

/// The matcher for Ctrl+G and Select All Occurrences: case-sensitive, whole words when the
/// query came from the word under the caret.
fn occurrence_matcher(query: &str, words: bool) -> Option<Matcher> {
    let opts = FindOptions { match_case: true, words, multiline: query.contains('\n'), ..FindOptions::default() };
    Matcher::new(query, &opts).ok().flatten()
}

/// The first occurrence at or after `from` that `taken` rejects not, wrapping at the end. It
/// searches growing windows of lines, so a near hit in a big file costs little.
fn next_occurrence(doc: &Document, matcher: &Matcher, from: usize, taken: &dyn Fn(&Range<usize>) -> bool) -> Option<Range<usize>> {
    let total = doc.line_count();
    let span = matcher.span_lines().unwrap_or(total);
    let first = doc.char_to_position(from).line;
    // Lines `first..total`, then `0..=first` after the wrap.
    for (start, end, min) in [(first, total, from), (0, (first + 1).min(total), 0)] {
        let mut a = start;
        let mut n = 1024;
        while a < end {
            let b = (a + n).min(end);
            let hay_end = if b + span >= total { doc.len_chars() } else { doc.line_start(b + span) };
            let base = doc.line_start(a);
            // A match belongs to the window its start is in.
            let limit = doc.line_start(b);
            let text = doc.slice(base..hay_end);
            let (found, _) = matcher.find(&text, base, MAX_MATCHES);
            if let Some(r) = found.into_iter().find(|r| r.start >= min && (r.start < limit || b == total) && !taken(r)) {
                return Some(r);
            }
            a = b;
            n *= 2;
        }
    }
    None
}

/// Builds the layout job for one line (or one window of a long line), expanding tabs so the
/// monospace column math in the view matches what is drawn.
fn line_job(text: &str, spans: &[Span], window: Range<usize>, font: &FontId, theme: &EditorTheme) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    job.break_on_newline = false;
    let mut out = String::with_capacity(text.len().min(window.len()));
    let mut sections: Vec<LayoutSection> = Vec::new();
    let mut d = 0usize;
    let mut si = 0usize;
    let mut cur_kind = HlKind::None;
    let mut sec_start = 0usize;
    for (b, c) in text.char_indices() {
        let next = editing::advance(d, c);
        if d >= window.end {
            break;
        }
        while si < spans.len() && spans[si].end as usize <= b {
            si += 1;
        }
        let kind = match spans.get(si) {
            Some(s) if (s.start as usize) <= b => s.kind,
            _ => HlKind::None,
        };
        if next > window.start {
            if kind != cur_kind && out.len() > sec_start {
                sections.push(section(sec_start..out.len(), cur_kind, font, theme));
                sec_start = out.len();
            }
            cur_kind = kind;
            if c == '\t' {
                for _ in d.max(window.start)..next {
                    out.push(' ');
                }
            } else if c.is_control() {
                // Stray CR or other controls would otherwise draw as a missing-glyph box.
                out.push(' ');
            } else {
                out.push(c);
            }
        }
        d = next;
    }
    if out.len() > sec_start {
        sections.push(section(sec_start..out.len(), cur_kind, font, theme));
    }
    job.text = out;
    job.sections = sections;
    job
}

/// `line_job` for one soft-wrapped row. `text` is the row's slice of its line, starting at byte
/// `byte0` and display column `col0` of the line, so tabs expand like in the whole line and the
/// cost is the row, not the line.
fn row_job(text: &str, spans: &[Span], byte0: usize, col0: usize, font: &FontId, theme: &EditorTheme) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    job.break_on_newline = false;
    let mut out = String::with_capacity(text.len());
    let mut sections: Vec<LayoutSection> = Vec::new();
    let mut d = col0;
    let mut si = spans.partition_point(|s| (s.end as usize) <= byte0);
    let mut cur_kind = HlKind::None;
    let mut sec_start = 0usize;
    for (b, c) in text.char_indices() {
        let b = byte0 + b;
        let next = editing::advance(d, c);
        while si < spans.len() && spans[si].end as usize <= b {
            si += 1;
        }
        let kind = match spans.get(si) {
            Some(s) if (s.start as usize) <= b => s.kind,
            _ => HlKind::None,
        };
        if kind != cur_kind && out.len() > sec_start {
            sections.push(section(sec_start..out.len(), cur_kind, font, theme));
            sec_start = out.len();
        }
        cur_kind = kind;
        if c == '\t' {
            for _ in d..next {
                out.push(' ');
            }
        } else if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
        d = next;
    }
    if out.len() > sec_start {
        sections.push(section(sec_start..out.len(), cur_kind, font, theme));
    }
    job.text = out;
    job.sections = sections;
    job
}

fn section(range: Range<usize>, kind: HlKind, font: &FontId, theme: &EditorTheme) -> LayoutSection {
    LayoutSection {
        leading_space: 0.0,
        byte_range: range,
        format: TextFormat {
            font_id: font.clone(),
            color: theme.color(kind),
            background: theme.background(kind),
            ..Default::default()
        },
    }
}

/// Width of one column of `font` as egui lays it out. egui snaps each glyph to the pixel grid,
/// so the real step between glyphs is the nominal advance rounded to pixels. Column math with
/// the nominal `glyph_width` drifts by a fraction of a pixel per column.
pub fn column_advance(fonts: &egui::epaint::Fonts, font: &FontId) -> f32 {
    const N: usize = 64;
    let g = fonts.layout_no_wrap("0".repeat(N), font.clone(), Default::default());
    match g.rows.first().map(|r| &r.glyphs[..]) {
        Some([first, .., last]) => (last.pos.x - first.pos.x) / (N - 1) as f32,
        _ => fonts.glyph_width(font, '0'),
    }
}

/// X of display column `i` inside a line galley, relative to the galley. Columns past the
/// last glyph continue with `char_w`.
pub(crate) fn galley_col_x(g: &Galley, i: usize, char_w: f32, ppp: f32) -> f32 {
    let glyphs = g.rows.first().map_or(&[][..], |r| &r.glyphs[..]);
    match (glyphs.get(i), glyphs.last()) {
        (Some(gl), _) => gl.pos.x,
        (None, Some(last)) => {
            // Where egui would put the next glyph: the end, snapped to the pixel grid.
            let end = ((last.pos.x + last.advance_width) * ppp).round() / ppp;
            end + (i - glyphs.len()) as f32 * char_w
        }
        (None, None) => i as f32 * char_w,
    }
}

/// The fractional display column at `x` (relative to the text origin) on `line`, measured on
/// the glyphs drawn last frame. Lines that were not drawn fall back to `char_w` steps.
pub(crate) fn display_col_at(drawn: &[DrawnLine], line: usize, x: f32, char_w: f32) -> f32 {
    let fallback = x / char_w;
    let Some(d) = drawn.iter().find(|d| d.line == line) else { return fallback };
    let xr = x - d.window_start as f32 * char_w;
    let glyphs = d.galley.rows.first().map_or(&[][..], |r| &r.glyphs[..]);
    if xr < 0.0 || glyphs.is_empty() {
        return fallback;
    }
    let i = glyphs.partition_point(|g| g.pos.x + g.advance_width <= xr);
    let col = match glyphs.get(i) {
        Some(g) => i as f32 + ((xr - g.pos.x) / g.advance_width.max(0.01)).clamp(0.0, 1.0),
        None => {
            let last = glyphs[glyphs.len() - 1];
            glyphs.len() as f32 + (xr - last.pos.x - last.advance_width) / char_w
        }
    };
    d.window_start as f32 + col
}

