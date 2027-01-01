//! Marks that stay with the text of their line through edits (breakpoints).
//!
//! `Document::changes_since` is not enough for them: it holds char offsets of texts that are
//! gone, and it reports a step with several carets as one change that spans them all, so every
//! line in between would look replaced. The document therefore keeps a second journal, in lines
//! and with every raw edit of a step. Only edits that add or remove a line break get an entry,
//! so plain typing pays one check of the typed text.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use ropey::Rope;

use crate::document::Document;

/// Old entries go when the journal holds more than this. Ten thousand carets add ten thousand
/// entries per Enter; the newest step always stays whole.
const JOURNAL_LEN: usize = 64 * 1024;

/// What one raw edit did to the lines. Lines are numbered in the text right before the edit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LineChange {
    /// The first and the last line the removed range touches.
    first: usize,
    last: usize,
    /// Line breaks in the inserted text.
    inserted: usize,
    /// The text of line `first` left that line: an insert before it pushed it down, or the
    /// removed range covers it.
    first_moved: bool,
    /// The lines whose text was removed, and the new lines that came in their place.
    old: Range<usize>,
    new: Range<usize>,
    /// Lines of `old` that `new` has too, as (old line, new line, count), ascending in both.
    same: Vec<(usize, usize, usize)>,
}

impl LineChange {
    /// The line after the edit, or `None` when the line was deleted.
    fn map(&self, line: usize) -> Option<usize> {
        if line < self.first || (line == self.first && !self.first_moved) {
            return Some(line);
        }
        if !self.old.contains(&line) {
            // The text below the edit, or what is left of the last touched line.
            return Some(line - (self.last - self.first) + self.inserted);
        }
        let next = self.same.partition_point(|s| s.0 <= line);
        let (mut old_from, mut new_from) = (self.old.start, self.new.start);
        if let Some(&(o, n, count)) = next.checked_sub(1).and_then(|i| self.same.get(i)) {
            if line < o + count {
                return Some(n + line - o);
            }
            (old_from, new_from) = (o + count, n + count);
        }
        // A rewritten line: line by line between the equal lines around it. Lines without a
        // counterpart there are gone.
        let new_to = self.same.get(next).map_or(self.new.end, |s| s.1);
        let to = new_from + (line - old_from);
        (to < new_to).then_some(to)
    }
}

/// The part of a `LineChange` that needs the text before the edit.
pub(crate) struct Before {
    first: usize,
    last: usize,
    first_moved: bool,
    /// The last touched line keeps some of its text (or had none to lose).
    last_stays: bool,
    /// Hashes of the lines whose text goes, only for a multi-line replace.
    hashes: Vec<u64>,
}

/// Whether the range spans a line break.
pub(crate) fn has_break(rope: &Rope, range: &Range<usize>) -> bool {
    match range.len() {
        0 => false,
        1 => is_break(rope.char(range.start)),
        _ => rope.char_to_line(range.start) != rope.char_to_line(range.end),
    }
}

/// The line breaks ropey counts.
fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Whether the line of char `from` has a char that is not white space at `from` or behind it.
fn has_text_after(rope: &Rope, from: usize) -> bool {
    rope.chars_at(from).take_while(|c| !is_break(*c)).any(|c| !c.is_whitespace())
}

fn line_hash(rope: &Rope, line: usize) -> u64 {
    let mut h = DefaultHasher::new();
    // Trimmed, so a reindented line still counts as the same line.
    let text = String::from(rope.line(line));
    text.trim().hash(&mut h);
    h.finish()
}

/// Equal lines of two line lists, in order: the common ends, then lines that occur once in both
/// (patience diff), each grown over its equal neighbours. About linear, so a
/// reload of a big file stays cheap.
fn same_lines(old: &[u64], new: &[u64]) -> Vec<(usize, usize, usize)> {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (old_end, new_end) = (old.len() - tail, new.len() - tail);

    // (count in old, count in new, place in new)
    let mut seen: HashMap<u64, (u32, u32, usize)> = HashMap::new();
    for h in &old[head..old_end] {
        seen.entry(*h).or_default().0 += 1;
    }
    for (j, h) in new[head..new_end].iter().enumerate() {
        if let Some(e) = seen.get_mut(h) {
            e.1 += 1;
            e.2 = head + j;
        }
    }
    let unique: Vec<(usize, usize)> = (head..old_end).filter_map(|i| seen.get(&old[i]).filter(|e| e.0 == 1 && e.1 == 1).map(|e| (i, e.2))).collect();

    // The longest run of pairs that ascends in `new` too. `ends[k]` is the pair that ends the
    // best run of length k + 1.
    let mut ends: Vec<usize> = Vec::new();
    let mut previous = vec![usize::MAX; unique.len()];
    for (i, &(_, n)) in unique.iter().enumerate() {
        let k = ends.partition_point(|&e| unique[e].1 < n);
        if k > 0 {
            previous[i] = ends[k - 1];
        }
        if k == ends.len() {
            ends.push(i);
        } else {
            ends[k] = i;
        }
    }
    let mut chain = Vec::with_capacity(ends.len());
    let mut at = ends.last().copied();
    while let Some(i) = at {
        chain.push(unique[i]);
        at = Some(previous[i]).filter(|&p| p != usize::MAX);
    }

    let mut out: Vec<(usize, usize, usize)> = Vec::new();
    if head > 0 {
        out.push((0, 0, head));
    }
    let (mut old_from, mut new_from) = (head, head);
    for &(o, n) in chain.iter().rev() {
        if o < old_from || n < new_from {
            continue; // The run before it already grew over this pair.
        }
        let (mut a, mut b) = (o, n);
        while a > old_from && b > new_from && old[a - 1] == new[b - 1] {
            (a, b) = (a - 1, b - 1);
        }
        let mut count = o - a + 1;
        while a + count < old_end && b + count < new_end && old[a + count] == new[b + count] {
            count += 1;
        }
        out.push((a, b, count));
        (old_from, new_from) = (a + count, b + count);
    }
    if tail > 0 {
        out.push((old_end, new_end, tail));
    }
    out
}

/// The line changes of a document, each with the version that contains it.
#[derive(Default)]
pub(crate) struct LineJournal {
    changes: VecDeque<(u64, LineChange)>,
    /// The version of the newest entry that was dropped: older versions cannot catch up.
    lost: u64,
}

impl LineJournal {
    /// Call before `range` of `rope` is replaced by `text`, then `after` with the result.
    /// `None` when no line moves, which is every plain keystroke.
    /// `removes` is `has_break` of the range.
    pub fn before(rope: &Rope, range: &Range<usize>, removes: bool, text: &str) -> Option<Before> {
        let inserts = text.contains(is_break);
        if !removes && !inserts {
            return None;
        }
        let first = rope.char_to_line(range.start);
        let last = rope.char_to_line(range.end);
        let first_start = rope.line_to_char(first);
        let at_text_start = rope.chars_at(first_start).take(range.start - first_start).all(char::is_whitespace);
        if first == last {
            // Text pasted over a part of one line, or an insert. The line follows its text only
            // when all of it is behind the edit.
            let first_moved = at_text_start && has_text_after(rope, range.end);
            return Some(Before { first, last, first_moved, last_stays: true, hashes: Vec::new() });
        }
        let last_start = rope.line_to_char(last);
        let last_stays = has_text_after(rope, range.end) || rope.chars_at(last_start).take(range.end - last_start).all(char::is_whitespace);
        let mut hashes = Vec::new();
        if inserts {
            let old = first + usize::from(!at_text_start)..last + usize::from(!last_stays);
            hashes.extend(old.map(|l| line_hash(rope, l)));
        }
        Some(Before { first, last, first_moved: at_text_start, last_stays, hashes })
    }

    /// Records the edit. `rope` holds the new text, `start` and `text` are the edit's, `version`
    /// is the one the document reports once the edit is done.
    pub fn after(&mut self, b: Before, rope: &Rope, start: usize, text: &str, version: u64) {
        let inserted = rope.char_to_line(start + text.chars().count()) - b.first;
        let empty = 0..0;
        let (old, new) = if b.first == b.last {
            (empty.clone(), empty)
        } else {
            let from = b.first + usize::from(!b.first_moved);
            let to = b.first + inserted + usize::from(!b.last_stays);
            // Without new text the lines were deleted, even if an empty line is left there.
            (from..b.last + usize::from(!b.last_stays), from..if text.is_empty() { from } else { to.max(from) })
        };
        let mut same = Vec::new();
        if !b.hashes.is_empty() && !new.is_empty() {
            let hashes: Vec<u64> = new.clone().map(|l| line_hash(rope, l)).collect();
            same = same_lines(&b.hashes, &hashes);
            for s in &mut same {
                s.0 += old.start;
                s.1 += new.start;
            }
        }
        let change = LineChange { first: b.first, last: b.last, inserted, first_moved: b.first_moved, old, new, same };
        self.changes.push_back((version, change));
        while self.changes.len() > JOURNAL_LEN && self.changes.front().is_some_and(|c| c.0 < version) {
            self.lost = self.changes.pop_front().map_or(self.lost, |c| c.0);
        }
    }
}

impl Document {
    /// Moves marks that belong to lines (breakpoints) from the text of `version` to the current
    /// text. The caller keeps its marks and the `version()` they are valid for, nothing else.
    /// `line` gives the 0-based line of a mark.
    ///
    /// - A mark stays with its line's text: Enter before the first char that is not white space
    ///   pushes it down, Enter anywhere behind it does not. A line joined to the one above takes
    ///   its mark along.
    /// - A deleted line drops its mark, and undo does not bring the mark back. A line that is
    ///   only emptied or retyped keeps it.
    /// - A replace of many lines (a reload after a formatter or a checkout) finds the equal lines
    ///   again.
    /// - The marks end up sorted, one per line. When two lines join, the upper line's mark stays.
    ///
    /// Returns true when a mark moved or went. `None` when the edits no longer reach back to
    /// `version`: the marks keep their lines, and only those past the end go.
    pub fn shift_lines<T>(&self, version: u64, marks: &mut Vec<T>, line: impl Fn(&mut T) -> &mut usize) -> Option<bool> {
        if version == self.version() || marks.is_empty() {
            return Some(false);
        }
        let journal = self.line_journal();
        if version > self.version() || version < journal.lost {
            marks.retain_mut(|m| *line(m) < self.line_count());
            return None;
        }
        let from = journal.changes.partition_point(|c| c.0 <= version);
        if from == journal.changes.len() {
            return Some(false);
        }
        let mut moved = false;
        // (the line before the edits, the line after them, the mark)
        let mut work: Vec<(usize, Option<usize>, T)> = marks
            .drain(..)
            .map(|mut m| {
                let l = *line(&mut m);
                (l, Some(l), m)
            })
            .collect();
        for (_, c) in journal.changes.range(from..) {
            for w in &mut work {
                w.1 = w.1.and_then(|l| c.map(l));
            }
        }
        work.sort_by_key(|w| w.0);
        for (old, new, mut m) in work {
            let above = marks.last_mut().map(|m| *line(m));
            let Some(to) = new.filter(|l| *l < self.line_count() && above != Some(*l)) else {
                moved = true;
                continue;
            };
            moved |= to != old;
            *line(&mut m) = to;
            marks.push(m);
        }
        Some(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carets;
    use crate::{editing, Carets, EditKind, Language, Position, Selection};

    const TEXT: &str = "fn a() {\n    one();\n    two();\n\n    three();\n}\n";

    struct Marked {
        doc: Document,
        version: u64,
        lines: Vec<usize>,
    }

    impl Marked {
        fn new(text: &str, lines: &[usize]) -> Marked {
            let doc = Document::from_text(text, Language::Rust);
            Marked { version: doc.version(), doc, lines: lines.to_vec() }
        }

        /// The marks after the edits since the last call.
        fn sync(&mut self) -> &[usize] {
            assert!(self.doc.shift_lines(self.version, &mut self.lines, |l| l).is_some());
            self.version = self.doc.version();
            &self.lines
        }

        fn at(&self, line: usize, column: usize) -> usize {
            self.doc.position_to_char(Position::new(line, column))
        }

        fn enter(&mut self, line: usize, column: usize) -> &[usize] {
            let mut sel = Selection::caret(self.at(line, column));
            editing::newline(&mut self.doc, &mut sel);
            self.sync()
        }

        fn edit(&mut self, from: (usize, usize), to: (usize, usize), text: &str) -> &[usize] {
            let r = self.at(from.0, from.1)..self.at(to.0, to.1);
            let s = Selection::caret(r.start);
            self.doc.edit(r, text, s, s, EditKind::Other);
            self.sync()
        }
    }

    #[test]
    fn enter_pushes_the_mark_only_before_the_text() {
        assert_eq!(Marked::new(TEXT, &[1]).enter(1, 0), [2], "at the line start");
        assert_eq!(Marked::new(TEXT, &[1]).enter(1, 4), [2], "behind the indent");
        assert_eq!(Marked::new(TEXT, &[1]).enter(1, 7), [1], "inside the text");
        assert_eq!(Marked::new(TEXT, &[1]).enter(1, 10), [1], "at the line end");
        assert_eq!(Marked::new(TEXT, &[1]).enter(0, 8), [2], "in the line above");
        assert_eq!(Marked::new(TEXT, &[1]).enter(2, 4), [1], "in the line below");
        assert_eq!(Marked::new(TEXT, &[3]).enter(3, 0), [3], "on an empty line");
    }

    #[test]
    fn undo_and_redo_of_enter_move_the_mark_back_and_forth() {
        let mut m = Marked::new(TEXT, &[1, 4]);
        assert_eq!(m.enter(1, 4), [2, 5]);
        m.doc.undo();
        assert_eq!(m.sync(), [1, 4]);
        m.doc.redo();
        assert_eq!(m.sync(), [2, 5]);
        // Both in one sync, as when the tab was not drawn in between.
        m.doc.undo();
        m.doc.redo();
        m.doc.undo();
        assert_eq!(m.sync(), [1, 4]);
    }

    #[test]
    fn a_deleted_line_drops_its_mark() {
        let mut m = Marked::new(TEXT, &[1, 2, 4]);
        let mut sel = Selection::caret(m.at(2, 6));
        editing::delete_line(&mut m.doc, &mut sel);
        assert_eq!(m.sync(), [1, 3]);
        m.doc.undo();
        assert_eq!(m.sync(), [1, 4], "undo brings the text back, not the mark");
        // From the end of the line above to the end of the line.
        assert_eq!(Marked::new(TEXT, &[1, 2, 4]).edit((1, 10), (2, 10), ""), [1, 3]);
        // Several lines, from the middle of one to the middle of another.
        assert_eq!(Marked::new(TEXT, &[1, 2, 4, 5]).edit((1, 7), (4, 6), ""), [1, 2], "lines 1 and 4 joined: one mark");
        // The last line has no break of its own.
        let mut m = Marked::new("a\nb", &[0, 1]);
        let mut sel = Selection::caret(3);
        editing::delete_line(&mut m.doc, &mut sel);
        assert_eq!(m.sync(), [0]);
    }

    #[test]
    fn an_emptied_or_retyped_line_keeps_its_mark() {
        let mut m = Marked::new(TEXT, &[2]);
        assert_eq!(m.edit((2, 0), (2, 10), ""), [2]);
        assert_eq!(m.edit((2, 0), (2, 0), "other();"), [2]);
        // Two whole lines replaced by one: the first keeps a line, the second has none.
        assert_eq!(Marked::new(TEXT, &[1, 2, 4]).edit((1, 0), (3, 0), "    both();\n"), [1, 3]);
    }

    #[test]
    fn a_joined_line_takes_its_mark_along() {
        assert_eq!(Marked::new(TEXT, &[2]).edit((1, 10), (2, 4), ""), [1]);
        assert_eq!(Marked::new(TEXT, &[1, 2]).edit((1, 10), (2, 4), ""), [1], "one mark per line");
    }

    #[test]
    fn a_paste_above_or_at_the_line_start_pushes_the_mark() {
        assert_eq!(Marked::new(TEXT, &[1]).edit((1, 0), (1, 0), "    x();\n    y();\n"), [3]);
        assert_eq!(Marked::new(TEXT, &[1]).edit((1, 10), (1, 10), "\n    x();"), [1]);
    }

    /// Several carets are one change in `changes_since` that spans them all; the lines between
    /// them must not count as replaced.
    #[test]
    fn multi_caret_edits_move_every_mark_on_its_own() {
        let mut m = Marked::new(TEXT, &[1, 2, 4]);
        let mut c = Carets::from_vec(vec![Selection::caret(m.at(1, 4)), Selection::caret(m.at(2, 10)), Selection::caret(m.at(4, 4))], 0);
        carets::edit_each(&mut m.doc, &mut c, |doc, sel, _| editing::newline(doc, sel));
        assert_eq!(m.doc.changes_since(m.version).map(|c| c.len()), Some(1));
        assert_eq!(m.sync(), [2, 3, 7]);
        assert_eq!([2, 3, 7].map(|l| m.doc.line(l).trim().to_string()), ["one();", "two();", "three();"]);
        m.doc.undo_carets();
        assert_eq!(m.sync(), [1, 2, 4]);

        // Typing at many carets moves nothing.
        let mut c = Carets::from_vec((0..6).map(|l| Selection::caret(m.at(l, 0))).collect(), 0);
        carets::edit_each(&mut m.doc, &mut c, |doc, sel, _| editing::type_char(doc, sel, "x"));
        assert_eq!(m.sync(), [1, 2, 4]);

        // Delete Line at two carets.
        let mut c = Carets::from_vec(vec![Selection::caret(m.at(1, 4)), Selection::caret(m.at(3, 0))], 0);
        carets::edit_each(&mut m.doc, &mut c, |doc, sel, _| editing::delete_line(doc, sel));
        assert_eq!(m.sync(), [1, 2]);
    }

    /// More than 16 edits in one undo step go through a batch as well, also on undo.
    #[test]
    fn a_big_step_and_its_undo_keep_the_marks() {
        let text: String = (0..40).map(|i| format!("line{i}();\n")).collect();
        let all: Vec<usize> = (0..40).collect();
        let mut m = Marked::new(&text, &all);
        let s = Selection::caret(0);
        let edits = (0..40).rev().map(|l| (m.doc.line_start(l)..m.doc.line_start(l), "// note\n".to_string())).collect();
        m.doc.transact(edits, s, s, EditKind::Other);
        assert_eq!(m.sync(), (0..40).map(|l| l * 2 + 1).collect::<Vec<_>>());
        m.doc.undo();
        assert_eq!(m.sync(), all);
    }

    #[test]
    fn a_reload_finds_the_equal_lines_again() {
        let old = "use x;\nfn a() {\none();\ntwo();\nold();\n}\nfn b() {\nthree();\n}\nend\n";
        let mut m = Marked::new(old, &[2, 3, 4, 7, 8]);
        // A formatter indented the bodies, a checkout added a line on top and changed the end,
        // `old()` went away.
        m.doc.set_text("use x;\nuse y;\nfn a() {\n    one();\n    two();\n}\nfn b() {\n    three();\n}\nthe end\n");
        assert_eq!(m.sync(), [3, 4, 7, 8]);
        assert_eq!(m.doc.line(7).trim(), "three();");
    }

    #[test]
    fn equal_lines_pair_up_in_order() {
        assert_eq!(same_lines(&[1, 2, 3], &[1, 2, 3]), [(0, 0, 3)]);
        assert_eq!(same_lines(&[1, 9, 2, 9, 3], &[1, 9, 7, 2, 9, 3]), [(0, 0, 2), (2, 3, 3)]);
        // 5 moved up: only one side of the swap can stay in order.
        assert_eq!(same_lines(&[0, 3, 4, 5, 8], &[7, 5, 3, 4, 6]), [(1, 2, 2)]);
        assert_eq!(same_lines(&[1, 1], &[1]), [(0, 0, 1)]);
        assert_eq!(same_lines(&[], &[1]), []);
    }

    /// Random whole-line inserts, deletes, joins and undos: a mark is always on the line that
    /// holds its unique text, and it goes only with that line.
    #[test]
    fn random_edits_keep_marks_on_their_text() {
        let mut seed = 7u64;
        let mut rnd = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..200 {
            let text: String = (0..30).map(|i| format!("{}id{i}_\n", " ".repeat(i % 5))).collect();
            let mut doc = Document::from_text(&text, Language::Plain);
            let mut marks: Vec<(usize, String)> = (0..30).step_by(3).map(|i| (i, format!("id{i}_"))).collect();
            let mut version = doc.version();
            for step in 0..12 {
                let n = 1 + rnd(4);
                let mut at: Vec<usize> = (0..n).map(|_| rnd(doc.line_count() - 1)).collect();
                at.sort_unstable();
                at.dedup();
                let edits: Vec<(Range<usize>, String)> = at
                    .iter()
                    .rev()
                    .map(|&l| match rnd(4) {
                        0 => (doc.line_start(l)..doc.line_start(l + 1), String::new()),
                        1 => (doc.line_start(l)..doc.line_start(l), "new\n".to_string()),
                        2 => (doc.line_end(l)..doc.line_end(l), "\n  new".to_string()),
                        _ => (doc.line_start(l)..doc.line_start(l), "\n".to_string()),
                    })
                    .collect();
                let s = Selection::caret(0);
                doc.transact(edits, s, s, EditKind::Other);
                if rnd(3) == 0 {
                    assert!(doc.shift_lines(version, &mut marks, |m| &mut m.0).is_some());
                    version = doc.version();
                }
                if rnd(5) == 0 {
                    doc.undo();
                }
                let mut now = marks.clone();
                assert!(doc.shift_lines(version, &mut now, |m| &mut m.0).is_some());
                for (l, id) in &now {
                    assert_eq!(doc.line(*l).trim(), id, "round {round}, step {step}");
                }
            }
            let text = doc.text();
            doc.shift_lines(version, &mut marks, |m| &mut m.0);
            assert!(marks.len() <= text.matches("id").count());
        }
    }

    #[test]
    fn a_version_the_journal_lost_reports_none() {
        let mut m = Marked::new("a\nb\nc\n", &[0, 2]);
        let first = m.version;
        assert_eq!(m.doc.shift_lines(first + 1, &mut vec![1usize, 9], |l| l), None, "a version of the future");
        // Typing never fills the journal.
        for _ in 0..5000 {
            m.edit((0, 0), (0, 0), "x");
        }
        assert!(m.doc.changes_since(first).is_none());
        assert_eq!(m.doc.shift_lines(first, &mut vec![0usize, 2], |l| l), Some(false));
        for _ in 0..=JOURNAL_LEN / 2 {
            m.doc.replace(Position::new(1, 0), Position::new(1, 0), "\n");
            m.doc.replace(Position::new(1, 0), Position::new(2, 0), "");
        }
        let mut marks = vec![0usize, 2, 9];
        assert_eq!(m.doc.shift_lines(first, &mut marks, |l| l), None);
        assert_eq!(marks, [0, 2], "only marks past the end go");
    }
}
