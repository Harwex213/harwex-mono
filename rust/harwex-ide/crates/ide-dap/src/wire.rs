//! DAP JSON to our types and back. This is the only place that knows the wire's positions:
//! lines count from 1, and columns count from 1 in UTF-8 bytes (LLDB passes on the columns that
//! rustc wrote into the debug info).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::{BreakpointStatus, Evaluated, Event, Scope, SourceBreakpoint, StackFrame, Thread, Variable};

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn count(v: &Value) -> Option<usize> {
    v.as_u64().map(|n| n as usize)
}

/// 0 means "no line": LLDB sends it for code without debug info.
fn line(v: &Value) -> Option<usize> {
    count(v)?.checked_sub(1)
}

/// The items of an array that is missing in a sloppy answer.
pub(crate) fn items<T>(v: &Value, convert: impl FnMut(&Value) -> T) -> Vec<T> {
    v.as_array().map(|a| a.iter().map(convert).collect()).unwrap_or_default()
}

pub(crate) fn source_breakpoint(b: &SourceBreakpoint) -> Value {
    let mut out = json!({"line": b.line + 1});
    for (key, value) in [("condition", &b.condition), ("hitCondition", &b.hit_condition), ("logMessage", &b.log_message)] {
        if let Some(value) = value {
            out[key] = json!(value);
        }
    }
    out
}

pub(crate) fn breakpoint_status(v: &Value) -> BreakpointStatus {
    BreakpointStatus {
        id: v["id"].as_i64(),
        verified: v["verified"].as_bool().unwrap_or(false),
        line: line(&v["line"]),
        message: text(&v["message"]),
    }
}

pub(crate) fn thread(v: &Value) -> Thread {
    Thread { id: v["id"].as_i64().unwrap_or_default(), name: string(&v["name"]) }
}

pub(crate) fn scope(v: &Value) -> Scope {
    Scope {
        name: string(&v["name"]),
        reference: v["variablesReference"].as_i64().unwrap_or_default(),
        expensive: v["expensive"].as_bool().unwrap_or(false),
    }
}

pub(crate) fn variable(v: &Value) -> Variable {
    Variable {
        name: string(&v["name"]),
        value: string(&v["value"]),
        type_name: text(&v["type"]),
        reference: v["variablesReference"].as_i64().unwrap_or_default(),
        named: count(&v["namedVariables"]),
        indexed: count(&v["indexedVariables"]),
        evaluate_name: text(&v["evaluateName"]),
    }
}

/// `value_key` is `result` for `evaluate` and `value` for `setVariable`.
pub(crate) fn evaluated(v: &Value, value_key: &str) -> Evaluated {
    Evaluated {
        // lldb-dap answers `setVariable` with `result`, against the specification.
        value: text(&v[value_key]).unwrap_or_else(|| string(&v["result"])),
        type_name: text(&v["type"]),
        reference: v["variablesReference"].as_i64().unwrap_or_default(),
        named: count(&v["namedVariables"]),
        indexed: count(&v["indexedVariables"]),
    }
}

/// The source files of one stack trace. Each is read once, to count the chars of a column.
#[derive(Default)]
pub(crate) struct Sources {
    files: HashMap<PathBuf, (PathBuf, Option<String>)>,
}

impl Sources {
    fn get(&mut self, path: &str) -> &(PathBuf, Option<String>) {
        self.files.entry(PathBuf::from(path)).or_insert_with_key(|path| {
            let text = std::fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
            (ide_lsp::canonical(path), text)
        })
    }
}

pub(crate) fn stack_frame(v: &Value, sources: &mut Sources) -> StackFrame {
    let line = line(&v["line"]);
    // A source without a path is generated text (disassembly), which only the adapter has.
    // `/rustc/...` is a compiled path on every system, and Windows calls it relative.
    let source = v["source"]["path"].as_str().filter(|p| p.starts_with('/') || Path::new(p).is_absolute()).map(|p| sources.get(p));
    let column = count(&v["column"]).and_then(|c| c.checked_sub(1)).map(|bytes| {
        let row = source.and_then(|(_, text)| text.as_deref()?.lines().nth(line?));
        row.map_or(bytes, |row| chars_before(row, bytes))
    });
    StackFrame {
        id: v["id"].as_i64().unwrap_or_default(),
        name: string(&v["name"]),
        path: source.map(|(path, _)| path.clone()),
        line,
        column: line.and(column),
    }
}

/// How many chars start before byte `bytes` of `row`.
fn chars_before(row: &str, bytes: usize) -> usize {
    row.char_indices().take_while(|(at, _)| *at < bytes).count()
}

/// While `lldb-dap` loads the program it calls each breakpoint unverified for a moment, with
/// the invalid address, and never takes that back. The breakpoint works all the same, so the
/// answer to `setBreakpoints` stays the truth.
fn is_loading(breakpoint: &Value) -> bool {
    breakpoint["verified"] == false && breakpoint["instructionReference"].as_str().is_some_and(|a| a.eq_ignore_ascii_case("0xffffffffffffffff"))
}

/// The session kills this process, so only a number that can be one process passes: `kill`
/// gives 0, 1 and negative numbers another meaning.
fn process_id(v: &Value) -> Option<u32> {
    let pid = v.as_u64()?;
    (2..=i32::MAX as u64).contains(&pid).then_some(pid as u32)
}

/// `None` for events that nobody needs (`module`, `thread`, `progressStart`, extensions).
pub(crate) fn event(name: &str, body: &Value) -> Option<Event> {
    Some(match name {
        "stopped" => Event::Stopped {
            reason: string(&body["reason"]),
            thread: body["threadId"].as_i64(),
            description: text(&body["description"]),
            text: text(&body["text"]),
            hit_breakpoints: items(&body["hitBreakpointIds"], |id| id.as_i64()).into_iter().flatten().collect(),
            all_threads: body["allThreadsStopped"].as_bool().unwrap_or(false),
        },
        "continued" => Event::Continued,
        "output" => Event::Output {
            category: text(&body["category"]).unwrap_or_else(|| "console".into()),
            text: string(&body["output"]),
        },
        // We remove breakpoints ourselves, so the removal is no news.
        "breakpoint" if body["reason"] == "removed" || is_loading(&body["breakpoint"]) => return None,
        "breakpoint" => Event::Breakpoint(breakpoint_status(&body["breakpoint"])),
        "process" => Event::Process { pid: process_id(&body["systemProcessId"])? },
        "exited" => Event::Exited { code: body["exitCode"].as_i64().unwrap_or_default() },
        "terminated" => Event::Terminated,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_columns() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("main.rs");
        std::fs::write(&file, "fn main() {\n    id(\"Привет\", x());\n}\n").unwrap();
        let mut sources = Sources::default();
        let mut frame = |line: i64, column: i64| {
            let f = stack_frame(&json!({"id": 1, "name": "f", "line": line, "column": column, "source": {"path": file}}), &mut sources);
            (f.line, f.column)
        };
        // `x` is char 17 and byte 23 of its line.
        assert_eq!(frame(2, 24), (Some(1), Some(17)));
        assert_eq!(frame(2, 1), (Some(1), Some(0)));
        assert_eq!(frame(0, 0), (None, None));
        // The file is shorter than when it was compiled: the raw column is the best guess.
        assert_eq!(frame(99, 5), (Some(98), Some(4)));
        assert_eq!(frame(2, 999), (Some(1), Some(22)));
    }

    #[test]
    fn frames_without_a_file() {
        let mut sources = Sources::default();
        let f = stack_frame(&json!({"id": 7, "name": "start", "line": 0, "source": {"name": "start", "sourceReference": 3}}), &mut sources);
        assert_eq!(f, StackFrame { id: 7, name: "start".into(), ..StackFrame::default() });
        // A file that is not on this machine keeps the compiled path.
        let f = stack_frame(&json!({"line": 5, "column": 3, "source": {"path": "/rustc/abc/library/x.rs"}}), &mut sources);
        assert_eq!((f.path, f.line, f.column), (Some("/rustc/abc/library/x.rs".into()), Some(4), Some(2)));
    }

    #[test]
    fn breakpoints() {
        let mut b = SourceBreakpoint::at(8);
        assert_eq!(source_breakpoint(&b), json!({"line": 9}));
        b.condition = Some("i == 3".into());
        b.hit_condition = Some("2".into());
        b.log_message = Some("i={i}".into());
        assert_eq!(source_breakpoint(&b), json!({"line": 9, "condition": "i == 3", "hitCondition": "2", "logMessage": "i={i}"}));
        assert_eq!(
            breakpoint_status(&json!({"id": 4, "verified": true, "line": 9, "column": 3})),
            BreakpointStatus { id: Some(4), verified: true, line: Some(8), message: None }
        );
        assert_eq!(breakpoint_status(&json!({})), BreakpointStatus::default());
    }

    #[test]
    fn events_with_missing_fields() {
        assert_eq!(event("module", &json!({})), None);
        assert_eq!(event("process", &json!({"name": "x"})), None);
        for pid in [json!(0), json!(1), json!(-1), json!(u32::MAX), json!("5")] {
            assert_eq!(event("process", &json!({"systemProcessId": pid})), None);
        }
        let loading = json!({"id": 1, "line": 27, "verified": false, "instructionReference": "0xFFFFFFFFFFFFFFFF"});
        assert_eq!(event("breakpoint", &json!({"reason": "changed", "breakpoint": loading})), None);
        assert!(event("breakpoint", &json!({"reason": "changed", "breakpoint": {"id": 1, "verified": false}})).is_some());
        assert_eq!(event("breakpoint", &json!({"reason": "removed", "breakpoint": {"id": 1}})), None);
        assert_eq!(event("output", &json!({"output": "x"})), Some(Event::Output { category: "console".into(), text: "x".into() }));
        assert!(matches!(event("stopped", &Value::Null), Some(Event::Stopped { thread: None, all_threads: false, .. })));
    }
}
