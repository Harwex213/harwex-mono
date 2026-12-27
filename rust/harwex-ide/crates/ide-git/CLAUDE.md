# ide-git

Git logic for the IDE's IDEA-style Git UI: status, commit of a file subset, diffs, gutter line changes, log and graph, blame, branches, remote, stash and conflicts. No UI.

## Boundaries

- Never depend on egui. No UI strings beyond git's own output. The app turns `CommandOutcome` into toasts.
- Every function blocks. The app calls them only from worker threads.
- Never reimplement a git write in libgit2. See the split below.

## The libgit2 / CLI split, and why

- Small reads (one blob or commit, refs, config) use libgit2 (`git2`, no default features: no openssl, no ssh). They need no child process.
- Reads that grow with the repository use the CLI (`reads.rs`): the log and the file history (`git log --date-order`), tree diffs (`diff-tree`), staged renames (`diff-index --cached`), index lookups (`ls-files`). On mono the first log page takes 0.2 s against 0.9-2 s, a commit's files 0.1 s against 1.1 s. git and libgit2 may order commits of the same second differently and pair a few renames differently in changes of thousands of files.
- `status` and `status_of` run `git status --porcelain=v2 -z` with `GIT_OPTIONAL_LOCKS=0`, so they never rewrite the index (the full status with fsmonitor on is the exception, see `watch.rs` below). On a 480k-file monorepo libgit2 walks on one core (19 s against 15 s for the CLI), needs 0.7 s even for a pathspec (the CLI 0.1 s), ignores the untracked cache and fsmonitor, and cannot be cancelled. `changed_paths` also uses the CLI (`diff-tree`, `diff-index --cached`): on mono libgit2's tree diff took 3-4 s, `git diff-tree` 0.06 s.
- The ahead/behind counts of `branches()` come from one `git for-each-ref` run. libgit2 1.9 rejects a commit-graph file with a `GDA2` chunk (git writes it by default), so `graph_ahead_behind` unpacks every commit under process-wide pack mutexes: on mono 0.3 s alone, 3.9 s for 16 parallel calls, and Cancel cannot stop it. Avoid libgit2 graph walks on a hot path. `current_branch_name()` is the cheap call when only the branch name is needed.
- Every write to the index or the worktree uses the `git` CLI: stage, rollback, commit, checkout, stash, reset, revert, cherry-pick, resolve. So do all network commands. The CLI runs hooks, credential helpers, SSH agents and clean/smudge filters. harwex-mono uses git-lfs, and libgit2 would write LFS pointer files into the worktree. Only `unstage` uses libgit2, because it touches the index only, and only while `core.fsmonitor` is off: libgit2 drops the fsmonitor data when it writes the index.
- The CLI runs with `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=true`, `GIT_SEQUENCE_EDITOR=true` and a null stdin. A command must fail, never hang waiting for input.
- Paths go to the CLI as `:(literal)` pathspecs in chunks of at most 500 that also fit `cli::ARGS_BUDGET` (`cli::arg_chunks`): Windows caps a command line at 32767 chars and fails the spawn with os error 206. Do not use `GIT_LITERAL_PATHSPECS`: it breaks the cleanup in `git stash -u`.
- The git binary: `HARWEX_GIT`, then `PATH`, then `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin` (Windows: `git.exe` on PATH, then Git for Windows' `cmd\git.exe`). A GUI app on macOS gets a minimal PATH.

- `watch.rs`: with `core.fsmonitor` on, the full status runs on a copy of the index in the git dir (`HARWEX_STATUS_INDEX.<pid>.<n>`, a clone on APFS) that git may write, and then renames the copy over the real index under `index.lock`, only if nobody changed the index meanwhile. Without a written index git keeps its old watcher token, and after each restart of the watcher every status walks the whole tree. The copy keeps the index's mtime, or git would miss an edit made right after the index was written.

## Contract

- `Repo` stores the canonical workdir plus an optional command sink, and is `Send + Sync`. Each call opens its own `git2::Repository`, because that type is not `Sync`.
- Input paths may be absolute (also through `/var` symlinks, also for deleted files) or relative to the workdir. Returned paths are relative to the workdir.
- Lines are 0-based. Inline diff ranges are char columns.
- `commit(message, paths, amend)` commits exactly `paths`. Other staged changes stay staged. A rejected commit (hook failure) returns `Ok` with `success() == false` and the stderr.
- `commit_selection(message, whole, staged_only, amend)` also commits the index version of `staged_only` (a partly staged file without its unstaged rest). It builds the commit in a temporary index (`GIT_INDEX_FILE=.git/HARWEX_COMMIT_INDEX`): HEAD, plus the real index entries of `staged_only`, plus the worktree of `whole`. Hooks see that index. Afterwards `whole` is staged in the real index, like `--only` does.
- A failed CLI command returns `CommandOutcome` with `success == false` or `Error::Command`. Keep stderr: the UI shows it.
- Every CLI run has a time limit (`cli::timeout_for`: reads 30 s, the full status 10 min, local writes 10 min, network and hook commands none) and watches the thread's cancel flag (`CancelScope`). git starts in its own process group. A stop sends SIGTERM to the group (hooks and git-lfs die too, git removes `index.lock` itself), then SIGKILL after 2 s. Windows has no groups and no graceful signal: `taskkill /T /F` kills the tree at once, and git may leave `index.lock`. Every run there starts with `CREATE_NO_WINDOW`. The app never deletes `index.lock` itself: after a SIGKILL it may belong to another git. The result is `Error::Cancelled` (its text holds `CANCELLED`) or `Error::Timeout`.
- Every CLI run goes through `cli::git_run`, which reports a start and a finish `CommandEvent` (same `id`) to the sink from `set_command_sink`. Clones share the sink. libgit2 reads are not reported.
- `status_of(paths)` reports only rows under `paths`. A staged rename shows as a rename only when both of its sides are in `paths`; otherwise its new side is an addition. Callers add the partners.
- `changed_paths(since_head, limit)`: the paths that differ between `since_head` and HEAD plus every staged or conflicted path, sorted; `None` above `limit` or with an unborn HEAD. `status_of` over them plus the caller's shown rows equals a full status, except for worktree edits that git did not make (the app's watcher reports those). `status_of` costs about 4 ms per file pathspec on a 500k-entry index (git matches each index entry against every pathspec), and directory pathspecs cost far more (190 dirs: 7.5 s), so the app passes files and caps the count.
- `stamp(prev) -> GitStamp`: HEAD (name and oid), the operation state and a hash of the index entries. Two stamps are equal when none of these changed; index stat data is not compared, so a stat-only index rewrite (a shell prompt's `git status`) gives an equal stamp. With `prev` from an unchanged index file the index is not read again (0.5 s for a 108 MB index).
- `LogFilter` lists (`branches`, `authors`, `paths`) match when any entry matches. Empty `branches` walks HEAD plus all branches.
- A commit selection (`changes_of`, `diff_commits_file`, `patch`): a first-parent chain is one tree diff from the oldest commit's parent; anything else is merged per path in history order. `patch` is `git diff --binary --full-index -M`; `cherry_pick_paths` pipes it to `git apply --3way --index`.
- `local_patch(files)` is the patch of uncommitted changes, one `diff --git` piece per file, sorted: `Staged` = `diff --cached`, `Unstaged` = index vs worktree, `Both` = HEAD (the empty tree on an unborn branch) vs worktree, `Untracked` = `diff --no-index /dev/null <file>` (exit code 1 is success there). A staged rename needs its `old_path`, so both sides go into one run. It forces the same options as `patch`.
- Push takes a local branch: `push_branch(name, force_with_lease, set_upstream)`, `outgoing_of(name)` and `push_target(name)` (the branch's upstream, else the default remote under the same name). They never check out. `push` and `outgoing` are the current-branch shortcuts.
- `rebase_update_refs(onto)` is `git rebase --update-refs <onto>` (git 2.38+): branches that point at rebased commits move too, only when the rebase completes. Conflicts stop it like `rebase`.
- `rebase_progress()` is the step of a rebase in progress (`RebaseProgress { step, total }`), `None` otherwise. It counts only todo lines that replay a commit (`pick`, `edit`, ...). git's own `msgnum`/`end` also count `update-ref` and `exec` lines.
- `update_branch(name)` updates a branch that is not checked out: `git fetch <remote> <merge>:refs/heads/<name>` fast-forwards it (git refuses a non-fast-forward and a branch checked out in any worktree) and moves the remote-tracking ref too. It returns `BranchUpdate::{UpToDate, FastForwarded, NotFastForward}`. The current branch is an error: use `pull`.
- `mr_changes(target)` is a GitLab MR's Changes with HEAD as the source: the tree of `merge-base(HEAD, target)` (`base`) against HEAD's tree (`tip`), renames detected, committed changes only. The merge-base comes from `git merge-base` (the CLI reads the commit-graph; libgit2 parses every commit it walks), once per call. Unrelated histories are an `Error::Other`, never a full tree diff. `mr_file_diff(base, tip, ..)` reads one of its files; a side over `max_bytes` gives `TooLarge` from the blob sizes, without a line diff.
- `can_enable_file_watch(min_files)` / `enable_file_watch()`: git's watcher, the untracked cache and `status.showUntrackedFiles=all` in the repository's config. All three are needed: git uses the untracked cache for `-uall` only with the third. `index_history()` writes the commit-graph with changed-path filters (46 s on mono).
- Graph lines longer than `LONG_EDGE_ROWS` (30) rows are cut into two one-row stubs with `GraphRow.arrows`; between them the line holds no lane.
- A binary `FileDiff` has no texts or hunks but keeps both sides' raw bytes (`old_bytes`, `new_bytes`; empty for text and for a missing side): the app's image diff decodes them.
- Diffs (`similar`, patience) have a 1.5 s line-diff deadline. Word ranges are computed only for blocks of at most 400 lines.

## Test

```sh
cargo test -p ide-git
cargo test -p ide-git --test git large_repo:: -- --nocapture   # status/log budgets on a generated large repo
```

Tests build throwaway repositories in a temp dir (`tests/common`). The test files are modules of one binary (`tests/git/main.rs`) and share one process, so a fake git goes through `Repo::with_git_binary`, never `HARWEX_GIT`. `tests/git/cancel.rs` runs a fake hanging git that way; `with_timeout` shortens the limits. The helpers set fixed dates, `GIT_EDITOR=true` and `core.autocrlf=false` (Git for Windows sets it globally). New behaviour gets a temp-repo test, including a bare remote for network commands. `large_repo` builds 4000 files and about 1400 commits with merges through `git fast-import` and asserts the status and log budgets. The UI side is covered by `cargo test -p harwex-ide --test app git_changes::` and `git_history::`.

## Traps

- `git commit --only` needs paths that git knows. New files are `git add`-ed first.
- During a merge, cherry-pick or revert, git forbids a partial commit. The selection is staged and the whole index is committed.
- `push_branch` sends `refs/heads/<name>:refs/heads/<upstream>` explicitly, so a user's `push.default` cannot make it fail and a branch that is not checked out pushes too.
- A branch that tracks a local branch (`branch.<name>.remote = .`) has no push upstream; pushing to `.` would move that local branch. `push_target` treats it as untracked.
- `pull` passes `--autostash`, so a dirty tree does not block a rebase update.
- git also refuses a fetch into a branch that is only ahead of its upstream (a rewind). git's messages are translated, so `update_branch` classifies a refused fetch by the commit graph against the remote-tracking ref, never by stderr.
- On a 500k-file repository a full status is 12 s: about 10 s of it is the untracked walk (`read_directory`), 2 s the lstat of every index entry. `-uno` takes 2.4 s. With `enable_file_watch` it is about 2 s (`watch.rs`); the first status after it still walks everything. The untracked cache without fsmonitor only reached 6 s, because git still stats all directories.
- Worktree renames are not detected (deleted + unversioned, like IDEA). Detecting them means reading every untracked file.
- Diffs read the raw blob. For LFS-tracked text files the HEAD side shows the pointer text.
- Diffs compare lines without terminators, so CRLF and a missing final newline do not show as changes. A line-ending-only change is therefore invisible.
- `blame` uses `git blame --porcelain`. libgit2 blame is much slower.
- A regex `$` must match the end of the message, so the text filter matches the message without its trailing newline.
- `patch` forces `--no-textconv --no-ext-diff --no-relative --src-prefix=a/ --dst-prefix=b/`: user config (textconv, `diff.noprefix`) would make the patch unappliable.
- A root commit's base is the empty tree id (`Oid::hash_object`); git knows it without storing it.
- Stash indices shift when a new stash is made. Callers resolve an entry by oid.
- A stash's untracked files sit in the stash commit's third parent. `commit_details(&entry.oid)` does not list them.
