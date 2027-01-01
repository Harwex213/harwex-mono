//! Variables as the window shows them. LLDB writes values for C: a `u8` as a character, a
//! struct as an address, a string as a list of bytes. This turns them into what a Rust
//! programmer expects. Everything here that takes an adapter blocks and runs on a worker.

use std::cell::Cell;
use std::collections::HashSet;

use ide_dap::{rust_type_name, Variable};

/// Variables of one request. A big `Vec` loads in pages.
pub const PAGE: usize = 100;
/// Extra requests one load may make to build the texts of structs. Past it the plain text of
/// LLDB is good enough; a step must stay fast.
const SUMMARY_REQUESTS: usize = 120;
const MAX_FIELDS: usize = 6;
const MAX_ITEMS: usize = 8;
const MAX_DEPTH: usize = 2;
/// `&&&T` and longer chains show as a pointer.
const MAX_POINTERS: usize = 3;

/// Where child variables come from: the adapter, or a table in tests.
pub trait Source {
    fn children(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>, String>;
}

impl Source for ide_dap::Session {
    fn children(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>, String> {
        self.variables(reference, start, count).map_err(|e| e.to_string())
    }
}

/// A variable, a field or an item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub value: String,
    /// The Rust name of the type.
    pub type_name: String,
    /// The names from the root to here. It stays the same over the stops, so an expanded node
    /// stays expanded.
    pub key: String,
    /// What to ask for the children; 0 for a leaf. Valid until the program runs.
    pub reference: i64,
    /// The reference this node came from, which Set Value needs with the name.
    pub container: i64,
    /// LLDB's name of a type that Set Value can write. Only a value of its own has it, not one
    /// behind a pointer: Set Value would change the pointer.
    pub scalar: Option<String>,
    pub kind: ValueKind,
    pub children: Children,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueKind {
    #[default]
    Plain,
    Text,
    Number,
    /// LLDB could not read it.
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Children {
    #[default]
    NotLoaded,
    Loading,
    Loaded {
        nodes: Vec<Node>,
        /// There are more than the loaded ones.
        more: bool,
    },
    Failed(String),
}

impl Node {
    /// A scope such as Globals, whose variables load when it is opened.
    pub fn group(name: &str, reference: i64) -> Node {
        Node { name: name.into(), key: format!("\u{1}{name}"), reference, ..Default::default() }
    }

    /// The same row without children: their references end with the stop.
    pub fn closed(self) -> Node {
        Node { reference: 0, scalar: None, children: Children::NotLoaded, ..self }
    }

    pub fn find<'a>(nodes: &'a mut [Node], key: &str) -> Option<&'a mut Node> {
        for n in nodes {
            if n.key == key {
                return Some(n);
            }
            if key.starts_with(&n.key) {
                if let Children::Loaded { nodes, .. } = &mut n.children {
                    if let Some(found) = Node::find(nodes, key) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }
}

/// One load of variables for one stop.
pub struct Loader<'a> {
    pub source: &'a dyn Source,
    /// Keys of the nodes whose children load along.
    pub expanded: &'a HashSet<String>,
    /// True when the program has gone on, so nobody waits for the rest.
    pub stale: &'a dyn Fn() -> bool,
    budget: Cell<usize>,
}

impl<'a> Loader<'a> {
    pub fn new(source: &'a dyn Source, expanded: &'a HashSet<String>, stale: &'a dyn Fn() -> bool) -> Loader<'a> {
        Loader { source, expanded, stale, budget: Cell::new(SUMMARY_REQUESTS) }
    }

    /// The children of `reference` from `start` on, at most one page. `parent_type` is the Rust
    /// name of the parent's type.
    pub fn load(&self, parent: &str, parent_type: &str, reference: i64, start: usize) -> Children {
        // One more than a page tells whether there is another page.
        let mut vars = match self.source.children(reference, start, PAGE + 1) {
            Ok(vars) => vars,
            Err(e) => return Children::Failed(e),
        };
        let more = vars.len() > PAGE;
        vars.truncate(PAGE);
        let mut seen = HashSet::new();
        let nodes = vars
            .into_iter()
            .map(|v| {
                let mut key = format!("{parent}/{}", v.name);
                // Shadowed variables have the same name.
                while !seen.insert(key.clone()) {
                    key.push('\'');
                }
                self.node(v, key, reference, parent_type)
            })
            .collect();
        Children::Loaded { nodes, more }
    }

    /// One value with the children it is open at. `container` is 0 when nothing holds it.
    pub fn node(&self, v: Variable, key: String, container: i64, parent_type: &str) -> Node {
        let shown = self.shown(&v, 0, 0);
        let type_name = v.type_name.as_deref().map(rust_type_name).unwrap_or_default();
        let mut node = Node {
            name: v.name,
            value: shown.text,
            type_name: pointer_in(parent_type, &type_name).unwrap_or(type_name),
            key,
            reference: shown.reference,
            container,
            scalar: v.type_name.filter(|raw| container != 0 && is_scalar(raw) && shown.kind != ValueKind::Failed),
            kind: shown.kind,
            children: Children::NotLoaded,
        };
        if node.reference != 0 && self.expanded.contains(&node.key) && !(self.stale)() {
            node.children = self.load(&node.key, &node.type_name, node.reference, 0);
        }
        node
    }

    /// One request of the budget.
    fn ask(&self, reference: i64, count: usize) -> Option<Vec<Variable>> {
        let left = self.budget.get();
        if left == 0 || (self.stale)() {
            return None;
        }
        self.budget.set(left - 1);
        self.source.children(reference, 0, count).ok()
    }

    fn shown(&self, v: &Variable, depth: usize, pointers: usize) -> Shown {
        let raw = v.type_name.as_deref().unwrap_or_default();
        if raw == "void" {
            return Shown::plain("()");
        }
        if is_failed(&v.value) {
            return Shown { text: v.value.clone(), reference: 0, kind: ValueKind::Failed };
        }
        if is_text(raw) {
            return Shown { text: v.value.clone(), reference: 0, kind: ValueKind::Text };
        }
        // A list of bytes comes as a C string.
        let bytes = raw.ends_with(']') && v.value.starts_with('"');
        if let Some(scalar) = scalar(&v.value, raw) {
            return Shown { text: scalar, reference: 0, kind: if raw == "char32_t" { ValueKind::Text } else { ValueKind::Number } };
        }
        if v.reference == 0 {
            let kind = if v.value.starts_with(|c: char| c.is_ascii_digit() || c == '-') { ValueKind::Number } else { ValueKind::Plain };
            return Shown { text: v.value.clone(), reference: 0, kind };
        }
        // A reference or a Box shows what it points to, and opens into the fields of that.
        if raw.ends_with('*') && v.value.starts_with("0x") && v.value.bytes().skip(2).any(|b| b != b'0') && pointers < MAX_POINTERS {
            return match self.ask(v.reference, 2) {
                Some(children) => match target(v, &children) {
                    Some(inner) => self.shown(&inner, depth, pointers + 1),
                    None => Shown { text: v.value.clone(), reference: v.reference, kind: ValueKind::Plain },
                },
                // No budget is left: what LLDB wrote after the address is the value.
                None => {
                    let text = v.value.split_once(' ').map_or(v.value.as_str(), |(_, text)| text);
                    Shown { text: text.to_string(), reference: v.reference, kind: ValueKind::Plain }
                }
            };
        }
        if let Some(n) = v.value.strip_prefix("size=") {
            return Shown { text: format!("len = {n}"), reference: v.reference, kind: ValueKind::Plain };
        }
        if let Some(n) = self.tree_length(v, raw) {
            return Shown { text: format!("len = {n}"), reference: v.reference, kind: ValueKind::Plain };
        }
        let text = if bytes || needs_fields(&v.value, raw) { self.fields(v, raw, depth) } else { v.value.clone() };
        Shown { text, reference: v.reference, kind: ValueKind::Plain }
    }

    /// The formatters do not know `BTreeMap` and `BTreeSet`, which hold their length as a field.
    fn tree_length(&self, v: &Variable, raw: &str) -> Option<String> {
        let field = |v: &Variable, name: &str| self.ask(v.reference, 4)?.into_iter().find(|c| c.name == name);
        let map = if raw.starts_with("alloc::collections::btree::set::BTreeSet<") {
            &field(v, "map")?
        } else if raw.starts_with("alloc::collections::btree::map::BTreeMap<") {
            v
        } else {
            return None;
        };
        field(map, "length").map(|l| l.value)
    }

    /// `{name: "Bob", age: 5}`, `(1, 2)`, `[1, 2]` or `Circle(1.5)` from the children.
    fn fields(&self, v: &Variable, raw: &str, depth: usize) -> String {
        let plain = v.value.split(" @ 0x").next().unwrap_or_default();
        let plain = if plain.starts_with('"') { "" } else { plain };
        let own_text = plain != raw && !plain.is_empty();
        // The variant of an enum stands before its fields.
        let variant = if own_text { plain.split(['(', '{', '[']).next().unwrap_or_default() } else { "" };
        let fallback = || if own_text { plain.to_string() } else { "{…}".to_string() };
        if depth >= MAX_DEPTH {
            return fallback();
        }
        let is_list = raw.ends_with(']');
        let limit = if is_list { MAX_ITEMS } else { MAX_FIELDS };
        let Some(mut children) = self.ask(v.reference, limit + 1) else { return fallback() };
        let more = children.len() > limit;
        children.truncate(limit);
        let positional = !children.is_empty() && children.iter().all(|c| c.name.bytes().all(|b| b.is_ascii_digit()));
        let mut parts: Vec<String> = children
            .iter()
            .map(|c| {
                let text = self.shown(c, depth + 1, 0).text;
                if is_list || positional {
                    text
                } else {
                    format!("{}: {text}", c.name)
                }
            })
            .collect();
        if more {
            parts.push("…".into());
        }
        let (open, close) = match (is_list, positional) {
            (true, _) => ('[', ']'),
            (_, true) => ('(', ')'),
            _ => ('{', '}'),
        };
        let space = if variant.is_empty() || positional { "" } else { " " };
        format!("{variant}{space}{open}{}{close}", parts.join(", "))
    }
}

struct Shown {
    text: String,
    reference: i64,
    kind: ValueKind,
}

impl Shown {
    fn plain(text: &str) -> Shown {
        Shown { text: text.into(), reference: 0, kind: ValueKind::Plain }
    }
}

/// What a pointer points to. Formatters up to Rust 1.99 give it as the child `*name`. Newer ones
/// write its text after the address, and its fields are the children of the pointer.
pub fn target(pointer: &Variable, children: &[Variable]) -> Option<Variable> {
    if let [inner] = children {
        if inner.name.starts_with('*') {
            return (!is_failed(&inner.value)).then(|| inner.clone());
        }
    }
    let raw = pointer.type_name.as_deref()?.trim_end().strip_suffix('*')?.trim_end().to_string();
    let value = pointer.value.split_once(' ').map(|(_, text)| text.to_string())?;
    Some(Variable { name: format!("*{}", pointer.name), value, type_name: Some(raw), ..pointer.clone() })
}

/// LLDB could not read it, or cannot know what it is (`enum_variant.py`).
pub fn is_failed(value: &str) -> bool {
    value.starts_with("<error") || value.starts_with("<unknown") || value == "<variable not available>"
}

/// Types that Set Value can write.
fn is_scalar(raw: &str) -> bool {
    const NAMES: [&str; 18] = [
        "bool", "char", "signed char", "unsigned char", "short", "unsigned short", "int", "unsigned int", "long", "unsigned long", "long long", "unsigned long long", "__int128", "unsigned __int128", "float", "double",
        "char32_t", "u8",
    ];
    NAMES.contains(&raw)
}

/// `&T` instead of `*T` when the parent's type tells: the field of `Option<&T>`.
fn pointer_in(parent: &str, name: &str) -> Option<String> {
    let target = name.strip_prefix('*')?;
    let forms = ["&mut ", "&", "*const ", "*mut "].map(|p| format!("{p}{target}"));
    let boxed = format!("Box<{target}>");
    // `&User` is also the beginning of `&UserId`.
    let whole = |form: &String| parent.match_indices(form.as_str()).any(|(at, _)| !parent[at + form.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == ':' || c == '<'));
    forms.into_iter().chain([boxed]).find(whole)
}

/// Types whose value is their text, so the bytes below are of no use.
pub fn is_text(raw: &str) -> bool {
    let inner = raw.strip_prefix("&mut ").or_else(|| raw.strip_prefix('&')).unwrap_or(raw);
    matches!(inner, "str" | "alloc::string::String" | "std::string::String")
}

/// LLDB's text has no fields (`app::User @ 0x16f...`, or only the type's name), names a pointer by
/// its address (`Some(0x16f...)`), shows a `u8` in it as a character, a list as `size=2`, or is
/// written by the formatters of Rust 1.100 (`{age:5}`, `{0:7}`), which look different.
fn needs_fields(value: &str, raw: &str) -> bool {
    let struct_text = || value.contains('{') && (value.contains(':') || value.contains("{}"));
    value == raw || value.is_empty() || ["0x", "'", "size="].iter().any(|s| value.contains(s)) || struct_text()
}

/// A `u8` or `i8` that came as a C character, and a Rust `char`.
pub fn scalar(value: &str, raw: &str) -> Option<String> {
    match raw {
        "unsigned char" | "u8" => c_char(value).map(|b| b.to_string()),
        "char" | "signed char" | "i8" => c_char(value).map(|b| (b as i8).to_string()),
        // "U+0x00000436 U'ж'"
        "char32_t" => value.rfind("U'").map(|at| value[at + 1..].to_string()),
        _ => None,
    }
}

/// The byte of `'A'`, `'\n'` or `'\x1b'`.
fn c_char(value: &str) -> Option<u8> {
    let inner = value.strip_prefix('\'')?.strip_suffix('\'')?;
    let Some(escape) = inner.strip_prefix('\\') else {
        let mut bytes = inner.bytes();
        return bytes.next().filter(|_| bytes.next().is_none());
    };
    if let Some(hex) = escape.strip_prefix('x') {
        return u8::from_str_radix(hex, 16).ok();
    }
    Some(match escape {
        "0" => 0,
        "a" => 7,
        "b" => 8,
        "t" => 9,
        "n" => 10,
        "v" => 11,
        "f" => 12,
        "r" => 13,
        "e" => 27,
        "\\" => b'\\',
        "'" => b'\'',
        "\"" => b'"',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Children by reference, as LLDB gave them for a real program.
    #[derive(Default)]
    struct Table(HashMap<i64, Vec<Variable>>, Cell<usize>);

    impl Source for Table {
        fn children(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>, String> {
            self.1.set(self.1.get() + 1);
            self.0.get(&reference).map(|v| v.iter().skip(start).take(count).cloned().collect()).ok_or_else(|| "stale".into())
        }
    }

    fn var(name: &str, value: &str, raw: &str, reference: i64) -> Variable {
        Variable { name: name.into(), value: value.into(), type_name: Some(raw.into()), reference, ..Default::default() }
    }

    fn user() -> Vec<Variable> {
        vec![var("name", "\"Bob\"", "alloc::string::String", 90), var("age", "5", "unsigned int", 0)]
    }

    fn load(table: &Table, expanded: &[&str]) -> Vec<Node> {
        let expanded = expanded.iter().map(|s| s.to_string()).collect();
        match Loader::new(table, &expanded, &|| false).load("", "", 1, 0) {
            Children::Loaded { nodes, .. } => nodes,
            other => panic!("{other:?}"),
        }
    }

    fn one(v: Variable, more: Vec<(i64, Vec<Variable>)>) -> Node {
        let mut table = Table::default();
        table.0.insert(1, vec![v]);
        table.0.extend(more);
        load(&table, &[]).remove(0)
    }

    #[test]
    fn scalars() {
        let text = |value: &str, raw: &str| one(var("x", value, raw, 0), vec![]).value;
        assert_eq!(text("'A'", "unsigned char"), "65");
        assert_eq!(text("'\\x01'", "unsigned char"), "1");
        assert_eq!(text("'\\t'", "unsigned char"), "9");
        assert_eq!(text("'\\''", "unsigned char"), "39");
        assert_eq!(text("'\\xfd'", "char"), "-3");
        assert_eq!(text("U+0x00000436 U+0x00000436 U'ж'", "char32_t"), "'ж'");
        assert_eq!(text("<error: could not get size of type void>", "void"), "()");
        assert_eq!(text("1099511627776", "unsigned long"), "1099511627776");
        let failed = one(var("x", "<variable not available>", "int", 0), vec![]);
        assert_eq!(failed.kind, ValueKind::Failed);
    }

    #[test]
    fn strings_are_leaves() {
        for raw in ["alloc::string::String", "&str", "&mut str"] {
            let n = one(var("s", "\"Bob \"q\" Привет\"", raw, 7), vec![]);
            assert_eq!((n.value.as_str(), n.reference, n.kind), ("\"Bob \"q\" Привет\"", 0, ValueKind::Text));
        }
    }

    #[test]
    fn structs_tuples_and_enums_show_their_fields() {
        let n = one(var("user", "probe::User @ 0x16fdfdc80", "probe::User", 4), vec![(4, user())]);
        assert_eq!((n.value.as_str(), n.type_name.as_str(), n.reference), ("{name: \"Bob\", age: 5}", "probe::User", 4));
        let n = one(var("t", "({name:\"Bob\", age:5}, '\\a')", "(probe::User, u8)", 5), vec![(5, vec![var("0", "probe::User", "probe::User", 4), var("1", "'\\a'", "unsigned char", 0)]), (4, user())]);
        assert_eq!(n.value, "({name: \"Bob\", age: 5}, 7)");
        let n = one(var("p", "probe::Pair @ 0x16f", "probe::Pair", 6), vec![(6, vec![var("0", "'\\t'", "unsigned char", 0), var("1", "U'ж'", "char32_t", 0)])]);
        assert_eq!(n.value, "(9, 'ж')");
        let n = one(var("o", "Some('A')", "core::option::Option<u8>", 6), vec![(6, vec![var("0", "'A'", "unsigned char", 0)])]);
        assert_eq!((n.value.as_str(), n.type_name.as_str()), ("Some(65)", "Option<u8>"));
        let n = one(var("r", "Rect{w:3, h:4}", "probe::Shape", 6), vec![]);
        assert_eq!(n.value, "Rect{w:3, h:4}", "a good text costs no request");
        let n = one(var("a", "unsigned short[3] @ 0x16f", "unsigned short[3]", 6), vec![(6, (1..=3).map(|i| var(&format!("[{}]", i - 1), &i.to_string(), "unsigned short", 0)).collect())]);
        assert_eq!((n.value.as_str(), n.type_name.as_str()), ("[1, 2, 3]", "[u16; 3]"));
        assert_eq!(one(var("v", "size=250", "alloc::vec::Vec<int, alloc::alloc::Global>", 6), vec![]).value, "len = 250");
    }

    #[test]
    fn a_reference_shows_and_opens_what_it_points_to() {
        let n = one(var("u", "0x000000016fdfdc80", "probe::User *", 4), vec![(4, vec![var("*u", "probe::User @ 0x16f", "probe::User", 5)]), (5, user())]);
        assert_eq!((n.value.as_str(), n.type_name.as_str(), n.reference), ("{name: \"Bob\", age: 5}", "*probe::User", 5));
        let null = one(var("u", "0x0000000000000000", "probe::User *", 4), vec![]);
        assert_eq!((null.value.as_str(), null.reference), ("0x0000000000000000", 4));
        // Newer formatters: the text stands after the address, and the fields are the children.
        let n = one(var("u", "0x000000016fdfdc80 {name:\"Bob\", age:5}", "probe::User *", 4), vec![(4, user())]);
        assert_eq!((n.value.as_str(), n.reference), ("{name: \"Bob\", age: 5}", 4));
        let n = one(var("u", "0x000000016fdfdc80 \"es\"", "alloc::string::String *", 4), vec![(4, vec![var("[0]", "'e'", "unsigned char", 0), var("[1]", "'s'", "unsigned char", 0)])]);
        assert_eq!((n.value.as_str(), n.reference, n.kind), ("\"es\"", 0, ValueKind::Text));
        let n = one(var("u", "0x000000016fdfdc80 size=2", "alloc::vec::Vec<int> *", 4), vec![(4, vec![var("[0]", "1", "int", 0), var("[1]", "2", "int", 0)])]);
        assert_eq!(n.value, "len = 2");
        // A reference inside an enum: the type of the enum tells that it is one.
        let n = one(var("o", "Some(0x000000016fdfdc80)", "core::option::Option<&probe::User>", 6), vec![(6, vec![var("0", "0x000000016fdfdc80", "probe::User *", 4)]), (4, vec![var("*0", "probe::User @ 0x16f", "probe::User", 5)]), (5, user())]);
        assert_eq!(n.value, "Some({name: \"Bob\", age: 5})");
        assert_eq!(pointer_in("Option<&probe::User>", "*probe::User").as_deref(), Some("&probe::User"));
        assert_eq!(pointer_in("Option<&probe::UserId>", "*probe::User"), None);
        assert_eq!(pointer_in("(Box<u32>, &mut u8)", "*u8").as_deref(), Some("&mut u8"));
        let bad = one(var("u", "0x0000000000000010", "int *", 4), vec![(4, vec![var("*u", "<error: read memory from 0x10 failed>", "int", 0)])]);
        assert_eq!(bad.value, "0x0000000000000010");
    }

    #[test]
    fn unknown_values_and_lists_without_a_formatter() {
        let n = one(var("x", "<unknown variant>", "probe::E", 4), vec![]);
        assert_eq!((n.kind, n.reference), (ValueKind::Failed, 0));
        let n = one(var("b", "\"\"", "unsigned char[2]", 4), vec![(4, vec![var("[0]", "'\\0'", "unsigned char", 0), var("[1]", "'\\0'", "unsigned char", 0)])]);
        assert_eq!(n.value, "[0, 0]");
        let map = || vec![var("root", "x", "R", 0), var("length", "3", "unsigned long", 0)];
        let n = one(var("m", "{root:None}", "alloc::collections::btree::map::BTreeMap<int, int>", 4), vec![(4, map())]);
        assert_eq!(n.value, "len = 3");
        let n = one(var("m", "{map:{}}", "alloc::collections::btree::set::BTreeSet<int>", 5), vec![(5, vec![var("map", "{}", "M", 4)]), (4, map())]);
        assert_eq!(n.value, "len = 3");
    }

    #[test]
    fn only_a_scalar_of_its_own_can_be_set() {
        let scalar = |v, more| one(v, more).scalar;
        assert_eq!(scalar(var("x", "5", "int", 0), vec![]).as_deref(), Some("int"));
        assert_eq!(scalar(var("x", "0x000000016f", "int *", 4), vec![(4, vec![var("*x", "5", "int", 0)])]), None, "it would change the pointer");
        assert_eq!(scalar(var("x", "Slow", "app::Mode", 0), vec![]), None);
    }

    #[test]
    fn expanded_nodes_load_along_and_pages_end() {
        let mut table = Table::default();
        table.0.insert(1, vec![var("v", "size=250", "alloc::vec::Vec<int>", 2), var("x", "1", "int", 0), var("x", "2", "int", 0)]);
        table.0.insert(2, (0..250).map(|i| var(&format!("[{i}]"), &i.to_string(), "int", 0)).collect());
        let mut nodes = load(&table, &["/v"]);
        assert_eq!(nodes.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(), ["/v", "/x", "/x'"], "a shadowed name gets a key of its own");
        let Children::Loaded { nodes: items, more } = &nodes[0].children else { panic!("not loaded") };
        assert_eq!((items.len(), *more), (PAGE, true));
        assert!(Node::find(&mut nodes, "/v/[7]").is_some_and(|n| n.value == "7"));
        let none = HashSet::new();
        let Children::Loaded { nodes, more } = Loader::new(&table, &none, &|| false).load("/v", "", 2, 200) else { panic!("not loaded") };
        assert_eq!((nodes.len(), more, nodes[0].name.as_str()), (50, false, "[200]"));
    }

    #[test]
    fn the_texts_of_structs_have_a_budget() {
        let mut table = Table::default();
        table.0.insert(1, (0..100).map(|i| var(&format!("u{i}"), "app::U @ 0x1", "app::U", 2)).collect());
        table.0.insert(2, vec![var("a", "app::U @ 0x1", "app::U", 2), var("b", "app::U @ 0x1", "app::U", 2)]);
        let nodes = load(&table, &[]);
        assert_eq!(nodes[0].value, "{a: {a: {…}, b: {…}}, b: {a: {…}, b: {…}}}");
        assert_eq!(nodes[99].value, "{…}");
        assert_eq!(table.1.get(), 1 + SUMMARY_REQUESTS);
    }
}
