//! Evaluates what a user types as Rust: paths, indexes, `len()`, arithmetic and comparisons.
//!
//! LLDB has no Rust. It reads an expression as C++, and then a wrong answer looks like a right
//! one: `pair.0` behind a reference is the number `.0`, and `list[1]` with a `&Vec` is the memory
//! after the `Vec`. So LLDB only looks up the first name of a path. The rest is done here, over
//! the children that the formatters give.
//!
//! Everything here blocks and runs on the session's queue thread.

use std::cmp::Ordering;

use ide_dap::{rust_type_name, EvalContext, Evaluated, Variable};

use super::values::{is_failed, target, Source};

pub const NO_CALLS: &str = "Calling Rust methods is not supported";
/// Fields of one struct that are looked at. An index asks for its item directly.
const FIELDS: usize = 300;
/// References in a row.
const MAX_POINTERS: usize = 8;

/// The frame an expression belongs to.
pub trait Frame: Source {
    fn lookup(&self, name: &str) -> Result<Evaluated, String>;
    /// The reference of the scope that holds the locals.
    fn locals(&self) -> Option<i64>;
    fn set(&self, container: i64, name: &str, value: &str) -> Result<(), String>;
}

pub struct SessionFrame<'a> {
    pub adapter: &'a ide_dap::Session,
    pub frame: i64,
}

impl Source for SessionFrame<'_> {
    fn children(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>, String> {
        self.adapter.children(reference, start, count)
    }
}

impl Frame for SessionFrame<'_> {
    fn lookup(&self, name: &str) -> Result<Evaluated, String> {
        self.adapter.evaluate(name, Some(self.frame), EvalContext::Watch).map_err(|e| e.to_string())
    }

    fn locals(&self) -> Option<i64> {
        self.adapter.scopes(self.frame).ok()?.into_iter().find(|s| s.name == "Locals").map(|s| s.reference)
    }

    fn set(&self, container: i64, name: &str, value: &str) -> Result<(), String> {
        self.adapter.set_variable(container, name, value).map(drop).map_err(|e| e.to_string())
    }
}

/// A value of the program, or one that was computed here.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i128),
    Float(f64),
    Bool(bool),
    Char(char),
    Text(String),
    /// A struct, a list, an enum: it can be shown, and a variant without fields compared.
    /// With the reference of what holds it.
    Variable(Variable, i64),
    /// `Mode::Slow`, which is only a name here.
    Name(Vec<String>),
}

/// The result of an expression.
#[derive(Clone, Debug)]
pub struct Answer {
    pub variable: Variable,
    /// The program's memory changed.
    pub assigned: bool,
}

pub fn evaluate(frame: &dyn Frame, text: &str, may_assign: bool) -> Result<Answer, String> {
    let tokens = lex(text)?;
    if tokens.is_empty() {
        return Err("There is nothing to evaluate".into());
    }
    if let Some(at) = tokens.iter().position(|t| *t == Token::Op("=")) {
        if !may_assign {
            return Err("A watch cannot change a value".into());
        }
        let mut left = Parser { frame, tokens: &tokens[..at], at: 0 };
        let Value::Variable(variable, container) = left.place()? else { return Err("Only a variable or a field can be set".into()) };
        left.end()?;
        set(frame, container, &variable, &text_after_assignment(text))?;
        let mut again = Parser { frame, tokens: &tokens[..at], at: 0 };
        return Ok(Answer { variable: again.place()?.into_variable(), assigned: true });
    }
    let mut parser = Parser { frame, tokens: &tokens, at: 0 };
    let value = parser.binary(0)?;
    parser.end()?;
    Ok(Answer { variable: value.into_variable(), assigned: false })
}

/// The part after the first `=`, which `lex` has found to be an assignment.
fn text_after_assignment(text: &str) -> String {
    text.split_once('=').map(|(_, right)| right.to_string()).unwrap_or_default()
}

/// Set Value of something in `container`, where 0 stands for a local: `text` is an expression too, so `'ж'`, `0xff` and `count + 1` all work.
pub fn set(frame: &dyn Frame, container: i64, variable: &Variable, text: &str) -> Result<(), String> {
    let raw = variable.type_name.as_deref().unwrap_or_default();
    let tokens = lex(text)?;
    let mut parser = Parser { frame, tokens: &tokens, at: 0 };
    let value = parser.binary(0)?.scalar();
    parser.end()?;
    let value = literal(raw, &value)?;
    let container = match container {
        0 => frame.locals().ok_or("There are no variables here")?,
        other => other,
    };
    frame.set(container, &variable.name, &value).map_err(|e| first_line(&e))
}

/// The value as LLDB reads it for the type `raw`.
fn literal(raw: &str, value: &Value) -> Result<String, String> {
    let name = rust_type_name(raw);
    let wrong = || Err(format!("This is not a value of the type {name}"));
    match (raw, value) {
        ("bool", Value::Bool(b)) => Ok(b.to_string()),
        ("char32_t", Value::Char(c)) => Ok(u32::from(*c).to_string()),
        ("float" | "double", Value::Float(f)) => Ok(format!("{f:?}")),
        ("float" | "double", Value::Int(n)) => Ok(n.to_string()),
        ("bool" | "char32_t" | "float" | "double", _) => wrong(),
        (_, Value::Int(n)) => match bounds(raw) {
            Some((low, high)) if (low..=high).contains(n) => Ok(n.to_string()),
            Some((low, high)) => Err(format!("{name} goes from {low} to {high}")),
            None => Err("Only numbers, bool and char can be set".into()),
        },
        _ if bounds(raw).is_some() => wrong(),
        _ => Err("Only numbers, bool and char can be set".into()),
    }
}

/// The range of an integer type, by LLDB's name or by Rust's.
fn bounds(name: &str) -> Option<(i128, i128)> {
    let (bits, signed) = match name {
        "char" | "signed char" | "i8" => (8, true),
        "unsigned char" | "u8" => (8, false),
        "short" | "i16" => (16, true),
        "unsigned short" | "u16" => (16, false),
        "int" | "i32" => (32, true),
        "unsigned int" | "u32" => (32, false),
        "long" | "long long" | "i64" | "isize" => (64, true),
        "unsigned long" | "unsigned long long" | "u64" | "usize" => (64, false),
        "__int128" | "i128" => (128, true),
        // The upper half is out of reach of the arithmetic here.
        "unsigned __int128" | "u128" => return Some((0, i128::MAX)),
        _ => return None,
    };
    Some(match (bits, signed) {
        (128, _) => (i128::MIN, i128::MAX),
        (_, true) => (-(1 << (bits - 1)), (1 << (bits - 1)) - 1),
        (_, false) => (0, (1 << bits) - 1),
    })
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().trim_start_matches("error: ").to_string()
}

impl Value {
    /// The number, the bool, the char or the text in a variable. Others stay a variable.
    fn scalar(self) -> Value {
        let Value::Variable(v, _) = &self else { return self };
        let raw = v.type_name.as_deref().unwrap_or_default();
        let number = || v.value.parse::<i128>().ok().map(Value::Int);
        let found = match raw {
            _ if is_failed(&v.value) => None,
            "bool" => v.value.parse().ok().map(Value::Bool),
            "char32_t" => super::values::scalar(&v.value, raw).and_then(|t| unquote(&t)).map(Value::Char),
            "float" | "double" => v.value.parse().ok().map(Value::Float),
            _ if bounds(raw).is_some() => number().or_else(|| super::values::scalar(&v.value, raw)?.parse().ok().map(Value::Int)),
            _ if super::values::is_text(raw) => v.value.strip_prefix('"').and_then(|t| t.strip_suffix('"')).map(|t| Value::Text(t.to_string())),
            _ => None,
        };
        found.unwrap_or(self)
    }

    fn into_variable(self) -> Variable {
        let (value, raw) = match self {
            Value::Variable(v, _) => return v,
            Value::Int(n) => (n.to_string(), None),
            // `5.0` and not `5`.
            Value::Float(f) => (format!("{f:?}"), Some("double")),
            Value::Bool(b) => (b.to_string(), Some("bool")),
            Value::Char(c) => (format!("U'{c}'"), Some("char32_t")),
            Value::Text(t) => (format!("\"{t}\""), Some("&str")),
            Value::Name(path) => (path.join("::"), None),
        };
        Variable { value, type_name: raw.map(str::to_string), ..Default::default() }
    }
}

fn unquote(text: &str) -> Option<char> {
    let inner = text.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut chars = inner.chars();
    let first = chars.next()?;
    match (first, chars.next()) {
        (c, None) => Some(c),
        ('\\', Some(c)) => Some(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '0' => '\0',
            c => c,
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Words

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Name(String),
    Value(Value),
    Op(&'static str),
}

const OPS: [&str; 30] = ["<<", ">>", "&&", "||", "==", "!=", "<=", ">=", "::", "..", "+=", "-=", "*=", "/=", "=", "<", ">", "+", "-", "*", "/", "%", "&", "|", "^", "!", ".", "(", ")", "["];

fn lex(text: &str) -> Result<Vec<Token>, String> {
    let mut out: Vec<Token> = Vec::new();
    let mut rest = text.trim_start();
    while let Some(c) = rest.chars().next() {
        let used;
        if c.is_alphabetic() || c == '_' {
            used = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
            out.push(match &rest[..used] {
                "true" => Token::Value(Value::Bool(true)),
                "false" => Token::Value(Value::Bool(false)),
                name => Token::Name(name.into()),
            });
        } else if c.is_ascii_digit() {
            // `pair.0.1` has two fields and no number.
            let field = out.last() == Some(&Token::Op("."));
            let (token, n) = number(rest, field)?;
            used = n;
            out.push(token);
        } else if c == '"' {
            let end = rest[1..].find('"').ok_or("The string does not end")? + 1;
            out.push(Token::Value(Value::Text(rest[1..end].to_string())));
            used = end + 1;
        } else if c == '\'' {
            let skip = if rest[1..].starts_with('\\') { 3 } else { 1 };
            let end = rest.char_indices().skip(skip).find(|(i, c)| *i > 1 && *c == '\'').map(|(i, _)| i).ok_or("The char does not end")?;
            out.push(Token::Value(Value::Char(unquote(&rest[..=end]).ok_or("This is not a char")?)));
            used = end + 1;
        } else if let Some(op) = OPS.iter().chain(&["]"]).find(|op| rest.starts_with(**op)) {
            out.push(Token::Op(op));
            used = op.len();
        } else {
            return Err(format!("`{c}` is not supported here"));
        }
        rest = rest[used..].trim_start();
    }
    Ok(out)
}

fn number(text: &str, field: bool) -> Result<(Token, usize), String> {
    let digits = |s: &str, radix: u32| s.find(|c: char| !c.is_digit(radix) && c != '_').unwrap_or(s.len());
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if let Some(body) = text.strip_prefix(prefix) {
            let n = digits(body, radix);
            let value = i128::from_str_radix(&body[..n].replace('_', ""), radix).map_err(|e| e.to_string())?;
            return Ok((Token::Value(Value::Int(value)), 2 + n + suffix(&body[n..])));
        }
    }
    let mut end = digits(text, 10);
    let mut float = false;
    if !field {
        let after = &text[end..];
        if after.starts_with('.') && !after.starts_with("..") && !after[1..].starts_with(|c: char| c.is_alphabetic()) {
            float = true;
            end += 1 + digits(&after[1..], 10);
        }
    }
    let plain = text[..end].replace('_', "");
    let value = if float { Value::Float(plain.parse().map_err(|_| "This is not a number")?) } else { Value::Int(plain.parse().map_err(|_| "This number is too big")?) };
    let extra = if field { 0 } else { suffix(&text[end..]) };
    let value = match value {
        Value::Int(n) if text[end..end + extra].starts_with('f') => Value::Float(n as f64),
        v => v,
    };
    Ok((Token::Value(value), end + extra))
}

/// The length of `u32` in `5u32`.
fn suffix(text: &str) -> usize {
    let n = text.find(|c: char| !c.is_alphanumeric()).unwrap_or(text.len());
    let known = bounds(&text[..n]).is_some() || matches!(&text[..n], "f32" | "f64");
    if known && text.starts_with(|c: char| c.is_ascii_alphabetic()) {
        n
    } else {
        0
    }
}

// ---------------------------------------------------------------------------------------------
// Grammar

struct Parser<'a> {
    frame: &'a dyn Frame,
    tokens: &'a [Token],
    at: usize,
}

/// Binary operators, the weakest first.
const LEVELS: [&[&str]; 8] = [&["||"], &["&&"], &["==", "!=", "<", ">", "<=", ">="], &["|"], &["^"], &["&"], &["<<", ">>"], &["+", "-"]];

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn take(&mut self, op: &str) -> bool {
        let found = matches!(self.peek(), Some(Token::Op(o)) if *o == op);
        self.at += usize::from(found);
        found
    }

    fn end(&self) -> Result<(), String> {
        match self.peek() {
            None => Ok(()),
            Some(Token::Op("(" | "!")) => Err(NO_CALLS.into()),
            Some(Token::Op(op)) => Err(format!("`{op}` is not supported here")),
            Some(Token::Name(n)) => Err(format!("`{n}` is not expected here")),
            Some(Token::Value(_)) => Err("An operator is missing".into()),
        }
    }

    fn binary(&mut self, level: usize) -> Result<Value, String> {
        let Some(ops) = LEVELS.get(level) else { return self.product() };
        let mut left = self.binary(level + 1)?;
        while let Some(op) = ops.iter().find(|op| self.take(op)) {
            // Rust does not read the right side here, and it can be a value that does not exist.
            if let (&"&&" | &"||", Value::Bool(b)) = (op, left.clone().scalar()) {
                let right = self.binary(level + 1);
                left = if b == (*op == "||") { Value::Bool(b) } else { apply(op, left, right?)? };
                continue;
            }
            let right = self.binary(level + 1)?;
            left = apply(op, left, right)?;
        }
        Ok(left)
    }

    fn product(&mut self) -> Result<Value, String> {
        let mut left = self.cast()?;
        while let Some(op) = ["*", "/", "%"].into_iter().find(|op| self.take(op)) {
            let right = self.cast()?;
            left = apply(op, left, right)?;
        }
        Ok(left)
    }

    fn cast(&mut self) -> Result<Value, String> {
        let mut value = self.unary()?;
        while self.peek() == Some(&Token::Name("as".into())) {
            self.at += 1;
            let Some(Token::Name(to)) = self.peek().cloned() else { return Err("A type is missing after `as`".into()) };
            self.at += 1;
            value = cast(value.scalar(), &to)?;
        }
        Ok(value)
    }

    fn unary(&mut self) -> Result<Value, String> {
        if self.take("-") {
            return match self.unary()?.scalar() {
                Value::Int(n) => Ok(Value::Int(-n)),
                Value::Float(f) => Ok(Value::Float(-f)),
                _ => Err("`-` needs a number".into()),
            };
        }
        if self.take("!") {
            return match self.unary()?.scalar() {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                _ => Err("`!` needs a bool".into()),
            };
        }
        // `&x` shows what `x` shows, as a reference does everywhere in this window.
        if self.take("&") {
            if self.peek() == Some(&Token::Name("mut".into())) {
                self.at += 1;
            }
            return self.unary();
        }
        self.place()
    }

    /// `*a`, `a.b[1].0`, a literal, or something in brackets.
    fn place(&mut self) -> Result<Value, String> {
        if self.take("*") {
            return match self.unary()? {
                Value::Variable(v, _) => {
                    let (v, container) = self.pointee(&v)?.ok_or("This is not a reference")?;
                    Ok(Value::Variable(v, container))
                }
                _ => Err("This is not a reference".into()),
            };
        }
        let mut value = if self.take("(") {
            let inner = self.binary(0)?;
            if !self.take(")") {
                self.end()?;
                return Err("`)` is missing".into());
            }
            inner
        } else {
            self.first()?
        };
        loop {
            if self.take(".") {
                let name = match self.peek().cloned() {
                    Some(Token::Name(n)) => n,
                    Some(Token::Value(Value::Int(n))) => n.to_string(),
                    _ => return Err("A field is missing after `.`".into()),
                };
                self.at += 1;
                if self.peek() == Some(&Token::Op("(")) {
                    self.at += 1;
                    if !["len", "is_empty"].contains(&name.as_str()) || !self.take(")") {
                        return Err(NO_CALLS.into());
                    }
                    let length = self.length(value)?;
                    value = if name == "len" { Value::Int(length) } else { Value::Bool(length == 0) };
                } else {
                    value = self.field(value, &name)?;
                }
            } else if self.take("[") {
                let index = self.binary(0)?.scalar();
                if !self.take("]") {
                    return Err("`]` is missing".into());
                }
                value = self.item(value, index)?;
            } else {
                return Ok(value);
            }
        }
    }

    fn first(&mut self) -> Result<Value, String> {
        let token = self.peek().cloned();
        self.at += 1;
        match token {
            Some(Token::Value(v)) => Ok(v),
            Some(Token::Name(name)) => {
                let mut path = vec![name];
                while self.take("::") {
                    let Some(Token::Name(next)) = self.peek().cloned() else { return Err("A name is missing after `::`".into()) };
                    self.at += 1;
                    path.push(next);
                }
                if matches!(self.peek(), Some(Token::Op("(" | "!"))) {
                    return Err(NO_CALLS.into());
                }
                let name = path.join("::");
                match self.frame.lookup(&name) {
                    Ok(found) => Ok(Value::Variable(
                        Variable { name, value: found.value, type_name: found.type_name, reference: found.reference, named: found.named, indexed: found.indexed, evaluate_name: None },
                        0,
                    )),
                    // `Mode::Slow`: a variant to compare with.
                    Err(_) if path.len() > 1 => Ok(Value::Name(path)),
                    Err(_) => Err(format!("There is no `{name}` here")),
                }
            }
            Some(Token::Op(op)) => Err(format!("A value is missing before `{op}`")),
            None => Err("The expression is not complete".into()),
        }
    }

    /// What a pointer points to, and the reference that holds it. `None` when it is no pointer.
    fn pointee(&self, v: &Variable) -> Result<Option<(Variable, i64)>, String> {
        if !v.type_name.as_deref().is_some_and(|t| t.ends_with('*')) {
            return Ok(None);
        }
        let children = self.frame.children(v.reference, 0, 2)?;
        target(v, &children).map(|t| Some((t, v.reference))).ok_or_else(|| "The reference cannot be read".to_string())
    }

    fn behind_pointers(&self, value: Value) -> Result<Variable, String> {
        let Value::Variable(mut v, _) = value else { return Err("This value has no fields".into()) };
        for _ in 0..MAX_POINTERS {
            match self.pointee(&v)? {
                Some((next, _)) => v = next,
                None => break,
            }
        }
        match is_failed(&v.value) {
            true => Err("The value cannot be read".into()),
            false => Ok(v),
        }
    }

    fn field(&self, value: Value, name: &str) -> Result<Value, String> {
        let mut v = self.behind_pointers(value)?;
        // Rc, Arc and the guards of a lock lead to what they hold, like in Rust.
        for _ in 0..MAX_POINTERS {
            let children = if v.reference == 0 { Vec::new() } else { self.frame.children(v.reference, 0, FIELDS)? };
            if let Some(found) = children.iter().find(|c| c.name == name || c.name.strip_prefix("__") == Some(name)) {
                return Ok(Value::Variable(found.clone(), v.reference));
            }
            let raw = v.type_name.clone().unwrap_or_default();
            let holder = ["alloc::rc::Rc<", "alloc::sync::Arc<"].iter().any(|p| raw.starts_with(p));
            match children.into_iter().find(|c| holder && (c.name == "value" || c.name == "data")) {
                Some(inner) => v = self.behind_pointers(Value::Variable(inner, v.reference))?,
                None => return Err(format!("{} has no field `{name}`", rust_type_name(&raw))),
            }
        }
        Err(format!("There is no field `{name}`"))
    }

    fn item(&self, value: Value, index: Value) -> Result<Value, String> {
        let v = self.behind_pointers(value)?;
        let raw = v.type_name.clone().unwrap_or_default();
        let list = raw.ends_with(']') || raw.starts_with("alloc::vec::Vec<") || raw.starts_with("alloc::collections::vec_deque::VecDeque<");
        if !list {
            return Err(format!("{} has no items to index", rust_type_name(&raw)));
        }
        let Value::Int(n) = index else { return Err("The index is not a number".into()) };
        let none = || format!("There is no item {n}");
        let start = usize::try_from(n).map_err(|_| none())?;
        let found = self.frame.children(v.reference, start, 1)?.into_iter().next();
        found.filter(|c| c.name == format!("[{n}]")).map(|c| Value::Variable(c, v.reference)).ok_or_else(none)
    }

    fn length(&self, value: Value) -> Result<i128, String> {
        if let Value::Text(t) = &value {
            return Ok(t.len() as i128);
        }
        let v = self.behind_pointers(value)?;
        let raw = v.type_name.as_deref().unwrap_or_default();
        let counted = |v: &Variable| v.value.strip_prefix("size=").and_then(|n| n.parse().ok()).or(v.indexed.map(|n| n as i128));
        let unknown = || "The length is not known".to_string();
        if super::values::is_text(raw) {
            // LLDB gives no count for an empty text.
            return Ok(if v.value == "\"\"" { 0 } else { v.indexed.ok_or_else(unknown)? as i128 });
        }
        if let Some(n) = raw.strip_suffix(']').and_then(|r| r.rsplit('[').next()).and_then(|n| n.parse().ok()) {
            return Ok(n);
        }
        if raw.contains("::BTreeMap<") || raw.contains("::BTreeSet<") {
            let map = if raw.contains("::BTreeSet<") && !raw.contains("::BTreeMap<") { self.field(Value::Variable(v.clone(), 0), "map")? } else { Value::Variable(v.clone(), 0) };
            return match self.field(map, "length")?.scalar() {
                Value::Int(n) => Ok(n),
                _ => Err(unknown()),
            };
        }
        let list = raw.ends_with(']') || ["Vec<", "VecDeque<", "HashMap<", "HashSet<"].iter().any(|n| raw.split('<').next().is_some_and(|p| p.ends_with(&format!("::{}", n.trim_end_matches('<')))));
        if !list {
            return Err(NO_CALLS.into());
        }
        // A slice that is empty has no children to count either.
        counted(&v).or_else(|| (v.reference == 0).then_some(0)).ok_or_else(unknown)
    }
}

fn cast(value: Value, to: &str) -> Result<Value, String> {
    let wrong = || Err(format!("This cannot be cast to {to}"));
    let n = match value {
        Value::Int(n) => n,
        Value::Bool(b) => i128::from(b),
        Value::Char(c) => i128::from(u32::from(c)),
        Value::Float(f) => match (to, bounds(to)) {
            ("f32", _) => return Ok(Value::Float(f64::from(f as f32))),
            ("f64", _) => return Ok(Value::Float(f)),
            // `as` stops at the ends of the type.
            (_, Some((low, high))) => return Ok(Value::Int((f as i128).clamp(low, high))),
            _ => return wrong(),
        },
        _ => return wrong(),
    };
    match to {
        "f32" => return Ok(Value::Float(f64::from(n as f32))),
        "f64" => return Ok(Value::Float(n as f64)),
        "char" => return u8::try_from(n).map(|b| Value::Char(b.into())).or_else(|_| wrong()),
        "i128" | "u128" => return Ok(Value::Int(n)),
        _ => {}
    }
    let Some((low, high)) = bounds(to) else { return wrong() };
    // Only the low bits stay.
    Ok(Value::Int((n - low).rem_euclid(high - low + 1) + low))
}

fn apply(op: &str, left: Value, right: Value) -> Result<Value, String> {
    use Value::{Bool, Char, Float, Int, Name, Text, Variable};
    let (left, right) = (left.scalar(), right.scalar());
    let order = match (&left, &right) {
        (Int(a), Int(b)) => Some(a.cmp(b)),
        (Float(a), Float(b)) => a.partial_cmp(b),
        (Float(a), Int(b)) => a.partial_cmp(&(*b as f64)),
        (Int(a), Float(b)) => (*a as f64).partial_cmp(b),
        (Char(a), Char(b)) => Some(a.cmp(b)),
        (Text(a), Text(b)) => Some(a.cmp(b)),
        (Bool(a), Bool(b)) => Some(a.cmp(b)),
        // A variant without fields shows as its name.
        (Variable(v, _), Name(path)) | (Name(path), Variable(v, _)) if ["==", "!="].contains(&op) => {
            let name = path.last().map(String::as_str).unwrap_or_default();
            let shown = v.value.split(['(', '{', ' ']).next().unwrap_or_default();
            if is_failed(&v.value) || v.value.contains('(') || v.value.contains('{') && shown == name {
                return Err("Only a variant without fields can be compared".into());
            }
            Some(if shown == name { Ordering::Equal } else { Ordering::Less })
        }
        _ if ["==", "!=", "<", ">", "<=", ">="].contains(&op) => return Err("These values cannot be compared".into()),
        _ => None,
    };
    // `None` with two floats is a NaN, where only `!=` holds.
    match op {
        "==" => return Ok(Bool(order == Some(Ordering::Equal))),
        "!=" => return Ok(Bool(order != Some(Ordering::Equal))),
        "<" => return Ok(Bool(order == Some(Ordering::Less))),
        ">" => return Ok(Bool(order == Some(Ordering::Greater))),
        "<=" => return Ok(Bool(matches!(order, Some(Ordering::Less | Ordering::Equal)))),
        ">=" => return Ok(Bool(matches!(order, Some(Ordering::Greater | Ordering::Equal)))),
        _ => {}
    }
    let float = |a: f64, b: f64| match op {
        "+" => Ok(Float(a + b)),
        "-" => Ok(Float(a - b)),
        "*" => Ok(Float(a * b)),
        "/" => Ok(Float(a / b)),
        "%" => Ok(Float(a % b)),
        _ => Err(format!("`{op}` needs whole numbers")),
    };
    match (left, right) {
        (Bool(a), Bool(b)) => match op {
            "&&" | "&" => Ok(Bool(a && b)),
            "||" | "|" => Ok(Bool(a || b)),
            "^" => Ok(Bool(a ^ b)),
            _ => Err(format!("`{op}` needs numbers")),
        },
        (Int(a), Int(b)) => {
            let shift = || u32::try_from(b).ok();
            let result = match op {
                "+" => a.checked_add(b),
                "-" => a.checked_sub(b),
                "*" => a.checked_mul(b),
                "/" | "%" if b == 0 => return Err("Division by zero".into()),
                "/" => a.checked_div(b),
                "%" => a.checked_rem(b),
                "&" => Some(a & b),
                "|" => Some(a | b),
                "^" => Some(a ^ b),
                "<<" => shift().and_then(|n| a.checked_shl(n)),
                ">>" => shift().and_then(|n| a.checked_shr(n)),
                _ => return Err(format!("`{op}` needs two bools")),
            };
            result.map(Int).ok_or_else(|| "The number is too big".into())
        }
        (Float(a), Float(b)) => float(a, b),
        (Float(a), Int(b)) => float(a, b as f64),
        (Int(a), Float(b)) => float(a as f64, b),
        _ => Err(format!("`{op}` needs numbers")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// Names and children as the real adapter gives them, from both kinds of formatters.
    #[derive(Default)]
    struct Table {
        names: HashMap<&'static str, Variable>,
        children: HashMap<i64, Vec<Variable>>,
        set: RefCell<Vec<(i64, String, String)>>,
    }

    impl Source for Table {
        fn children(&self, reference: i64, start: usize, count: usize) -> Result<Vec<Variable>, String> {
            self.children.get(&reference).map(|v| v.iter().skip(start).take(count).cloned().collect()).ok_or_else(|| format!("no reference {reference}"))
        }
    }

    impl Frame for Table {
        fn lookup(&self, name: &str) -> Result<Evaluated, String> {
            let v = self.names.get(name).ok_or("error: use of undeclared identifier")?;
            Ok(Evaluated { value: v.value.clone(), type_name: v.type_name.clone(), reference: v.reference, named: v.named, indexed: v.indexed })
        }
        fn locals(&self) -> Option<i64> {
            Some(50)
        }
        fn set(&self, container: i64, name: &str, value: &str) -> Result<(), String> {
            self.set.borrow_mut().push((container, name.into(), value.into()));
            Ok(())
        }
    }

    fn var(name: &str, value: &str, raw: &str, reference: i64) -> Variable {
        Variable { name: name.into(), value: value.into(), type_name: Some(raw.into()), reference, ..Default::default() }
    }

    fn table() -> Table {
        let mut t = Table::default();
        let text = |name: &str, value: &str| Variable { indexed: (value != "\"\"").then(|| value.len() - 2), ..var(name, value, "alloc::string::String", 90) };
        for v in [
            var("n", "5", "unsigned int", 0),
            var("byte", "'A'", "unsigned char", 0),
            var("letter", "U+0x0000044f U'я'", "char32_t", 0),
            var("on", "true", "bool", 0),
            var("ratio", "2.5", "double", 0),
            var("mode", "Slow", "app::Mode", 0),
            var("lost", "<unknown variant>", "app::Mode", 0),
            // A reference, old and new.
            var("old", "0x000000016f", "app::P *", 1),
            var("new", "0x000000016f {}", "app::P *", 3),
            var("list", "size=3", "alloc::vec::Vec<unsigned int, alloc::alloc::Global>", 5),
            var("lists", "0x000000016f size=1", "alloc::vec::Vec<unsigned int, alloc::alloc::Global> *", 6),
            var("array", "unsigned int[2] @ 0x1", "unsigned int[2]", 5),
            var("tree", "{}", "alloc::collections::btree::map::BTreeMap<int, int>", 7),
            var("rc", "strong=1, weak=0", "alloc::rc::Rc<app::P, alloc::alloc::Global>", 8),
            text("empty", "\"\""),
            text("word", "\"жук\""),
        ] {
            let name: &'static str = Box::leak(v.name.clone().into_boxed_str());
            t.names.insert(name, v);
        }
        t.children.insert(1, vec![var("*old", "app::P @ 0x16f", "app::P", 2)]);
        t.children.insert(2, vec![var("x", "8", "int", 0), text("name", "\"nm\""), var("pair", "(1, 2)", "(u8, u8)", 4)]);
        t.children.insert(3, vec![var("__0", "3", "unsigned char", 0), var("x", "9", "int", 0)]);
        t.children.insert(4, vec![var("0", "'\\x01'", "unsigned char", 0), var("1", "'\\x02'", "unsigned char", 0)]);
        t.children.insert(5, (1..=3).map(|i| var(&format!("[{}]", i - 1), &(i * 10).to_string(), "unsigned int", 0)).collect());
        t.children.insert(6, vec![var("*lists", "size=3", "alloc::vec::Vec<unsigned int, alloc::alloc::Global>", 5)]);
        t.children.insert(7, vec![var("root", "x", "R", 0), var("length", "4", "unsigned long", 0)]);
        t.children.insert(8, vec![var("value", "app::P @ 0x16f", "app::P", 2)]);
        t
    }

    fn eval(text: &str) -> String {
        match evaluate(&table(), text, false) {
            Ok(a) => a.variable.value,
            Err(e) => format!("! {e}"),
        }
    }

    #[test]
    fn paths_follow_references_like_rust() {
        for (text, want) in [
            ("old.x", "8"),
            ("old.pair.1", "'\\x02'"),
            ("new.0", "3"),
            ("new.x", "9"),
            ("list[1]", "20"),
            ("lists[2]", "30"),
            ("lists[n - 4]", "20"),
            ("(*lists)[0]", "10"),
            ("&old.x", "8"),
            ("rc.x", "8"),
            ("*old", "app::P @ 0x16f"),
        ] {
            assert_eq!(eval(text), want, "{text}");
        }
    }

    #[test]
    fn lengths() {
        for (text, want) in [("list.len()", "3"), ("lists.len()", "3"), ("array.len()", "2"), ("word.len()", "6"), ("empty.len()", "0"), ("empty.is_empty()", "true"), ("old.name.is_empty()", "false"), ("tree.len()", "4"), ("list.len() > 2", "true")] {
            assert_eq!(eval(text), want, "{text}");
        }
    }

    #[test]
    fn operators() {
        for (text, want) in [
            ("n + 1", "6"),
            ("n * 2 + 1 == 11 && on", "true"),
            ("n - 2 - 1", "2"),
            ("!on || n >= 5", "true"),
            ("byte == 65", "true"),
            ("letter == 'я'", "true"),
            ("old.name == \"nm\"", "true"),
            ("mode == Mode::Slow", "true"),
            ("mode != app::Mode::Slow", "false"),
            ("ratio * 2", "5.0"),
            ("300 as u8", "44"),
            ("-1 as u32", "4294967295"),
            ("letter as u32", "1103"),
            ("0xff & 0b1111", "15"),
            ("1_000u64 / 3", "333"),
            ("'a' as u8 + 1", "98"),
            ("on || nope", "true"),
            ("1 == 1.0", "true"),
        ] {
            assert_eq!(eval(text), want, "{text}");
        }
    }

    #[test]
    fn what_it_refuses() {
        for (text, want) in [
            ("old.go()", NO_CALLS),
            ("old.go(1)", NO_CALLS),
            ("list.iter()", NO_CALLS),
            ("old.len()", NO_CALLS),
            ("work(n)", NO_CALLS),
            ("vec![1]", NO_CALLS),
            ("nope", "There is no `nope` here"),
            ("old.nope", "app::P has no field `nope`"),
            ("list[9]", "There is no item 9"),
            ("n n", "`n` is not expected here"),
            ("n +", "The expression is not complete"),
            ("old == 1", "These values cannot be compared"),
            ("mode + 1", "`+` needs numbers"),
            ("lost == Mode::Slow", "Only a variant without fields can be compared"),
            ("n / 0", "Division by zero"),
            ("n = 1", "A watch cannot change a value"),
            ("n; 1", "`;` is not supported here"),
            ("", "There is nothing to evaluate"),
        ] {
            assert_eq!(eval(text), format!("! {want}"), "{text}");
        }
    }

    #[test]
    fn values_are_set_in_the_form_lldb_reads() {
        let t = table();
        let set = |name: &str, raw: &str, text: &str| set(&t, 7, &var(name, "", raw, 0), text);
        for (raw, text, value) in [("char32_t", "'ж'", "1078"), ("bool", "false", "false"), ("unsigned char", "'A' as u8", "65"), ("double", "1", "1"), ("int", "-9", "-9"), ("unsigned int", "n + 1", "6")] {
            set("v", raw, text).unwrap();
            assert_eq!(t.set.borrow_mut().pop().unwrap(), (7, "v".into(), value.to_string()), "{raw} {text}");
        }
        assert_eq!(set("v", "unsigned char", "256"), Err("u8 goes from 0 to 255".into()));
        assert_eq!(set("v", "int", "true"), Err("This is not a value of the type i32".into()));
        assert_eq!(set("v", "app::Mode", "1"), Err("Only numbers, bool and char can be set".into()));
        assert!(t.set.borrow().is_empty());
        // An assignment goes the same way.
        assert!(evaluate(&t, "old.x = 3", true).unwrap().assigned);
        assert_eq!(t.set.borrow_mut().pop().unwrap(), (2, "x".into(), "3".into()));
        evaluate(&t, "n = n * 2", true).unwrap();
        assert_eq!(t.set.borrow_mut().pop().unwrap(), (50, "n".into(), "10".into()));
        assert!(evaluate(&t, "1 = 3", true).is_err());
    }
}
