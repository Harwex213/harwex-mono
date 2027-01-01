//! The text that the running program was built from. The debugger knows only its lines, and the
//! editor shows the lines of now. A line of one is found in the other by comparing the texts.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ide_editor::Rope;
use similar::{capture_diff_slices_deadline, Algorithm, DiffOp};

use crate::state::AppState;
use crate::tabs::Tabs;

/// Past it the comparison takes big steps. It runs once per edit, on the UI thread.
const DIFF_LIMIT: Duration = Duration::from_millis(30);

/// Lines of the built text and where they are now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LineMap {
    /// Equal or retyped lines: (the first built line, the first line of now, their number).
    runs: Vec<(usize, usize, usize)>,
    edited: bool,
}

impl LineMap {
    fn new(built: &Rope, now: &Rope) -> LineMap {
        if built == now {
            return LineMap { runs: vec![(0, 0, built.len_lines())], edited: false };
        }
        // Most of the text is equal. Only the part between the first and the last change is compared.
        let (a, b) = (built.len_lines(), now.len_lines());
        let top = built.lines().zip(now.lines()).take_while(|(x, y)| x == y).count();
        let most = a.min(b) - top;
        let bottom = (0..most).take_while(|i| built.line(a - 1 - i) == now.line(b - 1 - i)).count();
        let lines = |rope: &Rope, range: Range<usize>| range.map(|i| rope.line(i).to_string()).collect::<Vec<_>>();
        let (old, new) = (lines(built, top..a - bottom), lines(now, top..b - bottom));
        let mut runs = vec![(0, 0, top)];
        for op in capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(Instant::now() + DIFF_LIMIT)) {
            match op {
                DiffOp::Equal { old_index, new_index, len } => runs.push((top + old_index, top + new_index, len)),
                // As many lines as before: each one was retyped.
                DiffOp::Replace { old_index, old_len, new_index, new_len } if old_len == new_len => runs.push((top + old_index, top + new_index, old_len)),
                _ => {}
            }
        }
        runs.push((a - bottom, b - bottom, bottom));
        LineMap { runs, edited: true }
    }

    fn to_built(&self, line: usize) -> Option<usize> {
        self.runs.iter().find(|(_, now, n)| (*now..now + n).contains(&line)).map(|(built, now, _)| built + line - now)
    }

    /// The line of now, or the place where the built line was.
    fn to_now(&self, line: usize) -> usize {
        let before = self.runs.iter().rfind(|(built, _, n)| *built <= line && *n > 0);
        before.map_or(0, |(built, now, n)| if line < built + n { now + line - built } else { now + n })
    }
}

struct File {
    text: Rope,
    map: LineMap,
    /// The document version of `map`. `None` while no tab shows the file.
    version: Option<u64>,
    /// The file changed on disk between the build and its first look, so `text` is not what
    /// was built.
    unknown: bool,
}

/// The texts of one build.
#[derive(Default)]
pub struct Built {
    files: BTreeMap<PathBuf, File>,
    since: Option<SystemTime>,
}

impl Built {
    /// The build starts: the files are saved, and the open ones are kept as they are now.
    pub fn start(&mut self, tabs: &Tabs) {
        *self = Built { files: BTreeMap::new(), since: Some(SystemTime::now()) };
        self.follow(tabs);
    }

    /// Compares the open files whose text has changed. Returns files seen for the first time.
    fn follow(&mut self, tabs: &Tabs) -> Vec<PathBuf> {
        if self.since.is_none() {
            return Vec::new();
        }
        for (path, file) in &mut self.files {
            if !tabs.editors().any(|e| e.path == *path) {
                file.version = None;
            }
        }
        let mut new = Vec::new();
        for e in tabs.editors().filter(|e| !e.read_only && e.path.extension().is_some_and(|x| x == "rs")) {
            let version = e.doc.version();
            match self.files.get_mut(&e.path) {
                Some(file) if file.version == Some(version) => {}
                Some(file) => {
                    file.map = LineMap::new(&file.text, e.doc.rope());
                    file.version = Some(version);
                }
                None => {
                    let text = e.doc.rope().clone();
                    self.files.insert(e.path.clone(), File { map: LineMap::new(&text, &text), text, version: Some(version), unknown: false });
                    new.push(e.path.clone());
                }
            }
        }
        new
    }

    /// The built text of a file that was open since.
    pub fn text(&self, path: &Path) -> Option<&Rope> {
        self.files.get(path).filter(|f| !f.unknown).map(|f| &f.text)
    }

    /// The built line of an editor's line. `None` when the program has no such line.
    pub fn to_built(&self, path: &Path, line: usize) -> Option<usize> {
        self.files.get(path).map_or(Some(line), |f| f.map.to_built(line))
    }

    /// Where a line of the program is in the editor.
    pub fn to_now(&self, path: &Path, line: usize) -> usize {
        self.files.get(path).map_or(line, |f| f.map.to_now(line))
    }

    /// The text differs from the one that runs.
    pub fn is_edited(&self, path: &Path) -> bool {
        self.files.get(path).is_some_and(|f| f.unknown || f.map.edited)
    }

    pub fn edited(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().filter(|(_, f)| f.unknown || f.map.edited).map(|(p, _)| p.as_path())
    }
}

/// Per-frame work: a few compares while nothing changes.
pub fn follow(s: &mut AppState) {
    let Some(x) = s.ws.debug.session.as_mut().filter(|x| x.is_active()) else { return };
    let (id, since) = (x.id, x.built.since);
    for path in x.built.follow(&s.ws.tabs) {
        // Opened during the session: is it still the text of the build?
        s.jobs.spawn_quiet(
            move || (std::fs::metadata(&path).and_then(|m| m.modified()).ok(), path),
            move |s, (modified, path)| {
                let x = s.ws.debug.session.as_mut().filter(|x| x.id == id);
                if let Some(file) = x.and_then(|x| x.built.files.get_mut(&path)) {
                    file.unknown = modified.zip(since).is_some_and(|(m, s)| m > s);
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(built: &str, now: &str) -> LineMap {
        LineMap::new(&Rope::from_str(built), &Rope::from_str(now))
    }

    #[test]
    fn lines_follow_the_edits() {
        let m = map("a\nb\nc\nd\ne\n", "new\na\nb\nX\nY\nc\ne\n");
        assert!(m.edited);
        // now: 0 new, 1 a, 2 b, 3 X, 4 Y, 5 c, 6 e
        assert_eq!((0..7).map(|l| m.to_built(l)).collect::<Vec<_>>(), [None, Some(0), Some(1), None, None, Some(2), Some(4)]);
        assert_eq!((0..5).map(|l| m.to_now(l)).collect::<Vec<_>>(), [1, 2, 5, 6, 6], "`d` is gone: its place");
    }

    #[test]
    fn a_retyped_line_stays_the_same_line() {
        let m = map("a\nb\nc\n", "a\nB!\nc\n");
        assert_eq!((m.to_built(1), m.to_now(1), m.edited), (Some(1), 1, true));
    }

    #[test]
    fn the_same_text_is_not_edited() {
        let m = map("a\nb", "a\nb");
        assert!(!m.edited);
        assert_eq!((m.to_built(1), m.to_now(1)), (Some(1), 1));
        assert_eq!(map("", "x\ny").to_built(1), None);
    }
}
