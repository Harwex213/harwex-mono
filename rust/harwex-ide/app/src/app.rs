//! The eframe app: frame layout and input routing. Feature logic lives in the other modules.

use std::path::PathBuf;
use std::time::Instant;

use egui::{pos2, Align, Context, CornerRadius, FontId, Frame, Id, Key, Layout, Margin, Modifiers, Modal, Rect, RichText, Sense, UiBuilder, ViewportCommand};
use ide_editor::{EditorAction, EditorView};

use crate::layout::{self, ToolWindow};
use crate::nav::{self, NavKind};
use crate::state::{AppState, TabEnv};
use crate::tabs::{TabBarEvent, TabContent};
use crate::testhook::TestScript;
use crate::icons::{self, Icon};
use crate::memory::{MemorySource, ProcessSource, RealSource};
use crate::{breadcrumbs, chrome, find, git, search, testhook, theme, tree};

pub use crate::persist::{STORAGE_LAST_FOLDER, STORAGE_LAYOUT};

/// The shell a new terminal tab runs instead of the user's login shell.
#[derive(Clone, Debug, Default)]
pub struct TerminalCommand {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// How the app starts. `main.rs` fills it from the command line; tests build it by hand.
pub struct AppOptions {
    /// Folder to open and activate, next to the restored ones.
    pub project: Option<PathBuf>,
    /// Reopen the projects of the last run (`persist.rs`).
    pub restore_last_folder: bool,
    /// File watching through `notify`. Tests turn it off: events arrive at OS-dependent times.
    pub watch_files: bool,
    /// Warm up `ide_ts::find_node` on a worker at startup.
    pub find_node_at_start: bool,
    /// Overrides the login shell for terminal tabs.
    pub terminal: Option<TerminalCommand>,
    /// For snapshot tests: toasts stay until dismissed, and durations ("12 ms", "3s ago") are
    /// not shown, so the same input always draws the same pixels.
    pub deterministic: bool,
    pub test: Option<TestScript>,
    /// The memory indicator's process source. `Auto` turns it off in deterministic mode.
    pub memory: MemorySource,
    /// Trash, Finder and the clipboard. `None` picks the system in a normal run and a
    /// recording stand-in in deterministic (test) mode, so tests never touch them.
    pub platform: Option<std::sync::Arc<dyn crate::fileops::Platform>>,
    /// Process start, for the timings log.
    pub start: Instant,
    /// The single-instance socket this process bound (`instance.rs`). `None` in tests.
    pub instance: Option<crate::instance::Server>,
    /// The SQLite file that keeps terminal tabs per project (`terminal_store.rs`). `None` (the
    /// default) keeps no tabs; tests that need it point it into their fixture folder.
    pub terminal_db: Option<PathBuf>,
    /// Where "Back up files before saving" keeps old versions (`settings::files`). `None` (the
    /// default, and every test that does not set it) makes no backups.
    pub backup_dir: Option<PathBuf>,
    /// The global settings file (`settings::global`). `None` (the default, and every test
    /// that does not set it) keeps the global settings in eframe storage.
    pub settings_file: Option<PathBuf>,
}

impl Default for AppOptions {
    fn default() -> Self {
        AppOptions {
            project: None,
            restore_last_folder: true,
            watch_files: true,
            find_node_at_start: true,
            terminal: None,
            deterministic: false,
            test: None,
            memory: MemorySource::Auto,
            platform: None,
            start: Instant::now(),
            instance: None,
            terminal_db: None,
            backup_dir: None,
            settings_file: None,
        }
    }
}

pub struct IdeApp {
    pub state: AppState,
    frames: u64,
}

impl IdeApp {
    pub fn new(state: AppState) -> IdeApp {
        IdeApp { state, frames: 0 }
    }

    /// Builds the app on `ctx`: theme, state, stored layout, and the project to open.
    /// `storage` is eframe's storage; tests pass `None` or an in-memory one.
    pub fn create(ctx: &Context, storage: Option<&dyn eframe::Storage>, options: AppOptions) -> IdeApp {
        theme::apply(ctx);
        // Tests take the macOS default instead of the machine's setting, through the same path.
        let interval = if options.deterministic { Some(chrome::DEFAULT_DOUBLE_CLICK_INTERVAL) } else { chrome::system_double_click_interval() };
        if let Some(interval) = interval {
            ctx.options_mut(|o| o.input_options.max_double_click_delay = interval);
        }
        let mut state = AppState::new(ctx.clone(), options.start);
        state.timings.quiet = options.deterministic;
        state.timings.log("window created");
        state.test = options.test;
        state.watch_files = options.watch_files;
        state.terminal_command = options.terminal.clone();
        state.ws.terminals.command = options.terminal;
        state.terminal_store = options.terminal_db.map(crate::terminal_store::TerminalStore::new);
        crate::settings::start(&mut state, options.backup_dir, options.deterministic);
        state.platform = match options.platform {
            Some(p) => p,
            None if options.deterministic => std::sync::Arc::new(crate::fileops::RecordingPlatform::new(std::env::temp_dir().join("harwex-ide-test-trash"))),
            None => std::sync::Arc::new(crate::fileops::SystemPlatform),
        };
        if !options.deterministic {
            state.input_log = crate::inputlog::InputLog::from_env();
            if let Some(log) = &state.input_log {
                log.note(format!("max_double_click_delay {:.3}", ctx.options(|o| o.input_options.max_double_click_delay)));
            }
        }
        if options.deterministic {
            state.deterministic = true;
            state.notifications.frozen = true;
        }
        let source: Option<std::sync::Arc<dyn ProcessSource>> = match options.memory {
            MemorySource::Auto if options.deterministic => None,
            MemorySource::Auto | MemorySource::Real => RealSource::new().map(|r| std::sync::Arc::new(r) as _),
            MemorySource::Off => None,
            MemorySource::Custom(s) => Some(s),
        };
        if let Some(source) = source {
            state.memory.start(source, state.jobs.window());
        }
        if options.find_node_at_start {
            // Warms ide-ts's node lookup (a login-shell probe can take ~0.5 s) before the
            // first navigation request needs it.
            state.jobs.window().spawn_quiet(ide_ts::find_node, |state, node| match node {
                Some(n) => state.timings.log(format!("node: {}", n.display())),
                None => state.notifications.warn("node not found", "TypeScript navigation needs node on PATH, in nvm or in /opt/homebrew/bin."),
            });
        }
        // Before any project opens: its config goes in force over the global defaults.
        crate::settings::load(&mut state, storage, options.settings_file);
        let mut restore = crate::persist::Restore::default();
        if let Some(storage) = storage {
            git::load_storage(&mut state, storage);
            find::load_storage(&mut state, storage);
            crate::debug::breakpoints::load_storage(&mut state, storage);
            restore = crate::persist::load(&mut state, storage);
        }
        if options.restore_last_folder {
            let mut active = None;
            for root in restore.roots {
                let id = state.open_workspace(root.clone());
                if restore.active.as_ref() == Some(&root) {
                    active = Some(id);
                }
            }
            if let Some(id) = active {
                state.activate(id);
            }
        }
        if let Some(folder) = options.project {
            state.open_workspace(folder);
        }
        if let Some(server) = options.instance {
            // A background or test window never pulls itself to the front.
            let focus = !options.deterministic && std::env::var_os("HARWEX_IDE_BACKGROUND").is_none_or(|v| v != "1");
            server.serve(state.jobs.window(), focus);
        }
        IdeApp::new(state)
    }
}

impl eframe::App for IdeApp {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        let s = &mut self.state;
        if let Some(log) = s.input_log.as_mut() {
            log.begin(ctx);
        }
        s.clicks.begin_frame(ctx);
        s.frame_clock.begin();
        self.frames += 1;
        if self.frames == 1 {
            s.timings.log("first frame (update called)");
        } else if self.frames == 2 {
            s.timings.log("second frame (first frame presented)");
        }
        // Each job callback is a section of its own (`drain_inbox`).
        s.drain_inbox();
        let mut t = Instant::now();
        shortcuts(s, ctx);
        chrome::sync(ctx, frame, s.test.as_mut().and_then(|t| t.chrome.as_mut()));
        lap(s, &mut t, "shortcuts");

        title_bar(s, ctx);
        // Right under the title bar while a merge/rebase/cherry-pick/revert is in progress.
        git::conflicts::banner(s, ctx);
        // In a big repository without git's file watcher.
        git::watch::banner(s, ctx);
        // Above the editor while an Unreal project has no compile database (task 085).
        crate::unreal::banner(s, ctx);
        status_bar(s, ctx);
        lap(s, &mut t, "title and status bars");
        let t = &theme::T;
        let unread = s.notifications.unread;
        let (terminals, changes) = (s.ws.terminals.len(), s.ws.git.changes.len());
        let program = s.ws.debug.is_active();
        let badge = |w: ToolWindow| match w {
            ToolWindow::Debug if program => layout::StripBadge::Dot,
            ToolWindow::Notifications if unread > 0 => layout::StripBadge::Dot,
            ToolWindow::Terminal => layout::StripBadge::Count(terminals),
            ToolWindow::Commit => layout::StripBadge::Count(changes),
            _ => layout::StripBadge::None,
        };
        let window = Frame::NONE.fill(t.window_bg);
        egui::SidePanel::left("left-strip").exact_width(t.space.strip_w).resizable(false).show_separator_line(false).frame(window).show(ctx, |ui| {
            layout::left_strip(ui, &mut s.ws.layout, badge);
        });
        // Islands: each tool window and the editor sit on the window background as a rounded
        // surface. Half a gap on each inner edge makes one gap between neighbours. No strip
        // sits on the right, so the islands keep a full gap to the right window edge.
        let half = (t.space.gap / 2.0) as i8;
        let gap = t.space.gap as i8;
        let (has_left, has_bottom) = (s.ws.layout.left.is_some(), s.ws.layout.bottom.is_some());
        if let Some(w) = s.ws.layout.bottom {
            egui::TopBottomPanel::bottom(crate::workspace::wid("bottom-tool-window"))
                .default_height(240.0)
                .height_range(80.0..=900.0)
                .resizable(true)
                .show_separator_line(false)
                .frame(window.inner_margin(Margin { top: half, right: gap, ..Margin::ZERO }))
                .show(ctx, |ui| timed_tool_window(s, ui, w));
        }
        if let Some(w) = s.ws.layout.left {
            egui::SidePanel::left(crate::workspace::wid("left-tool-window"))
                .default_width(300.0)
                .width_range(160.0..=900.0)
                .show_separator_line(false)
                .frame(window.inner_margin(Margin { right: half, bottom: if has_bottom { half } else { 0 }, ..Margin::ZERO }))
                .show(ctx, |ui| timed_tool_window(s, ui, w));
        }
        let editor_margin = Margin { left: if has_left { half } else { 0 }, right: gap, bottom: if has_bottom { half } else { 0 }, ..Margin::ZERO };
        egui::CentralPanel::default().frame(window.inner_margin(editor_margin)).show(ctx, |ui| {
            // The central panel's id is egui's own; the salt keeps the editor's ids per project.
            ui.push_id(crate::workspace::salt(), |ui| {
                layout::island(t.space.editor_pad).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    let t = Instant::now();
                    editor_area(s, ui);
                    s.frame_clock.note("editor", t.elapsed());
                });
            });
        });
        open_dropped_files(s, ctx);

        let mut t = Instant::now();
        if let Some(path) = search::show(s, ctx) {
            s.open_location(&path, None, true);
        }
        find::show_dialog(s, ctx);
        crate::tree_menu::show_dialogs(s, ctx);
        crate::settings::show(s, ctx);
        nav::show_popup(s, ctx);
        crate::lang::npm::show_popup(s, ctx);
        crate::rename_symbol::show(s, ctx);
        crate::unreal::show(s, ctx);
        crate::debug::show_popups(s, ctx);
        breadcrumbs::show_popup(s, ctx);
        crate::projects_popup::show(s, ctx);
        confirm_close(s, ctx);
        confirm_close_workspace(s, ctx);
        git::show_windows(s, ctx);
        s.notifications.show_toasts(ctx, 48.0);
        finish_tool_escape(s, ctx);
        crate::terminal::end_frame(s);
        crate::util::close_orphaned_context_menu(ctx);
        lap(s, &mut t, "popups and dialogs");

        s.tick_workspaces();
        crate::settings::files::tick(s, ctx);
        testhook::tick(s);
        lap(s, &mut t, "workspace ticks");
        if !s.jobs.running().is_empty() {
            // Keeps the spinner turning; ~10 fps is enough and costs nothing measurable.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(log) = s.input_log.as_mut() {
            log.end();
        }
        if let Some(slow) = s.frame_clock.end() {
            report_slow_frame(s, &slow);
        }
    }

    fn raw_input_hook(&mut self, _ctx: &Context, raw_input: &mut egui::RawInput) {
        crate::testhook::tree_hits::inject(&mut self.state, raw_input);
        if let Some(log) = self.state.input_log.as_mut() {
            log.raw(raw_input);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        crate::persist::save(&mut self.state, storage);
        git::save_storage(&self.state, storage);
        find::save_storage(&self.state, storage);
        crate::debug::breakpoints::save_storage(&mut self.state, storage);
        crate::settings::save_storage(&self.state, storage);
        // Terminal tabs live in their own database; this refreshes the shells' directories.
        crate::terminal::save_all(&mut self.state);
    }

    fn on_exit(&mut self) {
        // Before the shells die: their working directories are read now.
        crate::terminal::flush_on_exit(&mut self.state);
        self.state.shutdown_all();
    }
}

/// Notes the time since `t` as section `name` and restarts `t`.
fn lap(s: &mut AppState, t: &mut Instant, name: &'static str) {
    s.frame_clock.note(name, t.elapsed());
    *t = Instant::now();
}

fn timed_tool_window(s: &mut AppState, ui: &mut egui::Ui, w: ToolWindow) {
    let t = Instant::now();
    tool_window(s, ui, w);
    s.frame_clock.note(w.title(), t.elapsed());
}

/// One timings line per slow frame. Outside the tests it also goes to the Notifications log,
/// because an IDE started from the Finder has no stderr to read.
fn report_slow_frame(s: &mut AppState, slow: &crate::frame_clock::SlowFrame) {
    let line = slow.line();
    s.timings.log(&line);
    if !s.deterministic {
        s.notifications.log_only(crate::notifications::Level::Info, "Slow frame", line);
    }
}

fn shortcuts(s: &mut AppState, ctx: &Context) {
    nav::take_popup_keys(s, ctx);
    crate::lang::npm::take_keys(s, ctx);
    find::take_keys(s, ctx);
    crate::projects_popup::take_keys(s, ctx);
    breadcrumbs::take_keys(s, ctx);
    track_tool_press(s, ctx);
    // Before the terminal: a focused terminal or a text field would read Shift+Esc as Escape.
    if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Escape)) {
        hide_active_tool_window(s, ctx);
    }
    // Before the terminal, like a browser's tab keys: the shell never sees them. ⇧⌘T first,
    // because consume_key(COMMAND, T) ignores an extra Shift.
    let (reopen_t, new_term_t) = ctx.input_mut(|i| (i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::T), i.consume_key(Modifiers::COMMAND, Key::T)));
    if reopen_t {
        crate::tabs::reopen_closed(s);
    }
    if new_term_t {
        crate::terminal::open_new(s);
    }
    // Before the terminal, like IDEA: the shell never gets Cmd keys, and the terminal reports
    // only mouse buttons 1-3 to its program.
    nav::mouse_buttons(s, ctx);
    tool_window_keys(s, ctx);
    // An editor tab drag takes Escape before the terminal and the editor do.
    s.ws.tabs.take_escape(ctx);
    // A focused terminal gets every key except Alt+F12 and Escape.
    if crate::terminal::shortcuts(s, ctx) {
        return;
    }
    // The program of the Debug console reads its keys like a shell does; the debugger keeps its
    // function keys there.
    let console = crate::debug::console_has_focus(s, ctx);
    crate::debug::shortcuts(s, ctx, console);
    if console {
        return;
    }
    arm_tool_escape(s, ctx);
    breadcrumbs::shortcut(s, ctx);
    crate::terminal::open_here(s, ctx);
    let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
    // Most specific first: consume_key ignores extra Shift. ⇧⌘R (Replace in Files) is taken
    // here, before the editor's ⌘R.
    let mut replace_r = false;
    let (search_o, find_f, save_all, save, close, back, fwd, back_alt, fwd_alt) = ctx.input_mut(|i| {
        (
            i.consume_key(cmd_shift, Key::O),
            i.consume_key(cmd_shift, Key::F) || {
                replace_r = i.consume_key(cmd_shift, Key::R);
                replace_r
            },
            i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::S),
            i.consume_key(Modifiers::COMMAND, Key::S),
            i.consume_key(Modifiers::COMMAND, Key::W),
            i.consume_key(Modifiers::COMMAND, Key::OpenBracket),
            i.consume_key(Modifiers::COMMAND, Key::CloseBracket),
            i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowLeft),
            i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowRight),
        )
    });
    let (push_k, recent_e) = ctx.input_mut(|i| (i.consume_key(cmd_shift, Key::K), i.consume_key(Modifiers::COMMAND, Key::E)));
    // IDEA's Reformat Code (⌥⌘L) and Settings (⌘,).
    let (reformat, settings) = ctx.input_mut(|i| (i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::L), i.consume_key(Modifiers::COMMAND, Key::Comma)));
    // IDEA's "Branches..." (Ctrl+Shift+`) and "Select In > Project View" (Alt+F1).
    let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
    let (branches, select_in) = ctx.input_mut(|i| (i.consume_key(ctrl_shift, Key::Backtick), i.consume_key(Modifiers::ALT, Key::F1)));
    // Shift+F2 first: `consume_key(NONE, F2)` ignores an extra Shift.
    let (prev_problem, next_problem) = ctx.input_mut(|i| (i.consume_key(Modifiers::SHIFT, Key::F2), i.consume_key(Modifiers::NONE, Key::F2)));
    if prev_problem || next_problem {
        crate::diagnostics::goto_next(s, next_problem);
    }
    editor_find_keys(s, ctx);
    if select_in {
        tree::select_opened_file(s);
    }
    if recent_e && s.ws.project.is_some() {
        s.ws.search.open_recent();
    }
    if s.ws.git.repo.is_some() {
        if branches {
            let anchor = s.ws.git_ui.branches_anchor.unwrap_or(pos2(chrome::current(ctx).content_x, theme::T.space.title_h));
            git::open_branches_popup(s, anchor);
        }
        if push_k {
            git::push_clicked(s);
        }
    }
    let double_shift = s.ws.search.detect_double_shift(ctx);
    if (search_o || double_shift) && s.ws.project.is_some() {
        s.ws.search.open();
    }
    if find_f && s.ws.project.is_some() {
        // From the Project tree, Find and Replace in Files search the selected folder.
        if tree::has_focus(ctx) {
            let dir = s.ws.tree.selected_dir();
            s.ws.find.open_scoped(dir, replace_r);
        } else {
            let selected = s.ws.tabs.active_editor().map(|e| e.doc.slice(e.view.selection().range()));
            s.ws.find.open_scoped(None, replace_r);
            s.ws.find.open_dialog(selected);
        }
    }
    if save_all {
        crate::save::save_all(s, crate::save::Reason::Explicit);
    } else if save && !git::diff::save_active(s) {
        if let Some(id) = s.ws.tabs.active {
            crate::save::save(s, crate::save::Target::Tab(id), crate::save::Reason::Explicit);
        }
    }
    if reformat {
        crate::format::reformat_active(s);
    }
    if settings && s.ws.project.is_some() {
        crate::settings::open(s);
    }
    if close {
        if let Some(id) = s.ws.tabs.active {
            s.close_tab(id, false);
        }
    }
    if back || back_alt {
        nav::go_back(s);
    }
    if fwd || fwd_alt {
        nav::go_forward(s);
    }
}

/// The editor's find bar: Cmd+F, Cmd+R, Find Next, Find Previous and Select All
/// Occurrences (`ide_editor::keys`). They act on the active editor while it or its bar has the focus (or nothing
/// has), never on another text field. From a tool window they focus the editor first.
fn editor_find_keys(s: &mut AppState, ctx: &Context) {
    // ⌃⌘G / ⇧⌘G / ⌘G on macOS; Ctrl+Alt+Shift+J / Shift+F3 / F3 elsewhere, where Ctrl+G and
    // Ctrl+Cmd+G would be one key (`command` is Ctrl there).
    use ide_editor::keys;
    let (all_mods, all_key) = keys::select_all_occurrences();
    let (prev_mods, prev_key) = keys::find_previous();
    let (next_mods, next_key) = keys::find_next();
    let Some(owns) = s.ws.tabs.active_editor().map(|e| ctx.memory(|m| m.focused()).is_none() || e.view.owns_focus(ctx)) else { return };
    // From a tool window (not its text fields) these keys move to the editor and act there.
    let from_tool = !owns && focused_tool_side(&s.ws, ctx).is_some() && !ctx.memory(|m| m.focused()).is_some_and(|id| egui::text_edit::TextEditState::load(ctx, id).is_some());
    let Some(e) = s.ws.tabs.active_editor_mut() else { return };
    if !owns && !from_tool {
        return;
    }
    let (select_all, prev, next, replace, find) = ctx.input_mut(|i| {
        (
            i.consume_key(all_mods, all_key),
            i.consume_key(prev_mods, prev_key),
            i.consume_key(next_mods, next_key),
            i.consume_key(Modifiers::COMMAND, Key::R),
            i.consume_key(Modifiers::COMMAND, Key::F),
        )
    });
    // The find bar focuses its own query field; the other keys leave the caret in the text.
    if from_tool && (next || prev || select_all) {
        e.view.request_focus();
    }
    if find || replace {
        e.view.open_find(&e.doc, replace);
    }
    if next {
        e.view.find_next();
    }
    if prev {
        e.view.find_previous();
    }
    if select_all {
        e.view.select_all_occurrences(&mut e.doc);
    }
}

/// The title bar, merged with the window chrome like IDEA's New UI: the macOS window buttons,
/// vertically centered (`chrome`), and a group of the project widget (badge, name), Settings and
/// the current branch, centered on the window (`title_group_place`). A soft tint of the badge
/// color runs across it from the left.
fn title_bar(s: &mut AppState, ctx: &Context) {
    let t = &theme::T;
    egui::TopBottomPanel::top("title-bar").exact_height(t.space.title_h).show_separator_line(false).frame(Frame::NONE.fill(t.window_bg)).show(ctx, |ui| {
        let full = ui.max_rect();
        let name = s.ws.project.as_ref().map(|p| p.name.clone());
        let badge = name.as_deref().map(|n| t.badge_color(n));
        if let Some(color) = badge {
            paint_tint(ui.painter(), full, color);
        }
        // The empty part of the bar moves the window; a double click zooms it.
        let drag = ui.interact(full, Id::new("title-bar-drag"), Sense::click_and_drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if s.clicks.double(&drag) {
            // Tests do not depend on the user's macOS setting.
            let action = if s.deterministic { chrome::DoubleClick::Zoom } else { chrome::system_double_click() };
            match action {
                chrome::DoubleClick::Zoom => {
                    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }
                chrome::DoubleClick::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                chrome::DoubleClick::Nothing => {}
            }
        }
        let has_branch = s.ws.git.repo.is_some();
        let branch_label = has_branch.then(|| {
            let branch = s.ws.git.branch.clone().unwrap_or_else(|| "...".into());
            if s.ws.git.detached {
                format!("detached: {branch}")
            } else {
                branch
            }
        });
        let project_text = name.as_deref().unwrap_or("Open Folder...").to_string();
        let project_badge = name.as_deref().map(|n| (initials(n), badge.unwrap_or(t.accent)));
        let measure = |text: &str, font: egui::FontId| ui.painter().layout_no_wrap(text.to_string(), font, t.text).size().x;
        let project_text_w = measure(&project_text, t.semibold(t.font.ui));
        let branch_text_w = branch_label.as_deref().map_or(0.0, |b| measure(b, t.ui_font()));
        let place = title_group_place(
            full.min.x..full.max.x,
            full.min.x + chrome::current(ctx).content_x,
            TitleGroup { project_fixed: title_widget_fixed_w(project_badge.is_some()), project_text: project_text_w, settings: t.space.strip_button - 4.0, branch_fixed: has_branch.then_some(BRANCH_FIXED_W), branch_text: branch_text_w },
        );
        let mut row = ui.new_child(UiBuilder::new().max_rect(full.shrink2(egui::vec2(0.0, 6.0))).layout(Layout::left_to_right(Align::Center)));
        row.add_space(place.x - full.min.x);
        row.spacing_mut().item_spacing.x = 0.0;
        let open_projects = s.all_ws().count();
        let project = title_widget(&mut row, project_badge, &project_text, place.project_text, &format!("Project {}", name.as_deref().unwrap_or("")), s.projects.open, open_projects);
        crate::projects_popup::on_widget(s, &row, &project);
        row.add_space(TITLE_GAP);
        let settings = layout::icon_button(&mut row, Icon::Settings, "Settings", "Settings");
        if settings.clicked() {
            crate::settings::open(s);
        }
        // The branch is display-only. The branches popup opens with Ctrl+Shift+` and drops
        // down from here.
        if let Some(label) = branch_label {
            row.add_space(TITLE_GAP);
            let r = branch_widget(&mut row, &label, place.branch_text);
            s.ws.git_ui.branches_anchor = Some(r.rect.left_bottom() + egui::vec2(0.0, 4.0));
        }
    });
}

/// The badge color fading out to the right across the title bar.
fn paint_tint(painter: &egui::Painter, rect: Rect, color: egui::Color32) {
    let t = &theme::T;
    let strong = color.gamma_multiply(t.title_tint_alpha as f32 / 255.0);
    let mid = egui::pos2(rect.min.x + rect.width() * 0.45, rect.max.y);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), strong);
    mesh.colored_vertex(egui::pos2(mid.x, rect.min.y), t.clear);
    mesh.colored_vertex(mid, t.clear);
    mesh.colored_vertex(rect.left_bottom(), strong);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// "harwex-mono" -> "HM", "ide" -> "ID".
pub fn initials(name: &str) -> String {
    let parts: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|p| !p.is_empty()).collect();
    let mut out: String = match parts.as_slice() {
        [] => String::new(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    out.make_ascii_uppercase();
    out.to_uppercase()
}

/// The space between the project widget, Settings and the branch.
const TITLE_GAP: f32 = 6.0;
/// The branch widget without its text: padding, icon, gap, padding.
const BRANCH_FIXED_W: f32 = 8.0 + 16.0 + 6.0 + 8.0;
/// A name never truncates below this width.
const TITLE_TEXT_MIN_W: f32 = 24.0;

/// The project widget without its text: padding, badge, chevron.
fn title_widget_fixed_w(badge: bool) -> f32 {
    let badge_w = if badge { 20.0 + 8.0 } else { 0.0 };
    8.0 + badge_w + 6.0 + 12.0 + 8.0
}

/// The widths of the title bar group: the project widget, Settings and the optional branch.
#[derive(Clone, Copy, Debug)]
pub struct TitleGroup {
    pub project_fixed: f32,
    pub project_text: f32,
    pub settings: f32,
    pub branch_fixed: Option<f32>,
    pub branch_text: f32,
}

/// Where the title bar group goes: its left x and the text widths after truncation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TitlePlace {
    pub x: f32,
    pub project_text: f32,
    pub branch_text: f32,
}

/// Centers the group on the window width (`bar`). A narrow window moves the group right until it
/// starts at `content_x` (after the macOS buttons). When the group still does not fit before the
/// right padding, the longer name truncates first, then both.
pub fn title_group_place(bar: std::ops::Range<f32>, content_x: f32, g: TitleGroup) -> TitlePlace {
    let right = bar.end - theme::T.space.title_pad;
    let fixed = g.project_fixed + TITLE_GAP + g.settings + g.branch_fixed.map_or(0.0, |b| TITLE_GAP + b);
    let branch_text = if g.branch_fixed.is_some() { g.branch_text } else { 0.0 };
    let (mut project_text, mut branch_text) = (g.project_text, branch_text);
    let room = (right - content_x - fixed).max(0.0);
    if project_text + branch_text > room {
        if g.branch_fixed.is_none() {
            project_text = room;
        } else {
            let half = room / 2.0;
            if project_text <= half {
                branch_text = room - project_text;
            } else if branch_text <= half {
                project_text = room - branch_text;
            } else {
                project_text = half;
                branch_text = half;
            }
        }
        project_text = project_text.max(TITLE_TEXT_MIN_W.min(g.project_text));
        branch_text = branch_text.max(TITLE_TEXT_MIN_W.min(g.branch_text));
    }
    let width = fixed + project_text + branch_text;
    let center = (bar.start + bar.end) / 2.0;
    let x = (center - width / 2.0).max(content_x).round();
    TitlePlace { x, project_text, branch_text }
}

/// One line of `text`, cut with `…` to `max_w`.
fn title_galley(ui: &egui::Ui, text: &str, font: egui::FontId, max_w: f32) -> std::sync::Arc<egui::Galley> {
    let t = &theme::T;
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, t.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.ceil());
    ui.painter().layout_job(job)
}

/// A title bar widget: an optional badge, a text and a dropdown chevron, with a hover fill.
/// `text_w`: the room for the text, which truncates with `…` beyond it. `open`: its popup is
/// open, so it keeps the hover fill. `projects`: the open projects; a count badge on the
/// initials shows it above 1.
fn title_widget(ui: &mut egui::Ui, badge: Option<(String, egui::Color32)>, text: &str, text_w: f32, label: &str, open: bool, projects: usize) -> egui::Response {
    let t = &theme::T;
    let galley = title_galley(ui, text, t.semibold(t.font.ui), text_w);
    let badge_w = if badge.is_some() { 20.0 + 8.0 } else { 0.0 };
    let size = egui::vec2(title_widget_fixed_w(badge.is_some()) + text_w, t.space.title_h - 12.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    crate::util::label_widget(&resp, egui::WidgetType::Button, label);
    let painter = ui.painter();
    let hovered = resp.hovered() || open;
    if hovered {
        painter.rect_filled(rect, t.radius.button, t.hover_on_window);
    }
    let mut x = rect.min.x + 8.0;
    if let Some((initials, color)) = badge {
        let b = Rect::from_min_size(egui::pos2(x, rect.center().y - 10.0), egui::vec2(20.0, 20.0));
        painter.rect_filled(b, t.radius.badge, color);
        painter.text(b.center(), egui::Align2::CENTER_CENTER, initials, t.semibold(t.font.badge), t.badge_text);
        if projects > 1 {
            // The tint under the bar is faint; the plain bar color makes a clean enough ring.
            let ring = if hovered { t.hover_on_window } else { t.window_bg };
            crate::badge::show(ui, Id::new("title-projects-badge"), b.right_top() + egui::vec2(-1.0, 1.0), projects, ring, format!("{projects} open projects"));
        }
        x += badge_w;
    }
    painter.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley.clone(), t.text);
    x = rect.max.x - 8.0 - 12.0;
    icons::paint(painter, Rect::from_center_size(egui::pos2(x + 6.0, rect.center().y + 1.0), egui::vec2(12.0, 12.0)), Icon::ChevronDown, t.text_dim);
    resp
}

/// The current branch: an icon and the name. It takes no clicks.
fn branch_widget(ui: &mut egui::Ui, branch: &str, text_w: f32) -> egui::Response {
    let t = &theme::T;
    let galley = title_galley(ui, branch, t.ui_font(), text_w);
    let size = egui::vec2(BRANCH_FIXED_W + text_w, t.space.title_h - 12.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    crate::util::label_widget(&resp, egui::WidgetType::Label, format!("Branch {branch}"));
    let painter = ui.painter();
    let mut x = rect.min.x + 8.0;
    icons::paint(painter, Rect::from_min_size(egui::pos2(x, rect.center().y - 8.0), egui::vec2(16.0, 16.0)), Icon::Branch, t.icon);
    x += 22.0;
    painter.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, t.text);
    resp
}

fn status_bar(s: &mut AppState, ctx: &Context) {
    let t = &theme::T;
    let panel = egui::TopBottomPanel::bottom("status-bar").exact_height(t.space.status_h).show_separator_line(false).frame(Frame::NONE.fill(t.window_bg).inner_margin(Margin::symmetric(10, 2))).show(ctx, |ui| {
        let full = ui.max_rect();
        // The right part goes first: the breadcrumbs get the width that is left.
        let right = ui
            .scope_builder(UiBuilder::new().max_rect(full).layout(Layout::right_to_left(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                status_right(s, ui);
            })
            .response
            .rect;
        let left = Rect::from_min_max(full.min, pos2((right.min.x - 16.0).max(full.min.x), full.max.y));
        ui.scope_builder(UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)).id_salt(crate::workspace::salt()), |ui| {
            ui.set_clip_rect(left);
            breadcrumbs::bar(s, ui);
            if let Some(note) = s.notifications.log().last() {
                if note.time.elapsed().as_secs() < 60 && ui.available_width() > 60.0 {
                    if !s.ws.breadcrumbs.slots.is_empty() {
                        ui.add_space(12.0);
                    }
                    ui.add(egui::Label::new(RichText::new(&note.title).size(t.font.small).color(t.text_dim)).truncate());
                }
            }
        });
    });
    // The breadcrumb popups rest on the top edge of the status bar.
    s.ws.breadcrumbs.baseline = Some(panel.response.rect.min.y);
}

fn status_right(s: &mut AppState, ui: &mut egui::Ui) {
    let t = &theme::T;
    // A narrow window keeps its room for the breadcrumbs.
    let wide = ui.available_width() >= 800.0;
    let item = |ui: &mut egui::Ui, text: &str, color: egui::Color32| {
        ui.label(RichText::new(text).size(t.font.small).color(color));
    };
    // Right to left: the memory indicator sits in the bottom right corner.
    // The branch lives in the title bar; the caret position is not shown. The language stays:
    // it tells whether the IDE understands the file or treats it as plain text.
    crate::memory::status_widget(s, ui);
    // Read the tab first: the Unreal item below needs `s` mutably.
    let editor = s.ws.tabs.active_tab().and_then(|tab| match &tab.content {
        TabContent::Editor(e) => Some((e.doc.language().name(), e.lang.and_then(|l| s.ws.langs.status(l, &e.path)), e.read_only)),
        TabContent::Custom(_) => None,
    });
    if let Some((language, backend, read_only)) = editor {
        item(ui, language, t.text);
        // The Unreal project and engine of a C/C++ file: "clangd 22.1 · Game2 · UE 5.8".
        let unreal = crate::unreal::status_label(s);
        let is_unreal = unreal.is_some();
        let backend = match (backend, unreal) {
            (Some(b), Some(u)) => Some(format!("{b} · {u}")),
            (b, u) => b.or(u),
        };
        if let Some(backend) = backend.filter(|_| wide) {
            // An Unreal file's text opens the compile database menu (task 120).
            if is_unreal {
                crate::unreal::status_item(s, ui, &backend);
            } else {
                item(ui, &backend, t.text_dim);
            }
        }
        if read_only {
            item(ui, "read-only", t.warning);
        }
    }
    // A fixed-width slot, so a job that starts or ends never moves the breadcrumbs.
    crate::progress::status_widget(s, ui, if wide { crate::progress::SLOT_W } else { crate::progress::SLOT_W_NARROW });
}

/// A tool window island: the header with the title and the hide button, then the body.
fn tool_window(s: &mut AppState, ui: &mut egui::Ui, w: ToolWindow) {
    let t = &theme::T;
    let island = layout::island(0.0).inner_margin(Margin { left: t.space.island_pad as i8, right: t.space.island_pad as i8, top: 0, bottom: t.space.island_pad as i8 / 2 }).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        let mut locate = false;
        let can_locate = w == ToolWindow::Project && breadcrumbs::active_file(s).is_some();
        let extra = |ui: &mut egui::Ui| match w {
            ToolWindow::Project => {
                let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::ChevronDown, t.text_dim);
            }
            ToolWindow::Terminal => crate::terminal::header_tabs(s, ui),
            ToolWindow::Git => git::log_header(s, ui),
            ToolWindow::Find => crate::find_window::header_tabs(s, ui),
            ToolWindow::Debug => crate::debug::window::header(s, ui),
            _ => {}
        };
        let actions = |ui: &mut egui::Ui| {
            if w == ToolWindow::Project {
                locate = layout::icon_button_enabled(ui, can_locate, Icon::Locate, "Select Opened File", "Select Opened File (⌥F1)").clicked();
            }
        };
        let hide = layout::header_with_actions(ui, w.title(), extra, actions);
        if locate {
            tree::select_opened_file(s);
        }
        if hide {
            match w.side() {
                layout::Side::Left => s.ws.layout.left = None,
                layout::Side::Bottom => s.ws.layout.bottom = None,
            }
            return;
        }
        // The header can hide its own window (closing the last terminal tab does). The body
        // must not run then: the Terminal body would start a new shell in the hidden window.
        if s.ws.layout.left != Some(w) && s.ws.layout.bottom != Some(w) {
            return;
        }
        tool_window_body(s, ui, w);
    });
    note_tool_window_use(ui.ctx(), w, island.response.rect);
    focus_activated(ui.ctx(), w, island.response.rect);
}

/// Which side's tool window Shift+Esc hides: the one used last (per project).
fn last_tool_side_id() -> Id {
    crate::workspace::wid("last-tool-window-side")
}

/// Stores the island rect of `w`'s side and marks the side as the last used one when the
/// window has just been shown.
fn note_tool_window_use(ctx: &Context, w: ToolWindow, rect: Rect) {
    let side = w.side();
    let shown_id = crate::workspace::wid(match side {
        layout::Side::Left => "left-tool-window-shown",
        layout::Side::Bottom => "bottom-tool-window-shown",
    });
    // The window and the pass it was drawn in: a gap of a pass means it was hidden meanwhile.
    let pass = ctx.cumulative_pass_nr();
    let fresh = ctx.data_mut(|d| {
        let before = d.get_temp::<(ToolWindow, u64)>(shown_id);
        d.insert_temp(shown_id, (w, pass));
        before != Some((w, pass.wrapping_sub(1)))
    });
    ctx.data_mut(|d| {
        d.insert_temp(island_rect_id(side), rect);
        if fresh {
            d.insert_temp(last_tool_side_id(), side);
        }
    });
}

fn island_rect_id(side: layout::Side) -> Id {
    crate::workspace::wid(match side {
        layout::Side::Left => "left-tool-window-rect",
        layout::Side::Bottom => "bottom-tool-window-rect",
    })
}

fn last_press_side_id() -> Id {
    crate::workspace::wid("last-press-tool-window-side")
}

fn tool_side_open(ws: &crate::workspace::Workspace, side: layout::Side) -> bool {
    match side {
        layout::Side::Left => ws.layout.left.is_some(),
        layout::Side::Bottom => ws.layout.bottom.is_some(),
    }
}

/// The open tool window under `pos`, by last frame's island rects.
fn tool_side_at(ws: &crate::workspace::Workspace, ctx: &Context, pos: egui::Pos2) -> Option<layout::Side> {
    [layout::Side::Left, layout::Side::Bottom].into_iter().find(|&side| tool_side_open(ws, side) && ctx.data(|d| d.get_temp::<Rect>(island_rect_id(side))).is_some_and(|r| r.contains(pos)))
}

/// Remembers where each press lands: in a tool window (which becomes the last used one) or
/// elsewhere. A tool window without focusable widgets is active only through this.
fn track_tool_press(s: &AppState, ctx: &Context) {
    let Some(origin) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.press_origin() } else { None }) else { return };
    let side = tool_side_at(&s.ws, ctx, origin);
    ctx.data_mut(|d| {
        d.insert_temp(last_press_side_id(), side);
        if let Some(side) = side {
            d.insert_temp(last_tool_side_id(), side);
        }
    });
}

/// The tool window that has the keyboard: the focused widget lies on its island, or nothing
/// has focus and the last press landed in it.
fn focused_tool_side(ws: &crate::workspace::Workspace, ctx: &Context) -> Option<layout::Side> {
    if ws.layout.bottom == Some(ToolWindow::Terminal) && ws.terminals.has_focus(ctx) {
        return Some(layout::Side::Bottom);
    }
    if ws.layout.left == Some(ToolWindow::Project) && tree::has_focus(ctx) {
        return Some(layout::Side::Left);
    }
    let Some(id) = ctx.memory(|m| m.focused()) else {
        return ctx.data(|d| d.get_temp::<Option<layout::Side>>(last_press_side_id())).flatten().filter(|&side| tool_side_open(ws, side));
    };
    // `read_response` surrenders the focus of a widget that a press misses, so it is asked only
    // on frames without a press.
    if ctx.input(|i| i.pointer.any_pressed()) {
        return None;
    }
    let r = ctx.read_response(id)?;
    if r.layer_id.order != egui::Order::Background {
        return None;
    }
    tool_side_at(ws, ctx, r.rect.center())
}

fn tool_escape_id() -> Id {
    crate::workspace::wid("tool-window-escape")
}

/// Esc in a tool window gives the editor the keys, like IDEA; the window stays open. The
/// decision uses the focus at the start of the frame, but `finish_tool_escape` acts only when
/// no inner widget consumed the Esc meanwhile (a rename, a drag, a filter field). An open
/// popup, context menu, modal or drag takes the Esc for itself.
fn arm_tool_escape(s: &AppState, ctx: &Context) {
    let armed = s.ws.tabs.active_editor().is_some()
        && ctx.input(|i| i.modifiers.is_none() && i.key_pressed(Key::Escape))
        && !ctx.is_context_menu_open()
        && !ctx.memory(|m| m.any_popup_open() || m.top_modal_layer().is_some())
        && ctx.dragged_id().is_none()
        && focused_tool_side(&s.ws, ctx).is_some();
    ctx.data_mut(|d| d.insert_temp(tool_escape_id(), armed));
}

fn finish_tool_escape(s: &mut AppState, ctx: &Context) {
    let armed = ctx.data_mut(|d| d.remove_temp::<bool>(tool_escape_id())).unwrap_or(false);
    if armed && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        crate::terminal::focus_editor(s, ctx);
    }
}

/// Shift+Esc, like IDEA: hides the last used tool window and gives the editor the keys.
/// Without an open tool window it does nothing.
fn hide_active_tool_window(s: &mut AppState, ctx: &Context) {
    let open = |side: layout::Side| tool_side_open(&s.ws, side);
    // The window with the keyboard wins over the last used one (Alt+F12, Alt+F1 move the focus).
    let last = focused_tool_side(&s.ws, ctx).or_else(|| ctx.data(|d| d.get_temp::<layout::Side>(last_tool_side_id())));
    let Some(side) = last.filter(|&side| open(side)).or_else(|| [layout::Side::Bottom, layout::Side::Left].into_iter().find(|&side| open(side))) else {
        return;
    };
    match side {
        layout::Side::Left => s.ws.layout.left = None,
        layout::Side::Bottom => s.ws.layout.bottom = None,
    }
    crate::terminal::focus_editor(s, ctx);
}

fn hidden_tool_windows_id() -> Id {
    crate::workspace::wid("hidden-tool-windows")
}

fn activated_tool_window_id() -> Id {
    crate::workspace::wid("activated-tool-window")
}

/// IDEA's tool window keys: ⌘1 Project, ⌘0 Commit, ⌘9 Git, ⌘6 Problems, ⌘5 Debug (Alt+F12 Terminal is
/// in `terminal::shortcuts`), and ⇧⌘F12 Hide All Tool Windows, which restores them when
/// pressed again.
fn tool_window_keys(s: &mut AppState, ctx: &Context) {
    let hide_all = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::F12));
    if hide_all {
        let id = hidden_tool_windows_id();
        let mut saved = ctx.data(|d| d.get_temp::<layout::Layout>(id));
        let hid = s.ws.layout.toggle_all(&mut saved);
        ctx.data_mut(|d| match saved {
            Some(l) => d.insert_temp(id, l),
            None => d.remove::<layout::Layout>(id),
        });
        if hid {
            crate::terminal::focus_editor(s, ctx);
        }
        return;
    }
    // Exact modifiers: consume_key ignores an extra Shift, and ⇧⌘<digit> is not ours. IDEA's
    // Windows keymap uses Alt+<digit>; Ctrl+<digit> stays free there.
    let digit = ctx.input_mut(|i| {
        let m = i.modifiers;
        let (exact, mods) = if ide_editor::keys::MAC {
            (m.command_only(), Modifiers::COMMAND)
        } else {
            (m.alt && !m.ctrl && !m.shift && !m.command, Modifiers::ALT)
        };
        if !exact {
            return None;
        }
        [Key::Num1, Key::Num0, Key::Num9, Key::Num6, Key::Num5].into_iter().find(|&k| i.consume_key(mods, k))
    });
    if let Some(w) = digit.and_then(ToolWindow::for_digit) {
        activate_tool_window(s, ctx, w);
    }
}

/// IDEA's Activate Tool Window: shows `w` and gives it the keys; when `w` already has them,
/// hides it and gives the editor the keys.
fn activate_tool_window(s: &mut AppState, ctx: &Context, w: ToolWindow) {
    let side = w.side();
    let shown = s.ws.layout.left == Some(w) || s.ws.layout.bottom == Some(w);
    if shown && focused_tool_side(&s.ws, ctx) == Some(side) {
        match side {
            layout::Side::Left => s.ws.layout.left = None,
            layout::Side::Bottom => s.ws.layout.bottom = None,
        }
        crate::terminal::focus_editor(s, ctx);
        return;
    }
    s.ws.layout.show(w);
    // Until the window's list takes the focus (`focus_activated`), the window counts as used
    // by a press, so Esc, Shift+Esc and a second press see it as the active one. A window
    // without a focusable list (Problems, Notifications) stays so.
    if let Some(id) = ctx.memory(|m| m.focused()) {
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
    ctx.data_mut(|d| {
        d.insert_temp(last_press_side_id(), Some(side));
        d.insert_temp(last_tool_side_id(), side);
    });
    if w == ToolWindow::Project {
        s.ws.tree.focus_pending();
    } else {
        let pending = Activated { window: w, since: ctx.input(|i| i.time), pass: ctx.cumulative_pass_nr() };
        ctx.data_mut(|d| d.insert_temp(activated_tool_window_id(), pending));
    }
}

/// A ⌘<digit> activation that waits for the window's list to take the focus.
#[derive(Clone, Copy)]
struct Activated {
    window: ToolWindow,
    /// egui time of the key press.
    since: f64,
    /// The last pass that drew the window.
    pass: u64,
}

/// After `w`'s body is drawn: if ⌘<digit> activated it, the biggest keyboard-only widget on its
/// island (the Commit tree, the Git log table, the Find results tree) takes the focus. A list
/// that loads later (the Git log) still gets it, until the user presses a key or a button, the
/// window misses a pass, or `ACTIVATE_WAIT_S` passes.
fn focus_activated(ctx: &Context, w: ToolWindow, rect: Rect) {
    const ACTIVATE_WAIT_S: f64 = 5.0;
    let id = activated_tool_window_id();
    let Some(mut pending) = ctx.data(|d| d.get_temp::<Activated>(id)) else { return };
    if pending.window.side() != w.side() {
        return;
    }
    let now = ctx.cumulative_pass_nr();
    let (time, input) = ctx.input(|i| (i.time, i.pointer.any_pressed() || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))));
    let stale = pending.window != w || now > pending.pass + 1 || time > pending.since + ACTIVATE_WAIT_S || (input && time > pending.since);
    if stale {
        ctx.data_mut(|d| d.remove::<Activated>(id));
        return;
    }
    let target = ctx.viewport(|v| {
        v.this_pass
            .widgets
            .layers()
            .filter(|(layer, _)| layer.order == egui::Order::Background)
            .flat_map(|(_, widgets)| widgets.iter())
            .filter(|r| r.sense == Sense::focusable_noninteractive() && rect.contains(r.rect.center()))
            .max_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
            .map(|r| r.id)
    });
    match target {
        Some(target) => {
            ctx.memory_mut(|m| m.request_focus(target));
            ctx.data_mut(|d| d.remove::<Activated>(id));
        }
        None => {
            pending.pass = now;
            ctx.data_mut(|d| d.insert_temp(id, pending));
        }
    }
}

fn open_dropped_files(s: &mut AppState, ctx: &Context) {
    let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
    if s.ws.project.is_none() {
        return;
    }
    for path in dropped {
        s.open_location(&path, None, true);
    }
}

fn tool_window_body(s: &mut AppState, ui: &mut egui::Ui, w: ToolWindow) {
    match w {
        ToolWindow::Project => {
            if let Some(tree::TreeEvent::Open(p)) = tree::show(s, ui) {
                s.open_location(&p, None, true);
            }
        }
        ToolWindow::Commit => git::commit_tool_window(s, ui),
        ToolWindow::Find => crate::find_window::show(s, ui),
        ToolWindow::Git => git::log_tool_window(s, ui),
        ToolWindow::Problems => crate::diagnostics::problems::tool_window(s, ui),
        ToolWindow::Debug => crate::debug::window::show(s, ui),
        ToolWindow::Terminal => crate::terminal::tool_window(s, ui),
        ToolWindow::Notifications => s.notifications.show_log(ui),
    }
}

fn editor_area(s: &mut AppState, ui: &mut egui::Ui) {
    if s.ws.project.is_none() {
        welcome(s, ui);
        return;
    }
    // Custom tabs (diffs, commits) open without `add_editor_tab`; they count toward the limit too.
    crate::tabs::enforce_limit(s);
    if !s.ws.tabs.list.is_empty() {
        let any_unmodified = s.ws.tabs.list.iter().any(|t| !s.tab_modified(t));
        crate::tab_status::request(s);
        let colors = crate::tab_status::colors(s);
        let event = s.ws.tabs.show_bar(ui, any_unmodified, &colors);
        match event {
            Some(TabBarEvent::Activate(id)) => {
                s.ws.tabs.activate(id);
                if let Some(e) = s.ws.tabs.editor_mut(id) {
                    e.view.request_focus();
                }
            }
            Some(TabBarEvent::Move(id, to)) => {
                s.ws.tabs.move_tab(id, to);
                if let Some(e) = s.ws.tabs.editor_mut(id) {
                    e.view.request_focus();
                }
            }
            Some(TabBarEvent::Close(id)) => s.close_tab(id, false),
            Some(TabBarEvent::CloseMany(id, scope)) => s.close_tabs(id, scope),
            None => {}
        }
    }
    let Some(active) = s.ws.tabs.active else {
        empty_editor_hints(ui);
        return;
    };

    let font_size = s.settings.global.editor.font_size;
    let backups = crate::save::backups(s);
    let AppState { ws, jobs, notifications, editor_theme, .. } = &mut *s;
    let crate::workspace::Workspace { tabs, project, git: git_info, commands, debug, .. } = ws;
    // A custom tab that edits a file's document in place borrows that file's editor tab.
    let shared = match tabs.get(active).map(|t| &t.content) {
        Some(TabContent::Custom(c)) => c.shared_editor().and_then(|p| tabs.editor_by_path(&p)),
        _ => None,
    };
    let (Some(tab), editor) = tabs.get_with_editor(active, shared) else { return };
    let out = match &mut tab.content {
        TabContent::Editor(e) => {
            let draw = |ui: &mut egui::Ui, e: &mut crate::tabs::EditorTab| {
                e.problems.refresh(&e.doc);
                let debug = debug.marks(&e.path);
                let r = EditorView::new(&mut e.doc, &mut e.view)
                    .problems(&e.problems.marks)
                    .gutter_marks(&e.marks)
                    .annotations(&e.annotations)
                    .debuggable(debug.debuggable)
                    .breakpoints(&debug.breakpoints)
                    .breakpoints_muted(debug.muted)
                    .run_lines(&debug.run_lines)
                    .execution_line(debug.execution_line)
                    .line_hints(&debug.hints)
                    .debug_paused(debug.paused)
                    .theme(editor_theme)
                    .font_size(font_size)
                    .read_only(e.read_only)
                    .show(ui);
                if r.changed {
                    e.last_edit = Instant::now();
                    e.problems.refresh(&e.doc);
                }
                let next_problem = crate::diagnostics::problems::counts_widget(ui, e.view.geometry().map_or(r.response.rect, |g| g.text_rect), e);
                let hover_problems = r.hover.map(|p| crate::diagnostics::hover_lines(e, p)).unwrap_or_default();
                (r, next_problem, hover_problems)
            };
            // A Markdown tab splits into editor and preview (`viewer::markdown`).
            match e.markdown.as_deref().map(|p| crate::viewer::markdown::panes(ui, p)) {
                None => Some(draw(ui, e)),
                Some(panes) => {
                    let out = panes.editor.map(|r| draw(&mut ui.new_child(egui::UiBuilder::new().max_rect(r)), e));
                    let env = crate::viewer::markdown::Env { jobs, root: project.as_ref().map(|p| p.root.as_path()) };
                    crate::viewer::markdown::finish(ui, e, panes, &env);
                    out
                }
            }
        }
        TabContent::Custom(c) => {
            let mut env = TabEnv {
                jobs,
                notifications,
                project: project.as_ref(),
                git: git_info,
                commands,
                tab_id: active,
                editor_theme,
                editor,
                backups,
            };
            c.ui(ui, &mut env);
            None
        }
    };
    let Some((r, next_problem, hover_problems)) = out else { return };
    crate::lang::npm::after_editor(s, active, r.changed, r.has_focus);
    if next_problem {
        crate::diagnostics::goto_next(s, true);
    }
    let rect = r.response.rect;
    if let Some(action) = r.action {
        let anchor = nav::anchor_for(ui.ctx(), rect);
        match action {
            EditorAction::GoToDeclaration(p) => nav::request(s, NavKind::Declaration, active, p, anchor),
            EditorAction::GoToSourceDefinition(p) => nav::request(s, NavKind::SourceDefinition, active, p, anchor),
            EditorAction::GoToTypeDefinition(p) => nav::request(s, NavKind::TypeDefinition, active, p, anchor),
            EditorAction::FindUsages(p) => nav::request(s, NavKind::Usages, active, p, anchor),
            EditorAction::GoToImplementation(p) => nav::request(s, NavKind::Implementation, active, p, anchor),
            EditorAction::RenameSymbol(p) => crate::rename_symbol::start(s, active, p),
            other @ (EditorAction::GitAnnotate | EditorAction::GitShowHistory | EditorAction::GitRollbackLines) => {
                git::on_editor_action(s, active, &other)
            }
            EditorAction::ToggleBreakpoint(p) => crate::debug::on_toggle_action(s, active, p),
            EditorAction::RunToCursor(p) => crate::debug::stops::run_to_cursor(s, Some(p)),
            EditorAction::EvaluateExpression(p) => crate::debug::watch::evaluate_here(s, Some(p)),
        }
    }
    if let Some((line, mods)) = r.line_number_clicked {
        crate::debug::on_line_number(s, active, line, mods);
    }
    if let Some(line) = r.line_number_secondary {
        let pos = ui.ctx().pointer_latest_pos().unwrap_or(rect.min);
        crate::debug::breakpoint_ui::open_popup(s, active, line, pos);
    }
    if let Some(line) = r.run_clicked {
        let pos = ui.ctx().pointer_latest_pos().unwrap_or(rect.min);
        crate::debug::on_run_icon(s, active, line, pos);
    }
    if let Some(line) = r.gutter_clicked {
        git::on_gutter_click(s, active, line);
    }
    if let Some(line) = r.annotation_clicked {
        git::on_annotation_click(s, active, line);
    }
    let menu_open = ui.ctx().memory(|m| m.any_popup_open());
    let quiet = menu_open || s.ws.nav.popup.is_some();
    nav::hover(s, active, if quiet { None } else { r.hover }, r.response.layer_id, if quiet { &[] } else { &hover_problems });
}

/// IDEA's hint list in an empty editor.
fn empty_editor_hints(ui: &mut egui::Ui) {
    let t = &theme::T;
    let hints = [
        ("Search Everywhere", "Double ⇧"),
        ("Go to File", "⇧⌘O"),
        ("Recent Files", "⌘E"),
        ("Navigation Bar", "⌥Home"),
        ("Drop files here to open them", ""),
    ];
    let rect = ui.max_rect();
    let line_h = 26.0;
    let top = rect.center().y - line_h * hints.len() as f32 / 2.0;
    let painter = ui.painter();
    let gap = 10.0;
    for (i, (action, keys)) in hints.iter().enumerate() {
        let y = top + i as f32 * line_h + line_h / 2.0;
        let a = painter.layout_no_wrap(action.to_string(), FontId::proportional(t.font.hint), t.text_dim);
        let k = painter.layout_no_wrap(ide_editor::shortcut_label(keys).into_owned(), FontId::proportional(t.font.hint), t.link);
        let w = a.size().x + if keys.is_empty() { 0.0 } else { gap + k.size().x };
        let x = rect.center().x - w / 2.0;
        painter.galley(pos2(x, y - a.size().y / 2.0), a.clone(), t.text_dim);
        if !keys.is_empty() {
            painter.galley(pos2(x + a.size().x + gap, y - k.size().y / 2.0), k, t.link);
        }
    }
    let resp = ui.interact(rect, crate::workspace::wid("empty-editor"), Sense::hover());
    crate::util::label_widget(&resp, egui::WidgetType::Other, "Empty editor");
}

fn welcome(s: &mut AppState, ui: &mut egui::Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.35);
        ui.label(RichText::new("harwex-ide").size(theme::T.font.welcome).color(theme::T.text_bright));
        ui.add_space(12.0);
        if ui.add(egui::Button::new(RichText::new("Open Folder...").size(theme::T.font.big)).corner_radius(CornerRadius::same(4)).min_size(egui::vec2(160.0, 32.0))).clicked() {
            s.pick_folder();
        }
        let _ = ui.interact(ui.max_rect(), crate::workspace::wid("welcome"), Sense::hover());
    });
}

fn confirm_close(s: &mut AppState, ctx: &Context) {
    s.advance_close_batch();
    let Some(id) = s.ws.confirm_close else { return };
    let Some(title) = s.ws.tabs.get(id).map(|t| t.title()) else {
        s.ws.confirm_close = None;
        return;
    };
    let mut choice = None;
    let modal = Modal::new(crate::workspace::wid("confirm-close")).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.label(RichText::new(format!("Save changes to {title}?")).strong());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Save").clicked() {
                choice = Some(0);
            }
            if ui.button("Don't Save").clicked() {
                choice = Some(1);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(2);
            }
        });
    });
    if choice.is_none() && modal.should_close() {
        choice = Some(2);
    }
    match choice {
        Some(0) => {
            s.ws.confirm_close = None;
            // A merge tab saves by resolving the conflict; it closes itself afterwards.
            if !crate::git::conflicts::request_merge_save(s, id) {
                crate::save::save_then_close(s, id);
            }
        }
        Some(1) => {
            s.ws.confirm_close = None;
            s.close_tab(id, true);
        }
        Some(_) => {
            // Cancel stops a tab menu close action too.
            s.ws.confirm_close = None;
            s.ws.close_batch = None;
        }
        None => {}
    }
    if choice.is_some() && s.ws.close_batch.is_some() {
        s.advance_close_batch();
        ctx.request_repaint();
    }
}

/// "Close project?" for a workspace with unsaved files (`AppState::close_workspace`). The
/// workspace is active while the prompt shows.
fn confirm_close_workspace(s: &mut AppState, ctx: &Context) {
    let Some(id) = s.confirm_close_ws else { return };
    if s.ws.id != id && !s.activate(id) {
        s.confirm_close_ws = None;
        return;
    }
    let dirty: Vec<String> = s.ws.tabs.list.iter().filter(|t| t.is_dirty()).map(|t| t.title()).collect();
    if dirty.is_empty() {
        // Saved meanwhile: nothing to ask.
        s.confirm_close_ws = None;
        s.close_workspace_now(id);
        return;
    }
    let name = s.ws.project.as_ref().map_or_else(String::new, |p| p.name.clone());
    let mut choice = None;
    let modal = Modal::new(Id::new("confirm-close-project")).show(ctx, |ui| {
        ui.set_width(380.0);
        ui.label(RichText::new(format!("Close project {name}?")).strong());
        ui.add_space(4.0);
        ui.label(format!("Unsaved changes: {}.", dirty.join(", ")));
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Save and Close").clicked() {
                choice = Some(0);
            }
            if ui.button("Close Without Saving").clicked() {
                choice = Some(1);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(2);
            }
        });
    });
    if choice.is_none() && modal.should_close() {
        choice = Some(2);
    }
    match choice {
        Some(0) => {
            s.confirm_close_ws = None;
            crate::save::save_all(s, crate::save::Reason::ClosePrompt);
            s.ws.close_when_saved = true;
        }
        Some(1) => s.close_workspace_now(id),
        Some(_) => s.confirm_close_ws = None,
        None => {}
    }
}
