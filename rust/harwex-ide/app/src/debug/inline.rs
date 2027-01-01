//! The values of the locals behind the lines of the paused function.
//!
//! They are made once per stop, when the variables arrive, and a frame only hands them to the
//! editor. An edit or a resume removes them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ide_editor::{Document, Position};

use super::source::{self, Code, Pointer};
use super::values::{Children, Node, ValueKind};
use crate::state::AppState;

/// Chars of one value, and values of one line.
const VALUE: usize = 60;
const PER_LINE: usize = 5;

/// What the hints belong to. A change means that they have to be made again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    session: u64,
    stop: u64,
    frame: usize,
    /// `Stopped::revision`.
    revision: u64,
}

#[derive(Default)]
pub struct Inline {
    key: Option<Key>,
    path: PathBuf,
    /// The document version the hints belong to.
    version: u64,
    pub hints: Arc<Vec<(usize, String)>>,
    /// The function of the frame, for the hover.
    code: Option<Code>,
    /// How often the hints were made, for tests.
    pub made: u64,
}

impl Inline {
    pub fn of(&self, path: &Path) -> Arc<Vec<(usize, String)>> {
        if self.path == path {
            self.hints.clone()
        } else {
            Arc::default()
        }
    }

    /// The path under the pointer, if the paused function can know it.
    pub fn path_at(&self, path: &Path, pos: Position) -> Option<String> {
        let code = self.code.as_ref().filter(|_| self.path == path)?;
        source::path_at(code.line(pos.line)?, pos.column)
    }

    fn clear(&mut self) {
        (self.hints, self.code) = (Arc::default(), None);
    }
}

/// Per-frame work: a few compares, unless there is a new stop, a new value or an edit.
pub fn tick(s: &mut AppState) {
    let debug = &mut s.ws.debug;
    let inline = &mut debug.inline;
    let Some(x) = debug.session.as_mut().filter(|x| x.view().is_some()) else {
        if inline.key.take().is_some() {
            inline.clear();
        }
        return;
    };
    let Some(st) = x.stopped.as_mut() else { return };
    let key = Key { session: x.id, stop: x.stop, frame: st.frame, revision: st.revision };
    // The resume counts as a stop, and the old data stays for a moment.
    if x.phase != super::session::Phase::Paused {
        return;
    }
    let Some((path, line, name)) = st.frames.get(st.frame).and_then(|f| Some((f.path.clone()?, f.line?, f.name.clone()))) else {
        inline.clear();
        return;
    };
    let Some(doc) = s.ws.tabs.editors().find(|e| e.path == path).map(|e| &e.doc) else { return };
    let same_place = inline.path == path && inline.key.as_ref().is_some_and(|k| (k.session, k.stop, k.frame) == (key.session, key.stop, key.frame));
    if same_place && inline.version != doc.version() {
        // The values belong to the text before the edit. They come back at the next stop.
        if !inline.hints.is_empty() || inline.code.is_some() {
            inline.clear();
        }
        return;
    }
    if same_place && inline.key.as_ref() == Some(&key) {
        return;
    }
    (inline.key, inline.path, inline.version) = (Some(key), path.clone(), doc.version());
    inline.made += 1;
    let line = x.built.to_now(&path, line);
    inline.code = source::function_name(&name).and_then(|n| function(Some(n), line, doc));
    let Some(code) = &inline.code else {
        inline.hints = Arc::default();
        return;
    };
    let pointers = source::pointers(code, line);
    if let Children::Loaded { nodes, .. } = &mut st.variables {
        for n in nodes.iter_mut().chain(&mut st.watches).chain(&mut st.evaluated) {
            name_reference(n, &pointers);
        }
    }
    let Children::Loaded { nodes, .. } = &st.variables else { return };
    let built = &x.built;
    inline.hints = Arc::new(hints(code, line, nodes, &|declared| built.to_now(&path, declared)));
}

pub fn function(name: Option<&str>, line: usize, doc: &Document) -> Option<Code> {
    let count = doc.line_count();
    source::function(name, line, count, |r| doc.slice(doc.line_start(r.start)..doc.line_end(r.end.clamp(1, count) - 1)))
}

/// `&T` instead of LLDB's `*T`, when the source declares the variable as a reference.
fn name_reference(n: &mut Node, pointers: &BTreeMap<String, Pointer>) {
    if let Some(p) = pointers.get(declared(&n.name).0).filter(|_| n.type_name.starts_with('*')) {
        n.type_name = p.type_name(&n.type_name);
    }
}

/// LLDB calls shadowed variables `a @ main.rs:12`. The name and the 0-based line.
fn declared(name: &str) -> (&str, Option<usize>) {
    match name.split_once(" @ ") {
        Some((name, place)) => (name, place.rsplit(':').next().and_then(|l| l.parse::<usize>().ok()).and_then(|l| l.checked_sub(1))),
        None => (name, None),
    }
}

fn hints(code: &Code, last: usize, nodes: &[Node], to_now: &dyn Fn(usize) -> usize) -> Vec<(usize, String)> {
    let mut known: BTreeMap<&str, Vec<(Option<usize>, &Node)>> = BTreeMap::new();
    for n in nodes.iter().filter(|n| n.kind != ValueKind::Failed && !n.value.is_empty()) {
        let (name, line) = declared(&n.name);
        known.entry(name).or_default().push((line.map(to_now), n));
    }
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut in_line = 0;
    let mut self_shown = false;
    for (line, name) in source::uses(code, last, &|w| known.contains_key(w)) {
        // `self` is in most lines of a method.
        if name == "self" && std::mem::replace(&mut self_shown, true) {
            continue;
        }
        // The last declaration above this line is the one the line means.
        let node = known[name].iter().rfind(|(declared, _)| declared.is_none_or(|d| d <= line));
        let Some((_, node)) = node else { continue };
        let text = format!("{name} = {}", short(&node.value));
        match out.last_mut().filter(|(l, _)| *l == line) {
            Some((_, all)) if in_line < PER_LINE => {
                all.push_str("   ");
                all.push_str(&text);
                in_line += 1;
            }
            Some(_) => {}
            None => {
                out.push((line, text));
                in_line = 1;
            }
        }
    }
    out
}

fn short(value: &str) -> String {
    let line = value.replace('\n', "⏎");
    match line.char_indices().nth(VALUE) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, value: &str) -> Node {
        Node { name: name.into(), value: value.into(), ..Default::default() }
    }

    #[test]
    fn a_shadowed_name_has_the_value_of_its_line() {
        let code = Code::new(10, "fn f(a: u32) {\n  let a = a + 1;\n  let b = a;\n  let a = a * 2;\n  g(a, b);");
        let nodes = [node("a @ main.rs:11", "1"), node("a @ main.rs:12", "2"), node("a @ main.rs:14", "4"), node("b", "2")];
        let found = hints(&code, 14, &nodes, &|l| l);
        let want = [(10, "a = 1"), (11, "a = 2"), (12, "b = 2   a = 2"), (13, "a = 4"), (14, "a = 4   b = 2")];
        assert_eq!(found, want.map(|(l, t)| (l, t.to_string())));
    }

    #[test]
    fn values_stay_short_and_failed_ones_are_left_out() {
        let code = Code::new(0, "fn f(&self, text: &str, lost: E) {\n  self.a + self.b");
        let nodes = [node("self", "{a: 1}"), node("text", &"ж".repeat(70)), Node { kind: ValueKind::Failed, ..node("lost", "<unknown variant>") }];
        let found = hints(&code, 1, &nodes, &|l| l);
        assert_eq!(found, [(0, format!("self = {{a: 1}}   text = {}…", "ж".repeat(VALUE)))]);
    }
}
