//! Types that LLDB mixes up: a struct and an enum variant of the same name, as in
//! `enum Expr { Call(Call) }`. `enum_variant.py` tells why. LLDB cannot answer which types
//! these are without reading them, which is what goes wrong, so the sources tell.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Names for [`crate::read_types_command`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeClashes {
    /// Types to read before any enum: `demo::Call` in the root of a crate, `ast::Call` in a module.
    pub types: Vec<String>,
    /// Variants that hold the type of their own name: `Expr::Call`, `ast::Expr::Call`.
    pub wrappers: Vec<String>,
}

/// Looks through the `.rs` files of a project. `crates` are the names its crates can have.
///
/// This reads tokens, not Rust: macros that write types stay unknown.
pub fn type_clashes(files: &[(PathBuf, String)], crates: &[String]) -> TypeClashes {
    let mut found = Found::default();
    for (path, text) in files {
        found.read(&module_of(path), &tokens(text));
    }
    let variants: BTreeSet<&str> = found.variants.iter().map(String::as_str).collect();
    let mut types = BTreeSet::new();
    for (module, name) in found.types.iter().filter(|(_, name)| variants.contains(name.as_str())) {
        match module.last() {
            Some(m) => drop(types.insert(format!("{m}::{name}"))),
            None => types.extend(crates.iter().map(|c| format!("{}::{name}", c.replace('-', "_")))),
        }
    }
    let known = |name: &str| found.types.iter().any(|(_, n)| n == name);
    let wrappers: BTreeSet<String> = found.wrappers.iter().filter(|(_, _, v)| known(v)).map(|(module, name, variant)| module.last().into_iter().chain([name, variant]).cloned().collect::<Vec<_>>().join("::")).collect();
    TypeClashes { types: types.into_iter().collect(), wrappers: wrappers.into_iter().collect() }
}

/// The module of a file, without the crate: `src/ast/expr.rs` is `["ast", "expr"]`.
fn module_of(path: &Path) -> Vec<String> {
    let parts: Vec<String> = path.with_extension("").iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let Some(src) = parts.iter().rposition(|p| p == "src") else { return Vec::new() };
    let mut module = parts[src + 1..].to_vec();
    if module.first().is_some_and(|m| m == "bin") || module.len() == 1 && ["main", "lib"].contains(&module[0].as_str()) {
        return Vec::new();
    }
    if module.last().is_some_and(|m| m == "mod") {
        module.pop();
    }
    module
}

#[derive(Default)]
struct Found {
    /// Module and name.
    types: Vec<(Vec<String>, String)>,
    variants: BTreeSet<String>,
    /// Module, enum and variant.
    wrappers: Vec<(Vec<String>, String, String)>,
}

impl Found {
    fn read(&mut self, module: &[String], tokens: &[&str]) {
        let mut module = module.to_vec();
        // The bracket depth, and for each open `mod` the depth of its body.
        let (mut depth, mut open) = (0usize, Vec::new());
        let mut i = 0;
        while i < tokens.len() {
            let name = tokens.get(i + 1).copied().unwrap_or_default();
            match tokens[i] {
                "{" => depth += 1,
                "}" => {
                    if open.last() == Some(&depth) {
                        open.pop();
                        module.pop();
                    }
                    depth = depth.saturating_sub(1);
                }
                "mod" if tokens.get(i + 2) == Some(&"{") => {
                    module.push(name.to_string());
                    depth += 1;
                    open.push(depth);
                    i += 2;
                }
                // `Call<T>` has another name in LLDB for every `T`, and none that fits here.
                "struct" | "enum" | "union" if tokens.get(i + 2) != Some(&"<") && is_name(name) => self.types.push((module.clone(), name.to_string())),
                _ => {}
            }
            if tokens[i] == "enum" && is_name(name) {
                if let Some(start) = tokens[i..].iter().position(|t| *t == "{").map(|at| i + at + 1) {
                    self.enum_body(&module, name, &tokens[start..]);
                }
            }
            i += 1;
        }
    }

    fn enum_body(&mut self, module: &[String], name: &str, tokens: &[&str]) {
        let mut depth = 0i32;
        let mut expected = true;
        for (i, token) in tokens.iter().enumerate() {
            match *token {
                "(" | "{" | "[" => depth += 1,
                "}" if depth == 0 => return,
                ")" | "}" | "]" => depth -= 1,
                "," if depth == 0 => expected = true,
                // An attribute stands before the name.
                variant if depth == 0 && expected && is_name(variant) => {
                    expected = false;
                    self.variants.insert(variant.to_string());
                    // `Call(Call)`, `Call(ast::Call)`, `Call(Call,)`.
                    let field: Vec<&str> = tokens[i + 1..].iter().copied().take_while(|t| *t != ")").collect();
                    let path = field.strip_suffix(&[","]).unwrap_or(&field);
                    if let Some(("(", path)) = path.split_first().map(|(f, rest)| (*f, rest)) {
                        if path.last() == Some(&variant) && path.iter().all(|t| is_name(t) || *t == ":") {
                            self.wrappers.push((module.to_vec(), name.to_string(), variant.to_string()));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn is_name(token: &str) -> bool {
    token.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

/// Names, numbers and single characters. Comments and literals are left out.
fn tokens(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let c = bytes[i];
        let length = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            block_comment(rest)
        } else if c == b'"' {
            quoted(rest)
        } else if let Some(length) = raw_string(rest) {
            length
        } else if c == b'\'' {
            // 'a', '\n', or the lifetime 'a.
            let mut chars = rest.char_indices().skip(1);
            match (chars.next(), chars.next()) {
                (Some((_, '\\')), _) => 3 + rest[3..].find('\'').unwrap_or(0),
                (_, Some((end, '\''))) => end + 1,
                _ => 1,
            }
        } else if c.is_ascii_alphanumeric() || c == b'_' {
            let length = bytes[i..].iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
            out.push(&rest[..length]);
            length
        } else {
            let length = rest.chars().next().map_or(1, char::len_utf8);
            if !c.is_ascii_whitespace() {
                out.push(&rest[..length]);
            }
            length
        };
        i += length.max(1);
        while !text.is_char_boundary(i.min(text.len())) {
            i += 1;
        }
    }
    out
}

fn block_comment(rest: &str) -> usize {
    let (mut level, mut i) = (0, 0);
    let bytes = rest.as_bytes();
    while i + 1 < bytes.len() {
        match &bytes[i..i + 2] {
            b"/*" => (level, i) = (level + 1, i + 2),
            b"*/" => (level, i) = (level - 1, i + 2),
            _ => i += 1,
        }
        if level == 0 {
            return i;
        }
    }
    rest.len()
}

fn quoted(rest: &str) -> usize {
    let mut escaped = false;
    for (i, b) in rest.bytes().enumerate().skip(1) {
        match b {
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            b'"' => return i + 1,
            _ => {}
        }
    }
    rest.len()
}

/// `r"…"`, `r#"…"#`, `br"…"`.
fn raw_string(rest: &str) -> Option<usize> {
    let body = rest.strip_prefix('b').unwrap_or(rest).strip_prefix('r')?;
    let hashes = body.bytes().take_while(|b| *b == b'#').count();
    let text = body[hashes..].strip_prefix('"')?;
    let end = format!("\"{}", "#".repeat(hashes));
    let start = rest.len() - text.len();
    Some(text.find(&end).map_or(rest.len(), |at| start + at + end.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clashes(files: &[(&str, &str)]) -> TypeClashes {
        let files: Vec<(PathBuf, String)> = files.iter().map(|(p, t)| (p.into(), t.to_string())).collect();
        type_clashes(&files, &["my-app".into()])
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_struct_named_like_a_variant() {
        let found = clashes(&[
            ("/p/src/main.rs", "struct Call { a: u8 }\nenum Expr {\n    #[doc = \"Lit(Lit)\"]\n    Call(Call),\n    Lit(u8), Nil }\nstruct Other;"),
            ("/p/src/ast/mod.rs", "pub struct Node(u8); mod inner { pub struct Leaf; } enum Tree { Node(Box<Node>), Leaf(inner::Leaf,), Pair(u8, u8) } struct Pair;"),
        ]);
        assert_eq!(found.types, strings(&["ast::Node", "ast::Pair", "inner::Leaf", "my_app::Call"]));
        assert_eq!(found.wrappers, strings(&["Expr::Call", "ast::Tree::Leaf"]));
        assert_eq!(clashes(&[("/p/src/lib.rs", "struct A; enum B { C(u8), D { a: A } }")]), TypeClashes::default());
    }

    #[test]
    fn comments_and_literals_are_not_code() {
        let text = "// enum X { A(A) }\n/* struct A; /* */ */ const S: &str = r#\"struct A;\"#; const C: char = '{'; const Q: char = '\\''; fn f<'a>(x: &'a str) { \"}\\\"{\" } enum X { A(A) } struct A; // ж";
        let found = clashes(&[("/p/src/lib.rs", text)]);
        assert_eq!((found.types, found.wrappers), (strings(&["my_app::A"]), strings(&["X::A"])));
    }

    #[test]
    fn modules_of_files() {
        for (path, module) in [("/p/src/main.rs", &[][..]), ("/p/src/bin/tool.rs", &[]), ("/p/tests/it.rs", &[]), ("/p/src/a/b.rs", &["a", "b"]), ("/src/p/src/a/mod.rs", &["a"])] {
            assert_eq!(module_of(Path::new(path)), strings(module), "{path}");
        }
    }
}
