//! A repository with `core.fsmonitor` on. The watcher here is a hook that knows the token of
//! the last call and reports no change, so no daemon starts. Unix only (sh).

use crate::common::{p, TestRepo};
use ide_git::ChangeKind;

/// Version 2 of the hook protocol: a new token, NUL, then the changed paths. `/` means
/// "anything may have changed", the answer to a token of another watcher.
const HOOK: &str = "#!/bin/sh\nprintf 'harwex-token\\0'\nif [ \"$2\" != harwex-token ]; then printf '/\\0'; else cat .git/changed 2>/dev/null; fi\nexit 0\n";

fn watched_repo() -> TestRepo {
    use std::os::unix::fs::PermissionsExt;
    let t = TestRepo::new();
    t.write("a.txt", "a\n");
    t.write("dir/b.txt", "b\n");
    t.commit_all("one");
    let hook = t.path().join(".git/hooks/watch");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, HOOK).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    t.git(&["config", "core.fsmonitor", hook.to_str().unwrap()]);
    t.git(&["config", "core.untrackedCache", "true"]);
    t.git(&["config", "status.showUntrackedFiles", "all"]);
    t
}

/// The index carries the watcher's token (the `FSMN` extension).
fn has_token(t: &TestRepo) -> bool {
    std::fs::read(t.path().join(".git/index")).unwrap().windows(12).any(|w| w == b"harwex-token")
}

fn no_leftovers(t: &TestRepo) {
    for e in std::fs::read_dir(t.path().join(".git")).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        assert!(!name.starts_with("HARWEX_STATUS_INDEX") && name != "index.lock", "{name}");
    }
}

#[test]
fn a_full_status_stores_the_watcher_token() {
    let t = watched_repo();
    assert!(!has_token(&t));
    let before = t.repo.stamp(None).unwrap();
    assert!(t.repo.status().unwrap().is_empty());
    assert!(has_token(&t));
    assert_eq!(t.repo.stamp(Some(&before)).unwrap(), before, "only cache data changed");
    no_leftovers(&t);

    // The next status trusts the watcher: it sees an edit only when the watcher names it.
    t.write("a.txt", "changed\n");
    assert!(t.repo.status().unwrap().is_empty());
    std::fs::write(t.path().join(".git/changed"), "a.txt\0").unwrap();
    let rows = t.repo.status().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].path.clone(), rows[0].kind()), (p("a.txt"), ChangeKind::Modified));
    no_leftovers(&t);
}

#[test]
fn a_locked_index_does_not_fail_the_status() {
    let t = watched_repo();
    std::fs::write(t.path().join(".git/index.lock"), "").unwrap();
    assert!(t.repo.status().unwrap().is_empty());
    assert!(!has_token(&t));
    assert!(t.path().join(".git/index.lock").exists());
}

#[test]
fn unstage_keeps_the_watcher_token() {
    let t = watched_repo();
    t.repo.status().unwrap();
    std::fs::write(t.path().join(".git/changed"), "a.txt\0dir/\0").unwrap();
    t.write("a.txt", "changed\n");
    t.git(&["mv", "dir/b.txt", "dir/c.txt"]);
    t.repo.stage(&[p("a.txt")]).unwrap();
    // The new side of a rename brings the old one back too.
    t.repo.unstage(&[p("a.txt"), p("dir/c.txt")]).unwrap();
    assert!(has_token(&t));
    let rows: Vec<_> = t.repo.status().unwrap().into_iter().map(|c| (c.path, c.staged, c.unstaged)).collect();
    assert_eq!(
        rows,
        [
            (p("a.txt"), None, Some(ChangeKind::Modified)),
            (p("dir/b.txt"), None, Some(ChangeKind::Deleted)),
            (p("dir/c.txt"), None, Some(ChangeKind::Untracked)),
        ]
    );
}

#[test]
fn the_offer_respects_size_and_the_users_choice() {
    let t = TestRepo::new();
    t.write("a.txt", "a\n");
    t.write("b.txt", "b\n");
    t.commit_all("one");
    assert_eq!(t.repo.index_len().unwrap(), 2);
    assert!(!t.repo.can_enable_file_watch(3).unwrap());
    t.git(&["config", "core.fsmonitor", "false"]);
    assert!(!t.repo.can_enable_file_watch(1).unwrap(), "switched off by the user");
}
