//! Git UI entry points. The app shell calls these hooks; the Git UI phase replaces the bodies
//! (and adds sibling modules under `app/src/git/`) without touching the shell.
//!
//! Data the shell already keeps fresh: `state.ws.git` (repo handle, branch, status map; refreshed
//! after file changes and `.git` changes, see `refresh.rs`). A git write goes through
//! `remote::run_op` / `run_op_with`, or brackets its job with `refresh::write_started` and
//! `refresh::write_done`.

use egui::{Context, Ui};
use ide_editor::EditorAction;

use crate::state::AppState;
use crate::tabs::TabId;

// Owned by the "changes" agent: commit window, diff tabs, editor-side git (gutter, blame).
pub mod changes;
pub mod diff;
pub mod editor_git;
pub mod patch;
// Owned by the "history" agent: log, branches popup, push/update/stash, conflicts.
pub mod branches;
pub mod conflicts;
pub mod log;
pub mod remote;
// Git tool window rebuild: task 028 (window, branch_tree, console), task 029 (log, commit_changes).
pub mod branch_tree;
pub mod commit_changes;
pub mod console;
// Compare MR Diff (Beta), task 125.
pub mod mr_diff;
// Full and path-limited status refresh (task 067).
pub mod refresh;
// The offer to turn on git's file watcher in a big repository.
pub mod watch;
pub mod window;

/// Git UI state. Each sub-module owns its own state struct.
#[derive(Default)]
pub struct GitUi {
    pub changes: changes::ChangesUi,
    pub editor: editor_git::EditorGitUi,
    pub log: log::LogUi,
    pub branches: branches::BranchesUi,
    pub remote: remote::RemoteUi,
    pub conflicts: conflicts::ConflictsUi,
    pub window: window::GitWindowUi,
    pub watch: watch::WatchUi,
    /// The bottom-left corner of the title bar's branch widget, drawn last frame. The branches
    /// popup drops down from it.
    pub branches_anchor: Option<egui::Pos2>,
}

impl GitUi {
    /// A debounced reload (log filter, re-blame) has not started yet.
    pub fn has_pending_debounce(&self, tabs: &crate::tabs::Tabs) -> bool {
        self.log.filter_pending() || self.editor.blame_pending(tabs)
    }
}

/// Ctrl+Shift+` ("Branches..."): toggles the branches popup. `anchor` is the bottom-left corner
/// of the title bar's branch widget.
pub fn open_branches_popup(state: &mut AppState, anchor: egui::Pos2) {
    branches::open_popup(state, anchor);
}

/// Cmd+Shift+K: Push.
pub fn push_clicked(state: &mut AppState) {
    remote::open_push_dialog(state);
}

/// Body of the left "Commit" tool window.
pub fn commit_tool_window(state: &mut AppState, ui: &mut Ui) {
    changes::tool_window(state, ui);
}

/// Body of the bottom "Git" (log) tool window.
pub fn log_tool_window(state: &mut AppState, ui: &mut Ui) {
    window::tool_window(state, ui);
}

/// The Git tool window's header right of its title: the Log / Console / History tabs.
pub fn log_header(state: &mut AppState, ui: &mut Ui) {
    window::header_tabs(state, ui);
}

/// Git UI settings in app storage (favourite branches, the refused watcher offers), read once at startup.
pub fn load_storage(state: &mut AppState, storage: &dyn eframe::Storage) {
    window::load_storage(state, storage);
    watch::load_storage(state, storage);
}

pub fn save_storage(state: &AppState, storage: &mut dyn eframe::Storage) {
    window::save_storage(state, storage);
    watch::save_storage(state, storage);
}

/// Editor context-menu actions under "Git >". `tab` is the editor tab they came from.
pub fn on_editor_action(state: &mut AppState, tab: TabId, action: &EditorAction) {
    editor_git::on_editor_action(state, tab, action);
}

/// A click on a gutter change bar (line is 0-based).
pub fn on_gutter_click(state: &mut AppState, tab: TabId, line: usize) {
    editor_git::on_gutter_click(state, tab, line);
}

/// A click in the blame annotation column.
pub fn on_annotation_click(state: &mut AppState, tab: TabId, line: usize) {
    editor_git::on_annotation_click(state, tab, line);
}

/// Every frame, after the panels: popups, dialogs, modal windows.
pub fn show_windows(state: &mut AppState, ctx: &Context) {
    changes::show_windows(state, ctx);
    editor_git::show_windows(state, ctx);
    branches::show_windows(state, ctx);
    remote::show_windows(state, ctx);
    conflicts::show_windows(state, ctx);
    log::show_windows(state, ctx);
}

/// After the shell refreshed `state.ws.git` (status and branch).
pub fn on_git_refreshed(state: &mut AppState) {
    changes::on_git_refreshed(state);
    window::on_git_refreshed(state);
    conflicts::on_git_refreshed(state);
}

/// Some view shows the branches or follows ref moves.
pub fn shows_branches(state: &AppState) -> bool {
    state.ws.git_ui.log.is_drawn() || state.ws.layout.bottom == Some(crate::layout::ToolWindow::Git)
}

/// The one branch loader (`refresh::reload_branches`) finished.
pub fn on_branches(state: &mut AppState, res: ide_git::Result<ide_git::Branches>) {
    match res {
        Ok(b) => {
            log::on_branches(state, &b);
            branches::on_branches(state, Some(b.clone()));
            window::on_branches(state, b);
        }
        Err(e) => {
            let waiting = branches::on_branches(state, None) || shows_branches(state);
            if waiting {
                state.notifications.error("Cannot list branches", e.to_string());
            } else {
                state.notifications.log_only(crate::notifications::Level::Warning, "git branches failed", e.to_string());
            }
        }
    }
}
