//! The debugger's layer (task 131): breakpoints, run icons, the execution line and line hints
//! in the plain layout, with folds and with soft wrap. The snapshots are in
//! `tests/snapshots/debug/`; `UPDATE_SNAPSHOTS=1` rewrites them.

use std::path::Path;
use std::sync::Arc;

use egui::{CentralPanel, Event, FontData, FontDefinitions, FontFamily, Key, Modifiers, PointerButton, Pos2, Rect, Vec2};
use egui_kittest::kittest::Queryable;
use egui_kittest::{Harness, SnapshotOptions};
use ide_editor::{
    BreakpointKind, BreakpointLook, Document, EditorAction, EditorState, EditorTheme, EditorView, ExecutionLine, Fold, GutterIconKind, GutterMark, Language, Position,
};

const CODE: &str = "use std::fmt;

struct User { name: String, age: u32 }

fn main() {
    let users = load();
    for (i, u) in users.iter().enumerate() {
\t\tlet total = work(i as u32, u);
        println!(\"{total}\");
    }
}

fn work(i: u32, u: &User) -> u32 {
    let doubled = i * 2;
    let len = u.name.len() as u32;
    doubled + len
}

#[test]
fn doubles() {
    assert_eq!(work(3, &bob()), 9);
}
";

const PROSE: &str = "# Notes

A paragraph that is much longer than the editor is wide, so it wraps into several visual rows and every one of them belongs to the same logical line.
A short line.
Another paragraph that wraps, because it goes on and on past the right edge of this small window until it needs a second row.
The end.
";

#[derive(Default)]
struct Clicks {
    bar: Option<usize>,
    number: Option<(usize, Modifiers)>,
    secondary: Option<usize>,
    run: Option<usize>,
    annotation: Option<usize>,
    action: Option<EditorAction>,
}

struct App {
    doc: Document,
    state: EditorState,
    theme: EditorTheme,
    breakpoints: Vec<(usize, BreakpointLook)>,
    muted: bool,
    runs: Vec<usize>,
    execution: Option<ExecutionLine>,
    hints: Vec<(usize, String)>,
    marks: Vec<(usize, GutterMark)>,
    annotations: Vec<String>,
    debuggable: bool,
    paused: bool,
    got: Clicks,
}

struct Ide {
    h: Harness<'static, App>,
}

fn bp(line: usize) -> (usize, BreakpointLook) {
    (line, BreakpointLook::default())
}

fn look(enabled: bool, verified: Option<bool>, kind: BreakpointKind) -> BreakpointLook {
    BreakpointLook { enabled, verified, kind }
}

impl Ide {
    fn new(text: &str, language: Language, size: Vec2) -> Ide {
        let app = App {
            doc: Document::from_text(text, language),
            state: EditorState::new(),
            theme: EditorTheme::islands_dark(),
            breakpoints: Vec::new(),
            muted: false,
            runs: Vec::new(),
            execution: None,
            hints: Vec::new(),
            marks: Vec::new(),
            annotations: Vec::new(),
            debuggable: false,
            paused: false,
            got: Clicks::default(),
        };
        let mut h = Harness::builder().with_size(size).with_pixels_per_point(1.0).wgpu().build_state(
            |ctx, a: &mut App| {
                CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    let r = EditorView::new(&mut a.doc, &mut a.state)
                        .theme(&a.theme)
                        .gutter_marks(&a.marks)
                        .annotations(&a.annotations)
                        .breakpoints(&a.breakpoints)
                        .breakpoints_muted(a.muted)
                        .run_lines(&a.runs)
                        .execution_line(a.execution)
                        .line_hints(&a.hints)
                        .debuggable(a.debuggable)
                        .debug_paused(a.paused)
                        .name("main")
                        .show(ui);
                    let g = &mut a.got;
                    g.bar = r.gutter_clicked.or(g.bar);
                    g.number = r.line_number_clicked.or(g.number);
                    g.secondary = r.line_number_secondary.or(g.secondary);
                    g.run = r.run_clicked.or(g.run);
                    g.annotation = r.annotation_clicked.or(g.annotation);
                    g.action = r.action.or(g.action.take());
                });
            },
            app,
        );
        // The app's font, so the pictures do not depend on egui's default one.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/assets/fonts/JetBrainsMono-Regular.ttf");
        let bytes = std::fs::read(path).expect("the app bundles JetBrains Mono");
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("jbm".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.get_mut(&FontFamily::Monospace).expect("monospace family").insert(0, "jbm".into());
        h.ctx.set_fonts(fonts);
        h.state_mut().state.clear_caches();
        let mut ide = Ide { h };
        ide.steps(3);
        ide
    }

    fn code() -> Ide {
        Ide::new(CODE, Language::Rust, Vec2::new(620.0, 500.0))
    }

    fn prose() -> Ide {
        let mut ide = Ide::new(PROSE, Language::Markdown, Vec2::new(520.0, 260.0));
        ide.app().state.set_soft_wrap(true);
        ide.steps(3);
        assert!(ide.app().state.wrap_cols().is_some());
        ide
    }

    fn app(&mut self) -> &mut App {
        self.h.state_mut()
    }

    fn steps(&mut self, n: usize) {
        (0..n).for_each(|_| self.h.step());
    }

    fn click_with(&mut self, p: Pos2, button: PointerButton, modifiers: Modifiers) {
        self.app().got = Clicks::default();
        self.h.input_mut().modifiers = modifiers;
        for pressed in [true, false] {
            self.h.input_mut().events.push(Event::PointerMoved(p));
            self.h.input_mut().events.push(Event::PointerButton { pos: p, button, pressed, modifiers });
            self.h.step();
        }
        self.h.input_mut().modifiers = Modifiers::NONE;
        self.steps(2);
    }

    fn click(&mut self, p: Pos2) -> &Clicks {
        self.click_with(p, PointerButton::Primary, Modifiers::NONE);
        &self.app().got
    }

    /// The center of the visual row where `line` starts, at screen `x`.
    fn at_line(&mut self, x: f32, line: usize) -> Pos2 {
        let a = self.app();
        let y = a.state.char_center(&a.doc, Position::new(line, 0)).expect("drawn").y;
        Pos2::new(x, y)
    }

    fn number(&mut self, line: usize) -> Pos2 {
        let x = self.app().state.geometry().expect("drawn").number_center(0).x;
        self.at_line(x, line)
    }

    fn bar(&mut self, line: usize) -> Pos2 {
        let x = self.app().state.geometry().expect("drawn").mark_center(0).x;
        self.at_line(x, line)
    }

    fn icon(&mut self, line: usize, run: bool) -> Option<Rect> {
        self.app().state.gutter_icons().iter().find(|(i, _)| i.line == line && (i.kind == GutterIconKind::Run) == run).map(|(_, r)| *r)
    }

    /// (label, value) of every widget the editor named.
    fn names(&self) -> Vec<(String, Option<String>)> {
        self.h.query_all_by(|n| n.label().is_some()).map(|n| (n.label().unwrap_or_default(), n.value())).filter(|(l, _)| l.contains(" line ")).collect()
    }

    fn snapshot(&mut self, name: &str) {
        self.h.input_mut().events.push(Event::PointerGone);
        self.steps(3);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/debug");
        // The tolerance of the app's suites: anti-aliasing noise between GPU runs.
        match self.h.try_snapshot_options(name, &SnapshotOptions::new().output_path(&dir)) {
            Ok(()) => {}
            Err(egui_kittest::SnapshotError::Diff { diff, .. }) if diff <= 64 => {
                let _ = std::fs::remove_file(dir.join(format!("{name}.diff.png")));
            }
            Err(e) => panic!("{e}"),
        }
        let _ = std::fs::remove_file(dir.join(format!("{name}.new.png")));
    }
}

fn every_look() -> Vec<(usize, BreakpointLook)> {
    use BreakpointKind::*;
    vec![
        (0, look(true, None, Plain)),
        (2, look(true, Some(true), Plain)),
        (4, look(true, Some(false), Plain)),
        (5, look(false, None, Plain)),
        (7, look(true, Some(true), Conditional)),
        (8, look(false, None, Conditional)),
        (13, look(true, None, Log)),
        (14, look(false, None, Log)),
        (15, look(true, Some(false), Log)),
        (20, look(true, Some(false), Conditional)),
    ]
}

#[test]
fn breakpoints_take_the_place_of_the_numbers() {
    let mut ide = Ide::code();
    let before = ide.app().state.geometry();
    ide.app().breakpoints = every_look();
    ide.app().marks = vec![(5, GutterMark::Modified), (6, GutterMark::Added), (9, GutterMark::Deleted)];
    ide.steps(2);
    assert_eq!(ide.app().state.geometry(), before, "a breakpoint takes no room of its own");
    assert_eq!(ide.app().state.gutter_icons().len(), 10);
    let names = ide.names();
    let value = |l: &str| names.iter().find(|n| n.0 == l).unwrap_or_else(|| panic!("{l} in {names:?}")).1.clone();
    assert_eq!(value("Breakpoint line 1").as_deref(), Some("enabled"));
    assert_eq!(value("Breakpoint line 5").as_deref(), Some("unverified"));
    assert_eq!(value("Breakpoint line 6").as_deref(), Some("disabled"));
    ide.snapshot("breakpoints");
    ide.app().muted = true;
    ide.snapshot("breakpoints_muted");
}

#[test]
fn the_run_column_is_there_only_with_run_lines() {
    let mut ide = Ide::code();
    let plain = ide.app().state.geometry().expect("drawn");
    ide.app().runs = vec![4, 19];
    ide.app().breakpoints = vec![bp(4)];
    ide.app().marks = vec![(4, GutterMark::Modified)];
    ide.app().annotations = (0..23).map(|_| "2024-01-01 Bob".to_string()).collect();
    ide.steps(2);
    let g = ide.app().state.geometry().expect("drawn");
    assert_eq!(g.mark_x - g.numbers_right, plain.mark_x - plain.numbers_right + 15.0);
    assert!(ide.names().contains(&("Run line 20".into(), None)));
    ide.snapshot("run_icons");

    // Each part of the row answers for itself.
    let run = ide.icon(4, true).expect("a run icon").center();
    let got = ide.click(run);
    assert_eq!((got.run, got.number, got.bar), (Some(4), None, None));
    let p = ide.number(4);
    assert_eq!(ide.click(p).number, Some((4, Modifiers::NONE)));
    let p = ide.bar(4);
    let got = ide.click(p);
    assert_eq!((got.run, got.number, got.bar), (None, None, Some(4)));
    let p = ide.at_line(8.0, 4);
    let got = ide.click(p);
    assert_eq!((got.annotation, got.number), (Some(4), None));
    // The run column beside a line without an icon belongs to the numbers.
    let p = ide.at_line(run.x, 6);
    let got = ide.click(p);
    assert_eq!((got.run, got.number.map(|n| n.0)), (None, Some(6)));

    ide.app().runs.clear();
    ide.app().annotations.clear();
    ide.steps(2);
    assert_eq!(ide.app().state.geometry(), Some(plain));
}

#[test]
fn a_changed_line_has_both_a_number_and_a_bar_to_click() {
    let mut ide = Ide::code();
    ide.app().marks = vec![(5, GutterMark::Modified), (9, GutterMark::Deleted)];
    ide.app().breakpoints = vec![bp(5)];
    ide.steps(2);
    let dot = ide.icon(5, false).expect("a breakpoint").center();
    let got = ide.click(dot);
    assert_eq!((got.number, got.bar), (Some((5, Modifiers::NONE)), None), "the dot, not the git popup");
    let bar = ide.bar(5);
    // The bar is 5 pt wide; a few points on both sides hit it too.
    for dx in [-5.0, 0.0, 6.0] {
        let got = ide.click(bar + Vec2::new(dx, 0.0));
        assert_eq!((got.number, got.bar), (None, Some(5)), "{dx}");
    }
    // The mark of a deletion lies between two lines.
    for line in [8, 9] {
        let p = ide.bar(line);
        assert_eq!(ide.click(p).bar, Some(line));
    }
    // No bar, so its place sets a breakpoint.
    let p = ide.bar(2);
    let got = ide.click(p);
    assert_eq!((got.number.map(|n| n.0), got.bar), (Some(2), None));
    // Modifiers come along; a right click is its own answer.
    let p = ide.number(7);
    ide.click_with(p, PointerButton::Primary, Modifiers::ALT);
    assert_eq!(ide.app().got.number, Some((7, Modifiers::ALT)));
    ide.click_with(p, PointerButton::Secondary, Modifiers::NONE);
    let got = &ide.app().got;
    assert_eq!((got.secondary, got.number), (Some(7), None));
    ide.click_with(bar, PointerButton::Secondary, Modifiers::NONE);
    let got = &ide.app().got;
    assert_eq!((got.secondary, got.bar), (None, None));
    assert_eq!(ide.app().state.cursor(), Position::new(0, 0), "gutter clicks leave the caret alone");
}

#[test]
fn the_execution_line_and_the_hints() {
    let mut ide = Ide::code();
    ide.app().breakpoints = vec![bp(13)];
    ide.app().execution = Some(ExecutionLine { line: 14, top_frame: true });
    ide.app().hints = vec![
        (7, "total: 7   i: 3   u: &User".into()),
        (12, "i: 3   u: &User".into()),
        (13, "doubled: 6".into()),
        (14, "len: 3".into()),
        (15, "text: \"one\ntwo\" and a value that is so long that the edge of the view cuts it off ".repeat(200)),
        (17, "an empty line".into()),
    ];
    ide.steps(2);
    ide.snapshot("execution_line");
    ide.app().execution = Some(ExecutionLine { line: 7, top_frame: false });
    // The selection shows on the execution line.
    ide.app().state.set_selection(Position::new(7, 6), Position::new(7, 11));
    ide.snapshot("execution_line_caller");
    ide.app().theme = EditorTheme::darcula();
    ide.app().execution = Some(ExecutionLine { line: 14, top_frame: true });
    ide.app().breakpoints = every_look();
    ide.app().runs = vec![4];
    ide.snapshot("darcula");
}

#[test]
fn hints_are_paint_only() {
    let mut ide = Ide::code();
    let (geometry, center) = {
        let a = ide.app();
        (a.state.geometry(), a.state.char_center(&a.doc, Position::new(13, 23)).expect("drawn"))
    };
    ide.app().hints = vec![(13, "doubled: 6 ".repeat(100))];
    ide.steps(2);
    assert_eq!(ide.app().state.geometry(), geometry);
    assert_eq!(ide.app().state.hbar_rect(), None, "a long hint adds no scroll range");
    // A click on the hint puts the caret at the line end, as on free space.
    ide.click(center + Vec2::new(80.0, 0.0));
    assert_eq!(ide.app().state.cursor(), Position::new(13, 24));
    ide.app().state.request_focus();
    ide.steps(1);
    ide.h.input_mut().events.push(Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND });
    ide.h.input_mut().events.push(Event::Copy);
    ide.h.step();
    let copied = ide.h.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(t) => Some(t.clone()),
        _ => None,
    });
    assert_eq!(copied.as_deref(), Some(CODE));
}

#[test]
fn folds_hide_the_layer_of_their_lines() {
    let mut ide = Ide::code();
    {
        let a = ide.app();
        a.state.set_folds(vec![Fold { lines: 5..10, label: "5 lines".into() }]);
        a.breakpoints = vec![bp(4), bp(6), bp(13)];
        a.runs = vec![4, 7, 19];
        a.execution = Some(ExecutionLine { line: 14, top_frame: true });
        a.hints = vec![(6, "hidden".into()), (13, "doubled: 6".into())];
        a.marks = vec![(6, GutterMark::Modified), (13, GutterMark::Modified)];
    }
    ide.steps(2);
    let lines: Vec<usize> = ide.app().state.gutter_icons().iter().map(|i| i.0.line).collect();
    assert_eq!(lines, [4, 4, 13, 19]);
    let dot = ide.icon(13, false).expect("drawn").center();
    let (top, bottom) = ide.app().state.line_span(13).expect("drawn");
    assert!(top < dot.y && dot.y < bottom);
    assert_eq!(ide.click(dot).number, Some((13, Modifiers::NONE)));
    // The fold's row has no number and no bar.
    for p in [ide.number(6), ide.bar(6)] {
        let got = ide.click(p);
        assert_eq!((got.number, got.bar, got.run), (None, None, None));
    }
    assert_eq!(ide.app().state.folds().len(), 1);
    ide.snapshot("folds");
}

#[test]
fn soft_wrap_draws_the_layer_on_the_rows_of_the_line() {
    let mut ide = Ide::prose();
    {
        let a = ide.app();
        a.breakpoints = vec![bp(2), (4, look(false, None, BreakpointKind::Plain))];
        a.runs = vec![3];
        a.execution = Some(ExecutionLine { line: 2, top_frame: true });
        a.hints = vec![(2, "after the last row".into()), (3, "short: 1".into()), (4, "cut at the edge ".repeat(20))];
        a.marks = vec![(2, GutterMark::Modified)];
    }
    ide.steps(3);
    ide.snapshot("soft_wrap");
    let first = ide.number(2);
    let line_h = ide.app().state.geometry().expect("drawn").line_h;
    assert!((ide.icon(2, false).expect("drawn").center().y - first.y).abs() < 1.0, "the dot is on the first row");
    // A continuation row belongs to its line.
    let p = first + Vec2::new(0.0, line_h);
    assert_eq!(ide.click(p).number, Some((2, Modifiers::NONE)));
    let p = ide.bar(2) + Vec2::new(0.0, line_h);
    assert_eq!(ide.click(p).bar, Some(2));
    let p = ide.icon(3, true).expect("drawn").center();
    assert_eq!(ide.click(p).run, Some(3));
}

#[test]
fn the_context_menu_has_the_debug_items_only_when_debuggable() {
    let mut ide = Ide::code();
    let p = {
        let a = ide.app();
        // Left of the center, so the nearest caret place is before the char.
        a.state.char_center(&a.doc, Position::new(13, 9)).expect("drawn") - Vec2::new(3.0, 0.0)
    };
    ide.click_with(p, PointerButton::Secondary, Modifiers::NONE);
    assert!(ide.h.query_by_label_contains("Find Usages").is_some());
    assert!(ide.h.query_by_label_contains("Toggle Breakpoint").is_none());
    ide.h.press_key(Key::Escape);
    ide.steps(3);
    ide.app().debuggable = true;
    // Without a paused program only the breakpoint item works.
    ide.click_with(p, PointerButton::Secondary, Modifiers::NONE);
    assert!(!ide.h.get_by_label_contains("Toggle Breakpoint").is_disabled());
    assert!(ide.h.get_by_label_contains("Run to Cursor").is_disabled());
    assert!(ide.h.get_by_label_contains("Evaluate Expression").is_disabled());
    ide.h.press_key(Key::Escape);
    ide.steps(3);
    ide.app().paused = true;
    type Make = fn(Position) -> EditorAction;
    let items: [(&str, Make); 3] =
        [("Toggle Breakpoint", EditorAction::ToggleBreakpoint), ("Run to Cursor", EditorAction::RunToCursor), ("Evaluate Expression", EditorAction::EvaluateExpression)];
    for (label, action) in items {
        ide.click_with(p, PointerButton::Secondary, Modifiers::NONE);
        if label == "Toggle Breakpoint" {
            ide.snapshot("context_menu");
        }
        let b = ide.h.get_by_label_contains(label).raw_bounds().expect("laid out");
        let at = Pos2::new((b.x0 + b.x1) as f32 / 2.0, (b.y0 + b.y1) as f32 / 2.0);
        ide.click(at);
        assert_eq!(ide.app().got.action, Some(action(Position::new(13, 9))));
    }
}
