//! Stops with something to do: a panic with its message, a breakpoint that stops once, and
//! Run to Cursor.

use std::time::{Duration, Instant};

use ide_dap::BreakpointStatus;
use ide_editor::Position;

use super::breakpoints::Sent;
use super::send::{list_for, prepare, send_breakpoints};
use super::session::{self, Frame, Phase, Stopped};
use crate::state::AppState;

/// The program has printed the message before the stop, but it goes through a tty.
const MESSAGE_WAIT: Duration = Duration::from_secs(1);
/// Rows of the console where the message can be.
const ROWS: usize = 400;
const NO_CODE: &str = "There is no code on this line";

/// The frame to show first. The top of a panic is the machinery of std.
pub(super) fn first_frame(frames: &[Frame], panic: bool) -> usize {
    frames.iter().position(|f| !f.library).filter(|_| panic).unwrap_or(0)
}

/// What happens to the breakpoints at a stop.
pub(super) fn after_stop(s: &mut AppState, hits: &[i64]) {
    let mut changed = s.ws.debug.breakpoints.hit(hits);
    changed.extend(s.ws.debug.breakpoints.temporary.take().map(|(path, _)| path));
    changed.dedup();
    for path in changed {
        send_breakpoints(s, &path);
    }
}

/// Looks for the message of a panic in the console until it is there.
pub(super) fn tick(s: &mut AppState) {
    let Some(x) = s.ws.debug.session.as_mut().filter(|x| x.phase == Phase::Paused) else { return };
    let Some(since) = x.stopped.as_ref().filter(|st| st.panic && st.message.is_none()).and_then(|st| st.since) else { return };
    let text = x.terminal.as_ref().map(|t| t.tail_text(ROWS)).unwrap_or_default();
    let message = panic_message(&text);
    let Some(st) = &mut x.stopped else { return };
    if message.is_none() && since.elapsed() < MESSAGE_WAIT {
        s.ctx.request_repaint_after(Duration::from_millis(20));
        return;
    }
    (st.message, st.since) = (message, None);
}

/// The text after the last `thread 'main' panicked at src/main.rs:3:5:`.
fn panic_message(output: &str) -> Option<String> {
    let lines: Vec<&str> = output.lines().collect();
    let at = lines.iter().rposition(|l| l.contains(" panicked at ") && l.trim_end().ends_with(':'))?;
    let message: Vec<&str> = lines[at + 1..].iter().map(|l| l.trim_end()).take_while(|l| !l.starts_with("note: ") && !l.starts_with("stack backtrace:")).collect();
    let message = message.join("\n").trim().to_string();
    // The next lines are still on their way.
    (!message.is_empty()).then_some(message)
}

/// Run to Cursor: a breakpoint of its own on the line, which goes away at any stop.
pub fn run_to_cursor(s: &mut AppState, at: Option<Position>) {
    let here = s.ws.tabs.active_editor().filter(|e| e.path.extension().is_some_and(|x| x == "rs"));
    let Some((path, line)) = here.map(|e| (e.path.clone(), at.unwrap_or_else(|| e.doc.char_to_position(e.view.selection().head)).line)) else { return };
    let Some(x) = session::paused(s) else { return };
    let Some(line) = x.built.to_built(&path, line) else {
        s.notifications.warn("Cannot run to the cursor", "The running program does not have this line.");
        return;
    };
    s.ws.debug.breakpoints.temporary = Some((path.clone(), line));
    let Some((sent, text)) = list_for(s, &path) else { return };
    session::go_on(s, None, move |a, thread| {
        let answer = a.set_breakpoints(&sent.path, &prepare(&sent, text.as_ref()))?;
        if !stops(&sent, &answer) {
            return Err(ide_dap::Error::Request { command: "setBreakpoints".into(), message: NO_CODE.into() });
        }
        a.resume(thread)
    });
}

fn stops(sent: &Sent, answer: &[BreakpointStatus]) -> bool {
    sent.temporary().and_then(|i| answer.get(i)).is_some_and(|b| b.verified)
}

/// The program did not go on: Run to Cursor leaves nothing behind.
pub(super) fn forget_temporary(s: &mut AppState) {
    if let Some((path, _)) = s.ws.debug.breakpoints.temporary.take() {
        send_breakpoints(s, &path);
    }
}

impl Stopped {
    /// The header's text for a panic.
    pub fn panic_text(&self) -> Option<String> {
        self.panic.then(|| match &self.message {
            Some(m) => format!("Panic: {m}"),
            None => "Panic".to_string(),
        })
    }

    pub(super) fn starts_waiting(&mut self) {
        self.since = self.panic.then(Instant::now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_of_the_last_panic() {
        let text = "one\nthread 'a' (1) panicked at src/main.rs:1:1:\nfirst\n\nthread 'main' (2) panicked at src/main.rs:34:41:\nassertion `left == right` failed\n  left: 1\n right: 2\nnote: run with `RUST_BACKTRACE=1`\n";
        assert_eq!(panic_message(text).as_deref(), Some("assertion `left == right` failed\n  left: 1\n right: 2"));
        assert_eq!(panic_message("thread 'main' panicked at src/main.rs:3:5:\n"), None, "the message is not there yet");
        assert_eq!(panic_message("all is well\n"), None);
    }

    #[test]
    fn a_panic_shows_the_code_of_the_project() {
        let frame = |library| Frame { id: 0, name: String::new(), path: None, line: None, library };
        let frames = [frame(true), frame(true), frame(false), frame(false)];
        assert_eq!((first_frame(&frames, true), first_frame(&frames, false), first_frame(&frames[..2], true)), (2, 0, 0));
    }
}
