//! The right side of the Debug window: the field for an expression, its result, the watches and
//! the variables.

use std::collections::HashSet;

use egui::{pos2, vec2, Align2, Key, Modifiers, Rect, Response, RichText, ScrollArea, Sense, Ui, Vec2};

use super::session::Stopped;
use super::values::{Children, Node, ValueKind};
use super::window::{row_background, Click, Window};
use crate::icons::{self, Icon};
use crate::layout::icon_button;
use crate::theme::T;
use crate::workspace::wid;

const ROW_H: f32 = 22.0;
const INDENT: f32 = 16.0;

/// Set Value at work.
pub struct Editing {
    key: String,
    text: String,
    /// The field has the focus. Losing it ends the edit.
    focused: bool,
}

/// What a row can do besides the things every row can.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Variable,
    Watch,
    /// The result of Evaluate.
    Result,
}

/// Copies what the row's value is to the field of Set Value: a char or a byte as it is typed.
fn editing(n: &Node) -> Editing {
    Editing { key: n.key.clone(), text: n.value.clone(), focused: false }
}

fn field(ui: &mut Ui, w: &mut Window, click: &mut Option<Click>) {
    let id = wid("debug-expression");
    ui.horizontal(|ui| {
        let edit = egui::TextEdit::singleline(&mut w.field.text).id(id).font(T.mono_small_font()).hint_text("Evaluate (Enter) or add a watch (⇧⌘Enter)").desired_width((ui.available_width() - 34.0).max(40.0));
        // Before the field sees it: Enter with modifiers would only end the edit.
        let add = ui.memory(|m| m.has_focus(id)) && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter));
        let mut out = edit.show(ui);
        crate::util::label_widget(&out.response, egui::WidgetType::TextEdit, "Evaluate expression");
        if std::mem::take(&mut w.field.focus) {
            out.response.request_focus();
            let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(w.field.text.chars().count()));
            out.state.cursor.set_char_range(Some(all));
            out.state.store(ui.ctx(), id);
        }
        if out.response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            out.response.request_focus();
            *click = Some(Click::Evaluate);
        }
        if icon_button(ui, Icon::Plus, "Add Watch", "Add Watch  ⇧⌘Enter").clicked() || add {
            *click = Some(Click::AddWatch(w.field.text.clone()));
        }
    });
}

enum VarRow<'a> {
    Node(&'a Node, usize, Kind),
    /// "Show 100 more" under the node with this key.
    More(&'a str, usize),
    Note(String, usize),
}

fn variable_rows<'a>(children: &'a Children, parent: &'a str, depth: usize, expanded: &HashSet<String>, out: &mut Vec<VarRow<'a>>) {
    match children {
        Children::NotLoaded => {}
        Children::Loading => out.push(VarRow::Note("Loading…".into(), depth)),
        Children::Failed(e) => out.push(VarRow::Note(format!("Cannot read: {e}"), depth)),
        Children::Loaded { nodes, more } => {
            if nodes.is_empty() {
                out.push(VarRow::Note(if depth == 0 { "No variables" } else { "Empty" }.into(), depth));
            }
            for n in nodes {
                node_rows(n, depth, Kind::Variable, expanded, out);
            }
            if *more {
                out.push(VarRow::More(parent, depth));
            }
        }
    }
}

fn node_rows<'a>(n: &'a Node, depth: usize, kind: Kind, expanded: &HashSet<String>, out: &mut Vec<VarRow<'a>>) {
    out.push(VarRow::Node(n, depth, kind));
    if n.reference != 0 && expanded.contains(&n.key) {
        variable_rows(&n.children, &n.key, depth + 1, expanded, out);
    }
}

pub(super) fn show(ui: &mut Ui, st: &Stopped, w: &mut Window, clicks: crate::clicks::Clicks, click: &mut Option<Click>) {
    let mut rows = Vec::new();
    field(ui, w, click);
    if let Some(n) = &st.evaluated {
        node_rows(n, 0, Kind::Result, &w.expanded, &mut rows);
    }
    for n in &st.watches {
        node_rows(n, 0, Kind::Watch, &w.expanded, &mut rows);
    }
    variable_rows(&st.variables, "", 0, &w.expanded, &mut rows);
    ui.spacing_mut().item_spacing.y = 0.0;
    ScrollArea::vertical().id_salt(wid("debug-variables")).auto_shrink(false).show_rows(ui, ROW_H, rows.len(), |ui, range| {
        for row in &rows[range] {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
            let (depth, mut x) = match row {
                VarRow::Node(_, d, _) | VarRow::More(_, d) | VarRow::Note(_, d) => (*d, rect.min.x + 4.0),
            };
            x += depth as f32 * INDENT;
            match row {
                VarRow::Node(n, _, _) if w.editing.as_ref().is_some_and(|e| e.key == n.key) => value_field(ui, rect, x, n, w, click),
                VarRow::Node(n, _, kind) => variable_row(ui, rect, resp, x, (n, *kind), w, clicks, click),
                VarRow::More(key, _) => {
                    let text = format!("Show {} more", super::values::PAGE);
                    crate::util::label_widget(&resp, egui::WidgetType::Button, text.clone());
                    row_background(ui, rect, false, &resp);
                    ui.painter().text(pos2(x + INDENT, rect.center().y), Align2::LEFT_CENTER, text, T.ui_font(), T.link);
                    if resp.clicked() {
                        *click = Some(Click::Page(key.to_string()));
                    }
                }
                VarRow::Note(text, _) => {
                    crate::util::label_widget(&resp, egui::WidgetType::Label, text.clone());
                    ui.painter().text(pos2(x + INDENT, rect.center().y), Align2::LEFT_CENTER, text, T.ui_font(), T.text_dim);
                }
            }
        }
    });
}

/// Set Value: Enter applies, and anything else that takes the focus cancels.
fn value_field(ui: &mut Ui, rect: Rect, x: f32, n: &Node, w: &mut Window, click: &mut Option<Click>) {
    let Some(editing) = &mut w.editing else { return };
    let font = T.mono_small_font();
    let name = ui.painter().text(pos2(x + INDENT, rect.center().y), Align2::LEFT_CENTER, format!("{} = ", n.name), font.clone(), T.debug_name);
    let id = wid("debug-set-value");
    let place = Rect::from_min_max(pos2(name.max.x, rect.min.y + 1.0), pos2(rect.max.x - 8.0, rect.max.y - 1.0));
    let r = ui.put(place, egui::TextEdit::singleline(&mut editing.text).id(id).font(font).margin(vec2(4.0, 1.0)));
    crate::util::label_widget(&r, egui::WidgetType::TextEdit, format!("New value of {}", n.name));
    if !std::mem::replace(&mut editing.focused, true) {
        r.request_focus();
    } else if !r.has_focus() {
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        *click = Some(if enter { Click::Set(editing.key.clone(), editing.text.clone()) } else { Click::StopEditing });
    }
}

#[allow(clippy::too_many_arguments)]
fn variable_row(ui: &Ui, rect: Rect, resp: Response, x: f32, (n, kind): (&Node, Kind), w: &Window, clicks: crate::clicks::Clicks, click: &mut Option<Click>) {
    let t = &T;
    let selected = w.selected.as_ref() == Some(&n.key);
    let open = w.expanded.contains(&n.key);
    let is_group = n.type_name.is_empty() && n.value.is_empty();
    let is_variable = kind == Kind::Variable;
    let label = if is_group { n.name.clone() } else { format!("{} = {}", n.name, n.value) };
    crate::util::label_selectable(&resp, label, selected);
    row_background(ui, rect, selected, &resp);
    let chevron = Rect::from_center_size(pos2(x + 6.0, rect.center().y), Vec2::splat(12.0));
    if n.reference != 0 {
        icons::paint(ui.painter(), chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.tree_chevron);
    }
    let value_color = match n.kind {
        ValueKind::Text => t.debug_text,
        ValueKind::Number => t.debug_number,
        ValueKind::Failed => t.text_dim,
        ValueKind::Plain => t.text,
    };
    let mut job = egui::text::LayoutJob::default();
    let mut add = |text: &str, color| job.append(text, 0.0, egui::TextFormat::simple(t.mono_small_font(), color));
    match kind {
        Kind::Variable => {}
        Kind::Watch => add("watch ", t.text_dim),
        Kind::Result => add("result ", t.text_dim),
    }
    add(&n.name, if is_group { t.text } else { t.debug_name });
    if !is_group {
        add(" = ", t.text_dim);
        if !n.type_name.is_empty() {
            add(&format!("{{{}}} ", n.type_name), t.text_dim);
        }
        // One line: a text with line breaks stays one row.
        add(&n.value.replace('\n', "⏎"), value_color);
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.max.x - x - 20.0).max(1.0));
    let galley = ui.painter().layout_job(job);
    let cut = galley.elided;
    ui.painter().galley(pos2(x + INDENT, rect.center().y - galley.size().y / 2.0), galley, t.text);
    if resp.clicked() {
        let on_chevron = resp.interact_pointer_pos().is_some_and(|p| p.x < chevron.max.x + 2.0);
        let double = clicks.double(&resp);
        let toggles = n.reference != 0 && (on_chevron || double);
        *click = Some(match toggles {
            true => Click::Toggle(n.key.clone()),
            false if double && n.scalar.is_some() => Click::Edit(editing(n)),
            false => Click::Select(n.key.clone()),
        });
    }
    resp.context_menu(|ui| {
        if n.scalar.is_some() && ui.button("Set Value…").clicked() {
            *click = Some(Click::Edit(editing(n)));
            ui.close_menu();
        }
        // The name of a field alone means nothing in the frame.
        let top = is_variable && x < rect.min.x + INDENT && !n.name.contains(' ');
        if (kind == Kind::Result || top) && ui.button("Add to Watches").clicked() {
            *click = Some(Click::AddWatch(n.name.clone()));
            ui.close_menu();
        }
        if kind == Kind::Watch && ui.button("Remove Watch").clicked() {
            *click = Some(Click::RemoveWatch(n.name.clone()));
            ui.close_menu();
        }
        if ui.button("Copy Value").clicked() {
            *click = Some(Click::Copy(n.value.clone()));
            ui.close_menu();
        }
        if ui.button("Copy Name").clicked() {
            *click = Some(Click::Copy(n.name.clone()));
            ui.close_menu();
        }
    });
    if cut {
        resp.on_hover_ui(|ui| {
            ui.set_max_width(600.0);
            // A huge string would make a tooltip taller than the screen.
            ui.label(RichText::new(n.value.chars().take(2000).collect::<String>()).font(t.mono_small_font()));
        });
    }
}

/// The value in the tooltip of a name in the editor.
pub fn hover_ui(ui: &mut Ui, name: &str, n: &Node) {
    let text: String = n.value.chars().take(600).collect();
    let mut job = egui::text::LayoutJob::default();
    let mut add = |text: &str, color| job.append(text, 0.0, egui::TextFormat::simple(T.mono_small_font(), color));
    add(name, T.debug_name);
    add(" = ", T.text_dim);
    if !n.type_name.is_empty() {
        add(&format!("{{{}}} ", n.type_name), T.text_dim);
    }
    add(&text, T.text_bright);
    job.wrap.max_width = 620.0;
    let r = ui.label(job);
    crate::util::label_widget(&r, egui::WidgetType::Label, format!("{name} = {text}"));
}
