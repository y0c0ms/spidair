//! The Jobs tab's shell: one interactive shell child in a pseudo-terminal, its output parsed into a screen that the panel
//! draws.
//!
//! The child gets its own pty (a `ConPTY` on Windows): spidair writes the keys into it and reads its output back, so the
//! console spidair runs on is read by spidair alone (#33). A reader thread feeds the bytes to a `vt100` parser; the
//! panel draws the parser's screen, follows the pane's size, and scrolls back through the parser's scrollback.
//!
//! The shell starts when [`PanelTerminal::start`] is called (the Jobs tab does it on the first focus) and ends with
//! [`PanelTerminal::stop`] or when the terminal is dropped: that kills the shell's whole process group on Unix (the
//! shell leads its own session, see `portable-pty`), and its Job Object on Windows. A shell that exits stays on screen
//! with its last output until it is started again.

mod keys;

use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Widget};
use spidair_proctree::ProcessTree;

use crate::theme::{Theme, Token};

/// The lines the parser keeps above the screen for the scrollback.
const SCROLLBACK: usize = 5_000;
/// The size the screen starts at, before the first draw tells the real one.
const START_SIZE: (u16, u16) = (24, 80);
/// The shell's program on Windows when no `SPIDAIR_SHELL` names one.
#[cfg(windows)]
const DEFAULT_SHELL: &str = "powershell.exe";
/// The shell's program on Unix when `$SHELL` is not set.
#[cfg(not(windows))]
const DEFAULT_SHELL: &str = "/bin/sh";

/// The program a shell runs before the host gives one (see `shell_detect`): the platform default.
#[must_use]
pub(super) fn default_program() -> String {
    DEFAULT_SHELL.to_owned()
}

/// The name of a shell program for the header: its file name without `.exe` (`pwsh` for `C:\…\pwsh.exe`).
fn shell_name(program: &str) -> &str {
    let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
    file.strip_suffix(".exe").unwrap_or(file)
}

/// A running shell: its pty, its writer, the child, and the parser its output is read into.
struct Live {
    master: Box<dyn MasterPty + Send>,
    /// Shared with the reader thread, which answers the shell's cursor-position queries (see [`read_output`]).
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn Child + Send + Sync>,
    /// The Job Object on Windows (a no-op on Unix, where [`kill_group`] does the job).
    tree: ProcessTree,
    parser: Arc<Mutex<vt100::Parser>>,
    /// Set by the reader thread after each chunk of output; the Jobs tab takes it to redraw.
    dirty: Arc<AtomicBool>,
    /// The child has exited (seen by [`PanelTerminal::poll`]); its screen stays.
    ended: bool,
}

impl Live {
    /// Sizes the pty and the parser's screen to `rows` by `cols`.
    fn resize(&mut self, rows: u16, cols: u16) {
        self.master.resize(pty_size(rows, cols)).ok();
        if let (Some(rows), Some(cols)) = (NonZeroU16::new(rows), NonZeroU16::new(cols)) {
            lock(&self.parser).screen_mut().set_size(rows, cols);
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // The group first (the shell's jobs too), then the child itself, reaped so no zombie is left behind.
        kill_group(self.child.process_id());
        self.tree.kill();
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// The Jobs tab's shell. See the [module docs](self).
pub(super) struct PanelTerminal {
    program: String,
    pub(in crate::panel::side) cwd: PathBuf,
    live: Option<Live>,
    /// Why the last start failed; shown until the next start.
    failed: Option<String>,
    /// The screen's size (rows, columns) the pty and the parser have.
    size: (u16, u16),
    /// Lines scrolled back from the live screen; 0 is the live screen.
    scroll: usize,
}

impl PanelTerminal {
    /// A terminal that runs `program` in `cwd` once started. Nothing runs until [`PanelTerminal::start`].
    #[must_use]
    pub(super) fn new(program: String, cwd: PathBuf) -> Self {
        Self {
            program,
            cwd,
            live: None,
            failed: None,
            size: START_SIZE,
            scroll: 0,
        }
    }

    /// Changes the folder the next start runs in. A running shell is ended first: it runs in the folder it started in.
    pub(super) fn set_cwd(&mut self, cwd: PathBuf) {
        if self.cwd != cwd {
            self.stop();
            self.cwd = cwd;
        }
    }

    /// Whether a shell runs now (started, and not exited).
    #[must_use]
    pub(super) fn is_running(&self) -> bool {
        self.live.as_ref().is_some_and(|live| !live.ended)
    }

    /// The program the next start runs. A shell that runs keeps the program it started with.
    pub(super) fn set_program(&mut self, program: String) {
        self.program = program;
    }

    /// Starts the shell, ending the one that runs (or ended) first. A start that fails is shown in the title.
    pub(super) fn start(&mut self) {
        self.stop();
        match spawn(&self.program, &self.cwd, self.size) {
            Ok(live) => {
                self.live = Some(live);
                self.failed = None;
            }
            Err(e) => self.failed = Some(e.to_string()),
        }
        self.scroll = 0;
    }

    /// Ends the shell and its process group now.
    pub(super) fn stop(&mut self) {
        self.live = None;
        self.scroll = 0;
    }

    /// Notes whether the shell has exited since the last look: true once, when it has.
    pub(super) fn poll(&mut self) -> bool {
        let Some(live) = self.live.as_mut().filter(|live| !live.ended) else {
            return false;
        };
        if matches!(live.child.try_wait(), Ok(None)) {
            return false;
        }
        live.ended = true;
        true
    }

    /// Whether the shell printed since the last call (the reader thread's flag, taken).
    pub(super) fn take_dirty(&mut self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.dirty.swap(false, Ordering::AcqRel))
    }

    /// Sizes the screen to `rows` by `cols` (the pane's inner size): the pty and the parser follow it.
    pub(super) fn fit(&mut self, rows: u16, cols: u16) {
        if (rows, cols) == self.size || rows == 0 || cols == 0 {
            return;
        }
        self.size = (rows, cols);
        if let Some(live) = self.live.as_mut() {
            live.resize(rows, cols);
        }
    }

    /// A key for the shell: its bytes go to the pty, except shift+PageUp and shift+PageDown, which scroll the
    /// scrollback. Any other key first returns the screen to the live view.
    pub(super) fn key(&mut self, key: KeyEvent) {
        let page = isize::try_from(self.size.0.saturating_sub(1).max(1)).unwrap_or(isize::MAX);
        match (key.modifiers.contains(KeyModifiers::SHIFT), key.code) {
            (true, KeyCode::PageUp) => self.scroll_by(page),
            (true, KeyCode::PageDown) => self.scroll_by(-page),
            _ if self.is_running() => {
                self.scroll_to_live();
                if let Some(live) = self.live.as_mut() {
                    let application_cursor = lock(&live.parser).screen().application_cursor();
                    write_all(&live.writer, &keys::encode(key, application_cursor));
                }
            }
            _ => {}
        }
    }

    /// Pasted text for the shell: one write, wrapped in the bracketed-paste markers when the shell turned them on.
    pub(super) fn paste(&mut self, text: &str) {
        if !self.is_running() {
            return;
        }
        self.scroll_to_live();
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let bracketed = lock(&live.parser).screen().bracketed_paste();
        if bracketed {
            // The text cannot end the paste early: a literal end marker in it is dropped.
            let body = text.replace("\x1b[201~", "");
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend_from_slice(body.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            write_all(&live.writer, &bytes);
        } else {
            write_all(&live.writer, text.as_bytes());
        }
    }

    /// Scrolls the scrollback by `lines` (positive: back into the history). The parser clamps it to what it kept.
    pub(super) fn scroll_by(&mut self, lines: isize) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let mut parser = lock(&live.parser);
        parser
            .screen_mut()
            .set_scrollback(self.scroll.saturating_add_signed(lines));
        self.scroll = parser.screen().scrollback();
    }

    fn scroll_to_live(&mut self) {
        let back = isize::try_from(self.scroll).unwrap_or(isize::MAX);
        self.scroll_by(-back);
    }

    /// Draws the terminal into `area`: a rule above and below it (the lower one is the divider), the title in the
    /// upper rule, and the screen inside. The screen is sized to the inside first.
    pub(super) fn draw(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, focused: bool) {
        self.poll();
        let block = Block::new()
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(theme.fg(if focused { Token::Accent } else { Token::Dim }))
            .title(Line::styled(self.title(focused), theme.fg(Token::Dim)));
        let inner = block.inner(area);
        block.render(area, buf);
        self.fit(inner.height, inner.width);
        if self.live.is_some() {
            // An ended shell keeps its last screen on show.
            self.paint(inner, buf, focused);
        } else {
            let hint = self.idle_text();
            buf.set_stringn(inner.x, inner.y, hint, usize::from(inner.width), theme.fg(Token::Dim));
        }
    }

    /// The upper rule's title: what the shell is and what the next key does.
    fn title(&self, focused: bool) -> String {
        let name = shell_name(&self.program);
        if let Some(error) = &self.failed {
            format!(" shell · {name} could not start: {error} ")
        } else if self.live.as_ref().is_some_and(|live| live.ended) {
            format!(" shell · {name} ended, enter to restart ")
        } else if !self.is_running() {
            format!(" shell · {name} · enter starts it ")
        } else if focused {
            format!(" shell · {name} · ctrl+\\ back to the prompt ")
        } else {
            format!(" shell · {name} · enter focuses it ")
        }
    }

    /// The line drawn in the body while no shell runs.
    fn idle_text(&self) -> String {
        format!("{} runs in {}", self.program, self.cwd.display())
    }

    /// Paints the parser's screen into `area`, with the cursor as a reversed cell while focused and at the live view.
    fn paint(&self, area: Rect, buf: &mut Buffer, focused: bool) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let parser = lock(&live.parser);
        let screen = parser.screen();
        let cursor = (!screen.hide_cursor() && focused && self.scroll == 0).then(|| screen.cursor_position());
        for row in 0..area.height {
            for col in 0..area.width {
                paint_cell(screen, buf, (area.x + col, area.y + row), (row, col), cursor);
            }
        }
    }

    /// The screen's text, one line per row (the tests read the shell's output with it).
    #[cfg(test)]
    pub(super) fn text(&self) -> String {
        self.live
            .as_ref()
            .map(|live| lock(&live.parser).screen().contents())
            .unwrap_or_default()
    }
}

/// Draws the parser's cell at `(row, col)` of the screen into `at` of the buffer; the cursor cell is reversed.
fn paint_cell(
    screen: &vt100::Screen,
    buf: &mut Buffer,
    at: (u16, u16),
    (row, col): (u16, u16),
    cursor: Option<(u16, u16)>,
) {
    let Some(cell) = screen.cell(row, col) else {
        return;
    };
    // The right half of a wide character is drawn by its left cell.
    if cell.is_wide_continuation() {
        return;
    }
    let mut modifiers = Modifier::empty();
    modifiers.set(Modifier::BOLD, cell.bold());
    modifiers.set(Modifier::ITALIC, cell.italic());
    modifiers.set(Modifier::UNDERLINED, cell.underline());
    modifiers.set(Modifier::REVERSED, cell.inverse() || cursor == Some((row, col)));
    let style = Style::default()
        .fg(color(cell.fgcolor()))
        .bg(color(cell.bgcolor()))
        .add_modifier(modifiers);
    let symbol = if cell.has_contents() { cell.contents() } else { " " };
    buf[at].set_symbol(symbol).set_style(style);
}

/// Starts `program` in `cwd` on a pty of `size` (rows, columns) and reads its output on a thread.
fn spawn(program: &str, cwd: &Path, size: (u16, u16)) -> io::Result<Live> {
    let pair = native_pty_system()
        .openpty(pty_size(size.0, size.1))
        .map_err(io::Error::other)?;
    let mut command = CommandBuilder::new(program);
    command.cwd(cwd);
    command.env("TERM", "xterm-256color");
    let child = pair.slave.spawn_command(command).map_err(io::Error::other)?;
    drop(pair.slave);
    let tree = ProcessTree::assign(child.process_id());
    let reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
    let writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(io::Error::other)?));
    let (Some(rows), Some(cols)) = (NonZeroU16::new(size.0), NonZeroU16::new(size.1)) else {
        return Err(io::Error::other("a shell screen has no room"));
    };
    let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK)));
    let dirty = Arc::new(AtomicBool::new(true));
    read_output(reader, Arc::clone(&parser), Arc::clone(&dirty), Arc::clone(&writer));
    Ok(Live {
        master: pair.master,
        writer,
        child,
        tree,
        parser,
        dirty,
        ended: false,
    })
}

/// The cursor-position query a shell sends (`ConPTY` sends one at its start and waits for the answer before it passes
/// the shell's output on). A terminal answers it, so the reader does: with the cursor's row and column.
const CURSOR_QUERY: &[u8] = b"\x1b[6n";

/// Feeds the shell's output to `parser` until the pty closes (the shell exited, or its master was dropped). A
/// cursor-position query in the output is answered on `writer`.
fn read_output(
    mut reader: Box<dyn Read + Send>,
    parser: Arc<Mutex<vt100::Parser>>,
    dirty: Arc<AtomicBool>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
) {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        // The end of the previous read, for a cursor query that the read cut (see `feed`).
        let mut carry = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    feed(&parser, &writer, &buf[..n], &mut carry);
                    dirty.store(true, Ordering::Release);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
}

/// Feeds one chunk of the shell's output to `parser`, and answers a cursor-position query it holds, if any. A query cut by
/// the end of the previous read is answered too: `carry` holds the last bytes of that read, and the shell waits for the answer.
fn feed(parser: &Mutex<vt100::Parser>, writer: &Mutex<Box<dyn Write + Send>>, chunk: &[u8], carry: &mut Vec<u8>) {
    let answer = {
        let mut parser = lock(parser);
        parser.process(chunk);
        let joined = [carry.as_slice(), chunk].concat();
        let asked = joined.windows(CURSOR_QUERY.len()).any(|window| window == CURSOR_QUERY);
        carry.clear();
        carry.extend_from_slice(&joined[joined.len().saturating_sub(CURSOR_QUERY.len() - 1)..]);
        asked.then(|| cursor_report(parser.screen()))
    };
    if let Some(answer) = answer {
        write_all(writer, answer.as_bytes());
    }
}

/// The answer to a cursor-position query: the cursor's row and column, 1-based.
fn cursor_report(screen: &vt100::Screen) -> String {
    let (row, col) = screen.cursor_position();
    format!("\x1b[{};{}R", row + 1, col + 1)
}

fn write_all(writer: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) {
    // A shell that has gone away takes no more input; the next draw shows it ended.
    let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
    writer.write_all(bytes).and_then(|()| writer.flush()).ok();
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn lock(parser: &Mutex<vt100::Parser>) -> MutexGuard<'_, vt100::Parser> {
    parser.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A cell's color as the panel draws it: the terminal's default is the panel's reset.
fn color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Kills the process group `pid` leads: the shell is its session's leader (see `portable-pty`), so its jobs are in it.
#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 1) else {
        return;
    };
    nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL).ok();
}

/// On Windows the child's Job Object ends its tree (see [`ProcessTree`]).
#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

#[cfg(test)]
#[path = "panel_terminal_tests.rs"]
mod tests;
