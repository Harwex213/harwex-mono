# harwex-ide

A native IDE in Rust for macOS (Apple Silicon). It exists because IntelliJ IDEA is slow by architecture. The goals, in priority order:

1. Speed. A 100k-line file scrolls and types at 120 fps. Startup takes under 300 ms.
2. Git management that feels like JetBrains IDEA.
3. Go to Declaration in JS/TS and Rust, including jumps into dependencies (`node_modules`, `.d.ts`, the real `.js`, `~/.cargo/registry`, std).

Windows 10/11 (x64, MSVC) builds and runs; its unit tests and clippy are green. Linux should compile, but nobody tests it.

Read first: this file, the `CLAUDE.md` of each crate you touch (its contract and traps), and your task file in `docs/tasks/`. Other docs, when the task needs them:
- `docs/architecture.md`: the full architecture rules, how the code follows them, and the recorded exceptions.
- `docs/testing.md`: headless UI tests, snapshots, fixtures, real-window smoke tests.
- `docs/timings.md`: the asserted speed budgets and reference numbers. Read it when you touch a hot path.
- `docs/usage.md`: the user manual (in Russian). Update it when a user-visible behaviour changes.
- `docs/windows.md`: the Windows contracts and traps. Read it when you touch processes, paths, the terminal, keys or fileops.

Open work is in `docs/backlog.md`, one line per task.

## Crates and their direction

- `app` (binary and library `harwex-ide`): window, panels, wiring. It depends on every crate below.
- `crates/ide-editor`: text buffer, highlighting, the egui editor widget.
- `crates/ide-term`: PTY plus terminal emulator, and the egui terminal widget.
- `crates/ide-git`: git logic. No UI.
- `crates/ide-ts`: the TypeScript server client. No UI. It uses `ide-lsp`.
- `crates/ide-lsp`: the generic LSP client. No UI and no language knowledge.
- `crates/ide-dap`: the debug adapter client (`lldb-dap`) and what Rust needs on top of it. No UI. It uses `ide-lsp` for frames and processes.
- `xtask`: `cargo install-ide` / `cargo uninstall-ide`, `cargo xtask test-tools` (pinned test tools), `cargo xtask test` (the full suite, one run at a time), `cargo xtask nextest` (tests with per-test time limits), `cargo xtask clean-check` (tests on a simulated clean machine) and `cargo xtask debug-smoke` (the debugger with the real `lldb-dap`; run it after a debugger change).

`ide-git`, `ide-ts`, `ide-lsp` and `ide-dap` never depend on egui. Library crates never depend on `app`. egui and eframe come only from `[workspace.dependencies]` (`egui.workspace = true`). Never add a second egui version.

## Global rules

- Never block the UI thread. Disk, git, child processes and language-server calls run on a worker. The result comes back through a channel or `state.jobs`, and the UI calls `ctx.request_repaint()`.
- Never open a real IDE window without `HARWEX_IDE_BACKGROUND=1`. Any hidden `--test-*` flag also turns background mode on. A foreground window from an agent yanks the user to another macOS Space. Prefer the headless kittest suites; they open no window at all.
- Never run the `ide-editor` or `ide-term` examples. They open plain eframe windows and have no background mode.
- Never write to other repositories. This covers harwex-mono outside `rust/harwex-ide`. Tests never need another repository. Read-only checks there are fine. Do not run `yarn`, `npm install` or git writes in them. After a smoke run there, check with `find <repo> -newer <marker>` that nothing changed.
- Never touch `~/Library/Application Support/harwex-ide`. It holds the user's own IDE state. Background mode and the tests use their own storage.
- Never install toolchain components into `~/.rustup` or `~/.cargo`. Tests use the pinned tools that `cargo xtask test-tools` puts into `target/tools/` (see docs/testing.md).
- Do not commit and do not run `git add`. Other sessions share this repository's index.
- Do not write README files.
- Code and comments are in English. Comments explain why, not what. The JS/TS code style rules of harwex-mono do not apply here; rustfmt and clippy decide.
- A change that breaks an architecture rule needs a written reason under "Recorded exceptions" in `docs/architecture.md`.
- Never write an absolute user path (a home directory, a temp dir of this machine) into code, tests or docs. Name the env variable instead. `xtask/tests/no_machine_paths.rs` fails on home-directory and agent temp paths.

## Architecture rules (full text in docs/architecture.md)

1. The UI thread never waits.
2. No global locks. Share data through snapshots (a rope clone is cheap).
3. Language analysis lives in separate processes (tsserver, the TS 7 native server, rust-analyzer). Tree-sitter is used only for highlighting. Never write our own parser or type model for navigation.
4. No global index. The only index is the file-name index, and it respects `.gitignore`.
5. Lazy everything. A server starts with the first file of its language and stops after an idle timeout.
6. One server per toolchain: one TypeScript server per installation, one rust-analyzer per Cargo workspace.
7. The file system is the source of truth. Watch with `notify` and update only what changed.
8. No in-process plugins.
9. Speed has budgets in tests. A regression fails the build.
10. Per-project overrides live in `.harwex/ide.toml`. No global modes.

## Shared contracts

- Positions at every crate API are 0-based lines and 0-based columns in chars. Wire formats differ (tsserver is 1-based with UTF-16 offsets, LSP uses UTF-16 columns). Each crate converts in one place. `ide-term`'s `open_path` is the exception: it is 1-based as printed, so the app subtracts 1.
- Paths are canonical (`/var` becomes `/private/var`, symlinked workspace packages become their real path). Servers report real paths. Tabs are keyed by canonical path. Canonicalize on a worker, never on the UI thread, and through `dunce::canonicalize` or `ide_lsp::canonical`, never `std::fs::canonicalize` (`\\?\` on Windows).
- Library calls into `ide-git`, `ide-ts`, `ide-lsp` and `ide-dap` block. Call them only from worker threads.

## Done means

Every change ends with these two commands green, run from `rust/harwex-ide`:

```sh
cargo xtask test        # the full suite: cargo test --workspace, under the full-run lock
cargo clippy --workspace --all-targets -- -D warnings
```

All agents share one `target/`. During work, run only your own suites (`-p`, `--test app <suite>::`). Run the full suite once, at the end, through `cargo xtask test`: it waits while another full run is in progress, so two full runs never overlap. At most 2-3 agents build at the same time: macOS `syspolicyd` checks every new test binary, and more builds at once slow all of them down. A build error in a file you did not edit is another agent's work in progress: wait and run again, do not fix it (`docs/testing.md`, "One full run at a time").

A change to tests, fixtures or the tool lookup also needs `cargo xtask clean-check` green (zero failures, zero skips; `docs/testing.md`).

Every test has a time limit (`docs/testing.md`, "Time limits"): the driver's waits panic after 40 s, a frozen frame ends the test process after 30 s, and `cargo xtask nextest --workspace` (the pinned cargo-nextest from `cargo xtask test-tools`) kills a test after 180 s and names it. Wrap every test command in a wall-clock limit as well (`perl -e 'alarm 1800; exec @ARGV' cargo test ...`), and `sample <pid> 3` a run that seems stuck instead of waiting for it.

A UI change also needs its snapshots checked by eye (`docs/testing.md`, "Verify a UI change visually").

Log progress, timings and open problems in your task file's "Progress" section. Put a new contract or trap into the `CLAUDE.md` of its crate, short and without history. There is no project-wide status log.
