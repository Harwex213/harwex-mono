//! The debugger: breakpoints, run icons, building and running a program, and the Debug window.
//!
//! `DebugState` belongs to a workspace and holds at most one session. The shell calls the hooks
//! of this file; everything else is inside. Design and protocol facts: `docs/app-internals.md`.

pub mod breakpoint_ui;
pub mod breakpoints;
pub mod built;
pub mod eval;
pub mod inline;
pub mod inspect;
pub mod launch;
pub mod runnables;
mod send;
pub mod session;
pub mod source;
pub mod stops;
pub mod values;
pub mod variables;
pub mod watch;
pub mod window;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Context, Id, Key, Modifiers, RichText};
use ide_editor::{BreakpointLook, ExecutionLine, Position};

use crate::lang::Runnable;
use crate::state::AppState;
use crate::tabs::{TabContent, TabId};
use breakpoints::Breakpoints;
use runnables::Runnables;
use session::{Phase, Session, Step};

/// Programs the start page of the Debug window remembers.
const RECENT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Run,
    Debug,
}

impl Mode {
    pub fn verb(self) -> &'static str {
        match self {
            Mode::Run => "Run",
            Mode::Debug => "Debug",
        }
    }
}

#[derive(Default)]
pub struct DebugState {
    pub breakpoints: Breakpoints,
    pub runnables: Runnables,
    /// The running session, or the last one: its console stays readable.
    pub session: Option<Session>,
    /// Started while another program runs: a dialog asks to stop that one.
    pub pending: Option<(Runnable, Mode)>,
    /// The menu of a run icon: its rows and the place under the click.
    menu: Option<(Vec<Runnable>, egui::Pos2)>,
    pub window: window::Window,
    /// The last started programs, the newest first.
    pub recent: Vec<(Runnable, Mode)>,
    next_id: u64,
    /// Expressions that every stop evaluates. Saved per project.
    pub watches: Vec<String>,
    /// The values in the editor.
    pub inline: inline::Inline,
    /// The properties popup and the dialog with all breakpoints.
    pub dialogs: breakpoint_ui::Dialogs,
    /// Programs of the build. Tests put fakes here.
    pub tools: launch::Tools,
}

impl DebugState {
    pub fn is_active(&self) -> bool {
        self.session.as_ref().is_some_and(Session::is_active)
    }

    pub fn phase(&self) -> Option<Phase> {
        self.session.as_ref().map(|s| s.phase)
    }

    /// Requests in flight. A running program is not work.
    pub fn is_busy(&self) -> bool {
        self.session.as_ref().is_some_and(Session::is_busy)
    }

    /// The build, the adapter and the program of the session.
    pub fn pids(&self) -> Vec<u32> {
        self.session.as_ref().map(Session::pids).unwrap_or_default()
    }

    /// Ends the session without waiting: the project or the window closes.
    pub fn shutdown(&mut self) {
        self.session = None;
    }

    /// Another project loads into the workspace.
    pub fn reset(&mut self, (breakpoints, watches): (Breakpoints, Vec<String>)) {
        let (tools, next_id) = (std::mem::take(&mut self.tools), self.next_id);
        *self = DebugState { breakpoints, watches, tools, next_id, ..Default::default() };
    }

    /// What the editor of `path` draws in this frame.
    pub fn marks(&self, path: &Path) -> EditorMarks {
        let debuggable = path.extension().is_some_and(|e| e == "rs");
        if !debuggable {
            return EditorMarks::default();
        }
        let session = self.session.as_ref();
        let mark = session.filter(|s| s.view().is_some()).and_then(|s| s.mark.as_ref()).filter(|m| m.path == path);
        EditorMarks {
            debuggable,
            breakpoints: self.breakpoints.looks(path),
            muted: self.breakpoints.muted,
            run_lines: self.runnables.lines(path),
            hints: self.inline.of(path),
            paused: self.phase() == Some(Phase::Paused),
            execution_line: mark.map(|m| ExecutionLine { line: m.line, top_frame: m.top_frame }),
        }
    }
}

/// The debugger's part of an editor.
#[derive(Default)]
pub struct EditorMarks {
    /// Breakpoints can be set in this file.
    pub debuggable: bool,
    pub breakpoints: Vec<(usize, BreakpointLook)>,
    pub muted: bool,
    pub run_lines: Vec<usize>,
    pub hints: Arc<Vec<(usize, String)>>,
    /// Run to Cursor and Evaluate Expression work.
    pub paused: bool,
    pub execution_line: Option<ExecutionLine>,
}

/// Per-frame work of the workspace in context.
pub fn tick(s: &mut AppState) {
    let ws = &mut s.ws;
    let lost = ws.debug.breakpoints.follow(&ws.tabs);
    built::follow(s);
    for path in lost {
        session::send_breakpoints(s, &path);
    }
    session::follow(s);
    runnables::tick(s);
    session::tick(s);
    stops::tick(s);
    inline::tick(s);
}

// ---------------------------------------------------------------------------------------------
// Starting

/// Runs or debugs a program. With another one running it asks first.
pub fn start(s: &mut AppState, target: Runnable, mode: Mode) {
    if s.ws.debug.is_active() {
        s.ws.debug.pending = Some((target, mode));
        return;
    }
    let recent = &mut s.ws.debug.recent;
    recent.retain(|(r, _)| r.label != target.label || r.cargo_args != target.cargo_args);
    recent.insert(0, (target.clone(), mode));
    recent.truncate(RECENT);
    session::start(s, target, mode);
}

/// Stops the program and starts it again.
pub fn rerun(s: &mut AppState) {
    let Some((target, mode)) = s.ws.debug.session.as_ref().map(|x| (x.target.clone(), x.mode)) else { return };
    session::stop(s);
    start(s, target, mode);
}

/// ⌃D and ⌃R: the program started last, else the one around the caret, else the file's `main`.
fn start_last(s: &mut AppState, mode: Mode) {
    let debug = &s.ws.debug;
    let here = || {
        let e = s.ws.tabs.active_editor()?;
        let line = e.doc.char_to_position(e.view.selection().head).line;
        let main = || debug.runnables.in_file(&e.path).iter().find(|r| r.cargo_args.first().is_some_and(|c| c == "run"));
        debug.runnables.around(&e.path, line).or_else(main).cloned()
    };
    let target = debug.recent.first().map(|(r, _)| r.clone()).or_else(here);
    match target {
        Some(target) => start(s, target, mode),
        // The window's start page lists the configurations and says what to do.
        None => {
            s.ws.debug.window.view = window::View::Debugger;
            s.ws.layout.show(crate::layout::ToolWindow::Debug);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Hooks of the editor

/// A click on a line number: a breakpoint comes or goes. With ⌥ it turns off and on.
pub fn on_line_number(s: &mut AppState, tab: TabId, line: usize, mods: Modifiers) {
    let Some(path) = s.ws.tabs.editor_mut(tab).map(|e| e.path.clone()) else { return };
    if mods.alt && s.ws.debug.breakpoints.toggle_enabled(&path, line) {
        session::send_breakpoints(s, &path);
        return;
    }
    toggle_breakpoint(s, &path, line);
}

pub fn toggle_breakpoint(s: &mut AppState, path: &Path, line: usize) {
    s.ws.debug.breakpoints.toggle(path, line);
    session::send_breakpoints(s, path);
}

pub fn on_toggle_action(s: &mut AppState, tab: TabId, pos: Position) {
    on_line_number(s, tab, pos.line, Modifiers::NONE);
}

/// Mute Breakpoints: the adapter gets empty lists, and the IDE keeps its own.
pub fn toggle_mute(s: &mut AppState) {
    s.ws.debug.breakpoints.muted = !s.ws.debug.breakpoints.muted;
    for path in s.ws.debug.breakpoints.paths() {
        session::send_breakpoints(s, &path);
    }
    session::send_functions(s);
}

/// A click on a run icon opens its menu.
pub fn on_run_icon(s: &mut AppState, tab: TabId, line: usize, pos: egui::Pos2) {
    let Some(path) = s.ws.tabs.editor_mut(tab).map(|e| e.path.clone()) else { return };
    let rows: Vec<Runnable> = s.ws.debug.runnables.in_file(&path).iter().filter(|r| r.line == line).cloned().collect();
    s.ws.debug.menu = (!rows.is_empty()).then_some((rows, pos));
}

// ---------------------------------------------------------------------------------------------
// Keys

/// The debugger's keys. Runs after the terminal took its own. `console`: the program's terminal
/// has the focus, so only the keys a program cannot want are ours.
pub fn shortcuts(s: &mut AppState, ctx: &Context, console: bool) {
    // Exact modifiers: `consume_key` ignores an extra Shift or Alt, and ⇧⌘F8 is not ⌘F8.
    let take = |mods: Modifiers, key: Key| {
        ctx.input_mut(|i| {
            let m = i.modifiers;
            let exact = m.alt == mods.alt && m.shift == mods.shift && m.command == mods.command && (!ide_editor::keys::MAC || m.ctrl == mods.ctrl);
            exact && i.consume_key(mods, key)
        })
    };
    let mac = ide_editor::keys::MAC;
    let phase = s.ws.debug.phase();
    let (none, shift) = (Modifiers::NONE, Modifiers::SHIFT);
    if s.ws.debug.is_active() && take(Modifiers::COMMAND, Key::F2) {
        session::stop(s);
        return;
    }
    if phase == Some(Phase::Paused) {
        let resume = if mac { take(Modifiers::COMMAND | Modifiers::ALT, Key::R) } else { take(none, Key::F9) };
        if resume {
            session::resume(s);
            return;
        }
        // F7 and ⇧F7 step through the changes of a diff tab while one is in front.
        let in_diff = matches!(s.ws.tabs.active_tab().map(|t| &t.content), Some(TabContent::Custom(_)));
        let mut step = None;
        if take(none, Key::F8) {
            step = Some(Step::Over);
        } else if take(shift, Key::F8) {
            step = Some(Step::Out);
        } else if !in_diff && take(Modifiers::ALT | shift, Key::F7) {
            step = Some(Step::ForceInto);
        } else if !in_diff && take(none, Key::F7) {
            step = Some(Step::Into);
        }
        if let Some(step) = step {
            session::step(s, step);
            return;
        }
        if take(Modifiers::ALT, Key::F9) {
            stops::run_to_cursor(s, None);
            return;
        }
        if take(Modifiers::ALT, Key::F8) {
            watch::evaluate_here(s, None);
            return;
        }
    }
    if console {
        return;
    }
    let (debug, run) = if mac { (take(Modifiers::CTRL, Key::D), take(Modifiers::CTRL, Key::R)) } else { (take(shift, Key::F9), take(shift, Key::F10)) };
    if debug || run {
        start_last(s, if debug { Mode::Debug } else { Mode::Run });
    }
    if take(Modifiers::COMMAND | shift, Key::F8) {
        breakpoint_ui::open_dialog(s);
    }
    if take(Modifiers::COMMAND, Key::F8) {
        let here = s.ws.tabs.active_editor().filter(|e| e.path.extension().is_some_and(|x| x == "rs"));
        if let Some((path, line)) = here.map(|e| (e.path.clone(), e.doc.char_to_position(e.view.selection().head).line)) {
            toggle_breakpoint(s, &path, line);
        }
    }
}

/// The program's terminal has the focus.
pub fn console_has_focus(s: &AppState, ctx: &Context) -> bool {
    s.ws.debug.session.is_some() && ctx.memory(|m| m.focused()) == Some(console_id())
}

pub(crate) fn console_id() -> Id {
    crate::workspace::wid("debug-console")
}

// ---------------------------------------------------------------------------------------------
// Popups

pub fn show_popups(s: &mut AppState, ctx: &Context) {
    show_menu(s, ctx);
    breakpoint_ui::show(s, ctx);
    show_stop_first(s, ctx);
}

fn show_menu(s: &mut AppState, ctx: &Context) {
    let t = &crate::theme::T;
    let Some((rows, pos)) = s.ws.debug.menu.take() else { return };
    let mut chosen = None;
    let frame = egui::Frame::popup(&ctx.style())
        .fill(t.popup_bg)
        .stroke(egui::Stroke::new(1.0_f32, t.popup_border))
        .corner_radius(egui::CornerRadius::same(t.radius.popup as u8))
        .shadow(t.popup_shadow());
    let area = egui::Area::new(crate::workspace::wid("run-menu")).order(egui::Order::Foreground).fixed_pos(pos).constrain(true).show(ctx, |ui| {
        frame.show(ui, |ui| {
            for (i, r) in rows.iter().enumerate() {
                for mode in [Mode::Run, Mode::Debug] {
                    let text = format!("{} '{}'", mode.verb(), runnables::name(r));
                    if ui.add(egui::Button::new(RichText::new(text).font(t.ui_font())).frame(false).min_size(egui::vec2(200.0, 24.0))).clicked() {
                        chosen = Some((i, mode));
                    }
                }
            }
        });
    });
    if let Some((i, mode)) = chosen {
        start(s, rows[i].clone(), mode);
        return;
    }
    let rect = area.response.rect;
    let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p)));
    let escape = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    // A start from elsewhere, e.g. by its key, closes the menu too.
    if !outside && !escape {
        s.ws.debug.menu = Some((rows, pos));
    }
}

/// One session per project: a second start asks to stop the first.
fn show_stop_first(s: &mut AppState, ctx: &Context) {
    let Some((target, mode)) = s.ws.debug.pending.clone() else { return };
    let Some(running) = s.ws.debug.session.as_ref().filter(|x| x.is_active()).map(|x| x.name().to_string()) else {
        // It ended by itself.
        s.ws.debug.pending = None;
        start(s, target, mode);
        return;
    };
    let mut choice = None;
    let modal = egui::Modal::new(crate::workspace::wid("stop-first")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.label(RichText::new(format!("Stop '{running}'?")).strong());
        ui.add_space(4.0);
        ui.label(format!("'{running}' is running. {} '{}' starts after it stops.", mode.verb(), runnables::name(&target)));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(format!("Stop and {}", mode.verb())).clicked() {
                choice = Some(true);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(false);
            }
        });
    });
    if choice.is_none() && modal.should_close() {
        choice = Some(false);
    }
    let Some(go) = choice else { return };
    s.ws.debug.pending = None;
    if go {
        session::stop(s);
        start(s, target, mode);
    }
}

/// The configurations of `.harwex/ide.toml` as programs.
pub fn configured(s: &AppState) -> Vec<Runnable> {
    let root: PathBuf = s.ws.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
    s.ws.langs.config.debug.configs.iter().map(|c| runnables::from_config(c, &root)).collect()
}
