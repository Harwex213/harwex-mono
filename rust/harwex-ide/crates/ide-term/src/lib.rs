//! Integrated terminal: a PTY (`portable-pty`) feeding an `alacritty_terminal` emulator, drawn
//! by an egui widget.
//!
//! Threads per terminal:
//! - reader: blocking reads from the PTY master, hands chunks to the parser over a bounded
//!   channel. The bound gives back-pressure, so a flood (`yes`) throttles the child instead of
//!   growing memory.
//! - parser: drains every chunk that is already queued, feeds them to the emulator under one
//!   lock, then asks egui for one repaint. Batching keeps lock traffic and repaints per frame,
//!   not per read.
//! - writer: owns the PTY input. Keys, pastes and the emulator's own replies (DA, DSR, OSC
//!   queries) go through a channel, so a large paste or a child that stops reading never
//!   blocks the UI or the parser.

mod blocks;
mod keys;
mod links;
mod theme;
mod view;

pub use keys::{key_to_bytes, paste_bytes, KeyMode};
pub use links::{
    hyperlink_at, is_openable_url, path_at, resolve as resolve_path, url_at, PathHit, UrlHit,
};
pub use theme::TerminalTheme;
pub use view::{TerminalResponse, TerminalView};

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, Handler};
#[cfg(unix)]
use portable_pty::SlavePty;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

/// Bytes the parser feeds to the emulator before it releases the lock so the UI can draw.
/// 256 KiB parse in about 2 ms, so a frame never waits long for the lock during a flood.
const MAX_LOCKED_BYTES: usize = 256 * 1024;
/// Read size and queue depth: at most 16 x 64 KiB waits between the reader and the parser.
const READ_CHUNK: usize = 64 * 1024;
const QUEUE_DEPTH: usize = 16;

pub(crate) type Emulator = Term<Listener>;

/// Grid size handed to the emulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GridSize {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// State the emulator reports through events. It is written on the parser thread while the
/// emulator lock is held, so it cannot live inside the emulator itself.
pub(crate) struct EventState {
    title: Mutex<Option<String>>,
    clipboard: Mutex<Option<String>>,
    palette: Mutex<TerminalTheme>,
    window: Mutex<WindowSize>,
    writer: Sender<Vec<u8>>,
}

#[derive(Clone)]
pub(crate) struct Listener(Arc<EventState>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let state = &self.0;
        match event {
            Event::Title(title) => *state.title.lock().unwrap() = Some(title),
            Event::ResetTitle => *state.title.lock().unwrap() = None,
            Event::ClipboardStore(_, text) => *state.clipboard.lock().unwrap() = Some(text),
            Event::PtyWrite(text) => {
                let _ = state.writer.send(text.into_bytes());
            }
            Event::ColorRequest(index, format) => {
                let rgb = state.palette.lock().unwrap().slot_rgb(index);
                let _ = state.writer.send(format(rgb).into_bytes());
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *state.window.lock().unwrap();
                let _ = state.writer.send(format(size).into_bytes());
            }
            _ => {}
        }
    }
}

/// Flags shared by the I/O threads and the UI.
pub(crate) struct IoState {
    /// Set by the parser after new output, cleared by the view when it draws. Only the
    /// false -> true edge requests a repaint, which coalesces a flood into one repaint per frame.
    dirty: AtomicBool,
    alive: AtomicBool,
    bytes: AtomicU64,
}

/// What to run and how big the PTY starts. `Terminal::spawn` uses the login shell.
#[derive(Clone, Debug)]
pub struct SpawnOptions {
    pub cwd: PathBuf,
    /// Program and arguments. `None` runs `$SHELL -l` (fallback `/bin/zsh`), on Windows
    /// `pwsh.exe` (fallback `powershell.exe`).
    pub command: Option<Vec<String>>,
    /// Extra environment, applied after `TERM`/`COLORTERM`.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Scrollback lines kept above the screen.
    pub scrollback: usize,
    /// More folders that relative paths in the output may start from, after the working
    /// directory. Rust prints paths from the workspace root, but runs tests in the package.
    pub link_dirs: Vec<PathBuf>,
}

impl SpawnOptions {
    pub fn new(cwd: &Path) -> Self {
        SpawnOptions {
            cwd: cwd.to_path_buf(),
            command: None,
            env: Vec::new(),
            cols: 80,
            rows: 24,
            scrollback: 10_000,
            link_dirs: Vec::new(),
        }
    }
}

pub struct Terminal {
    pub(crate) emulator: Arc<FairMutex<Emulator>>,
    pub(crate) events: Arc<EventState>,
    pub(crate) io: Arc<IoState>,
    master: Box<dyn MasterPty + Send>,
    /// `None` for `open_pty`, and inside `drop`, which hands the child to a reaper thread.
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    /// Our own handle of the slave side, held only by `open_pty` terminals until `finish`.
    #[cfg(unix)]
    slave: Mutex<Option<Box<dyn SlavePty + Send>>>,
    /// Whether this terminal started a child. Without one it lives as long as its PTY.
    has_child: bool,
    writer: Sender<Vec<u8>>,
    cwd: PathBuf,
    link_dirs: Vec<PathBuf>,
    ctx: egui::Context,
    program_name: String,
    killed: bool,
    pub(crate) size: GridSize,
    pub(crate) theme: TerminalTheme,
    pub(crate) view: view::ViewState,
}

#[cfg(unix)]
fn default_argv() -> Vec<String> {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/zsh".to_string());
    vec![shell, "-l".to_string()]
}

/// PowerShell 7 when it is on `PATH`, else the Windows PowerShell every Windows has. `$SHELL`
/// is ignored: on Windows only Git Bash and MSYS set it, and it names a POSIX path.
#[cfg(windows)]
fn default_argv() -> Vec<String> {
    let on_path = |exe: &str| {
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(exe).is_file()))
    };
    let shell = if on_path("pwsh.exe") { "pwsh.exe" } else { "powershell.exe" };
    vec![shell.to_string(), "-NoLogo".to_string()]
}

impl Terminal {
    /// Starts the user's login shell in `cwd`. `ctx` is used to request repaints on output.
    pub fn spawn(cwd: &Path, ctx: egui::Context) -> std::io::Result<Terminal> {
        Self::spawn_with(SpawnOptions::new(cwd), ctx)
    }

    pub fn spawn_with(options: SpawnOptions, ctx: egui::Context) -> std::io::Result<Terminal> {
        let pty_size = initial_size(&options);
        let pair = native_pty_system().openpty(pty_size).map_err(io_err)?;

        let argv = options
            .command
            .clone()
            .unwrap_or_else(default_argv);
        let program_name = program_name(&argv[0]);
        let mut cmd = CommandBuilder::from_argv(argv.iter().map(Into::into).collect());
        cmd.cwd(&options.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // Inherited values describe the terminal the IDE was started from, not this one.
        cmd.env("TERM_PROGRAM", "harwex-ide");
        cmd.env_remove("TERM_PROGRAM_VERSION");
        cmd.env_remove("TERM_SESSION_ID");
        cmd.env_remove("ITERM_SESSION_ID");
        // An app started from Finder has no locale, and zsh then mangles UTF-8 input.
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            cmd.env("LANG", "en_US.UTF-8");
        }
        for (k, v) in &options.env {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).map_err(io_err)?;
        // The master only sees EOF when every slave handle is closed, so ours must go now.
        drop(pair.slave);
        Self::attach(pair.master, Some(child), program_name, pty_size, options, ctx)
    }

    /// A terminal without a child, and the path of its tty. A debugger starts the program and
    /// connects it to that path, so the program sees a real terminal.
    ///
    /// The terminal keeps the tty open itself. Otherwise the reader would see the end of the
    /// output before the program opens the tty. Call [`Terminal::finish`] when the program has
    /// ended. `options.command` only names the terminal; `options.env` is not used.
    #[cfg(unix)]
    pub fn open_pty(options: SpawnOptions, ctx: egui::Context) -> std::io::Result<(Terminal, PathBuf)> {
        let pty_size = initial_size(&options);
        let pair = native_pty_system().openpty(pty_size).map_err(io_err)?;
        let tty = pair.master.tty_name().ok_or_else(|| io_err("the pty has no tty name"))?;
        if let Some(fd) = pair.master.as_raw_fd() {
            erase_whole_characters(fd);
        }
        let name = options
            .command
            .as_ref()
            .and_then(|argv| argv.first())
            .map_or_else(|| "program".to_string(), |program| program_name(program));
        let mut terminal = Self::attach(pair.master, None, name, pty_size, options, ctx)?;
        terminal.slave = Mutex::new(Some(pair.slave));
        Ok((terminal, tty))
    }

    /// ConPTY has no tty path that another process could open.
    #[cfg(not(unix))]
    pub fn open_pty(_options: SpawnOptions, _ctx: egui::Context) -> std::io::Result<(Terminal, PathBuf)> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "a terminal without a child needs a unix pty",
        ))
    }

    /// Closes our handle of the tty (`open_pty`). The terminal ends once the program has closed
    /// the tty too; all output up to then still arrives. Idempotent, and it does nothing for a
    /// terminal that has a child.
    pub fn finish(&self) {
        #[cfg(unix)]
        if let Some(slave) = self.slave.lock().unwrap().take() {
            // The last close of a tty waits until its output is read, so it must not run on the
            // UI thread. If the thread cannot start, the closure is dropped and closes it here.
            let _ = std::thread::Builder::new().name("ide-term-finish".into()).spawn(move || drop(slave));
        }
    }

    /// Starts the I/O threads on an open PTY.
    fn attach(
        master: Box<dyn MasterPty + Send>,
        child: Option<Box<dyn Child + Send + Sync>>,
        program_name: String,
        pty_size: PtySize,
        options: SpawnOptions,
        ctx: egui::Context,
    ) -> std::io::Result<Terminal> {
        let reader = master.try_clone_reader().map_err(io_err)?;
        let pty_writer = master.take_writer().map_err(io_err)?;

        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let size = GridSize {
            cols: pty_size.cols as usize,
            rows: pty_size.rows as usize,
        };
        let events = Arc::new(EventState {
            title: Mutex::new(None),
            clipboard: Mutex::new(None),
            palette: Mutex::new(TerminalTheme::default()),
            window: Mutex::new(WindowSize {
                num_lines: pty_size.rows,
                num_cols: pty_size.cols,
                cell_width: 8,
                cell_height: 16,
            }),
            writer: write_tx.clone(),
        });
        let config = Config {
            scrolling_history: options.scrollback,
            ..Config::default()
        };
        let emulator = Arc::new(FairMutex::new(Term::new(
            config,
            &size,
            Listener(events.clone()),
        )));
        let io = Arc::new(IoState {
            dirty: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            bytes: AtomicU64::new(0),
        });

        let (chunk_tx, chunk_rx) = mpsc::sync_channel::<Vec<u8>>(QUEUE_DEPTH);
        std::thread::Builder::new()
            .name("ide-term-reader".into())
            .spawn(move || read_loop(reader, chunk_tx))?;
        {
            let emulator = emulator.clone();
            let io = io.clone();
            let ctx = ctx.clone();
            std::thread::Builder::new()
                .name("ide-term-parser".into())
                .spawn(move || parse_loop(chunk_rx, emulator, io, ctx))?;
        }
        std::thread::Builder::new()
            .name("ide-term-writer".into())
            .spawn(move || write_loop(pty_writer, write_rx))?;

        Ok(Terminal {
            emulator,
            events,
            io,
            master,
            has_child: child.is_some(),
            child: Mutex::new(child),
            #[cfg(unix)]
            slave: Mutex::new(None),
            writer: write_tx,
            cwd: options.cwd,
            link_dirs: options.link_dirs,
            ctx,
            program_name,
            killed: false,
            size,
            theme: TerminalTheme::default(),
            view: view::ViewState::default(),
        })
    }

    /// The OSC 0/2 title when the program set one, else the program name (e.g. "zsh").
    pub fn title(&self) -> String {
        self.events
            .title
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.program_name.clone())
    }

    pub fn is_alive(&self) -> bool {
        if self.killed || !self.io.alive.load(Ordering::Acquire) {
            return false;
        }
        if !self.has_child {
            return true;
        }
        matches!(self.child.lock().unwrap().as_mut().map(|c| c.try_wait()), Some(Ok(None)))
    }

    /// Sends SIGHUP to the child, like closing a terminal window. Idempotent. An `open_pty`
    /// terminal has no child: it only closes its tty, and the debugger stops the program.
    pub fn kill(&mut self) {
        if !self.killed {
            self.killed = true;
            self.finish();
            // A reaped shell's pid may belong to another process by now: no SIGHUP for it.
            if let Some(c) = self.child.lock().unwrap().as_mut() {
                if !matches!(c.try_wait(), Ok(Some(_))) {
                    let _ = c.kill();
                }
            }
        }
    }

    /// How the child ended. `None` while it runs, and always without a child. A signal counts as
    /// a failure (code 1).
    pub fn exit_code(&self) -> Option<u32> {
        match self.child.lock().unwrap().as_mut()?.try_wait() {
            Ok(Some(status)) => Some(status.exit_code()),
            _ => None,
        }
    }

    /// A handle that prints into the terminal from any thread.
    pub fn printer(&self) -> Printer {
        Printer { emulator: self.emulator.clone(), io: self.io.clone(), ctx: self.ctx.clone() }
    }

    /// The folders that relative paths in the output may start from (`SpawnOptions::link_dirs`).
    pub(crate) fn link_dirs(&self) -> &[PathBuf] {
        &self.link_dirs
    }

    /// The directory the terminal was started in.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The pid of the shell this terminal started, `None` without a child (`open_pty`). The
    /// app's memory indicator leaves this process and its whole subtree out of its total.
    pub fn process_id(&self) -> Option<u32> {
        self.child.lock().unwrap().as_ref().and_then(|c| c.process_id())
    }

    /// The working directory of the foreground process (the shell after `cd`), when the OS
    /// can tell. Used to resolve relative paths in the output.
    pub fn current_dir(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        let leader = self.master.process_group_leader();
        // ConPTY has no foreground process group.
        #[cfg(not(unix))]
        let leader = None;
        let pid = leader.or_else(|| self.process_id().map(|p| p as i32))?;
        process_cwd(pid)
    }

    /// Writes raw bytes to the child's input.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.writer.send(bytes);
        }
    }

    /// Pastes text, bracketed when the program asked for it (DECSET 2004).
    pub fn paste(&self, text: &str) {
        let bracketed = self
            .emulator
            .lock()
            .mode()
            .contains(TermMode::BRACKETED_PASTE);
        self.write(paste_bytes(text, bracketed));
    }

    /// True while the program uses the alternate screen (vim, less, htop). Such programs want
    /// Escape and other keys the host app would otherwise take for itself.
    pub fn is_alt_screen(&self) -> bool {
        self.emulator.lock().mode().contains(TermMode::ALT_SCREEN)
    }

    /// Cmd+K: drops the scrollback and moves the cursor's line to the top of the screen.
    /// Doing it locally works for any shell, without the shell's help.
    pub fn clear(&self) {
        let mut term = self.emulator.lock();
        if !term.mode().contains(TermMode::ALT_SCREEN) {
            let cursor = term.grid().cursor.point;
            if cursor.line.0 > 0 {
                term.scroll_up(cursor.line.0 as usize);
                term.goto(0, cursor.column.0);
            }
        }
        term.grid_mut().clear_history();
        term.selection = None;
        term.scroll_display(Scroll::Bottom);
    }

    /// Resizes the emulator and the PTY (SIGWINCH). Cell sizes are in physical pixels and
    /// only matter for programs that ask (`CSI 14 t`).
    pub fn resize(&mut self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        let size = GridSize {
            cols: cols.max(2) as usize,
            rows: rows.max(1) as usize,
        };
        *self.events.window.lock().unwrap() = WindowSize {
            num_lines: size.rows as u16,
            num_cols: size.cols as u16,
            cell_width,
            cell_height,
        };
        if size == self.size {
            return;
        }
        self.size = size;
        self.emulator.lock().resize(size);
        let _ = self.master.resize(PtySize {
            rows: size.rows as u16,
            cols: size.cols as u16,
            pixel_width: cell_width.saturating_mul(size.cols as u16),
            pixel_height: cell_height.saturating_mul(size.rows as u16),
        });
    }

    /// Columns and rows of the grid.
    pub fn grid_size(&self) -> (usize, usize) {
        (self.size.cols, self.size.rows)
    }

    /// Visible screen text, one line per row with trailing spaces trimmed.
    pub fn screen_text(&self) -> String {
        let term = self.emulator.lock();
        let grid = term.grid();
        let offset = grid.display_offset() as i32;
        let mut out = String::new();
        for row in 0..grid.screen_lines() as i32 {
            let line = &grid[Line(row - offset)];
            let mut text: String = (0..grid.columns())
                .map(|c| match line[Column(c)].c {
                    '\t' => ' ',
                    c => c,
                })
                .collect();
            text.truncate(text.trim_end().len());
            out.push_str(&text);
            out.push('\n');
        }
        out
    }

    /// The last `rows` rows with the scrollback, whatever the view shows. Rows that only wrap a
    /// long line are joined.
    pub fn tail_text(&self, rows: usize) -> String {
        let term = self.emulator.lock();
        let grid = term.grid();
        let last = grid.screen_lines() as i32 - 1;
        let first = (last + 1 - rows as i32).max(-(grid.history_size() as i32));
        let mut out = String::new();
        for row in first..=last {
            let line = &grid[Line(row)];
            let wraps = grid.columns() > 0 && line[Column(grid.columns() - 1)].flags.contains(alacritty_terminal::term::cell::Flags::WRAPLINE);
            let text: String = (0..grid.columns()).map(|c| line[Column(c)].c).map(|c| if c == '\t' { ' ' } else { c }).collect();
            out.push_str(if wraps { &text } else { text.trim_end() });
            if !wraps {
                out.push('\n');
            }
        }
        out
    }

    /// Total bytes the emulator has parsed, for throughput measurements.
    pub fn bytes_processed(&self) -> u64 {
        self.io.bytes.load(Ordering::Relaxed)
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        if theme != self.theme {
            *self.events.palette.lock().unwrap() = theme.clone();
            self.theme = theme;
        }
    }

    pub fn theme(&self) -> &TerminalTheme {
        &self.theme
    }

    /// Scrolls the view back to the live screen.
    pub fn scroll_to_bottom(&self) {
        self.emulator.lock().scroll_display(Scroll::Bottom);
    }

    pub(crate) fn take_osc52_clipboard(&self) -> Option<String> {
        self.events.clipboard.lock().unwrap().take()
    }
}

/// Prints text of the host app into a terminal, as if the program had written it. The build
/// output of a debugged program goes this way: it comes from a pipe, not from the tty.
///
/// The text has a parser of its own, so it must not arrive between two halves of an escape
/// sequence of the program. Print before the program starts or after it has ended.
#[derive(Clone)]
pub struct Printer {
    emulator: Arc<FairMutex<Emulator>>,
    io: Arc<IoState>,
    ctx: egui::Context,
}

impl Printer {
    /// Colors and other escape sequences work. `\n` starts a new line.
    pub fn print(&self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let mut parser: ansi::Processor = ansi::Processor::new();
        parser.advance(&mut *self.emulator.lock(), text.as_bytes());
        if !self.io.dirty.swap(true, Ordering::AcqRel) {
            self.ctx.request_repaint();
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.kill();
        // portable-pty's kill waits 200 ms for the SIGHUP and then sends SIGKILL without a
        // wait, and a dropped `std::process::Child` never waits. Only the parent can reap a
        // zombie, so the shell would stay one until the IDE exits. The wait runs on a thread:
        // a terminal drops on the UI thread.
        let Some(mut child) = self.child.get_mut().ok().and_then(Option::take) else { return };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = std::thread::Builder::new().name("ide-term-reaper".into()).spawn(move || {
            let _ = child.wait();
        });
    }
}

fn initial_size(options: &SpawnOptions) -> PtySize {
    PtySize {
        rows: options.rows.max(1),
        cols: options.cols.max(2),
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn program_name(program: &str) -> String {
    Path::new(program)
        .file_name()
        .map_or_else(|| program.to_string(), |n| n.to_string_lossy().into_owned())
}

/// Makes Backspace erase a whole UTF-8 character while the program reads a line. A shell edits
/// its line itself, but a debugged program uses the tty's own editing, which by default erases
/// one byte and leaves half a letter.
#[cfg(unix)]
fn erase_whole_characters(fd: std::os::fd::RawFd) {
    // SAFETY: both calls get an open descriptor and a termios that lives through the call; a
    // failed tcgetattr leaves the settings untouched.
    unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut termios) == 0 {
            termios.c_iflag |= libc::IUTF8;
            libc::tcsetattr(fd, libc::TCSANOW, &termios);
        }
    }
}

/// portable-pty reports `anyhow::Error`; the public API promises `std::io::Error`.
fn io_err(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

fn read_loop(mut reader: Box<dyn Read + Send>, tx: SyncSender<Vec<u8>>) {
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // EIO is how macOS and Linux report that the child side closed.
            Err(_) => break,
        }
    }
}

fn parse_loop(
    rx: Receiver<Vec<u8>>,
    emulator: Arc<FairMutex<Emulator>>,
    io: Arc<IoState>,
    ctx: egui::Context,
) {
    let mut parser: ansi::Processor = ansi::Processor::new();
    let notify = |io: &IoState| {
        if !io.dirty.swap(true, Ordering::AcqRel) {
            ctx.request_repaint();
        }
    };
    loop {
        // A synchronized update (DECSET 2026) holds output back until it ends or times out,
        // so wake up at the deadline even if no more bytes arrive.
        let first = match parser.sync_timeout().sync_timeout() {
            Some(deadline) => {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(chunk) => Some(chunk),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(chunk) => Some(chunk),
                Err(_) => break,
            },
        };
        let mut term = emulator.lock();
        let mut parsed = 0usize;
        if let Some(chunk) = first {
            parser.advance(&mut *term, &chunk);
            parsed += chunk.len();
            while parsed < MAX_LOCKED_BYTES {
                match rx.try_recv() {
                    Ok(chunk) => {
                        parser.advance(&mut *term, &chunk);
                        parsed += chunk.len();
                    }
                    Err(_) => break,
                }
            }
        }
        if parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|d| d <= Instant::now())
        {
            parser.stop_sync(&mut *term);
        }
        drop(term);
        io.bytes.fetch_add(parsed as u64, Ordering::Relaxed);
        notify(&io);
    }
    let mut term = emulator.lock();
    parser.stop_sync(&mut *term);
    parser.advance(&mut *term, b"\r\n\x1b[0;2m[Process completed]\x1b[0m");
    drop(term);
    io.alive.store(false, Ordering::Release);
    notify(&io);
}

fn write_loop(mut writer: Box<dyn Write + Send>, rx: Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if writer
            .write_all(&bytes)
            .and_then(|_| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

#[cfg(target_os = "macos")]
fn process_cwd(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: proc_pidinfo fills a plain C struct of the size we pass; a short result means
    // failure and the buffer is not read.
    unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        );
        if n != size {
            return None;
        }
        let path = &info.pvi_cdir.vip_path;
        let bytes =
            std::slice::from_raw_parts(path.as_ptr() as *const u8, std::mem::size_of_val(path));
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        (len > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..len])))
    }
}

#[cfg(target_os = "linux")]
fn process_cwd(pid: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cwd(_pid: i32) -> Option<PathBuf> {
    None
}

/// ConPTY: the shell scripts of the unix tests have no Windows twin, so these only check that a
/// console program starts, prints into the grid, reads input and exits.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::time::Duration;

    fn wait_for(term: &Terminal, what: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            let text = term.screen_text();
            if what(&text) || start.elapsed() > Duration::from_secs(10) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn cmd(script: &str) -> SpawnOptions {
        let mut options = SpawnOptions::new(&std::env::temp_dir());
        options.command = Some(vec!["cmd.exe".into(), "/d".into(), "/c".into(), script.into()]);
        options
    }

    #[test]
    fn echo_lands_in_the_grid_and_the_child_exits() {
        let term = Terminal::spawn_with(cmd("echo hi-from-conpty"), egui::Context::default()).unwrap();
        let text = wait_for(&term, |t| t.contains("hi-from-conpty"));
        assert!(text.contains("hi-from-conpty"), "screen was:\n{text}");
        assert!(!term.title().is_empty());
        let start = Instant::now();
        while term.is_alive() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!term.is_alive());
    }

    #[test]
    fn input_reaches_the_child() {
        let term = Terminal::spawn_with(cmd("set /p x=ask: & call echo got:%x%"), egui::Context::default()).unwrap();
        wait_for(&term, |t| t.contains("ask:"));
        term.write("abc\r");
        let text = wait_for(&term, |t| t.contains("got:abc"));
        assert!(text.contains("got:abc"), "screen was:\n{text}");
    }

    #[test]
    fn dropped_terminal_ends_its_child() {
        let term = Terminal::spawn_with(cmd("echo ready & ping -n 30 127.0.0.1 >nul"), egui::Context::default()).unwrap();
        wait_for(&term, |t| t.contains("ready"));
        let pid = term.process_id().unwrap();
        drop(term);
        let start = Instant::now();
        while std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        {
            assert!(start.elapsed() < Duration::from_secs(10), "pid {pid} still runs");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait_for(term: &Terminal, what: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            let text = term.screen_text();
            if what(&text) || start.elapsed() > Duration::from_secs(10) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn tail_text_has_the_scrollback_and_whole_lines() {
        let long = "x".repeat(200);
        let term = Terminal::spawn_with(sh(&format!("echo {long}; for i in $(seq 1 80); do echo line $i; done; echo end")), egui::Context::default()).unwrap();
        wait_for(&term, |text| text.contains("end"));
        let text = term.tail_text(400);
        assert!(text.contains(&format!("{long}\nline 1\n")) && text.contains("line 80\nend\n"), "{text}");
        assert!(!term.tail_text(30).contains("line 1\n"));
    }

    fn sh(script: &str) -> SpawnOptions {
        let mut options = SpawnOptions::new(&std::env::temp_dir());
        options.command = Some(vec!["/bin/sh".into(), "-c".into(), script.into()]);
        options
    }

    /// Whether `pid` still exists. A zombie still takes signal 0, so only a reaped process
    /// answers `ESRCH`. (`ps` is not allowed in the clean-check sandbox.)
    fn exists(pid: u32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[test]
    fn dropped_terminal_leaves_no_zombie() {
        // The second shell ignores SIGHUP, so the kill falls back to SIGKILL.
        for script in ["echo ready; sleep 30", "trap '' HUP; echo ready; while :; do sleep 1; done"] {
            let term = Terminal::spawn_with(sh(script), egui::Context::default()).unwrap();
            wait_for(&term, |t| t.lines().any(|l| l == "ready"));
            let pid = term.process_id().unwrap();
            drop(term);
            let start = Instant::now();
            while exists(pid) {
                assert!(start.elapsed() < Duration::from_secs(10), "{script:?}: pid {pid} was never reaped");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn echo_hi_lands_in_the_grid() {
        let term = Terminal::spawn_with(sh("echo hi"), egui::Context::default()).unwrap();
        let text = wait_for(&term, |t| t.lines().any(|l| l == "hi"));
        assert!(text.lines().any(|l| l == "hi"), "screen was:\n{text}");
        let start = Instant::now();
        while term.is_alive() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!term.is_alive());
    }

    #[test]
    fn env_title_and_input() {
        let mut options =
            sh(r#"printf '\033]0;my title\007'; echo "$TERM $COLORTERM"; read x; echo "got:$x""#);
        options.cols = 100;
        let term = Terminal::spawn_with(options, egui::Context::default()).unwrap();
        let text = wait_for(&term, |t| t.contains("xterm-256color truecolor"));
        assert!(
            text.contains("xterm-256color truecolor"),
            "screen was:\n{text}"
        );
        assert_eq!(term.title(), "my title");
        term.write("abc\r");
        let text = wait_for(&term, |t| t.contains("got:abc"));
        assert!(text.contains("got:abc"), "screen was:\n{text}");
    }

    #[test]
    fn resize_reaches_the_child() {
        let mut term =
            Terminal::spawn_with(sh("read x; stty size"), egui::Context::default()).unwrap();
        term.resize(120, 40, 16, 32);
        // Let the resize land before the child asks for it.
        std::thread::sleep(Duration::from_millis(100));
        term.write("\r");
        let text = wait_for(&term, |t| t.contains("40 120"));
        assert!(text.contains("40 120"), "screen was:\n{text}");
        assert_eq!(term.grid_size(), (120, 40));
    }

    #[test]
    fn clear_drops_scrollback() {
        let term = Terminal::spawn_with(sh("seq 1 100; read x"), egui::Context::default()).unwrap();
        wait_for(&term, |t| t.contains("100"));
        assert!(term.emulator.lock().grid().history_size() > 0);
        term.clear();
        assert_eq!(term.emulator.lock().grid().history_size(), 0);
    }

    /// Runs `script` with its stdio on `tty`, the way a debugger starts a program: the program
    /// opens the path, and nothing makes it the terminal's child.
    fn run_on(tty: &Path, script: &str) -> std::process::Child {
        let open = || std::fs::OpenOptions::new().read(true).write(true).open(tty).unwrap();
        std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(open())
            .stdout(open())
            .stderr(open())
            .spawn()
            .unwrap()
    }

    fn wait_dead(term: &Terminal) {
        let start = Instant::now();
        while term.is_alive() {
            assert!(start.elapsed() < Duration::from_secs(10), "the terminal never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn open_pty_shows_what_a_program_writes_to_the_tty() {
        let (term, tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        assert!(tty.is_absolute() && tty.exists(), "{tty:?}");
        assert!(term.is_alive(), "alive before any program opens the tty");
        assert_eq!(term.process_id(), None);
        assert_eq!(term.current_dir(), None);
        assert_eq!(term.title(), "program");
        // Two programs in a row: the first one closing the tty must not end the terminal.
        assert!(run_on(&tty, "echo 'Привет, ж → 漢字'; echo second line").wait().unwrap().success());
        let text = wait_for(&term, |t| t.contains("second line"));
        let lines: Vec<&str> = text.lines().take(2).collect();
        // A wide char takes two cells, and the second one reads as a space.
        assert_eq!(lines, ["Привет, ж → 漢 字", "second line"], "screen was:\n{text}");
        assert!(run_on(&tty, "test -t 0 && test -t 1 && echo is-a-tty").wait().unwrap().success());
        let text = wait_for(&term, |t| t.contains("is-a-tty"));
        assert!(text.contains("is-a-tty"), "screen was:\n{text}");
        assert!(term.is_alive());
    }

    #[test]
    fn printed_text_shows_next_to_the_program_output() {
        let (term, _tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        let printer = term.printer();
        std::thread::spawn(move || printer.print("one\n\x1b[1;31mtwo\x1b[0m\r\n")).join().unwrap();
        assert!(term.screen_text().starts_with("one\ntwo\n"), "screen was:\n{}", term.screen_text());
        assert_eq!(term.exit_code(), None, "a terminal without a child has no exit code");
    }

    #[test]
    fn exit_code_of_the_child() {
        let mut options = SpawnOptions::new(&std::env::temp_dir());
        options.command = Some(vec!["/bin/sh".into(), "-c".into(), "exit 3".into()]);
        let term = Terminal::spawn_with(options, egui::Context::default()).unwrap();
        let start = Instant::now();
        while term.exit_code().is_none() && start.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(term.exit_code(), Some(3));
    }

    #[test]
    fn open_pty_input_reaches_the_program_and_backspace_erases_a_letter() {
        let (term, tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        let mut program = run_on(&tty, r#"echo ready; read x; echo "got:$x.""#);
        wait_for(&term, |t| t.contains("ready"));
        term.write("жы\x7f\r");
        let text = wait_for(&term, |t| t.contains("got:"));
        assert!(text.contains("got:ж."), "screen was:\n{text}");
        assert!(program.wait().unwrap().success());
    }

    #[test]
    fn open_pty_resize_reaches_the_tty() {
        let (mut term, tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        assert!(run_on(&tty, "stty size").wait().unwrap().success());
        let text = wait_for(&term, |t| t.contains("24 80"));
        assert!(text.contains("24 80"), "screen was:\n{text}");
        term.resize(120, 40, 16, 32);
        assert_eq!(term.grid_size(), (120, 40));
        assert!(run_on(&tty, "stty size").wait().unwrap().success());
        let text = wait_for(&term, |t| t.contains("40 120"));
        assert!(text.contains("40 120"), "screen was:\n{text}");
    }

    #[test]
    fn finish_ends_the_terminal_after_the_last_output() {
        let (term, tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        let mut program = run_on(&tty, "echo one; read x; seq 1 500; echo last");
        wait_for(&term, |t| t.contains("one"));
        // The program still holds the tty, so its later output must arrive.
        term.finish();
        term.finish();
        assert!(term.is_alive(), "alive while the program holds the tty");
        term.write("\r");
        assert!(program.wait().unwrap().success());
        wait_dead(&term);
        let text = term.screen_text();
        assert!(text.contains("last") && text.contains("[Process completed]"), "screen was:\n{text}");
    }

    #[test]
    fn kill_without_a_child_ends_the_terminal() {
        let (mut term, tty) = Terminal::open_pty(SpawnOptions::new(&std::env::temp_dir()), egui::Context::default()).unwrap();
        run_on(&tty, "echo hi").wait().unwrap();
        wait_for(&term, |t| t.contains("hi"));
        term.kill();
        assert!(!term.is_alive());
        term.kill();
        // Nobody holds the tty any more, so the reader thread ends too.
        let start = Instant::now();
        while term.io.alive.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(10), "the reader never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn finish_leaves_a_terminal_with_a_child_alone() {
        let term = Terminal::spawn_with(sh("echo ready; read x; echo got:$x"), egui::Context::default()).unwrap();
        wait_for(&term, |t| t.contains("ready"));
        term.finish();
        assert!(term.is_alive());
        term.write("abc\r");
        let text = wait_for(&term, |t| t.contains("got:abc"));
        assert!(text.contains("got:abc"), "screen was:\n{text}");
    }

    /// `cargo test -p ide-term --release -- --ignored --nocapture throughput`
    ///
    /// `yes | head -c` straight into a tty is limited by macOS `head`, which line-buffers on a
    /// tty and issues one write per "y\n". The `| cat` variant shows what the terminal itself
    /// sustains.
    #[test]
    #[ignore]
    fn throughput() {
        for script in ["yes | head -c 50000000 | cat", "yes | head -c 50000000"] {
            let term = Terminal::spawn_with(sh(script), egui::Context::default()).unwrap();
            let start = Instant::now();
            while term.is_alive() && start.elapsed() < Duration::from_secs(120) {
                std::thread::sleep(Duration::from_millis(2));
            }
            let secs = start.elapsed().as_secs_f64();
            let mb = term.bytes_processed() as f64 / 1e6;
            eprintln!(
                "{script}: parsed {mb:.1} MB in {secs:.2} s = {:.0} MB/s",
                mb / secs
            );
            assert!(mb >= 50.0);
        }
    }
}
