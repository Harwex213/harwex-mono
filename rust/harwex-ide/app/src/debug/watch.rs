//! Expressions of the user: watches, Evaluate, the value under the pointer, Set Value and raw
//! LLDB commands. Each one is a call on the session's queue thread.

use std::collections::HashSet;

use ide_dap::EvalContext;

use super::eval::{self, SessionFrame};
use super::inspect::{read, reload_variables, stopped};
use super::session::{session, Phase};
use super::values::{Children, Loader, Node, ValueKind};
use crate::state::AppState;

/// Commands the LLDB tab remembers.
const HISTORY: usize = 100;

/// The field above the variables.
#[derive(Default)]
pub struct Field {
    pub text: String,
    /// Takes the focus in the next frame, with its text selected.
    pub focus: bool,
}

/// The LLDB tab's field.
#[derive(Default)]
pub struct Commands {
    pub text: String,
    history: Vec<String>,
    /// The place in the history, from the end. 0 is the text being written.
    back: usize,
}

impl Commands {
    /// The older (`true`) or the newer command of the history.
    pub fn browse(&mut self, older: bool) {
        self.back = if older { (self.back + 1).min(self.history.len()) } else { self.back.saturating_sub(1) };
        self.text = if self.back == 0 { String::new() } else { self.history[self.history.len() - self.back].clone() };
    }

    fn take(&mut self) -> Option<String> {
        let text = std::mem::take(&mut self.text).trim().trim_start_matches('`').to_string();
        self.back = 0;
        if text.is_empty() {
            return None;
        }
        self.history.retain(|h| *h != text);
        self.history.push(text.clone());
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        Some(text)
    }
}

fn watch_key(expression: &str) -> String {
    format!("\u{2}w/{expression}")
}

/// The value of an expression as a row. An error is a row too. Also true when it has changed
/// the program.
fn node(a: &ide_dap::Session, frame: i64, expression: &str, key: String, may_assign: bool, expanded: &HashSet<String>, stale: &dyn Fn() -> bool) -> (Node, bool) {
    match eval::evaluate(&SessionFrame { adapter: a, frame }, expression, may_assign) {
        Ok(answer) => {
            let mut node = Loader::new(a, expanded, stale).node(answer.variable, key, 0, "");
            node.name = expression.to_string();
            (node, answer.assigned)
        }
        Err(e) => (Node { name: expression.into(), value: e, key, kind: ValueKind::Failed, ..Default::default() }, false),
    }
}

fn frame_of(s: &mut AppState) -> Option<i64> {
    stopped(s).and_then(|st| st.frames.get(st.frame).map(|f| f.id))
}

/// Reads every watch for the chosen frame. The old values stay until then.
pub fn reload_watches(s: &mut AppState) {
    let (watches, expanded) = (s.ws.debug.watches.clone(), s.ws.debug.window.expanded.clone());
    let Some(st) = stopped(s) else { return };
    if watches.is_empty() {
        st.watches.clear();
        return;
    }
    let Some(frame) = frame_of(s) else { return };
    read(
        s,
        move |a, stale| {
            let mut nodes = Vec::new();
            for w in &watches {
                if stale() {
                    break;
                }
                nodes.push(node(a, frame, w, watch_key(w), false, &expanded, stale).0);
            }
            nodes
        },
        move |s, nodes| {
            if frame_of(s) != Some(frame) {
                return;
            }
            if let Some(st) = stopped(s) {
                st.watches = nodes;
                st.revision += 1;
            }
        },
    );
}

pub fn add_watch(s: &mut AppState, expression: &str) {
    let expression = expression.trim();
    if expression.is_empty() || s.ws.debug.watches.iter().any(|w| w == expression) {
        return;
    }
    s.ws.debug.watches.push(expression.to_string());
    reload_watches(s);
}

pub fn remove_watch(s: &mut AppState, expression: &str) {
    s.ws.debug.watches.retain(|w| w != expression);
    if let Some(st) = stopped(s) {
        st.watches.retain(|n| n.name != expression);
    }
}

/// Evaluate Expression: the result is the first row of the variables. It can assign.
pub fn evaluate(s: &mut AppState, expression: &str) {
    let expression = expression.trim().to_string();
    let expanded = s.ws.debug.window.expanded.clone();
    let Some(frame) = frame_of(s).filter(|_| !expression.is_empty()) else { return };
    let key = format!("\u{2}e/{expression}");
    read(
        s,
        move |a, stale| node(a, frame, &expression, key, true, &expanded, stale),
        move |s, (node, assigned)| {
            if let Some(st) = stopped(s) {
                st.evaluated = Some(node);
                st.revision += 1;
            }
            if assigned {
                reload_variables(s);
                reload_watches(s);
            }
        },
    );
}

/// Alt+F8: the field gets the selection, or else the path at the caret, and its value shows.
pub fn evaluate_here(s: &mut AppState, at: Option<ide_editor::Position>) {
    let text = s.ws.tabs.active_editor().and_then(|e| {
        let selection = e.view.selection();
        if !selection.is_empty() {
            return Some(e.doc.slice(selection.range())).filter(|t| !t.contains('\n'));
        }
        let pos = at.unwrap_or_else(|| e.doc.char_to_position(selection.head));
        s.ws.debug.inline.path_at(&e.path, pos)
    });
    s.ws.debug.window.view = super::window::View::Debugger;
    s.ws.layout.show(crate::layout::ToolWindow::Debug);
    s.ws.debug.window.field.focus = true;
    if let Some(text) = text {
        s.ws.debug.window.field.text = text.clone();
        evaluate(s, &text);
    }
}

/// The value under the pointer, for `nav::hover`. False when there is nothing to ask.
pub fn hover(s: &mut AppState, path: &str, done: impl FnOnce(&mut AppState, Option<Node>) + Send + 'static) -> bool {
    let Some(frame) = frame_of(s) else { return false };
    let path = path.to_string();
    read(
        s,
        move |a, stale| node(a, frame, &path, String::new(), false, &HashSet::new(), stale).0,
        |s, node| done(s, Some(node).filter(|n| n.kind != ValueKind::Failed)),
    );
    true
}

/// Set Value of a row of the variables.
pub fn set_value(s: &mut AppState, key: &str, text: &str) {
    let text = text.to_string();
    let Some(frame) = frame_of(s) else { return };
    let Some(node) = stopped(s).and_then(|st| st.node(key)) else { return };
    let Some(raw) = node.scalar.clone() else { return };
    let (container, variable) = (node.container, ide_dap::Variable { name: node.name.clone(), type_name: Some(raw), ..Default::default() });
    read(
        s,
        move |a, _| eval::set(&SessionFrame { adapter: a, frame }, container, &variable, &text),
        |s, result| match result {
            // LLDB can show the change in other places too.
            Ok(()) => {
                reload_variables(s);
                reload_watches(s);
            }
            Err(e) => s.notifications.warn("The value is not set", e),
        },
    );
}

/// Runs the command in the LLDB tab's field. It works while the program runs too.
pub fn run_command(s: &mut AppState) {
    let frame = frame_of(s);
    let Some(x) = s.ws.debug.session.as_ref().filter(|x| x.is_active() && x.phase != Phase::Starting) else { return };
    let (id, Some(link)) = (x.id, &x.link) else { return };
    let Some(command) = s.ws.debug.window.commands.take() else { return };
    link.call(
        // `lldb-dap` runs a text with a backtick as a command.
        move |a| a.evaluate(&format!("`{command}"), frame, EvalContext::Repl).map(|e| e.value).unwrap_or_else(|e| format!("{command}\n{e}\n")),
        move |s, text| {
            let Some(x) = session(s, id) else { return };
            x.log(&text);
            // The command can have changed anything.
            if x.phase == Phase::Paused && x.stopped.as_ref().is_some_and(|st| matches!(st.variables, Children::Loaded { .. })) {
                reload_variables(s);
                reload_watches(s);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_of_commands() {
        let mut c = Commands::default();
        for text in ["bt", "`frame variable", " ", "bt"] {
            c.text = text.into();
            c.take();
        }
        assert_eq!(c.history, ["frame variable", "bt"]);
        let mut seen = Vec::new();
        for older in [true, true, true, false, false, false] {
            c.browse(older);
            seen.push(c.text.clone());
        }
        assert_eq!(seen, ["bt", "frame variable", "frame variable", "bt", "", ""]);
    }
}
