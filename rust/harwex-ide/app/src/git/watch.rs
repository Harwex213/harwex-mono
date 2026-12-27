//! The offer to turn on git's file watcher in a big repository (`ide_git::Repo::enable_file_watch`).
//! Without it a full status of 685k files walks the whole tree (17-20 s on mono), with it 1.3 s.
//! It changes the repository's config, so the IDE asks first, once per repository.

use std::collections::BTreeSet;
use std::path::PathBuf;

use egui::{Context, Frame, RichText};

use super::refresh::Refresh;
use crate::notifications::Level;
use crate::state::AppState;
use crate::theme;

/// App storage: the repositories where the user pressed Not Now, one per line.
const STORAGE_DECLINED: &str = "git_watch_declined";
/// Below this many files a full walk is fast enough.
const MIN_FILES: usize = 100_000;

pub struct WatchUi {
    /// Set by tests: a fixture has a handful of files.
    pub min_files: usize,
    /// This repository was checked already.
    checked: bool,
    /// The banner is shown.
    offered: bool,
}

impl Default for WatchUi {
    fn default() -> Self {
        WatchUi { min_files: MIN_FILES, checked: false, offered: false }
    }
}

impl WatchUi {
    pub fn is_offered(&self) -> bool {
        self.offered
    }
}

fn workdir(state: &AppState) -> Option<PathBuf> {
    state.ws.git.repo.as_ref().map(|r| r.workdir().to_path_buf())
}

/// After a full status: asks once per project whether the watcher would help here.
pub fn check(state: &mut AppState) {
    let Some(repo) = state.ws.git.repo.clone() else { return };
    if state.ws.git_ui.watch.checked || state.git_watch_declined.contains(repo.workdir()) {
        return;
    }
    state.ws.git_ui.watch.checked = true;
    let min_files = state.ws.git_ui.watch.min_files;
    let generation = state.project_generation();
    state.jobs.spawn_quiet(
        move || repo.can_enable_file_watch(min_files).unwrap_or(false),
        move |state, offer| {
            if state.project_generation() == generation {
                state.ws.git_ui.watch.offered = offer;
            }
        },
    );
}

/// The bar above the editor. A panel, like the git operation banner.
pub fn banner(state: &mut AppState, ctx: &Context) {
    if !state.ws.git_ui.watch.offered {
        return;
    }
    let (mut enable, mut decline) = (false, false);
    egui::TopBottomPanel::top(crate::workspace::wid("git-watch-banner")).frame(Frame::NONE.fill(theme::T.banner_bg).inner_margin(egui::Margin::symmetric(10, 4))).show(ctx, |ui| {
        ui.horizontal(|ui| {
            enable = ui.button("Speed Up Git").on_hover_text("Sets core.fsmonitor, core.untrackedCache and status.showUntrackedFiles in this repository's git config and indexes the file history").clicked();
            decline = ui.button("Not Now").clicked();
            let text = "Git reads every file of this big repository for each status. It can watch the files instead.";
            ui.add(egui::Label::new(RichText::new(text).color(theme::T.text_bright)).truncate());
        });
    });
    if enable {
        state.ws.git_ui.watch.offered = false;
        turn_on(state);
    }
    if decline {
        state.ws.git_ui.watch.offered = false;
        state.git_watch_declined.extend(workdir(state));
    }
}

fn turn_on(state: &mut AppState) {
    // The full status after it fills git's cache.
    super::remote::run_op_with(
        state,
        "Speed Up Git",
        "Git watches the files of this repository now.",
        false,
        Refresh::Full,
        |repo| repo.enable_file_watch().map(|_| None),
        |state, ok| {
            let Some(repo) = state.ws.git.repo.clone().filter(|_| ok) else { return };
            state.jobs.spawn(
                "Indexing file history",
                move || repo.index_history(),
                |state, res| {
                    if let Err(e) = res {
                        state.notifications.log_only(Level::Warning, "Indexing file history failed", e.to_string());
                    }
                },
            );
        },
    );
}

pub fn load_storage(state: &mut AppState, storage: &dyn eframe::Storage) {
    let text = storage.get_string(STORAGE_DECLINED).unwrap_or_default();
    state.git_watch_declined = text.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect::<BTreeSet<_>>();
}

pub fn save_storage(state: &AppState, storage: &mut dyn eframe::Storage) {
    let lines: Vec<String> = state.git_watch_declined.iter().map(|d| d.display().to_string()).collect();
    storage.set_string(STORAGE_DECLINED, lines.join("\n"));
}
