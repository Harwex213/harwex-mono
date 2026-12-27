//! The offer to turn on git's file watcher (`app/src/git/watch.rs`). The threshold is lowered
//! for the fixture. No test presses "Speed Up Git": that would start git's watcher daemon.

use crate::common::*;

const SUITE: &str = "git_watch";

fn offer(ide: &mut Ide) {
    ide.state_mut().ws.git_ui.watch = Default::default();
    ide.state_mut().ws.git_ui.watch.min_files = 1;
    ide.state_mut().refresh_git();
    ide.wait_for("status", |s| s.is_idle());
    ide.settle();
}

#[test]
fn offered_once_and_not_after_a_refusal() {
    let fx = Fixture::new(SUITE, "offer");
    let repo = changed_repo(fx.path("repo"));
    let mut ide = Ide::open(SUITE, &repo.dir);
    assert!(!ide.has("Speed Up Git"), "a small repository needs no watcher");

    offer(&mut ide);
    assert!(ide.has("Speed Up Git"));
    ide.snapshot("banner");
    ide.click("Not Now");
    ide.settle();
    assert!(!ide.has("Speed Up Git"));
    offer(&mut ide);
    assert!(!ide.has("Speed Up Git"), "the refusal is remembered");
}

#[test]
fn not_offered_when_the_config_decides() {
    let fx = Fixture::new(SUITE, "config");
    let repo = changed_repo(fx.path("repo"));
    repo.git(&["config", "core.fsmonitor", "false"]);
    let mut ide = Ide::open(SUITE, &repo.dir);
    offer(&mut ide);
    assert!(!ide.state().ws.git_ui.watch.is_offered());
}
