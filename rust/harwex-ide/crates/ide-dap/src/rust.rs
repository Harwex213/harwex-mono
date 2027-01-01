//! What LLDB needs to know about Rust: the toolchain's formatters, the sources of std, and
//! readable type names.

use std::path::{Path, PathBuf};

/// LLDB commands that load the formatters of the toolchain in `sysroot`
/// (`rustc --print sysroot`). With them a `String` shows its text instead of an address. The
/// last one repairs how they show enums (`enum_variant.py`).
pub fn rust_init_commands(sysroot: &Path) -> Vec<String> {
    let etc = sysroot.join("lib/rustlib/etc");
    let mut commands = vec![format!("command script import {}", lldb_quote(&etc.join("lldb_lookup.py")))];
    // Newer toolchains register the formatters in the script and no longer ship this file.
    let extra = etc.join("lldb_commands");
    if extra.is_file() {
        commands.push(format!("command source -s true {}", lldb_quote(&extra)));
    }
    commands.push(python(include_str!("enum_variant.py")));
    commands
}

/// A command that runs a script. The code goes as hex: an LLDB command is one line, and LLDB
/// has its own rules for quotes. The `?` hides the long command from the output.
fn python(code: &str) -> String {
    let hex: String = code.bytes().map(|b| format!("{b:02x}")).collect();
    format!("?script exec(bytes.fromhex('{hex}').decode())")
}

/// The command for [`crate::LaunchConfig::pre_run_commands`] that keeps the structs of `clashes`
/// apart from the enum variants with the same name. `None` when there is nothing to do.
pub fn read_types_command(clashes: &crate::TypeClashes) -> Option<String> {
    // Names are identifiers, so this is valid Python.
    let list = |names: &[String]| names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", ");
    let code = format!("if hasattr(lldb, 'harwex_read_types'): lldb.harwex_read_types([{}], [{}])", list(&clashes.types), list(&clashes.wrappers));
    (!clashes.types.is_empty()).then(|| python(&code))
}

/// A path as one argument of an LLDB command. LLDB splits on spaces, and a backtick starts an
/// expression even inside quotes.
pub(crate) fn lldb_quote(path: &Path) -> String {
    let mut out = String::from("\"");
    for c in path.to_string_lossy().chars() {
        if matches!(c, '"' | '\\' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Where the sources of std are. The precompiled std names its files `/rustc/<hash>/library/...`,
/// where the hash is the `commit-hash` of `rustc -vV`. Empty without the `rust-src` component.
pub fn source_map(sysroot: &Path, commit_hash: &str) -> Vec<(String, PathBuf)> {
    let library = sysroot.join("lib/rustlib/src/rust/library");
    if commit_hash.is_empty() || !library.is_dir() {
        return Vec::new();
    }
    vec![(format!("/rustc/{commit_hash}/library"), library)]
}

/// A deeper type is shown as LLDB wrote it. Generated future types nest without a limit.
const MAX_DEPTH: usize = 48;

/// LLDB's type name as Rust: `alloc::vec::Vec<unsigned int, alloc::alloc::Global>` is
/// `Vec<u32>`. Module paths of std are cut for display; paths of other crates stay.
///
/// LLDB does not always know the Rust type. `unsigned long` is `u64` or `usize`, so the result
/// is `u64/usize`. A reference, a raw pointer and a `Box` all arrive as `T *`, shown as `*T`.
pub fn rust_type_name(name: &str) -> String {
    convert(name, CharIs::I8, 0)
}

/// What the word `char` means. LLDB says `char` for `i8` and `char32_t` for a Rust `char`. But
/// rustc writes the names of tuples, references, slices and enums itself, and `char` inside
/// them is the Rust type.
#[derive(Clone, Copy, PartialEq)]
enum CharIs {
    I8,
    Rust,
    /// A generic argument of a type from another crate: rustc's text for an enum, LLDB's for a
    /// struct, and the name does not say which.
    Unknown,
}

/// Enums of std, whose whole name is rustc's text.
const STD_ENUMS: [&str; 10] =
    ["Option", "Result", "Cow", "Poll", "ControlFlow", "Bound", "Entry", "Ordering", "IpAddr", "TryLockError"];

fn convert(name: &str, char_is: CharIs, depth: usize) -> String {
    let name = name.trim();
    if depth > MAX_DEPTH || name.is_empty() {
        return name.to_string();
    }
    let same = |s: &str| convert(s, char_is, depth + 1);
    let textual = |s: &str| convert(s, CharIs::Rust, depth + 1);

    // Forms that only rustc writes.
    for prefix in ["&mut ", "&", "*const ", "*mut "] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return format!("{prefix}{}", textual(rest));
        }
    }
    if let Some(rest) = name.strip_prefix("dyn ") {
        return format!("dyn {}", split(rest, " + ").into_iter().map(same).collect::<Vec<_>>().join(" + "));
    }
    if let Some(rest) = name.strip_prefix("fn(") {
        if let Some(end) = closing(rest, '(', ')') {
            let args = list(&rest[..end], &textual);
            let result = rest[end + 1..].trim().strip_prefix("->").map(|r| format!(" -> {}", textual(r)));
            return format!("fn({args}){}", result.unwrap_or_default());
        }
    }
    if let Some(inner) = name.strip_prefix('(').and_then(|n| n.strip_suffix(')')) {
        if closing(inner, '(', ')').is_none() {
            // `(u8,)` keeps the comma that makes it a tuple.
            return match inner.strip_suffix(',') {
                Some(one) => format!("({},)", textual(one)),
                None => format!("({})", list(inner, &textual)),
            };
        }
    }
    if let Some(inner) = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
        return match split(inner, "; ").as_slice() {
            [item, len] => format!("[{}; {len}]", textual(item)),
            _ => format!("[{}]", textual(inner)),
        };
    }

    // C forms that LLDB writes: pointers, arrays, functions.
    if let Some(rest) = name.strip_prefix("const ") {
        return same(rest);
    }
    if let Some(rest) = name.strip_suffix('*') {
        return format!("*{}", same(rest));
    }
    if let Some(at) = name.find(" (*)") {
        let (left, right) = (&name[..at], &name[at + 4..]);
        if let Some(args) = right.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            let args = if args == "void" { String::new() } else { list(args, &same) };
            return match left {
                "void" => format!("fn({args})"),
                _ => format!("fn({args}) -> {}", same(left)),
            };
        }
        if right.starts_with('[') {
            return format!("*{}", same(&format!("{left}{right}")));
        }
    }
    if name.ends_with(']') {
        // `unsigned char[2][3]` is two arrays of three bytes.
        let start = array_suffix(name);
        if start > 0 && start < name.len() {
            let dims: Vec<&str> = name[start + 1..name.len() - 1].split("][").collect();
            return dims.iter().rev().fold(same(&name[..start]), |item, len| match *len {
                "" => format!("[{item}]"),
                len => format!("[{item}; {len}]"),
            });
        }
    }
    if let Some(primitive) = primitive(name, char_is) {
        return primitive.to_string();
    }
    generic(name, depth).unwrap_or_else(|| short_path(name).to_string())
}

fn primitive(name: &str, char_is: CharIs) -> Option<&'static str> {
    Some(match name {
        "char" => match char_is {
            CharIs::I8 => "i8",
            CharIs::Rust => "char",
            CharIs::Unknown => "i8/char",
        },
        "signed char" => "i8",
        "unsigned char" => "u8",
        "short" => "i16",
        "unsigned short" => "u16",
        "int" => "i32",
        "unsigned int" => "u32",
        "long" => "i64/isize",
        "unsigned long" => "u64/usize",
        "long long" => "i64",
        "unsigned long long" => "u64",
        "__int128" => "i128",
        "unsigned __int128" => "u128",
        "_Float16" | "__fp16" | "half" => "f16",
        "float" => "f32",
        "double" => "f64",
        "char32_t" => "char",
        "void" => "()",
        _ => return None,
    })
}

/// `path<arguments>rest`.
fn generic(name: &str, depth: usize) -> Option<String> {
    let open = name.find('<').filter(|&at| at > 0)?;
    let end = open + 1 + closing(&name[open + 1..], '<', '>')?;
    let (path, args, rest) = (&name[..open], &name[open + 1..end], &name[end + 1..]);
    let short = short_path(path);
    let char_is = match (is_std(path), STD_ENUMS.contains(&short)) {
        (true, true) => CharIs::Rust,
        (true, false) => CharIs::I8,
        (false, _) => CharIs::Unknown,
    };
    let args: Vec<String> = split(args, ",")
        .into_iter()
        .map(str::trim)
        // The allocator parameter that nobody writes in the source.
        .filter(|arg| !matches!(*arg, "alloc::alloc::Global" | "std::alloc::Global"))
        .map(|arg| match split(arg, "=").as_slice() {
            // An associated type: `Output=u32` or `Output = u32`.
            [key, value] => format!("{} = {}", key.trim(), convert(value, CharIs::Rust, depth + 1)),
            _ => convert(arg, char_is, depth + 1),
        })
        .collect();
    let args = if args.is_empty() { String::new() } else { format!("<{}>", args.join(", ")) };
    Some(format!("{short}{args}{rest}"))
}

fn is_std(path: &str) -> bool {
    ["std::", "core::", "alloc::"].iter().any(|root| path.starts_with(root))
}

fn short_path(path: &str) -> &str {
    if is_std(path) {
        path.rsplit("::").next().filter(|last| !last.is_empty()).unwrap_or(path)
    } else {
        path
    }
}

/// Converts a comma-separated list.
fn list(items: &str, convert: &dyn Fn(&str) -> String) -> String {
    split(items, ",").into_iter().map(|item| convert(item.trim())).collect::<Vec<_>>().join(", ")
}

/// Splits at `separator` outside of every bracket pair.
fn split<'a>(s: &'a str, separator: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let (mut level, mut start) = (0i32, 0);
    let mut previous = ' ';
    for (at, c) in s.char_indices() {
        if level == 0 && at >= start && s[at..].starts_with(separator) {
            parts.push(&s[start..at]);
            start = at + separator.len();
        }
        match c {
            '<' | '(' | '[' | '{' => level += 1,
            // The arrow of `fn() -> T` closes nothing.
            '>' if previous == '-' => {}
            '>' | ')' | ']' | '}' => level -= 1,
            _ => {}
        }
        previous = c;
    }
    parts.push(&s[start..]);
    parts
}

/// The bracket that closes a pair opened just before `s`.
fn closing(s: &str, open: char, close: char) -> Option<usize> {
    let mut level = 0;
    let mut previous = ' ';
    for (at, c) in s.char_indices() {
        if c == open {
            level += 1;
        } else if c == close && previous != '-' {
            if level == 0 {
                return Some(at);
            }
            level -= 1;
        }
        previous = c;
    }
    None
}

/// Where the trailing `[2][3]` of a C array begins.
fn array_suffix(name: &str) -> usize {
    let mut start = name.len();
    while name[..start].ends_with(']') {
        match name[..start].rfind('[') {
            Some(at) => start = at,
            None => break,
        }
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names() {
        // The left side is what lldb-1703 reports for the types on the right.
        for (lldb, rust) in [
            ("char", "i8"),
            ("unsigned char", "u8"),
            ("short", "i16"),
            ("unsigned short", "u16"),
            ("int", "i32"),
            ("unsigned int", "u32"),
            ("long", "i64/isize"),
            ("unsigned long", "u64/usize"),
            ("__int128", "i128"),
            ("unsigned __int128", "u128"),
            ("float", "f32"),
            ("double", "f64"),
            ("char32_t", "char"),
            ("bool", "bool"),
            ("void", "()"),
            ("&str", "&str"),
            ("&[u32]", "&[u32]"),
            ("unsigned int[3]", "[u32; 3]"),
            ("unsigned char[2][3]", "[[u8; 3]; 2]"),
            ("unsigned int (*)[3]", "*[u32; 3]"),
            ("unsigned char *", "*u8"),
            ("unsigned long **", "**u64/usize"),
            ("alloc::string::String", "String"),
            ("probe::User", "probe::User"),
            ("&probe::User", "&probe::User"),
            ("core::option::Option<u32>", "Option<u32>"),
            ("core::option::Option<usize>", "Option<usize>"),
            ("core::option::Option<[u32; 2]>", "Option<[u32; 2]>"),
            ("core::result::Result<u32, alloc::string::String>", "Result<u32, String>"),
            ("alloc::vec::Vec<unsigned int, alloc::alloc::Global>", "Vec<u32>"),
            ("alloc::vec::Vec<unsigned short[3], alloc::alloc::Global>", "Vec<[u16; 3]>"),
            ("alloc::vec::Vec<&[u8], alloc::alloc::Global>", "Vec<&[u8]>"),
            ("alloc::collections::btree::map::BTreeMap<short, float, alloc::alloc::Global>", "BTreeMap<i16, f32>"),
            (
                "alloc::rc::Rc<core::cell::RefCell<alloc::vec::Vec<unsigned long, alloc::alloc::Global> >, alloc::alloc::Global>",
                "Rc<RefCell<Vec<u64/usize>>>",
            ),
            (
                "std::collections::hash::map::HashMap<alloc::string::String, int, std::hash::random::RandomState, alloc::alloc::Global>",
                "HashMap<String, i32, RandomState>",
            ),
            (
                "alloc::boxed::Box<dyn core::ops::function::Fn<(u32), Output=u32>, alloc::alloc::Global>",
                "Box<dyn Fn<(u32), Output = u32>>",
            ),
            ("unsigned long (*)(&str, unsigned long)", "fn(&str, u64/usize) -> u64/usize"),
            ("void (*)()", "fn()"),
            ("types::Gen<__int128>", "types::Gen<i128>"),
            ("core::ops::range::Range<unsigned int>", "Range<u32>"),
        ] {
            assert_eq!(rust_type_name(lldb), rust, "{lldb}");
        }
    }

    #[test]
    fn char_is_i8_only_in_names_that_lldb_built() {
        for (lldb, rust) in [
            ("alloc::vec::Vec<char, alloc::alloc::Global>", "Vec<i8>"),
            ("alloc::vec::Vec<char32_t, alloc::alloc::Global>", "Vec<char>"),
            ("core::option::Option<char>", "Option<char>"),
            ("(u32, char, [i8; 2])", "(u32, char, [i8; 2])"),
            ("&[char]", "&[char]"),
            ("types::Gen<(u32, char, [i8; 2])>", "types::Gen<(u32, char, [i8; 2])>"),
            ("types::Gen<char>", "types::Gen<i8/char>"),
        ] {
            assert_eq!(rust_type_name(lldb), rust, "{lldb}");
        }
    }

    #[test]
    fn rust_syntax_survives() {
        for (name, expected) in [
            ("()", "()"),
            ("(u8,)", "(u8,)"),
            ("((u8, u16), alloc::string::String)", "((u8, u16), String)"),
            ("&mut dyn core::fmt::Write", "&mut dyn Write"),
            ("fn(&alloc::string::String) -> core::option::Option<char>", "fn(&String) -> Option<char>"),
            ("&dyn core::ops::function::Fn<(), Output = i32> + core::marker::Sync", "&dyn Fn<(), Output = i32> + Sync"),
            ("alloc::vec::Vec<fn() -> u8, alloc::alloc::Global>", "Vec<fn() -> u8>"),
            // Words that only start like a C name or like a std path.
            ("app::int", "app::int"),
            ("printer::Printer", "printer::Printer"),
            ("core_types::Id", "core_types::Id"),
            ("app::main::{closure_env#0}", "app::main::{closure_env#0}"),
            ("alloc::boxed::Box<app::Node, app::GlobalPool>", "Box<app::Node, app::GlobalPool>"),
        ] {
            assert_eq!(rust_type_name(name), expected, "{name}");
        }
    }

    #[test]
    fn broken_and_huge_names_do_not_panic() {
        for name in ["", " ", "<", ">", "Vec<", "a<b", "]", "[", "(", "()(", "a]", "fn(", "*", "->", "ж<ж", "x[", "[]", "const "] {
            rust_type_name(name);
        }
        let deep = format!("{}u8{}", "a::B<".repeat(5000), ">".repeat(5000));
        assert!(rust_type_name(&deep).len() >= 100);
    }

    #[test]
    fn init_commands_quote_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sysroot = tmp.path().join("my tool\"chain`");
        let etc = sysroot.join("lib/rustlib/etc");
        std::fs::create_dir_all(&etc).unwrap();
        let commands = rust_init_commands(&sysroot);
        assert_eq!(commands.len(), 2, "no lldb_commands file: {commands:?}");
        assert!(commands[1].starts_with("?script exec(bytes.fromhex('") && !commands[1].contains('\n'), "the repair of the enums comes last");
        assert!(commands[0].starts_with("command script import \""), "{commands:?}");
        assert!(commands[0].contains("my tool\\\"chain\\`"), "{commands:?}");
        std::fs::write(etc.join("lldb_commands"), "").unwrap();
        let commands = rust_init_commands(&sysroot);
        assert!(commands[1].starts_with("command source -s true \"") && commands[1].ends_with("lldb_commands\""), "{commands:?}");
        assert!(commands[2].starts_with("?script"), "{commands:?}");
    }

    #[test]
    fn the_command_for_clashing_types() {
        assert_eq!(read_types_command(&crate::TypeClashes::default()), None);
        let command = read_types_command(&crate::TypeClashes { types: vec!["ast::Call".into(), "app::Leaf".into()], wrappers: vec!["ast::Expr::Call".into()] }).unwrap();
        let hex = command.strip_prefix("?script exec(bytes.fromhex('").and_then(|c| c.strip_suffix("').decode())")).unwrap();
        let code: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert_eq!(String::from_utf8(code).unwrap(), "if hasattr(lldb, 'harwex_read_types'): lldb.harwex_read_types(['ast::Call', 'app::Leaf'], ['ast::Expr::Call'])");
    }

    #[test]
    fn source_map_needs_the_sources() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(source_map(tmp.path(), "abc").is_empty());
        let library = tmp.path().join("lib/rustlib/src/rust/library");
        std::fs::create_dir_all(&library).unwrap();
        assert_eq!(source_map(tmp.path(), "abc"), [("/rustc/abc/library".to_string(), library)]);
        assert!(source_map(tmp.path(), "").is_empty());
    }
}
