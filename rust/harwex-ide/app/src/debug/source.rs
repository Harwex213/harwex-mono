//! What the source text tells the debugger: where the function of a frame is, where a local is
//! named, and whether a name is a reference. It reads tokens, not Rust, so it also works while
//! the file does not compile. Everything here is pure.

use std::collections::BTreeMap;
use std::ops::Range;

/// A longer function gets no inline values: nobody reads it at once, and the scan must stay cheap.
pub const MAX_LINES: usize = 5000;

/// The code of some lines: every char of a comment or of a literal is a space, so columns stay.
pub struct Code {
    /// The line of `lines[0]` in the document.
    pub first: usize,
    pub lines: Vec<String>,
}

impl Code {
    pub fn new(first: usize, text: &str) -> Code {
        Code { first, lines: mask(text).split('\n').map(str::to_string).collect() }
    }

    pub fn line(&self, line: usize) -> Option<&str> {
        self.lines.get(line.checked_sub(self.first)?).map(String::as_str)
    }
}

/// Replaces comments, strings and chars with spaces. Line breaks stay.
fn mask(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut i = 0;
    while i < chars.len() {
        let end = match (at(i), at(i + 1)) {
            ('/', '/') => (i..chars.len()).find(|&j| chars[j] == '\n').unwrap_or(chars.len()),
            ('/', '*') => {
                let (mut level, mut j) = (1, i + 2);
                while j < chars.len() && level > 0 {
                    match (at(j), at(j + 1)) {
                        ('/', '*') => (level, j) = (level + 1, j + 2),
                        ('*', '/') => (level, j) = (level - 1, j + 2),
                        _ => j += 1,
                    }
                }
                j
            }
            ('r', '"' | '#') if i == 0 || !is_word(chars[i - 1]) || chars[i - 1] == 'b' => {
                let hashes = (i + 1..chars.len()).take_while(|&j| chars[j] == '#').count();
                if at(i + 1 + hashes) == '"' {
                    let closes = |j: usize| chars[j] == '"' && (1..=hashes).all(|k| at(j + k) == '#');
                    (i + 2 + hashes..chars.len()).find(|&j| closes(j)).map_or(chars.len(), |j| j + 1 + hashes)
                } else {
                    i
                }
            }
            ('"', _) => {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != '"' {
                    j += if chars[j] == '\\' { 2 } else { 1 };
                }
                j + 1
            }
            ('\'', '\\') => (i + 3..chars.len()).find(|&j| chars[j] == '\'').map_or(i, |j| j + 1),
            // Not a lifetime.
            ('\'', _) if at(i + 2) == '\'' => i + 3,
            _ => i,
        };
        if end == i {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        out.extend(chars[i..end.min(chars.len())].iter().map(|c| if *c == '\n' { '\n' } else { ' ' }));
        i = end;
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A whole word and its byte place in a line.
fn words(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut rest = 0;
    std::iter::from_fn(move || {
        let start = rest + line[rest..].find(is_word)?;
        let end = line[start..].find(|c| !is_word(c)).map_or(line.len(), |n| start + n);
        rest = end;
        Some((start, &line[start..end]))
    })
}

/// The name of the function in a frame's name: `work` of `demo::work`, `go` of `<demo::P>::go` and
/// of `<demo::P as demo::T>::go::<u32>`, `main` of `demo::main::{closure#0}`.
pub fn function_name(frame: &str) -> Option<&str> {
    let mut depth = 0i32;
    let (mut parts, mut start) = (Vec::new(), 0);
    for (i, c) in frame.char_indices() {
        match c {
            '<' | '{' | '(' | '[' => depth += 1,
            // `->` is not a bracket.
            '>' if frame[..i].ends_with('-') => {}
            '>' | '}' | ')' | ']' => depth -= 1,
            ':' if depth == 0 && frame[i..].starts_with("::") => {
                parts.push(&frame[start..i]);
                start = i + 2;
            }
            _ => {}
        }
    }
    parts.push(&frame[start..]);
    let name = parts.into_iter().rev().find(|p| p.starts_with(|c: char| c.is_alphabetic() || c == '_'))?;
    name.split(['<', ' ']).next().filter(|n| !n.is_empty())
}

/// The lines of the function `name` around `line`: from its `fn` to its closing brace. Without
/// a name it is the innermost function. `text(range)` gives the text of some lines.
pub fn function(name: Option<&str>, line: usize, line_count: usize, text: impl Fn(Range<usize>) -> String) -> Option<Code> {
    let from = line.saturating_sub(MAX_LINES);
    // Not masked: a string can start far above. A `fn work` in a comment right above the
    // function is the price, and it only makes the range longer.
    let above = text(from..line + 1);
    let is_start = |l: &str| {
        let code = l.split("//").next().unwrap_or_default();
        let all: Vec<(usize, &str)> = words(code).collect();
        all.windows(2).any(|w| w[0].1 == "fn" && name.is_none_or(|n| w[1].1 == n))
    };
    let first = from + above.split('\n').collect::<Vec<_>>().iter().rposition(|l| is_start(l))?;
    let end = (first + MAX_LINES).min(line_count);
    let mut code = Code::new(first, &text(first..end));
    let mut depth = 0;
    let last = code.lines.iter().position(|l| {
        let mut closed = false;
        for c in l.chars() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    closed |= depth == 0;
                }
                _ => {}
            }
        }
        closed
    });
    code.lines.truncate(last.map_or(code.lines.len(), |l| l + 1));
    // The line is below the function that was found.
    (line < code.first + code.lines.len()).then_some(code)
}

/// The variables named in each line, in the order they stand there: `(line, name)`.
pub fn uses<'a>(code: &'a Code, last: usize, known: &dyn Fn(&str) -> bool) -> Vec<(usize, &'a str)> {
    let mut out: Vec<(usize, &str)> = Vec::new();
    // `name:` declares a parameter until the body starts, and after that it is a field.
    let mut body = false;
    for (i, line) in code.lines.iter().enumerate().take((last + 1).saturating_sub(code.first)) {
        for (at, word) in words(line) {
            let (before, after) = (line[..at].trim_end(), line[at + word.len()..].trim_start());
            let in_body = body || before.contains('{');
            let field = before.ends_with('.') && !before.ends_with("..");
            let path = after.starts_with("::") || before.ends_with("::");
            let pattern = ["let", "mut", "ref", "|", "&"].iter().any(|p| before.ends_with(p));
            let label = in_body && after.starts_with(':') && !pattern;
            let macro_name = after.starts_with('!') && !after.starts_with("!=");
            let lifetime = before.ends_with('\'');
            if !(field || path || label || macro_name || lifetime) && known(word) && !out.contains(&(code.first + i, word)) {
                out.push((code.first + i, word));
            }
        }
        body |= line.contains('{');
    }
    out
}

/// How a name was declared, as far as its text says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Ref,
    RefMut,
    Box,
    /// `*const T` or `*mut T`.
    Raw,
}

impl Pointer {
    /// `&T` for LLDB's `*T`.
    pub fn type_name(self, name: &str) -> String {
        let Some(target) = name.strip_prefix('*') else { return name.to_string() };
        match self {
            Pointer::Ref => format!("&{target}"),
            Pointer::RefMut => format!("&mut {target}"),
            Pointer::Box => format!("Box<{target}>"),
            Pointer::Raw => name.to_string(),
        }
    }

    fn of_type(text: &str) -> Option<Pointer> {
        let text = text.trim_start();
        if let Some(rest) = text.strip_prefix('&') {
            let rest = rest.trim_start();
            // `&'a mut T`
            let rest = rest.strip_prefix('\'').map_or(rest, |r| r.trim_start_matches(is_word).trim_start());
            let (mutable, target) = match rest.strip_prefix("mut ") {
                Some(target) => (true, target.trim_start()),
                None => (false, rest),
            };
            // These are pairs of a pointer and a length, not pointers.
            let fat = target.starts_with('[') || target.starts_with("dyn ") || target.strip_prefix("str").is_some_and(|r| !r.starts_with(is_word));
            return (!fat).then_some(if mutable { Pointer::RefMut } else { Pointer::Ref });
        }
        if text.starts_with("Box<") {
            return (!text.starts_with("Box<dyn") && !text.starts_with("Box<[") && !text.starts_with("Box<str")).then_some(Pointer::Box);
        }
        (text.starts_with("*const ") || text.starts_with("*mut ")).then_some(Pointer::Raw)
    }

    fn of_value(text: &str) -> Option<Pointer> {
        let text = text.trim_start();
        if text.starts_with("Box::new(") {
            return Some(Pointer::Box);
        }
        let target = text.strip_prefix('&')?;
        // `&a[1..]` and `&*s` can be a slice or a str.
        if target.contains('[') || target.starts_with(['*', ' ']) || target.trim().is_empty() || target.contains("as ") {
            return None;
        }
        Some(if target.starts_with("mut ") { Pointer::RefMut } else { Pointer::Ref })
    }
}

/// The names that the text declares as pointers, up to the line `last`. A later declaration
/// replaces an earlier one, and one that says nothing removes it.
pub fn pointers(code: &Code, last: usize) -> BTreeMap<String, Pointer> {
    let mut out = BTreeMap::new();
    let mut body = false;
    for line in code.lines.iter().take((last + 1).saturating_sub(code.first)) {
        for (at, word) in words(line) {
            let (before, after) = (line[..at].trim_end(), line[at + word.len()..].trim_start());
            let in_body = body || before.contains('{');
            let is_let = before.ends_with("let") || before.ends_with("let mut");
            let kind = match after.strip_prefix(':').filter(|a| !a.starts_with(':')) {
                Some(kind) if is_let || !in_body => Pointer::of_type(kind),
                _ if word == "self" && !in_body => match before {
                    b if b.ends_with("mut") && b.contains('&') => Some(Pointer::RefMut),
                    b if b.ends_with('&') || b.rsplit('&').next().is_some_and(|l| b.contains('&') && l.starts_with('\'') && l[1..].chars().all(is_word)) => Some(Pointer::Ref),
                    _ => None,
                },
                _ if is_let => after.strip_prefix('=').and_then(Pointer::of_value),
                _ => continue,
            };
            match kind {
                Some(kind) => drop(out.insert(word.to_string(), kind)),
                None => drop(out.remove(word)),
            }
        }
        body |= line.contains('{');
    }
    out
}

/// Why LLDB cannot use this condition or this part of a log message.
pub fn refused_by_lldb(text: &str) -> Option<&'static str> {
    let code = mask(text);
    if words(&code).any(|(at, w)| code[at + w.len()..].trim_start().starts_with('(')) {
        return Some(super::eval::NO_CALLS);
    }
    // On a `&Vec` it would read the memory after the `Vec`.
    code.contains('[').then_some("An index is not supported here")
}

/// A condition for LLDB, which reads C++: `self.x == 3` becomes `self->x == 3` when `self` is a
/// reference, and the field `0` is called `__0` there.
pub fn condition(text: &str, pointers: &BTreeMap<String, Pointer>) -> String {
    let code = mask(text);
    let mut out = String::new();
    // Masking keeps the chars, not the bytes.
    let mut original = text.chars();
    let mut rest = code.as_str();
    while let Some(c) = rest.chars().next() {
        if !is_word(c) {
            rest = &rest[c.len_utf8()..];
            out.extend(original.next());
            continue;
        }
        let word = &rest[..rest.find(|c| !is_word(c)).unwrap_or(rest.len())];
        rest = &rest[word.len()..];
        original.nth(word.chars().count() - 1);
        let is_field = out.ends_with(['.', '>']);
        // `pair.0`, but not the end of `1.5`.
        let before = out.strip_suffix('.').unwrap_or(&out);
        let before = &before[before.rfind(|c| !is_word(c)).map_or(0, |at| at + 1)..];
        let in_number = !before.is_empty() && before.bytes().all(|b| b.is_ascii_digit());
        if is_field && !in_number && word.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str("__");
        }
        out.push_str(word);
        if !is_field && rest.starts_with('.') && pointers.get(word).is_some_and(|p| *p != Pointer::Raw) {
            out.push_str("->");
            rest = &rest[1..];
            original.next();
        }
    }
    chars_as_numbers(&out)
}

/// A char literal of Rust can have more than one byte, and then C++ refuses it.
fn chars_as_numbers(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\'' && chars.get(i + 2) == Some(&'\'') && !chars[i + 1].is_ascii() {
            out.push_str(&u32::from(chars[i + 1]).to_string());
            i += 3;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// A log message for LLDB: the field names in `{pair.0}`. It follows references itself.
pub fn log_message(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((inner, tail)) = after.split_once('}') else { break };
        out.push_str(&format!("{before}{{{}}}", condition(inner, &BTreeMap::new())));
        rest = tail;
    }
    out + rest
}

/// The path that ends with the name at `column`: `a.b` for the `b` of `a.b.c`. `None` for a
/// call, a macro, a field of something that is not a path, and for a comment or a literal.
pub fn path_at(line: &str, column: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let word_start = |end: usize| (0..end).rev().take_while(|&i| is_word(chars[i])).last().unwrap_or(end);
    if !chars.get(column).copied().is_some_and(is_word) {
        return None;
    }
    let end = (column..chars.len()).find(|&i| !is_word(chars[i])).unwrap_or(chars.len());
    let after: String = chars[end..].iter().collect::<String>().trim_start().chars().take(2).collect();
    if after.starts_with('(') || after == "::" || (after.starts_with('!') && after != "!=") {
        return None;
    }
    let mut start = word_start(end);
    while start > 0 && chars[start - 1] == '.' {
        // `0..n`: the `n` stands alone.
        if start > 1 && chars[start - 2] == '.' {
            break;
        }
        let before = word_start(start - 1);
        if before == start - 1 {
            return None;
        }
        start = before;
    }
    if start > 1 && chars[start - 1] == ':' || start > 0 && chars[start - 1] == '\'' {
        return None;
    }
    let path: String = chars[start..end].iter().collect();
    let first = path.chars().next()?;
    const KEYWORDS: [&str; 26] =
        ["as", "async", "await", "break", "const", "continue", "else", "enum", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "struct", "true", "while"];
    (!first.is_ascii_digit() && !KEYWORDS.contains(&path.as_str())).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "fn other() {}\n\n// fn work does it\nfn work<'a>(user: &'a User, list: &[u8], n: u32) -> u32 {\n    let sum = list.len(); // user\n    let r = &sum;\n    let p = Point { n: 5, sum };\n    println!(\"user {}\", user.n);\n    let c = '{';\n    for i in 0..n { work(user, list, i); }\n    sum\n}\n\nfn last() {\n}\n";

    fn code(name: &str, line: usize) -> Option<Code> {
        let lines: Vec<&str> = TEXT.split('\n').collect();
        function(Some(name), line, lines.len(), |r| lines[r].join("\n"))
    }

    #[test]
    fn masks_keep_the_columns() {
        let text = "a /* b /* c */ \n d */ e \"f\\\"g\" r#\"h\"i\"# 'j' '\\'' 'k: &'k str // l\nm";
        let masked = mask(text);
        assert_eq!(masked.chars().count(), text.chars().count());
        assert_eq!(masked.split_whitespace().collect::<Vec<_>>(), ["a", "e", "'k:", "&'k", "str", "m"]);
    }

    #[test]
    fn names_of_frames() {
        for (frame, name) in [
            ("demo::work", "work"),
            ("<demo::P>::go", "go"),
            ("<demo::P as demo::T<u8>>::go::<u32>", "go"),
            ("demo::main::{closure#0}", "main"),
            ("demo::work::<alloc::string::String>", "work"),
            ("demo::work<fn(u8) -> u8>", "work"),
            ("main", "main"),
        ] {
            assert_eq!(function_name(frame), Some(name), "{frame}");
        }
        assert_eq!(function_name(""), None);
    }

    #[test]
    fn the_function_of_a_line() {
        let work = code("work", 7).unwrap();
        assert_eq!((work.first, work.lines.len()), (3, 9));
        assert_eq!(code("last", 13).unwrap().first, 13);
        assert!(code("work", 13).is_none(), "the line is below it");
        assert!(code("nope", 7).is_none());
    }

    #[test]
    fn whole_words_and_no_fields() {
        let work = code("work", 9).unwrap();
        let found = uses(&work, 9, &|w| ["user", "list", "n", "sum", "i", "work"].contains(&w));
        assert_eq!(found, [(3, "work"), (3, "user"), (3, "list"), (3, "n"), (4, "sum"), (4, "list"), (5, "sum"), (6, "sum"), (7, "user"), (9, "i"), (9, "n"), (9, "work"), (9, "user"), (9, "list")]);
        assert!(uses(&work, 5, &|w| w == "user").iter().all(|(l, _)| *l <= 5), "nothing below the execution line");
    }

    #[test]
    fn declared_pointers() {
        let found = pointers(&code("work", 9).unwrap(), 9);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), [("r".to_string(), Pointer::Ref), ("user".to_string(), Pointer::Ref)], "a slice is no pointer");
        let text = "fn f(&mut self, a: *const u8, b: Box<u8>, s: &mut str, v: &mut Vec<u8>, x: &str) {\n let a = 1;\n let c = &v[1..];\n let d: &u8 = g();\n let e = Box::new(1);\n}";
        let found = pointers(&Code::new(0, text), 5);
        let want = [("b", Pointer::Box), ("d", Pointer::Ref), ("e", Pointer::Box), ("self", Pointer::RefMut), ("v", Pointer::RefMut)];
        assert_eq!(found.iter().map(|(n, p)| (n.as_str(), *p)).collect::<Vec<_>>(), want);
        assert_eq!(pointers(&Code::new(0, "fn f(&self) {"), 0).get("self"), Some(&Pointer::Ref));
        assert_eq!(pointers(&Code::new(0, "fn f(self) {"), 0).get("self"), None);
        assert_eq!(Pointer::Ref.type_name("*app::User"), "&app::User");
        assert_eq!(Pointer::Raw.type_name("*u8"), "*u8");
    }

    #[test]
    fn conditions_for_lldb() {
        let pointers = BTreeMap::from([("self".to_string(), Pointer::Ref), ("p".to_string(), Pointer::Box)]);
        for (text, want) in [
            ("self.x == 3", "self->x == 3"),
            ("self.pair.0 > 1 && q.1 == 2", "self->pair.__0 > 1 && q.__1 == 2"),
            ("p.0 == 1.5", "p->__0 == 1.5"),
            ("c == 'ж' || c == 'a'", "c == 1078 || c == 'a'"),
            ("жук.self == \"self.x\"", "жук.self == \"self.x\""),
        ] {
            assert_eq!(condition(text, &pointers), want);
        }
        assert_eq!(log_message("a.0 = {a.0}, {self.x} {"), "a.0 = {a.__0}, {self.x} {");
        assert_eq!(refused_by_lldb("v.len() > 3"), Some(crate::debug::eval::NO_CALLS));
        assert!(refused_by_lldb("v[1] == 3").is_some());
        assert_eq!(refused_by_lldb("(a + 1) * 2 == 4 && s == \"f(x)\""), None);
    }

    #[test]
    fn plain_paths() {
        for (line, column, path) in [
            ("a.b.c", 2, Some("a.b")),
            ("a.b.c", 4, Some("a.b.c")),
            ("self.x + 1", 5, Some("self.x")),
            ("f(a).b", 5, None),
            ("list.len()", 6, None),
            ("list[0].n", 8, None),
            ("println!(x)", 2, None),
            ("println!(x)", 9, Some("x")),
            ("0..n", 3, Some("n")),
            ("t.0", 2, Some("t.0")),
            ("Mode::Fast", 7, None),
            ("let x = 5", 1, None),
            ("x + 15", 5, None),
        ] {
            assert_eq!(path_at(line, column).as_deref(), path, "{line} at {column}");
        }
    }
}
