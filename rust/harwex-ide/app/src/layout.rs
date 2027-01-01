//! Tool window strips and islands, like IDEA's New UI. The left strip toggles the left panel
//! (top group) and the bottom panel (bottom group). There is no right strip. One tool window per
//! side is visible at a time.

use egui::{pos2, vec2, Frame, Margin, Rect, Response, RichText, Sense, Stroke, Ui, UiBuilder, Vec2};

use crate::icons::{self, Icon};
use crate::theme::T;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolWindow {
    // Left side.
    Project,
    /// Git changes / commit. Body drawn by `git::commit_tool_window`.
    Commit,
    // Bottom side.
    /// Find Usages and Find in Files results, one tab per search. Body drawn by
    /// `find_window::show`.
    Find,
    /// Git log. Body drawn by `git::log_tool_window`.
    Git,
    /// Errors and warnings of the current file.
    Problems,
    /// The running program: frames, variables and console. Body drawn by `debug::window`.
    Debug,
    Terminal,
    Notifications,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Bottom,
}

impl ToolWindow {
    pub const LEFT: [ToolWindow; 2] = [ToolWindow::Project, ToolWindow::Commit];
    pub const BOTTOM: [ToolWindow; 6] = [ToolWindow::Find, ToolWindow::Git, ToolWindow::Problems, ToolWindow::Debug, ToolWindow::Terminal, ToolWindow::Notifications];

    pub fn title(self) -> &'static str {
        match self {
            ToolWindow::Project => "Project",
            ToolWindow::Commit => "Commit",
            ToolWindow::Find => "Find",
            ToolWindow::Git => "Git",
            ToolWindow::Problems => "Problems",
            ToolWindow::Debug => "Debug",
            ToolWindow::Terminal => "Terminal",
            ToolWindow::Notifications => "Notifications",
        }
    }

    pub fn side(self) -> Side {
        if ToolWindow::LEFT.contains(&self) {
            Side::Left
        } else {
            Side::Bottom
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub left: Option<ToolWindow>,
    pub bottom: Option<ToolWindow>,
}

impl Default for Layout {
    fn default() -> Self {
        Layout { left: Some(ToolWindow::Project), bottom: None }
    }
}

impl Layout {
    /// "left=Project;bottom=Git" for eframe storage. Panel sizes persist through egui memory.
    pub fn to_storage(&self) -> String {
        let name = |w: Option<ToolWindow>| w.map_or("", |w| w.title());
        format!("left={};bottom={}", name(self.left), name(self.bottom))
    }

    /// Parses `to_storage` output. Unknown names close the slot; a broken string is ignored.
    /// Older layouts had a left "Find" (Find in Files) and a bottom "Find Usages": the first
    /// closes the left slot, the second becomes the bottom Find window.
    pub fn from_storage(text: &str) -> Option<Layout> {
        let mut layout = Layout { left: None, bottom: None };
        let find = |name: &str, side: Side| {
            let name = if name == "Find Usages" { "Find" } else { name };
            ToolWindow::LEFT.iter().chain(ToolWindow::BOTTOM.iter()).copied().find(|w| w.title() == name && w.side() == side)
        };
        let mut seen = false;
        for part in text.split(';') {
            let (key, value) = part.split_once('=')?;
            match key {
                "left" => layout.left = find(value, Side::Left),
                "bottom" => layout.bottom = find(value, Side::Bottom),
                _ => continue,
            }
            seen = true;
        }
        seen.then_some(layout)
    }

    pub fn toggle(&mut self, w: ToolWindow) {
        let slot = match w.side() {
            Side::Left => &mut self.left,
            Side::Bottom => &mut self.bottom,
        };
        *slot = if *slot == Some(w) { None } else { Some(w) };
    }

    pub fn show(&mut self, w: ToolWindow) {
        match w.side() {
            Side::Left => self.left = Some(w),
            Side::Bottom => self.bottom = Some(w),
        }
    }

    /// IDEA's Hide All Tool Windows (⇧⌘F12): with a window open, hides every side and puts the
    /// open ones into `saved`. With nothing open, brings back `saved`. Returns true when it hid.
    pub fn toggle_all(&mut self, saved: &mut Option<Layout>) -> bool {
        if self.left.is_some() || self.bottom.is_some() {
            *saved = Some(*self);
            *self = Layout { left: None, bottom: None };
            return true;
        }
        if let Some(back) = saved.take() {
            *self = back;
        }
        false
    }
}

impl ToolWindow {
    pub fn icon(self) -> Icon {
        match self {
            ToolWindow::Project => Icon::Project,
            ToolWindow::Commit => Icon::Commit,
            ToolWindow::Find => Icon::Find,
            ToolWindow::Git => Icon::Branch,
            ToolWindow::Problems => Icon::Problems,
            ToolWindow::Debug => Icon::Debug,
            ToolWindow::Terminal => Icon::Terminal,
            ToolWindow::Notifications => Icon::Notifications,
        }
    }

    /// The shortcut shown in the strip button's tooltip: IDEA's tool window numbers. Find has
    /// none, because ⌘3 opens a terminal in the folder. Off macOS the digits go with Alt, as
    /// in IDEA's Windows keymap.
    pub fn shortcut(self) -> &'static str {
        let mac = ide_editor::keys::MAC;
        match self {
            ToolWindow::Project if mac => "⌘1",
            ToolWindow::Commit if mac => "⌘0",
            ToolWindow::Git if mac => "⌘9",
            ToolWindow::Problems if mac => "⌘6",
            ToolWindow::Debug if mac => "⌘5",
            ToolWindow::Project => "⌥1",
            ToolWindow::Commit => "⌥0",
            ToolWindow::Git => "⌥9",
            ToolWindow::Problems => "⌥6",
            ToolWindow::Debug => "⌥5",
            ToolWindow::Terminal => "⌥F12",
            ToolWindow::Find | ToolWindow::Notifications => "",
        }
    }

    /// The window that IDEA's ⌘<digit> activates (Alt+F12 for the Terminal lives in
    /// `terminal::shortcuts`).
    pub fn for_digit(key: egui::Key) -> Option<ToolWindow> {
        match key {
            egui::Key::Num1 => Some(ToolWindow::Project),
            egui::Key::Num0 => Some(ToolWindow::Commit),
            egui::Key::Num9 => Some(ToolWindow::Git),
            egui::Key::Num6 => Some(ToolWindow::Problems),
            egui::Key::Num5 => Some(ToolWindow::Debug),
            _ => None,
        }
    }
}

/// The left strip, like IDEA's New UI: the left tool windows at the top, the bottom tool
/// windows at the bottom. Icons only; the active one has a filled rounded highlight.
/// What a strip button shows over its icon's top-right corner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StripBadge {
    None,
    /// Something new (unread notifications).
    Dot,
    /// A count badge (`badge.rs`); hidden at 0.
    Count(usize),
}

pub fn left_strip(ui: &mut Ui, layout: &mut Layout, badge: impl Fn(ToolWindow) -> StripBadge) {
    let full = ui.max_rect();
    let t = &T;
    let b = t.space.strip_button;
    let step = b + 4.0;
    let x = full.center().x - b / 2.0;
    for (i, w) in ToolWindow::LEFT.into_iter().enumerate() {
        let rect = Rect::from_min_size(pos2(x, full.min.y + 2.0 + i as f32 * step), vec2(b, b));
        strip_button(ui, rect, layout, w, badge(w));
    }
    for (i, w) in ToolWindow::BOTTOM.into_iter().rev().enumerate() {
        let rect = Rect::from_min_size(pos2(x, full.max.y - b - 2.0 - i as f32 * step), vec2(b, b));
        strip_button(ui, rect, layout, w, badge(w));
    }
}

fn strip_button(ui: &mut Ui, rect: Rect, layout: &mut Layout, w: ToolWindow, badge: StripBadge) {
    let t = &T;
    let resp = ui.interact(rect, crate::workspace::wid(("strip", w.title())), Sense::click());
    let active = layout.left == Some(w) || layout.bottom == Some(w);
    crate::util::label_selectable(&resp, format!("{} tool window", w.title()), active);
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect, t.radius.button, t.strip_active_bg);
    } else if resp.hovered() {
        painter.rect_filled(rect, t.radius.button, t.hover_on_window);
    }
    let color = if active { t.icon_active } else { t.icon };
    let icon = Rect::from_center_size(rect.center(), Vec2::splat(t.space.icon));
    icons::paint(painter, icon, w.icon(), color);
    match badge {
        StripBadge::None | StripBadge::Count(0) => {}
        StripBadge::Dot => {
            let c = pos2(rect.max.x - 6.0, rect.min.y + 6.0);
            painter.circle(c, 3.5, t.accent, Stroke::new(1.5_f32, t.window_bg));
        }
        StripBadge::Count(n) => {
            let ring = if active {
                t.strip_active_bg
            } else if resp.hovered() {
                t.hover_on_window
            } else {
                t.window_bg
            };
            let label = format!("{}, {}", w.title(), count_label(w, n));
            // A little outside the icon's corner, so the pill covers less of the glyph.
            let corner = icon.right_top() + vec2(1.5, -1.5);
            crate::badge::show(ui, crate::workspace::wid(("strip-badge", w.title())), corner, n, ring, label);
        }
    }
    let tip = match w.shortcut() {
        "" => w.title().to_string(),
        k => format!("{}  {}", w.title(), ide_editor::shortcut_label(k)),
    };
    if resp.on_hover_text(tip).clicked() {
        layout.toggle(w);
    }
}

/// "3 tabs", "1 changed file": what a strip button's count means.
fn count_label(w: ToolWindow, n: usize) -> String {
    match w {
        ToolWindow::Terminal => crate::badge::plural(n, "tab", "tabs"),
        ToolWindow::Commit => crate::badge::plural(n, "changed file", "changed files"),
        _ => n.to_string(),
    }
}

/// A square icon button with a rounded hover fill. `label` is its accessibility name.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, tooltip: &str) -> Response {
    let t = &T;
    let size = Vec2::splat(t.space.strip_button - 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    crate::util::label_widget(&resp, egui::WidgetType::Button, label);
    if resp.hovered() || resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(rect, t.radius.button, if resp.is_pointer_button_down_on() { t.button_hover } else { t.hover });
    }
    let color = match (resp.enabled(), resp.hovered()) {
        (false, _) => t.text_dim,
        (true, true) => t.icon_active,
        (true, false) => t.icon,
    };
    icons::paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(t.space.icon)), icon, color);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(ide_editor::shortcut_label(tooltip).as_ref())
    }
}

/// `icon_button` that can be disabled (dimmed, never clicked).
pub fn icon_button_enabled(ui: &mut Ui, enabled: bool, icon: Icon, label: &str, tooltip: &str) -> Response {
    ui.add_enabled_ui(enabled, |ui| icon_button(ui, icon, label, tooltip)).inner
}

/// The frame of an island: the rounded, lighter surface every tool window and the editor sit
/// on. `inner` is the padding inside it.
pub fn island(inner: f32) -> Frame {
    Frame::NONE.fill(T.island_bg).corner_radius(T.island_radius()).inner_margin(Margin::same(inner as i8))
}

/// The header line of a tool window: the title on the left, `extra` (tabs, actions) after it,
/// and the hide button on the right. Returns true when the hide button was clicked.
pub fn header(ui: &mut Ui, title: &str, extra: impl FnOnce(&mut Ui)) -> bool {
    header_with_actions(ui, title, extra, |_| {})
}

/// Like `header`, with `actions` (icon buttons) drawn right to left, left of the hide button,
/// like IDEA's tool window actions.
pub fn header_with_actions(ui: &mut Ui, title: &str, extra: impl FnOnce(&mut Ui), actions: impl FnOnce(&mut Ui)) -> bool {
    let t = &T;
    let mut hide = false;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), t.space.header_h), Sense::hover());
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.add_space(4.0);
    child.label(RichText::new(title).font(t.semibold(t.font.ui)).color(t.text));
    child.add_space(8.0);
    let mut right = child.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::right_to_left(egui::Align::Center)));
    if icon_button(&mut right, Icon::Minus, &format!("Hide {title}"), "Hide  ⇧⎋").clicked() {
        hide = true;
    }
    actions(&mut right);
    let used_right = rect.max.x - right.min_rect().min.x;
    let rest = Rect::from_min_max(pos2(child.cursor().min.x, rect.min.y), pos2(rect.max.x - used_right - 8.0, rect.max.y));
    let mut extra_ui = child.new_child(UiBuilder::new().max_rect(rest).layout(egui::Layout::left_to_right(egui::Align::Center)));
    extra_ui.set_clip_rect(rest.intersect(extra_ui.clip_rect()));
    extra(&mut extra_ui);
    hide
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_round_trip() {
        let l = Layout { left: Some(ToolWindow::Commit), bottom: Some(ToolWindow::Terminal) };
        let back = Layout::from_storage(&l.to_storage()).unwrap();
        assert_eq!((back.left, back.bottom), (l.left, l.bottom));
        let empty = Layout::from_storage("left=;bottom=").unwrap();
        assert_eq!((empty.left, empty.bottom), (None, None));
        // A window on the wrong side is dropped.
        let wrong = Layout::from_storage("left=Git;bottom=Project").unwrap();
        assert_eq!((wrong.left, wrong.bottom), (None, None));
        assert!(Layout::from_storage("garbage").is_none());
    }

    #[test]
    fn hide_all_and_restore() {
        let mut l = Layout { left: Some(ToolWindow::Commit), bottom: Some(ToolWindow::Git) };
        let mut saved = None;
        assert!(l.toggle_all(&mut saved));
        assert_eq!((l.left, l.bottom), (None, None));
        assert!(!l.toggle_all(&mut saved));
        assert_eq!((l.left, l.bottom), (Some(ToolWindow::Commit), Some(ToolWindow::Git)));
        assert!(saved.is_none());
        // A window opened after Hide All is what the next press hides and restores.
        let mut saved = Some(Layout::default());
        l = Layout { left: None, bottom: Some(ToolWindow::Terminal) };
        assert!(l.toggle_all(&mut saved));
        assert!(!l.toggle_all(&mut saved));
        assert_eq!((l.left, l.bottom), (None, Some(ToolWindow::Terminal)));
        // Nothing open and nothing saved: nothing happens.
        l = Layout { left: None, bottom: None };
        assert!(!l.toggle_all(&mut None));
        assert_eq!((l.left, l.bottom), (None, None));
    }

    #[test]
    fn old_find_windows_migrate() {
        // The left Find in Files window is gone; the bottom Find Usages window is now Find.
        let old = Layout::from_storage("left=Find;bottom=Find Usages").unwrap();
        assert_eq!((old.left, old.bottom), (None, Some(ToolWindow::Find)));
        let back = Layout::from_storage(&Layout { left: Some(ToolWindow::Project), bottom: Some(ToolWindow::Find) }.to_storage()).unwrap();
        assert_eq!((back.left, back.bottom), (Some(ToolWindow::Project), Some(ToolWindow::Find)));
    }
}
