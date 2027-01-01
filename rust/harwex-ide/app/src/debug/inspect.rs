//! The data of a stop: frames, scopes and variables. Read on the session's queue thread,
//! chosen and opened by the user in the Debug window.

use std::collections::HashSet;
use std::sync::atomic::Ordering;

use ide_dap::StackFrame;

use super::session::{go_to_frame, paused, session, Frame, Stopped, FRAMES};
use super::values::{Children, Loader, Node};
use crate::lang::is_library_path;
use crate::state::AppState;

pub(super) fn frame(f: StackFrame) -> Frame {
    let path = f.path.and_then(|p| dunce::canonicalize(p).ok()).filter(|p| p.is_file());
    let library = path.as_ref().is_none_or(|p| is_library_path(p));
    Frame { id: f.id, name: f.name, path, line: f.line, library }
}

pub(super) fn read_frames(a: &ide_dap::Session, thread: i64, start: usize) -> Result<(Vec<Frame>, bool), String> {
    let trace = a.stack_trace(thread, start, FRAMES).map_err(|e| e.to_string())?;
    let more = trace.total.map_or(trace.frames.len() == FRAMES, |t| t > start + trace.frames.len());
    Ok((trace.frames.into_iter().map(frame).collect(), more))
}

/// The locals, then the other scopes as groups that load when they are opened: Globals of a
/// big program and Registers are slow and rarely wanted.
pub(super) fn read_scopes(a: &ide_dap::Session, frame: i64, expanded: &HashSet<String>, stale: &dyn Fn() -> bool) -> Children {
    let scopes = match a.scopes(frame) {
        Ok(s) => s,
        Err(e) => return Children::Failed(e.to_string()),
    };
    let (mut nodes, mut more) = (Vec::new(), false);
    for scope in scopes {
        if scope.name == "Locals" {
            match Loader::new(a, expanded, stale).load("", "", scope.reference, 0) {
                Children::Loaded { nodes: locals, more: m } => (nodes, more) = (locals, m),
                failed => return failed,
            }
        } else if scope.reference != 0 {
            nodes.push(Node::group(&scope.name, scope.reference));
        }
    }
    Children::Loaded { nodes, more }
}

/// Runs a data request of the current stop. The answer is dropped once the program goes on.
pub(super) fn read<R: Send + 'static>(s: &mut AppState, work: impl FnOnce(&ide_dap::Session, &dyn Fn() -> bool) -> R + Send + 'static, done: impl FnOnce(&mut AppState, R) + Send + 'static) {
    let Some(x) = paused(s) else { return };
    let (id, stop) = (x.id, x.stop);
    let Some(link) = &x.link else { return };
    let current = link.current.clone();
    link.call(
        move |a| work(a, &|| current.load(Ordering::SeqCst) != stop),
        move |s, result| {
            if session(s, id).is_some_and(|x| x.stop == stop) {
                done(s, result);
            }
        },
    );
}

pub(super) fn stopped(s: &mut AppState) -> Option<&mut Stopped> {
    paused(s).and_then(|x| x.stopped.as_mut())
}

pub fn select_frame(s: &mut AppState, index: usize) {
    let Some(st) = stopped(s).filter(|st| index < st.frames.len()) else { return };
    st.frame = index;
    st.variables = Children::Loading;
    st.evaluated = None;
    go_to_frame(s);
    reload_variables(s);
    super::watch::reload_watches(s);
}

/// Reads the locals of the chosen frame, with the children of every expanded node.
pub(super) fn reload_variables(s: &mut AppState) {
    let expanded = s.ws.debug.window.expanded.clone();
    let Some(st) = stopped(s) else { return };
    let Some(frame) = st.frames.get(st.frame).map(|f| f.id) else { return };
    read(
        s,
        move |a, stale| read_scopes(a, frame, &expanded, stale),
        move |s, variables| {
            // Another frame may have been chosen since.
            if let Some(st) = stopped(s).filter(|st| st.frames.get(st.frame).is_some_and(|f| f.id == frame)) {
                st.variables = variables;
                st.revision += 1;
            }
        },
    );
}

pub fn select_thread(s: &mut AppState, thread: i64) {
    let Some(st) = stopped(s).filter(|st| st.thread != thread) else { return };
    st.thread = thread;
    st.variables = Children::Loading;
    let expanded = s.ws.debug.window.expanded.clone();
    read(
        s,
        move |a, stale| {
            let (frames, more) = read_frames(a, thread, 0)?;
            let variables = frames.first().map_or(Children::NotLoaded, |f| read_scopes(a, f.id, &expanded, stale));
            Ok::<_, String>((frames, more, variables))
        },
        move |s, result| match result {
            Ok((frames, more, variables)) => {
                let Some(st) = stopped(s).filter(|st| st.thread == thread) else { return };
                (st.frames, st.more_frames, st.variables, st.frame, st.evaluated) = (frames, more, variables, 0, None);
                st.revision += 1;
                s.ws.debug.window.on_stop();
                go_to_frame(s);
                super::watch::reload_watches(s);
            }
            Err(e) => s.notifications.warn("Cannot read the thread", e),
        },
    );
}

pub fn load_more_frames(s: &mut AppState) {
    let Some(st) = stopped(s).filter(|st| st.more_frames) else { return };
    let (thread, start) = (st.thread, st.frames.len());
    st.more_frames = false;
    read(
        s,
        move |a, _| read_frames(a, thread, start),
        move |s, result| {
            let Some(st) = stopped(s).filter(|st| st.thread == thread && st.frames.len() == start) else { return };
            if let Ok((frames, more)) = result {
                st.more_frames = more && !frames.is_empty();
                st.frames.extend(frames);
            }
        },
    );
}

/// Opens or closes a variable. Its children load the first time.
pub fn toggle_variable(s: &mut AppState, key: &str) {
    let expanded = &mut s.ws.debug.window.expanded;
    if !expanded.remove(key) {
        expanded.insert(key.to_string());
        load_children(s, key, false);
    }
}

/// The next page of a node's children, or of the locals (an empty `key`).
pub fn load_page(s: &mut AppState, key: &str) {
    load_children(s, key, true);
}

fn load_children(s: &mut AppState, key: &str, page: bool) {
    let expanded = s.ws.debug.window.expanded.clone();
    let Some(st) = stopped(s) else { return };
    let Some(node) = st.node(key) else { return };
    let (reference, key, type_name) = (node.reference, key.to_string(), node.type_name.clone());
    let start = match &mut node.children {
        Children::Loaded { nodes, more } if page && *more => {
            // The row with the button goes at once, so a second click asks nothing.
            *more = false;
            nodes.len()
        }
        Children::NotLoaded | Children::Failed(_) if !page => {
            node.children = Children::Loading;
            0
        }
        _ => return,
    };
    let parent = key.clone();
    read(
        s,
        move |a, stale| Loader::new(a, &expanded, stale).load(&parent, &type_name, reference, start),
        move |s, loaded| {
            let Some(node) = stopped(s).and_then(|st| st.node(&key)).filter(|n| n.reference == reference) else { return };
            match (&mut node.children, loaded) {
                (Children::Loaded { nodes, more }, Children::Loaded { nodes: page, more: rest }) if start > 0 => {
                    nodes.extend(page);
                    *more = rest;
                }
                (children, loaded) if start == 0 => *children = loaded,
                _ => {}
            }
        },
    );
}
