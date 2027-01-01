# ide-dap

A Debug Adapter Protocol client. It exists so the app can debug Rust programs through the `lldb-dap` of Xcode. One `Session` is one adapter process and one program. `LspClient` does not fit: it restarts a dead server, and a debug session must never restart.

## Boundaries

- Never depend on egui. Keep the dependencies at `ide-lsp` (framing, `kill_tree`, `canonical`) and `serde_json`.
- No cargo, no breakpoint storage, no UI state. The app decides what to launch and where breakpoints are.
- `src/wire.rs` is the only place that knows JSON field names of answers and events, and the only place that converts positions.

## Contract

- All calls block. `Session` is `Send + Sync`. Requests from many threads run at the same time.
- Lines and columns are 0-based, columns count chars. The wire counts from 1, and its columns are UTF-8 bytes.
- `on_event` runs on the reader thread. It must not block and must not call the session: the response could never arrive.
- Exactly one final event per session (`Event::is_final`), and it is the last event. `Terminated`: the program ended, or we stopped the session. `AdapterDied`: a crash.
- After `Terminated` the adapter still runs (2 GB for a big program). Call `disconnect(true)` on a worker, or drop the session.
- `Stopped` can arrive before `launch` returns.
- `launch` works once. A refused breakpoint comes back unverified with the reason. Any other error kills the adapter.
- References of frames, scopes and variables end when the program runs. `lldb-dap` answers an old reference with an empty list or with another value, not with an error. The app drops answers from an older stop.
- `interrupt()` sends SIGINT to the program's group. LLDB stops the program on that signal unless the launch runs `PASS_INTERRUPT`; then the program gets it, as in a normal terminal.
- `disconnect` waits (0.3 s for a real program, at most 11 s). `kill` and drop never wait.
- `disconnect(false)` leaves the program running, also when `kill` or drop follows.
- `type_name` is LLDB's text. Pass it through `rust_type_name` for display.

## Test

```sh
cargo test -p ide-dap
cargo run -p ide-dap --example smoke -- <program> <source file> <line>   # the real lldb-dap
```

Tests use the scripted fake adapter; `src/fake.rs` describes its script. Tests of the app get it with `ide_dap::fake::install(dir, &script)`, which returns a path for `find_adapter(Some(path))`. Run the smoke after an Xcode update and after every change of the launch or of the stop. It needs a program that reaches the line without input and then ends.

## Traps (measured with lldb-1703)

- Never use `runInTerminal`. macOS refuses the attach, and the launch hangs. `LaunchConfig::tty` connects the program to a terminal instead.
- The `launch` response can arrive at any point of the handshake. Never wait for it before `configurationDone`.
- `debugserver` kills a paused program when the adapter dies, but lets a running one go. So `kill` sends a signal to a running program, and only to a running one: a second SIGKILL to a paused program leaves a zombie that nobody reaps.
- A session killed in the middle of a launch needs up to 1 s until `debugserver` and the program are gone.
- Before the `process` event the session does not know the program, so it relies on `debugserver` there. One program stayed behind, suspended, after a kill in the middle of a launch while the Mac went to sleep. 75 such kills on an awake Mac left nothing.
- `debugserver` and the program are not in the adapter's process group. The program leads its own group.
- While the program loads, `lldb-dap` reports good breakpoints as unverified with the address `0xFFFFFFFFFFFFFFFF`. `wire.rs` drops these events.
- A pause arrives as `exception` with `signal SIGSTOP`. The session turns it into `pause`.
- `setVariable` answers with `result` instead of `value`.
- `char` is `i8`, and `char32_t` is a Rust `char`. But in names that rustc writes itself (tuples, slices, enums) `char` is a Rust `char`.
- Formatters come from the toolchain. Rust 1.97 shows a struct as `app::User @ 0x16f...`, and 1.100 as `{name:"Bob", age:5}`. A pointer has one child `*name` in 1.97, and the fields of its target in 1.100.
- LLDB gets some enum variants wrong: `None::<String>` came out as `Some("garbage")`. `src/enum_variant.py` repairs that on top of rustc's formatters; its head lists the bugs. What it cannot know shows as `<unknown variant>` or `<unknown value>`. Never show such a text as a value.
- A variant and a struct with the same name and size are mixed up, and LLDB can then hang for good. `type_clashes` finds them in the sources, and `read_types_command` in `pre_run_commands` makes LLDB read the structs first.
- `evaluate` is C++ and applies fix-its, whatever `target.auto-apply-fixits` says. With `w: &W`, `w.0` answers `0`; with `v: &Vec`, `v[1]` answers garbage. Evaluate single names only.
- `hover` context cannot do `self.x`. Use `watch`.
- Conditions get no fix-its: a reference needs `->`, and a tuple field is `__0`. A condition with an error stops the program, and the reason comes as `stderr` output before the stop.
- Hit condition `"4"` stops at the 4th hit and at every later one.
- Shadowed locals are named `a @ main.rs:4`, with the built line.
- `setVariable` takes a `char` as the number of its code point. The reason of a refusal is in `body.message`. On a pointer it changes the pointer.
- At the closing brace of a function the locals can be empty.
- `xcrun` opens an install dialog when there are no developer tools. `find_adapter` asks `xcode-select -p` first.
