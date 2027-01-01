//! A Debug Adapter Protocol client.
//!
//! One [`Session`] is one adapter process (`lldb-dap`) and the one program it debugs. A session
//! is never restarted: a new run is a new `Session`. All calls block, so callers use worker
//! threads; `Session` is `Send + Sync`. Events arrive on the session's reader thread.
//!
//! Lines and columns are 0-based, columns count chars. `wire.rs` converts them.

mod adapter;
pub mod fake;
mod rust;
mod session;
mod type_clash;
mod wire;

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

pub use adapter::find_adapter;
pub use rust::{read_types_command, rust_init_commands, rust_type_name, source_map};
pub use session::Session;
pub use type_clash::{type_clashes, TypeClashes};

/// An init command that lets Ctrl+C ([`Session::interrupt`]) act as in a normal terminal: the
/// program gets the SIGINT. Without it LLDB keeps the signal and pauses the program.
pub const PASS_INTERRUPT: &str = "process handle -s false -p true -n false SIGINT";

/// How to start the adapter process.
#[derive(Clone, Debug)]
pub struct AdapterConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Extra environment of the adapter. The program's own goes into [`LaunchConfig::env`].
    pub env: Vec<(String, String)>,
    /// The limit of every request after the launch.
    pub request_timeout: Duration,
    /// The limit of the whole [`Session::launch`]. The first launch after an Xcode update took
    /// 7 s, and a big program loads its symbols here.
    pub launch_timeout: Duration,
}

impl AdapterConfig {
    pub fn new(program: impl Into<PathBuf>) -> AdapterConfig {
        AdapterConfig {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            request_timeout: Duration::from_secs(20),
            launch_timeout: Duration::from_secs(90),
        }
    }
}

/// The program to debug.
#[derive(Clone, Debug, Default)]
pub struct LaunchConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Added to the environment of the IDE, which the program inherits.
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// LLDB commands that run before the program is loaded, e.g. [`rust_init_commands`].
    pub init_commands: Vec<String>,
    /// LLDB commands that run after the program is loaded and before it starts, e.g.
    /// [`read_types_command`].
    pub pre_run_commands: Vec<String>,
    /// Source path prefixes: as compiled, and where the files are now (see [`source_map`]).
    pub source_map: Vec<(String, PathBuf)>,
    /// The tty for the program's input and output (`ide-term`'s `Terminal::open_pty`). Without
    /// it the output arrives as [`Event::Output`] and the program has no input.
    pub tty: Option<PathBuf>,
    pub stop_on_entry: bool,
}

/// Breakpoints that must be in place before the program starts.
#[derive(Clone, Debug, Default)]
pub struct InitialBreakpoints {
    pub files: Vec<(PathBuf, Vec<SourceBreakpoint>)>,
    /// Function names, e.g. `rust_panic`.
    pub functions: Vec<String>,
}

/// The adapter's answers to the [`InitialBreakpoints`], in the same order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchedBreakpoints {
    pub files: Vec<(PathBuf, Vec<BreakpointStatus>)>,
    pub functions: Vec<BreakpointStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceBreakpoint {
    pub line: usize,
    /// Stops only when this expression is true.
    pub condition: Option<String>,
    /// Stops only after this many hits.
    pub hit_condition: Option<String>,
    /// Prints this text and does not stop. `{expr}` inserts a value.
    pub log_message: Option<String>,
}

impl SourceBreakpoint {
    pub fn at(line: usize) -> SourceBreakpoint {
        SourceBreakpoint { line, ..SourceBreakpoint::default() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BreakpointStatus {
    /// Matches [`Event::Breakpoint`] and `hit_breakpoints`. `None` when the adapter refused it.
    pub id: Option<i64>,
    pub verified: bool,
    /// Where the breakpoint really is: the adapter moves it to the next line with code.
    pub line: Option<usize>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackTrace {
    pub frames: Vec<StackFrame>,
    /// Frames of the whole stack, when the adapter knows.
    pub total: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StackFrame {
    /// Valid until the program runs again.
    pub id: i64,
    pub name: String,
    /// Canonical when the file exists. `None` for code without debug info.
    pub path: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    /// The argument for [`Session::variables`], valid until the program runs again.
    pub reference: i64,
    /// Loading this scope is slow: only on demand.
    pub expensive: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    /// The debugger's type name. [`rust_type_name`] makes it readable.
    pub type_name: Option<String>,
    /// Not 0 when the value has children: the argument for [`Session::variables`].
    pub reference: i64,
    /// Number of children, when the adapter knows: named fields and indexed items.
    pub named: Option<usize>,
    pub indexed: Option<usize>,
    /// An expression that evaluates to this value, for a watch.
    pub evaluate_name: Option<String>,
}

/// The result of an expression or of an assignment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Evaluated {
    pub value: String,
    pub type_name: Option<String>,
    /// Not 0 when the value has children: the argument for [`Session::variables`].
    pub reference: i64,
    pub named: Option<usize>,
    pub indexed: Option<usize>,
}

/// Why an expression is evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalContext {
    Watch,
    Hover,
    /// The debug console. `lldb-dap` runs a text that starts with a backtick as an LLDB command.
    Repl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Stopped {
        /// `breakpoint`, `step`, `pause`, `exception`, `entry`, ...
        reason: String,
        thread: Option<i64>,
        description: Option<String>,
        text: Option<String>,
        hit_breakpoints: Vec<i64>,
        all_threads: bool,
    },
    /// The program runs again without a request of ours. An adapter may skip this event after
    /// `resume` and the steps: their `Ok` means the same.
    Continued,
    Output {
        /// `console`, `stdout`, `stderr`, ...
        category: String,
        text: String,
    },
    /// A breakpoint changed after it was set: resolved in a library, or moved.
    Breakpoint(BreakpointStatus),
    /// The program was started.
    Process { pid: u32 },
    /// The program ended. A final event follows.
    Exited { code: i64 },
    /// Final event: the session is over. The adapter may still run, so call
    /// [`Session::disconnect`] or drop the session.
    Terminated,
    /// Final event: the adapter ended by itself. `stderr` is the end of its error output.
    AdapterDied { stderr: String },
}

impl Event {
    /// Each session has exactly one final event, and it is the last one.
    pub fn is_final(&self) -> bool {
        matches!(self, Event::Terminated | Event::AdapterDied { .. })
    }
}

#[derive(Debug)]
pub enum Error {
    Spawn(std::io::Error),
    Timeout { command: String, after: Duration },
    /// The adapter process is gone. `stderr` is the end of its error output.
    Ended { stderr: String },
    /// The adapter refused the request, e.g. a wrong expression.
    Request { command: String, message: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Spawn(e) => write!(f, "failed to start the debug adapter: {e}"),
            Error::Timeout { command, after } => write!(f, "debug adapter `{command}` timed out after {after:?}"),
            Error::Ended { stderr } if stderr.trim().is_empty() => write!(f, "the debug session has ended"),
            Error::Ended { stderr } => write!(f, "the debug session has ended: {}", stderr.trim()),
            Error::Request { message, .. } => write!(f, "{}", message.trim()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Spawn(e) => Some(e),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
