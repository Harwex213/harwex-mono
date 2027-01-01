//! Breakpoints on their way to the adapter of a live session.

use std::path::Path;
use std::sync::atomic::Ordering;

use ide_dap::SourceBreakpoint;
use ide_editor::{Document, Language, Rope};

use super::breakpoints::Sent;
use super::{inline, source};
use crate::state::AppState;

/// The list of a file for the live session, and the text it was built from, if the IDE has it.
pub(super) fn list_for(s: &AppState, path: &Path) -> Option<(Sent, Option<Rope>)> {
    let x = s.ws.debug.session.as_ref().filter(|x| x.is_active() && x.link.is_some())?;
    Some((s.ws.debug.breakpoints.for_adapter(path, &x.built), x.built.text(path).cloned()))
}

/// The breakpoints with conditions and log messages in LLDB's words. It can read the file, so it
/// runs on the queue thread.
pub(super) fn prepare(sent: &Sent, text: Option<&Rope>) -> Vec<SourceBreakpoint> {
    let mut doc = None;
    let mut list = sent.list.clone();
    for b in &mut list {
        if let Some(condition) = &mut b.condition {
            let doc = doc.get_or_insert_with(|| {
                let text = text.map(Rope::to_string).or_else(|| std::fs::read_to_string(&sent.path).ok());
                Document::from_text(&text.unwrap_or_default(), Language::Plain)
            });
            let pointers = inline::function(None, b.line, doc).map(|code| source::pointers(&code, b.line)).unwrap_or_default();
            *condition = source::condition(condition, &pointers);
        }
        b.log_message = b.log_message.as_deref().map(source::log_message);
    }
    list
}

/// A file's breakpoints changed: a live session gets the new list at once.
pub fn send_breakpoints(s: &mut AppState, path: &Path) {
    let Some((sent, text)) = list_for(s, path) else { return };
    let Some(x) = &s.ws.debug.session else { return };
    let (id, Some(link)) = (x.id, &x.link) else { return };
    link.call(
        move |a| {
            let answer = a.set_breakpoints(&sent.path, &prepare(&sent, text.as_ref()));
            (sent, answer.map_err(|e| e.to_string()))
        },
        move |s, (sent, answer): (Sent, _)| {
            let Some(x) = s.ws.debug.session.as_ref().filter(|x| x.id == id && x.is_active()) else { return };
            match answer {
                Ok(statuses) => s.ws.debug.breakpoints.answered(&sent, &statuses, &x.built),
                Err(e) => s.notifications.warn("The debugger did not take the breakpoint", e),
            }
        },
    );
}

/// Break on panic or Mute changed.
pub fn send_functions(s: &mut AppState) {
    let functions = s.ws.debug.breakpoints.functions();
    let Some(link) = s.ws.debug.session.as_ref().filter(|x| x.is_active()).and_then(|x| x.link.as_ref()) else { return };
    let panic = link.panic.clone();
    link.call(
        move |a| {
            let answer = a.set_function_breakpoints(&functions).map_err(|e| e.to_string())?;
            panic.store(answer.first().and_then(|f| f.id).unwrap_or(0), Ordering::SeqCst);
            Ok(())
        },
        |s, result: Result<(), String>| {
            if let Err(e) = result {
                s.notifications.warn("The debugger did not take Break on panic", e);
            }
        },
    );
}
