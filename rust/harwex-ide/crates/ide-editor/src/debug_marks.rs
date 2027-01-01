//! What the debugger shows in the editor: breakpoint dots and run icons in the gutter, the
//! execution line and values after the lines. The app owns the data and passes it in per frame;
//! the editor draws it and reports clicks. Both layouts (`view.rs`) draw through this file.

use std::ops::Range;

use egui::text::LayoutJob;
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, TextFormat, Vec2};

use crate::theme::EditorTheme;

/// What a breakpoint does when the program reaches it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BreakpointKind {
    #[default]
    Plain,
    /// Stops when its condition holds: a dot with a question mark.
    Conditional,
    /// Prints a message and goes on: a diamond.
    Log,
}

/// How a breakpoint looks: filled when enabled, an outline when disabled, dim when the debugger
/// found no code for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BreakpointLook {
    pub enabled: bool,
    /// `None` without a debug session: it looks like a verified one.
    pub verified: Option<bool>,
    pub kind: BreakpointKind,
}

impl Default for BreakpointLook {
    fn default() -> Self {
        BreakpointLook { enabled: true, verified: None, kind: BreakpointKind::Plain }
    }
}

impl BreakpointLook {
    /// The accessibility value of the icon.
    pub(crate) fn state(self) -> &'static str {
        match self {
            BreakpointLook { enabled: false, .. } => "disabled",
            BreakpointLook { verified: Some(false), .. } => "unverified",
            _ => "enabled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GutterIconKind {
    Breakpoint(BreakpointLook),
    Run,
}

/// An icon the gutter drew on the first row of `line` (`EditorState::gutter_icons`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GutterIcon {
    pub line: usize,
    pub kind: GutterIconKind,
}

/// The line the program stopped at, or the call site in a caller frame picked in the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExecutionLine {
    pub line: usize,
    pub top_frame: bool,
}

/// The debug data of one frame. The slices are sorted by line with at most one entry per line,
/// so a visible line costs a binary search, and an empty slice costs nothing.
#[derive(Clone, Copy, Default)]
pub(crate) struct DebugMarks<'a> {
    pub breakpoints: &'a [(usize, BreakpointLook)],
    pub muted: bool,
    pub run_lines: &'a [usize],
    pub execution: Option<ExecutionLine>,
    pub hints: &'a [(usize, String)],
}

impl DebugMarks<'_> {
    pub fn breakpoint(&self, line: usize) -> Option<BreakpointLook> {
        self.breakpoints.binary_search_by_key(&line, |b| b.0).ok().map(|i| self.breakpoints[i].1)
    }

    pub fn runs(&self, line: usize) -> bool {
        self.run_lines.binary_search(&line).is_ok()
    }

    /// The background of `line` when the program stands there.
    pub fn execution_fill(&self, line: usize, theme: &EditorTheme) -> Option<Color32> {
        let e = self.execution.filter(|e| e.line == line)?;
        Some(if e.top_frame { theme.execution_line } else { theme.execution_line_caller })
    }

    /// Draws the hint of `line` from `x` on, cut at the right edge of `clip`. `x` is asked only
    /// for a line with a hint.
    pub fn paint_hint(&self, painter: &Painter, theme: &EditorTheme, line: usize, y: f32, (font, char_w): (&FontId, f32), x: impl FnOnce() -> f32) {
        let Ok(i) = self.hints.binary_search_by_key(&line, |h| h.0) else { return };
        let x = x() + HINT_GAP * char_w;
        let room = ((painter.clip_rect().right() - x) / char_w).ceil();
        if room < 1.0 || self.hints[i].1.is_empty() {
            return;
        }
        // A value can be megabytes long and hold line breaks. Only what fits is laid out.
        let text: String = self.hints[i].1.chars().take(room as usize + 1).map(|c| if c.is_control() { ' ' } else { c }).collect();
        let on_execution_line = self.execution.is_some_and(|e| e.line == line);
        let color = if on_execution_line { theme.line_hint_execution } else { theme.line_hint };
        let mut job = LayoutJob::single_section(text, TextFormat { font_id: font.clone(), color, italics: true, ..Default::default() });
        job.wrap.max_width = f32::INFINITY;
        // egui keeps the galleys of the last frame, so an unchanged hint is not laid out again.
        let galley = painter.layout_job(job);
        painter.galley(Pos2::new(x, y), galley, color);
    }
}

/// Free columns between a line's end and its hint.
const HINT_GAP: f32 = 3.0;

/// The parts of the gutter, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GutterZone {
    Annotation,
    /// The line numbers, and the run column next to a line without an icon.
    Number,
    Run,
    ChangeBar,
}

/// How far left of a change bar a click still hits the bar.
const BAR_GRAB: f32 = 3.0;

/// Where the gutter's columns are, in screen x.
#[derive(Clone, Copy)]
pub(crate) struct GutterColumns {
    /// Right end of the annotations.
    pub numbers_left: f32,
    /// Right end of the numbers, and the left end of the run column.
    pub numbers_right: f32,
    pub mark_x: f32,
}

impl GutterColumns {
    /// The part under `x` on a line with or without a change bar and a run icon. Without a bar
    /// its place belongs to the numbers, so a breakpoint is as easy to hit as possible.
    pub fn zone(&self, x: f32, has_bar: bool, has_run: bool) -> GutterZone {
        if x < self.numbers_left {
            GutterZone::Annotation
        } else if has_bar && x >= self.mark_x - BAR_GRAB {
            GutterZone::ChangeBar
        } else if has_run && x >= self.numbers_right {
            GutterZone::Run
        } else {
            GutterZone::Number
        }
    }
}

/// Width of the run column: nothing while no line has the icon.
pub(crate) fn run_column(marks: &DebugMarks, font_size: f32) -> f32 {
    if marks.run_lines.is_empty() {
        0.0
    } else {
        (font_size * 1.15).round()
    }
}

/// Draws a breakpoint in the place of the line number, right-aligned with the numbers.
pub(crate) fn paint_breakpoint(painter: &Painter, theme: &EditorTheme, look: BreakpointLook, muted: bool, right: f32, y: Range<f32>, font_size: f32) -> Rect {
    let r = (font_size * 0.46).round();
    let center = Pos2::new(right - r, (y.start + y.end) / 2.0);
    let color = if muted {
        theme.breakpoint_muted
    } else if look.enabled && look.verified == Some(false) {
        theme.breakpoint_unverified
    } else {
        theme.breakpoint
    };
    let outline = Stroke::new(1.5_f32, color);
    match (look.kind, look.enabled) {
        (BreakpointKind::Log, filled) => {
            // A diamond of the dot's size looks smaller than the dot.
            let d = r + 0.5;
            let points = vec![center - Vec2::new(0.0, d), center + Vec2::new(d, 0.0), center + Vec2::new(0.0, d), center - Vec2::new(d, 0.0)];
            painter.add(if filled { Shape::convex_polygon(points, color, Stroke::NONE) } else { Shape::closed_line(points, outline) });
        }
        (_, true) => {
            painter.circle_filled(center, r, color);
        }
        (_, false) => {
            painter.circle_stroke(center, r - 0.75, outline);
        }
    }
    if look.kind == BreakpointKind::Conditional {
        let glyph = if look.enabled { theme.breakpoint_glyph } else { color };
        painter.text(center, Align2::CENTER_CENTER, "?", FontId::monospace(font_size * 0.75), glyph);
    }
    Rect::from_center_size(center, Vec2::splat(r * 2.0))
}

/// Draws the green run triangle in its column.
pub(crate) fn paint_run(painter: &Painter, theme: &EditorTheme, column: Range<f32>, y: Range<f32>, font_size: f32) -> Rect {
    let h = (font_size * 0.38).round();
    let center = Pos2::new((column.start + column.end) / 2.0, (y.start + y.end) / 2.0);
    let (left, right) = (center.x - h * 0.8, center.x + h);
    let points = vec![Pos2::new(left, center.y - h), Pos2::new(right, center.y), Pos2::new(left, center.y + h)];
    painter.add(Shape::convex_polygon(points, theme.run_icon, Stroke::NONE));
    Rect::from_x_y_ranges(left..=right, center.y - h..=center.y + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_change_bar_gives_way_only_where_there_is_none() {
        let c = GutterColumns { numbers_left: 50.0, numbers_right: 90.0, mark_x: 106.0 };
        assert_eq!(c.zone(49.0, true, true), GutterZone::Annotation);
        assert_eq!(c.zone(70.0, true, true), GutterZone::Number);
        assert_eq!(c.zone(95.0, true, true), GutterZone::Run);
        assert_eq!(c.zone(95.0, true, false), GutterZone::Number);
        assert_eq!(c.zone(104.0, true, true), GutterZone::ChangeBar);
        assert_eq!(c.zone(115.0, true, false), GutterZone::ChangeBar);
        assert_eq!(c.zone(108.0, false, false), GutterZone::Number);
    }

    #[test]
    fn the_accessible_state_of_a_breakpoint() {
        let look = BreakpointLook::default();
        assert_eq!(look.state(), "enabled");
        assert_eq!(BreakpointLook { verified: Some(true), ..look }.state(), "enabled");
        assert_eq!(BreakpointLook { verified: Some(false), ..look }.state(), "unverified");
        assert_eq!(BreakpointLook { enabled: false, verified: Some(false), ..look }.state(), "disabled");
    }
}
