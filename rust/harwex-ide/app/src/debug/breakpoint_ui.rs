//! The properties of one breakpoint in a popup, and the dialog with all of them.

use std::path::PathBuf;

use egui::{Align, Context, Key, Layout, Modifiers, Pos2, RichText, ScrollArea, TextEdit, Ui};
use ide_editor::Position;

use super::breakpoints::Breakpoint;
use super::{session, source};
use crate::icons::Icon;
use crate::layout::icon_button;
use crate::state::AppState;
use crate::tabs::TabId;
use crate::theme::T;
use crate::workspace::wid;

#[derive(Default)]
pub struct Dialogs {
    popup: Option<Popup>,
    /// The dialog with all breakpoints.
    pub list: bool,
}

struct Popup {
    path: PathBuf,
    /// The line of a new breakpoint. One that exists is found by its key.
    line: usize,
    key: Option<u64>,
    pos: Pos2,
    fields: Fields,
    /// The fields as they were, to know an edit.
    initial: Fields,
    error: Option<String>,
    /// The dialog opened it, and comes back after it.
    from_list: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Fields {
    enabled: bool,
    condition: String,
    log: String,
    hits: String,
    once: bool,
}

impl Fields {
    fn of(b: &Breakpoint) -> Fields {
        let text = |t: &Option<String>| t.clone().unwrap_or_default();
        Fields { enabled: b.enabled, condition: text(&b.condition), log: text(&b.log_message), hits: text(&b.hit_condition), once: b.once }
    }

    /// Puts the fields into a breakpoint, or says what is wrong with them.
    fn apply(&self, b: &mut Breakpoint) -> Result<(), String> {
        let text = |t: &str| Some(t.trim().to_string()).filter(|t| !t.is_empty());
        if let Some(why) = source::refused_by_lldb(&self.condition) {
            return Err(format!("Condition: {why}."));
        }
        for part in self.log.split('{').skip(1) {
            let inner = part.split_once('}').ok_or("Log message: `}` is missing.")?.0;
            if let Some(why) = source::refused_by_lldb(inner) {
                return Err(format!("Log message: {why}."));
            }
        }
        if let Some(hits) = text(&self.hits) {
            hits.parse::<u32>().ok().filter(|n| *n > 0).ok_or("The hit count is a whole number from 1.")?;
        }
        (b.condition, b.log_message, b.hit_condition) = (text(&self.condition), text(&self.log), text(&self.hits));
        (b.enabled, b.once) = (self.enabled, self.once);
        Ok(())
    }
}

/// A right click on a line number. On a line without a breakpoint Done makes one.
pub fn open_popup(s: &mut AppState, tab: TabId, line: usize, pos: Pos2) {
    let Some(path) = s.ws.tabs.editor_mut(tab).map(|e| e.path.clone()) else { return };
    let found = s.ws.debug.breakpoints.in_file(&path).iter().find(|b| b.line == line).cloned();
    open(s, path, found.as_ref().map(|b| b.key), found.unwrap_or_else(|| Breakpoint::at(line)), pos, false);
}

fn open(s: &mut AppState, path: PathBuf, key: Option<u64>, b: Breakpoint, pos: Pos2, from_list: bool) {
    let fields = Fields::of(&b);
    s.ws.debug.dialogs.popup = Some(Popup { path, line: b.line, key, pos, initial: fields.clone(), fields, error: None, from_list });
}

pub fn open_dialog(s: &mut AppState) {
    s.ws.debug.dialogs = Dialogs { popup: None, list: true };
}

pub(super) fn show(s: &mut AppState, ctx: &Context) {
    show_popup(s, ctx);
    show_list(s, ctx);
}

enum Act {
    Done,
    Cancel,
    Remove,
    All,
}

fn show_popup(s: &mut AppState, ctx: &Context) {
    let Some(mut popup) = s.ws.debug.dialogs.popup.take() else { return };
    // It went away with its line, or a click removed it.
    let line = match popup.key.map(|key| s.ws.debug.breakpoints.by_key(key).map(|(_, b)| b.line)) {
        Some(None) => return,
        Some(Some(line)) => line,
        None => popup.line,
    };
    let focused = ctx.memory(|m| m.focused());
    let mut act = None;
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        act = Some(Act::Cancel);
    } else if focused.is_some() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
        act = Some(Act::Done);
    }
    let frame = egui::Frame::popup(&ctx.style())
        .fill(T.popup_bg)
        .stroke(egui::Stroke::new(1.0_f32, T.popup_border))
        .corner_radius(egui::CornerRadius::same(T.radius.popup as u8))
        .shadow(T.popup_shadow())
        .inner_margin(12.0);
    let area = egui::Area::new(wid("breakpoint-popup")).order(egui::Order::Foreground).fixed_pos(popup.pos).constrain(true).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.set_width(380.0);
            let file = popup.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let title = if popup.key.is_some() { "Breakpoint" } else { "New Breakpoint" };
            ui.label(RichText::new(format!("{title}: {file}:{}", line + 1)).strong());
            ui.add_space(6.0);
            let before = popup.fields.clone();
            properties(ui, &mut popup.fields);
            if popup.fields != before {
                popup.error = None;
            }
            if let Some(e) = &popup.error {
                ui.label(RichText::new(e).color(T.error).size(T.font.small));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Done").clicked() {
                    act = Some(Act::Done);
                }
                if popup.key.is_some() && ui.button("Remove").clicked() {
                    act = Some(Act::Remove);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.link("All Breakpoints…").clicked() {
                        act = Some(Act::All);
                    }
                });
            });
        });
    });
    let rect = area.response.rect;
    if act.is_none() && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))) {
        // A click elsewhere keeps what was typed.
        act = Some(if popup.fields == popup.initial { Act::Cancel } else { Act::Done });
    }
    let from_list = popup.from_list;
    match act {
        None => {
            s.ws.debug.dialogs.popup = Some(popup);
            return;
        }
        Some(Act::Cancel) => {}
        Some(Act::All) => s.ws.debug.dialogs.list = true,
        Some(Act::Remove) => remove(s, &popup.path, popup.key),
        Some(Act::Done) => {
            if let Err(e) = apply(s, &popup, line) {
                popup.error = Some(e);
                s.ws.debug.dialogs.popup = Some(popup);
                return;
            }
        }
    }
    s.ws.debug.dialogs.list |= from_list;
}

fn properties(ui: &mut Ui, f: &mut Fields) {
    ui.checkbox(&mut f.enabled, "Enabled");
    ui.add_space(4.0);
    for (label, text, hint) in [
        ("Condition", &mut f.condition, "count > 3 && self.ready"),
        ("Log message", &mut f.log, "count is {count}"),
        ("Hit count", &mut f.hits, "stops from this hit on"),
    ] {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(90.0, 22.0), egui::Sense::hover());
            ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, label, T.ui_font(), T.text);
            let r = ui.add(TextEdit::singleline(text).id(wid(("breakpoint-field", label))).hint_text(hint).font(T.mono_small_font()).desired_width(f32::INFINITY));
            crate::util::label_widget(&r, egui::WidgetType::TextEdit, format!("Breakpoint {}", label.to_lowercase()));
        });
    }
    ui.add_space(4.0);
    ui.checkbox(&mut f.once, "Remove once hit");
}

fn apply(s: &mut AppState, popup: &Popup, line: usize) -> Result<(), String> {
    let mut b = match popup.key.and_then(|key| s.ws.debug.breakpoints.by_key(key)) {
        Some((_, b)) => b.clone(),
        None => Breakpoint::at(line),
    };
    popup.fields.apply(&mut b)?;
    s.ws.debug.breakpoints.edit(&popup.path, |list| match list.iter_mut().find(|old| old.key == b.key) {
        Some(old) => *old = b,
        None => {
            // A click made one on this line meanwhile.
            list.retain(|old| old.line != line);
            list.push(b);
        }
    });
    session::send_breakpoints(s, &popup.path);
    Ok(())
}

fn remove(s: &mut AppState, path: &std::path::Path, key: Option<u64>) {
    s.ws.debug.breakpoints.edit(path, |list| list.retain(|b| Some(b.key) != key));
    session::send_breakpoints(s, path);
}

enum ListAct {
    Toggle,
    Remove,
    Edit(Pos2),
    GoTo,
}

fn show_list(s: &mut AppState, ctx: &Context) {
    if !s.ws.debug.dialogs.list {
        return;
    }
    let root = s.ws.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
    let rows: Vec<(PathBuf, Breakpoint)> = s.ws.debug.breakpoints.all().map(|(p, b)| (p.to_path_buf(), b.clone())).collect();
    let mut on_panic = s.ws.debug.breakpoints.on_panic;
    let (mut act, mut close) = (None, false);
    let modal = egui::Modal::new(wid("breakpoints")).show(ctx, |ui| {
        ui.set_width(560.0);
        ui.label(RichText::new("Breakpoints").strong());
        ui.add_space(6.0);
        ui.checkbox(&mut on_panic, "Break on panic");
        ui.separator();
        ScrollArea::vertical().id_salt(wid("breakpoints-list")).auto_shrink([false, true]).max_height(320.0).show(ui, |ui| {
            if rows.is_empty() {
                ui.label(RichText::new("Click a line number to set a breakpoint.").color(T.text_dim));
            }
            for (path, b) in &rows {
                let place = format!("{}:{}", crate::nav::display_path(&root, path), b.line + 1);
                ui.horizontal(|ui| {
                    let mut on = b.enabled;
                    let r = ui.checkbox(&mut on, "");
                    let state = b.enabled;
                    r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, state, format!("Enable {place}")));
                    if r.changed() {
                        act = Some((path.clone(), b.clone(), ListAct::Toggle));
                    }
                    if ui.link(&place).clicked() {
                        act = Some((path.clone(), b.clone(), ListAct::GoTo));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, &format!("Remove {place}"), "Remove").clicked() {
                            act = Some((path.clone(), b.clone(), ListAct::Remove));
                        }
                        let edit = icon_button(ui, Icon::Edit, &format!("Edit {place}"), "Properties");
                        if edit.clicked() {
                            act = Some((path.clone(), b.clone(), ListAct::Edit(edit.rect.left_bottom())));
                        }
                        ui.add(egui::Label::new(RichText::new(summary(b)).size(T.font.small).color(T.text_dim)).truncate());
                    });
                });
            }
        });
        ui.add_space(8.0);
        close = ui.button("Close").clicked();
    });
    if on_panic != s.ws.debug.breakpoints.on_panic {
        s.ws.debug.breakpoints.on_panic = on_panic;
        session::send_functions(s);
    }
    if close || modal.should_close() {
        s.ws.debug.dialogs.list = false;
    }
    let Some((path, b, act)) = act else { return };
    match act {
        ListAct::Toggle => {
            s.ws.debug.breakpoints.toggle_enabled(&path, b.line);
            session::send_breakpoints(s, &path);
        }
        ListAct::Remove => remove(s, &path, Some(b.key)),
        ListAct::Edit(pos) => {
            // A popup cannot take clicks over a modal, so the list makes room.
            s.ws.debug.dialogs.list = false;
            open(s, path, Some(b.key), b, pos, true);
        }
        ListAct::GoTo => {
            s.ws.debug.dialogs.list = false;
            s.open_location(&path, Some(Position::new(b.line, 0)), true);
        }
    }
}

fn summary(b: &Breakpoint) -> String {
    let mut parts = Vec::new();
    parts.extend(b.condition.as_ref().map(|c| format!("if {c}")));
    parts.extend(b.hit_condition.as_ref().map(|n| format!("from hit {n}")));
    parts.extend(b.log_message.as_ref().map(|m| format!("log \"{m}\"")));
    parts.extend(b.once.then(|| "once".to_string()));
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_become_a_breakpoint() {
        let mut b = Breakpoint::at(3);
        let good = Fields { enabled: true, condition: " n > 3 ".into(), log: "n={n}".into(), hits: "2".into(), once: true };
        good.apply(&mut b).unwrap();
        assert_eq!((b.condition.as_deref(), b.log_message.as_deref(), b.hit_condition.as_deref(), b.once), (Some("n > 3"), Some("n={n}"), Some("2"), true));
        assert!(Fields::of(&b) == Fields { condition: "n > 3".into(), ..good.clone() });
        assert_eq!(summary(&b), "if n > 3, from hit 2, log \"n={n}\", once");
        for bad in [Fields { condition: "v.len() > 1".into(), ..good.clone() }, Fields { log: "{v.len()}".into(), ..good.clone() }, Fields { log: "{n".into(), ..good.clone() }, Fields { hits: "0".into(), ..good.clone() }] {
            assert!(bad.apply(&mut b.clone()).is_err());
        }
    }
}
