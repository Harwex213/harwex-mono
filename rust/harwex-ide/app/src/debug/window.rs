//! The Debug tool window: the session's buttons, the frames with their variables, and the
//! console. Without a session it lists what can start.

use std::collections::HashSet;

use egui::{pos2, vec2, Key, Modifiers, Rect, Response, RichText, ScrollArea, Sense, Ui, Vec2};
use ide_editor::Position;
use ide_term::TerminalView;

use super::session::{self, Frame, Phase, Step, Stopped};
use super::{inspect, runnables, variables, watch, Mode};
use crate::icons::Icon;
use crate::layout::{icon_button, icon_button_enabled};
use crate::state::AppState;
use crate::theme::T;
use crate::workspace::wid;

/// The least height of an `expandable_row`, which is a button.
const FRAME_ROW_H: f32 = 24.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// Frames and variables.
    #[default]
    Debugger,
    Console,
    /// What LLDB printed, and a field for its commands.
    Lldb,
}

#[derive(Default)]
pub struct Window {
    pub view: View,
    /// `Node::key` of the open variables. It outlives a step.
    pub expanded: HashSet<String>,
    /// The chosen variable.
    pub selected: Option<String>,
    /// Evaluate Expression and New Watch.
    pub field: watch::Field,
    /// Set Value: the key of the row, and the text.
    pub editing: Option<variables::Editing>,
    pub commands: watch::Commands,
    /// Opened runs of library frames, by the index of their first frame.
    open_folds: HashSet<usize>,
}

impl Window {
    /// The frames are new, so the folds are closed again.
    pub fn on_stop(&mut self) {
        self.open_folds.clear();
        self.editing = None;
    }
}

/// The header: the name, the two views, the buttons and the state.
pub fn header(s: &mut AppState, ui: &mut Ui) {
    let t = &T;
    ui.spacing_mut().item_spacing.x = 2.0;
    let Some(x) = &s.ws.debug.session else { return };
    let (phase, mode, debugger) = (x.phase, x.mode, x.has_debugger());
    let (name, state, failed) = (x.name().to_string(), x.state_text(), x.failed);
    let view = s.ws.debug.window.view;
    ui.label(RichText::new(&name).size(t.font.small).color(t.text_bright));
    ui.add_space(8.0);
    for (v, label) in [(View::Debugger, "Threads & Variables"), (View::Console, "Console"), (View::Lldb, "LLDB")] {
        if v == View::Lldb && mode == Mode::Run {
            continue;
        }
        if view_tab(ui, label, view == v).clicked() {
            s.ws.debug.window.view = v;
        }
    }
    ui.add_space(8.0);
    let paused = phase == Phase::Paused;
    if icon_button(ui, Icon::Refresh, "Rerun", "Rerun").clicked() {
        super::rerun(s);
    }
    if icon_button_enabled(ui, phase != Phase::Ended, Icon::Stop, "Stop", "Stop  ⌘F2").clicked() {
        session::stop(s);
    }
    if mode == Mode::Debug {
        if icon_button_enabled(ui, paused, Icon::Resume, "Resume", "Resume  ⌥⌘R").clicked() {
            session::resume(s);
        }
        if icon_button_enabled(ui, phase == Phase::Running && debugger, Icon::Pause, "Pause", "Pause").clicked() {
            session::pause(s);
        }
        ui.add_space(6.0);
        for (icon, label, tip, step) in [
            (Icon::StepOver, "Step Over", "Step Over  F8", Step::Over),
            (Icon::StepInto, "Step Into", "Step Into  F7", Step::Into),
            (Icon::StepOut, "Step Out", "Step Out  ⇧F8", Step::Out),
        ] {
            if icon_button_enabled(ui, paused, icon, label, tip).clicked() {
                session::step(s, step);
            }
        }
        ui.add_space(6.0);
        mute_button(s, ui);
    }
    ui.add_space(8.0);
    // Last, because its width changes with every step.
    let color = if failed { t.error } else { t.text_dim };
    let r = ui.add(egui::Label::new(RichText::new(&state).size(t.font.small).color(color)).truncate());
    crate::util::label_widget(&r, egui::WidgetType::Label, format!("{name} · {state}"));
}

fn mute_button(s: &mut AppState, ui: &mut Ui) {
    let muted = s.ws.debug.breakpoints.muted;
    let (label, color) = if muted { ("Unmute Breakpoints", Some(T.strip_active_bg)) } else { ("Mute Breakpoints", None) };
    if let Some(color) = color {
        let size = Vec2::splat(T.space.strip_button - 4.0);
        let rect = Rect::from_min_size(pos2(ui.cursor().min.x, ui.max_rect().center().y - size.y / 2.0), size);
        ui.painter().rect_filled(rect, T.radius.button, color);
    }
    if icon_button(ui, Icon::Mute, label, label).clicked() {
        super::toggle_mute(s);
    }
}

fn view_tab(ui: &mut Ui, label: &str, active: bool) -> Response {
    let t = &T;
    let color = if active { t.text_bright } else { t.text };
    let galley = ui.painter().layout_no_wrap(label.to_string(), t.small_font(), color);
    let (rect, resp) = ui.allocate_exact_size(vec2(galley.size().x + 20.0, 24.0), Sense::click());
    crate::util::label_selectable(&resp, label, active);
    if active || resp.hovered() {
        ui.painter().rect_filled(rect, t.radius.button, if active { t.tab_active_bg } else { t.hover });
    }
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    resp
}

pub fn show(s: &mut AppState, ui: &mut Ui) {
    let Some(x) = &s.ws.debug.session else {
        start_page(s, ui);
        return;
    };
    if s.ws.debug.window.view == View::Console {
        console(s, ui);
        return;
    }
    if s.ws.debug.window.view == View::Lldb && x.mode == Mode::Debug {
        lldb(s, ui);
        return;
    }
    edited_strip(s, ui);
    let Some(x) = &s.ws.debug.session else { return };
    match (x.view().is_some(), x.phase) {
        (true, _) => {
            if let Some(text) = x.view().and_then(super::session::Stopped::panic_text) {
                let r = ui.add(egui::Label::new(RichText::new(text.replace('\n', " ")).color(T.error)).truncate());
                r.on_hover_text(text);
            }
            debugger(s, ui);
        }
        (_, Phase::Ended) => start_page(s, ui),
        (_, Phase::Running) if x.mode == Mode::Debug => hint(ui, "The program is running. It stops at a breakpoint, or press Pause."),
        (_, Phase::Running) => hint(ui, "The program runs without the debugger."),
        (_, Phase::Paused) => hint(ui, "The debugger did not describe the stop. Resume or stop the program."),
        (_, Phase::Building | Phase::Starting) => hint(ui, "The program starts soon. The Console shows the build."),
    }
}

/// The program still runs the text of the build.
fn edited_strip(s: &mut AppState, ui: &mut Ui) {
    let Some(x) = s.ws.debug.session.as_ref().filter(|x| x.is_active() && x.mode == Mode::Debug) else { return };
    let names: Vec<String> = x.built.edited().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    if names.is_empty() {
        return;
    }
    let mut rerun = false;
    ui.horizontal(|ui| {
        let was = if names.len() == 1 { "was" } else { "were" };
        ui.label(RichText::new(format!("{} {was} edited after the build. The program runs the old text.", names.join(", "))).size(T.font.small).color(T.warning));
        rerun = ui.link(RichText::new("Rebuild and Rerun").size(T.font.small)).clicked();
    });
    if rerun {
        super::rerun(s);
    }
}

fn hint(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(text).color(T.text_dim));
}

// ---------------------------------------------------------------------------------------------
// Start page

/// What ran lately and what `ide.toml` names, each with Run and Debug.
fn start_page(s: &mut AppState, ui: &mut Ui) {
    let recent: Vec<_> = s.ws.debug.recent.iter().map(|(r, _)| r.clone()).collect();
    let configs: Vec<_> = super::configured(s).into_iter().filter(|c| !recent.iter().any(|r| r.label == c.label && r.cargo_args == c.cargo_args)).collect();
    if recent.is_empty() && configs.is_empty() {
        hint(ui, "Click the run icon next to a main function or a test. Click a line number to set a breakpoint.");
        return;
    }
    let mut chosen = None;
    ScrollArea::vertical().id_salt(wid("debug-start")).auto_shrink(false).show(ui, |ui| {
        for (title, list) in [("Recent", recent), ("Configurations", configs)] {
            if list.is_empty() {
                continue;
            }
            ui.label(RichText::new(title).size(T.font.small).color(T.text_dim));
            for r in list {
                ui.horizontal(|ui| {
                    let name = runnables::name(&r).to_string();
                    for (icon, mode) in [(Icon::Run, Mode::Run), (Icon::Debug, Mode::Debug)] {
                        let label = format!("{} '{name}'", mode.verb());
                        if icon_button(ui, icon, &label, &label).clicked() {
                            chosen = Some((r.clone(), mode));
                        }
                    }
                    ui.label(&name);
                    ui.label(RichText::new(format!("cargo {}", r.cargo_args.join(" "))).size(T.font.small).color(T.text_dim));
                });
            }
            ui.add_space(6.0);
        }
    });
    if let Some((r, mode)) = chosen {
        super::start(s, r, mode);
    }
}

// ---------------------------------------------------------------------------------------------
// Console

fn console(s: &mut AppState, ui: &mut Ui) {
    let id = super::console_id();
    // The program's terminal is not the one its tty controls (the debugger started it), so the
    // tty makes no SIGINT of Ctrl+C. The signal goes to the program from here.
    if ui.memory(|m| m.has_focus(id)) && ui.input(|i| i.modifiers.ctrl && !i.modifiers.shift && !i.modifiers.alt && i.key_pressed(Key::C)) && session::interrupt(s) {
        ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::C));
    }
    let Some(term) = s.ws.debug.session.as_mut().and_then(|x| x.terminal.as_mut()) else { return };
    let r = TerminalView::new(term).id(id).theme(T.terminal.clone()).font_size(T.font.mono).show(ui);
    if let Some((path, line, col)) = r.open_path {
        // 1-based in the terminal, 0-based in the editor.
        let pos = line.map(|l| Position::new(l.saturating_sub(1), col.unwrap_or(1).saturating_sub(1)));
        s.open_location(&path, pos, true);
    }
    if let Some(url) = r.open_url {
        crate::terminal::open_url(s, url);
    }
}

// ---------------------------------------------------------------------------------------------
// LLDB

fn lldb(s: &mut AppState, ui: &mut Ui) {
    let Some(x) = &s.ws.debug.session else { return };
    let (lines, active) = (&x.log_lines, x.is_active());
    let font = T.mono_small_font();
    let row_h = ui.fonts(|f| f.row_height(&font));
    let log_h = (ui.available_height() - 30.0).max(row_h);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::both().id_salt(wid("debug-lldb")).auto_shrink(false).max_height(log_h).stick_to_bottom(true).show_rows(ui, row_h, lines.len(), |ui, range| {
            for line in lines.range(range) {
                ui.add(egui::Label::new(RichText::new(line).font(font.clone()).color(T.text)).extend());
            }
        });
    });
    let id = wid("debug-lldb-command");
    let focused = ui.memory(|m| m.has_focus(id));
    let commands = &mut s.ws.debug.window.commands;
    for (key, older) in [(Key::ArrowUp, true), (Key::ArrowDown, false)] {
        if focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
            commands.browse(older);
        }
    }
    let field = egui::TextEdit::singleline(&mut commands.text).id(id).font(font).hint_text("LLDB command, for example: bt all").desired_width(f32::INFINITY);
    let r = ui.add_enabled(active, field);
    crate::util::label_widget(&r, egui::WidgetType::TextEdit, "LLDB command");
    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        r.request_focus();
        watch::run_command(s);
    }
}

// ---------------------------------------------------------------------------------------------
// Frames

pub(super) enum Click {
    Frame(usize),
    Fold(usize),
    MoreFrames,
    Thread(i64),
    Toggle(String),
    Select(String),
    Page(String),
    Copy(String),
    /// Enter in the field above the variables.
    Evaluate,
    AddWatch(String),
    RemoveWatch(String),
    /// Opens the field of Set Value, and its Enter and Esc.
    Edit(variables::Editing),
    Set(String, String),
    StopEditing,
}

fn debugger(s: &mut AppState, ui: &mut Ui) {
    let mut click = None;
    let clicks = s.clicks;
    let Some((x, w)) = s.ws.debug.session.as_ref().map(|x| (x, &mut s.ws.debug.window)) else { return };
    let Some(st) = x.view() else { return };
    egui::SidePanel::left(wid("debug-frames")).default_width(300.0).width_range(140.0..=700.0).frame(egui::Frame::NONE).show_inside(ui, |ui| {
        threads(ui, st, &mut click);
        frames(ui, x, st, w, &mut click);
    });
    egui::CentralPanel::default().frame(egui::Frame::NONE.inner_margin(egui::Margin { left: 6, ..Default::default() })).show_inside(ui, |ui| variables::show(ui, st, w, clicks, &mut click));
    match click {
        Some(Click::Frame(i)) => inspect::select_frame(s, i),
        Some(Click::Fold(i)) => drop(s.ws.debug.window.open_folds.insert(i)),
        Some(Click::MoreFrames) => inspect::load_more_frames(s),
        Some(Click::Thread(id)) => inspect::select_thread(s, id),
        Some(Click::Toggle(key)) => inspect::toggle_variable(s, &key),
        Some(Click::Select(key)) => s.ws.debug.window.selected = Some(key),
        Some(Click::Copy(text)) => s.platform.copy_text(&s.ctx, &text),
        Some(Click::Page(key)) => inspect::load_page(s, &key),
        Some(Click::Evaluate) => {
            let text = s.ws.debug.window.field.text.clone();
            watch::evaluate(s, &text);
        }
        Some(Click::AddWatch(text)) => watch::add_watch(s, &text),
        Some(Click::RemoveWatch(text)) => watch::remove_watch(s, &text),
        Some(Click::Edit(editing)) => s.ws.debug.window.editing = Some(editing),
        Some(Click::Set(key, text)) => {
            s.ws.debug.window.editing = None;
            watch::set_value(s, &key, &text);
        }
        Some(Click::StopEditing) => s.ws.debug.window.editing = None,
        None => {}
    }
}

fn threads(ui: &mut Ui, st: &Stopped, click: &mut Option<Click>) {
    if st.threads.len() < 2 {
        return;
    }
    let name = |id: i64| st.threads.iter().find(|t| t.id == id).map_or_else(|| format!("thread {id}"), |t| t.name.clone());
    egui::ComboBox::from_id_salt(wid("debug-thread")).width(ui.available_width() - 12.0).truncate().selected_text(name(st.thread)).show_ui(ui, |ui| {
        for t in &st.threads {
            if ui.selectable_label(t.id == st.thread, &t.name).clicked() {
                *click = Some(Click::Thread(t.id));
            }
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum FrameRow {
    Frame(usize),
    /// A closed run of library frames: its first index and its length.
    Fold(usize, usize),
    More,
}

/// The rows of a stack. Library frames in a row become one, unless the chosen frame is there.
fn frame_rows(frames: &[Frame], selected: usize, open: &HashSet<usize>, more: bool) -> Vec<FrameRow> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < frames.len() {
        let run = frames[i..].iter().take_while(|f| f.library).count();
        if run > 0 && !open.contains(&i) && !(i..i + run).contains(&selected) {
            rows.push(FrameRow::Fold(i, run));
        } else {
            rows.extend((i..i + run.max(1)).map(FrameRow::Frame));
        }
        i += run.max(1);
    }
    if more {
        rows.push(FrameRow::More);
    }
    rows
}

/// "work, main.rs:9". The project's own functions go without the crate's name.
/// `line` is the editor's.
fn frame_text(f: &Frame, line: Option<usize>) -> String {
    let name = f.name.strip_suffix(" [opt]").unwrap_or(&f.name);
    let name = if f.library || name.starts_with('<') { name } else { name.split_once("::").map_or(name, |(_, rest)| rest) };
    match (f.path.as_ref().and_then(|p| p.file_name()), line) {
        (Some(file), Some(line)) => format!("{name}, {}:{}", file.to_string_lossy(), line + 1),
        _ => name.to_string(),
    }
}

fn frames(ui: &mut Ui, x: &session::Session, st: &Stopped, w: &Window, click: &mut Option<Click>) {
    let t = &T;
    let rows = frame_rows(&st.frames, st.frame, &w.open_folds, st.more_frames);
    ui.spacing_mut().item_spacing.y = 0.0;
    // Rows look like list items, not buttons, until hovered or selected.
    ui.visuals_mut().widgets.inactive.weak_bg_fill = t.clear;
    ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
    ScrollArea::vertical().id_salt(wid("debug-frames-scroll")).auto_shrink(false).show_rows(ui, FRAME_ROW_H, rows.len(), |ui, range| {
        for row in &rows[range] {
            let (text, color, selected, hit) = match *row {
                FrameRow::Frame(i) => {
                    let f = &st.frames[i];
                    (frame_text(f, x.line_now(f)), if f.library { t.text_dim } else { t.text }, i == st.frame, Click::Frame(i))
                }
                FrameRow::Fold(i, n) => (crate::badge::plural(n, "library frame", "library frames"), t.text_dim, false, Click::Fold(i)),
                FrameRow::More => ("Load more frames".to_string(), t.link, false, Click::MoreFrames),
            };
            let size = vec2(ui.available_width(), FRAME_ROW_H);
            let resp = crate::util::expandable_row(ui, RichText::new(&text).color(color), selected, size);
            crate::util::label_selectable(&resp, text, selected);
            if resp.clicked() {
                *click = Some(hit);
            }
        }
    });
}

pub(super) fn row_background(ui: &Ui, rect: Rect, selected: bool, resp: &Response) {
    if selected {
        ui.painter().rect_filled(rect, T.radius.row, T.tree_selection);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, T.radius.row, T.tree_hover);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(name: &str, library: bool) -> Frame {
        Frame { id: 0, name: name.into(), path: (!library).then(|| "/p/src/main.rs".into()), line: (!library).then_some(8), library }
    }

    #[test]
    fn library_frames_fold() {
        let f: Vec<Frame> = [false, true, true, false, true].iter().map(|&l| frame("app::x", l)).collect();
        let none = HashSet::new();
        use FrameRow::{Fold, Frame as F, More};
        assert_eq!(frame_rows(&f, 0, &none, false), [F(0), Fold(1, 2), F(3), Fold(4, 1)]);
        assert_eq!(frame_rows(&f, 2, &none, true), [F(0), F(1), F(2), F(3), Fold(4, 1), More], "the chosen frame is never hidden");
        assert_eq!(frame_rows(&f, 0, &HashSet::from([4]), false), [F(0), Fold(1, 2), F(3), F(4)]);
    }

    #[test]
    fn frame_names() {
        let text = |f: Frame| frame_text(&f, f.line);
        assert_eq!(text(frame("app::work [opt]", false)), "work, main.rs:9");
        assert_eq!(text(frame("app::User::new", false)), "User::new, main.rs:9");
        assert_eq!(text(frame("std::rt::lang_start", true)), "std::rt::lang_start");
        assert_eq!(text(frame("main", true)), "main");
    }
}
