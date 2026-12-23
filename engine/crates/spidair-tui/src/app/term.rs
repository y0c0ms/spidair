//! The real terminal: setup and restore (also on error and panic). The event loop that drives it is in [`super::run`].

use std::env;
use std::io::{self, Stdout, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    self, BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{cursor, execute, queue};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Gauge, Paragraph};

use super::{App, Handover};
use scroll::ScrollBackend;

mod scroll;

/// The terminal is in app mode; the panic hook restores it only then.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Keyboard enhancement flags were pushed and must be popped.
static ENHANCED: AtomicBool = AtomicBool::new(false);
/// The window title was pushed on the terminal's title stack and must be popped.
static TITLED: AtomicBool = AtomicBool::new(false);
static HOOK: Once = Once::new();
/// Where a panic's report also goes (`spidair.log`), set by the host before the UI starts.
static PANIC_LOG: OnceLock<PathBuf> = OnceLock::new();

/// Sets the file a UI-thread panic appends its report to (see [`report_panic`]). The first call wins.
pub fn set_panic_log(path: PathBuf) {
    PANIC_LOG.set(path).ok();
}

/// Longest title, in characters: a long path must not make the title bar unreadable.
const TITLE_MAX: usize = 120;

/// The terminal in raw mode on the alternate screen; dropping it restores the terminal. `W` is the output (stdout;
/// tests write into a buffer to count the bytes of a frame).
pub(super) struct Term<W: Write = Stdout> {
    terminal: Terminal<ScrollBackend<W>>,
}

impl<W: Write> Term<W> {
    /// One frame inside a synchronized update, so the terminal shows it at once.
    pub(super) fn draw(&mut self, app: &mut App) -> io::Result<()> {
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        self.terminal.draw(|frame| app.draw(frame))?;
        // A sixel picture that moved or was removed leaves its old cells behind (they are blank in both frames), so the
        // screen is cleared and drawn once more, before the synchronized update ends.
        if app.take_full_repaint() {
            self.terminal.clear()?;
            self.terminal.draw(|frame| app.draw(frame))?;
        }
        // Kitty images go out after the frame, placed at the cells the frame left blank.
        if let Some(bytes) = app.take_kitty_write() {
            self.terminal.backend_mut().write_all(&bytes)?;
        }
        // Clipboard sequences of a copied selection (OSC 52), queued by the app's mouse handling.
        let copied = app.take_terminal_bytes();
        self.terminal.backend_mut().write_all(&copied)?;
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }

    /// The boot animation's frame: `render` draws it, in a synchronized update like [`Self::draw`]. The cursor is hidden
    /// unless `show_cursor`: the base screen under a boot frame has a cursor that is not the boot's to show.
    pub(super) fn draw_with(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()> {
        queue!(self.terminal.backend_mut(), BeginSynchronizedUpdate)?;
        self.terminal.draw(|frame| render(frame))?;
        if !show_cursor {
            queue!(self.terminal.backend_mut(), cursor::Hide)?;
        }
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }
}

impl Term {
    pub(super) fn enter() -> io::Result<Self> {
        HOOK.call_once(|| {
            std::panic::set_hook(Box::new(report_panic));
        });
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        let (cols, rows) = terminal::size()?;
        let mut term = Term {
            terminal: Terminal::new(ScrollBackend::new(
                CrosstermBackend::new(io::stdout()),
                Rect::new(0, 0, cols, rows),
            ))?,
        };
        enter_screen(term.terminal.backend_mut())?;
        term.terminal.clear()?;
        Ok(term)
    }

    /// Gives the terminal back to the normal screen and cooked mode, for an external program (the editor) that runs
    /// in the foreground. [`Term::resume`] takes it back.
    pub(super) fn suspend() {
        restore();
    }

    /// Takes the terminal back after [`Term::suspend`]: app mode again, and the ratatui buffer is cleared so the next
    /// frame paints everything.
    pub(super) fn resume(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        enter_screen(self.terminal.backend_mut())?;
        self.terminal.clear()
    }

    /// Hands the terminal and this process over to `handover`: the terminal is given back first, then the program
    /// starts in this process's place.
    ///
    /// Unix uses `exec`: the new engine keeps this pid and this terminal, and this function does not return when the
    /// hand-over works. It returns only when the exec failed, and the terminal is taken back before it does.
    ///
    /// Windows has no `exec`, and the engine does not wait for a child: the hand-over is written to the launcher's file
    /// (the prompt's draft is in it by now), the terminal is given back, and this process exits with
    /// [`HANDOVER_EXIT_CODE`](super::HANDOVER_EXIT_CODE). The launcher that started this engine then starts the candidate once this process has
    /// gone, so the console is never read by two engines.
    #[cfg_attr(
        not(unix),
        expect(
            clippy::unused_self,
            reason = "on Windows the hand-over ends the process: this terminal is given back by `restore`"
        )
    )]
    pub(super) fn hand_over(&mut self, handover: &Handover) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let mut command = handover.command();
            restore();
            let error = command.exec();
            self.resume()?;
            Err(error)
        }
        #[cfg(not(unix))]
        {
            use super::HANDOVER_EXIT_CODE;
            // The terminal is untouched when the file cannot be written: the caller keeps the engine running on it.
            let written = match handover.launcher_file.as_deref() {
                Some(file) => handover.save(file),
                None => Err(io::Error::other("this engine was not started by the spidair launcher")),
            };
            written?;
            restore();
            std::process::exit(i32::from(HANDOVER_EXIT_CODE));
        }
    }
}

/// Raw escapes for the boot animation's images, written in a synchronized update after the frame they go with.
/// The loading frame of a start that reads a session (see the spidair crate's interactive start): the session's size,
/// the percentage of it read so far, a bar and the elapsed time. It owns the terminal until it is dropped, so the app's
/// own entry follows it; it is the first thing the operator sees while a big session loads.
pub struct LoadScreen {
    term: Term,
    size: u64,
    read: u64,
    started: Instant,
    drawn: Instant,
    /// The terminal is given back for a question on the normal screen (see [`LoadScreen::pause`]): no frame is drawn.
    paused: bool,
}

/// How often the loading frame is redrawn: a read reports every entry, and a frame per entry would cost more than the
/// read.
const LOAD_REDRAW: Duration = Duration::from_millis(100);

impl LoadScreen {
    /// Enters the terminal and draws the loading frame for a session file of `size` bytes.
    ///
    /// # Errors
    /// The terminal cannot be entered or drawn.
    pub fn enter(size: u64) -> io::Result<Self> {
        let now = Instant::now();
        let mut screen = Self {
            term: Term::enter()?,
            size,
            read: 0,
            started: now,
            drawn: now,
            paused: false,
        };
        screen.draw()?;
        Ok(screen)
    }

    /// Counts `bytes` more read from the session and redraws the frame when the last redraw is old enough. A frame that
    /// cannot be drawn is skipped: the load goes on, and the next redraw tries again.
    pub fn advance(&mut self, bytes: u64) {
        self.read = self.read.saturating_add(bytes);
        if !self.paused && self.drawn.elapsed() >= LOAD_REDRAW {
            self.draw().ok();
        }
    }

    /// Gives the terminal back to the normal screen and cooked mode, for a question the start asks before the app is up (an
    /// external provider to approve): it would otherwise be drawn over the frame, and centred text of the frame's kind would be
    /// cut at the left edge. [`LoadScreen::unpause`] takes the terminal back.
    pub fn pause(&mut self) {
        self.paused = true;
        Term::suspend();
    }

    /// Takes the terminal back after [`LoadScreen::pause`] and draws the frame again.
    pub fn unpause(&mut self) {
        self.paused = false;
        if self.term.resume().is_ok() {
            self.draw().ok();
        }
    }

    fn draw(&mut self) -> io::Result<()> {
        self.drawn = Instant::now();
        let percent = load_percent(self.read, self.size);
        let title = format!("Loading session ({}) \u{2026} {percent} %", size_label(self.size));
        let timing = format!("elapsed {:.1} s", self.started.elapsed().as_secs_f64());
        let ratio = f64::from(u32::try_from(percent).unwrap_or(100)) / 100.0;
        self.term.draw_with(false, &mut |frame| {
            let [_, middle, _] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(3), Constraint::Fill(1)]).areas(frame.area());
            let [title_row, bar_row, timing_row] = Layout::vertical([Constraint::Length(1); 3]).areas(middle);
            frame.render_widget(Paragraph::new(title.as_str()).centered(), title_row);
            frame.render_widget(Gauge::default().ratio(ratio).label(""), bar_row);
            frame.render_widget(Paragraph::new(timing.as_str()).centered(), timing_row);
        })
    }
}

/// The percentage of `size` that `read` is, at most 100; a file of no size counts as read.
fn load_percent(read: u64, size: u64) -> u64 {
    read.min(size).saturating_mul(100).checked_div(size).unwrap_or(100)
}

/// A file size as the loading frame names it: whole megabytes, or gigabytes to one decimal.
fn size_label(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    if bytes >= GB {
        format!("{}.{} GB", bytes / GB, (bytes % GB) * 10 / GB)
    } else {
        format!("{} MB", bytes.div_ceil(MB))
    }
}

#[cfg(test)]
mod load_screen_tests {
    use super::{load_percent, size_label};

    #[test]
    fn the_loading_frame_names_the_size_and_the_percentage() {
        assert_eq!(size_label(273 << 20), "273 MB");
        assert_eq!(size_label((273 << 20) - 1), "273 MB", "a part megabyte is rounded up");
        assert_eq!(size_label(3 << 30), "3.0 GB");
        assert_eq!(load_percent(0, 273 << 20), 0);
        assert_eq!(load_percent(137 << 20, 273 << 20), 50);
        assert_eq!(
            load_percent(400 << 20, 273 << 20),
            100,
            "more read than the size is 100"
        );
        assert_eq!(load_percent(0, 0), 100, "an empty file is loaded");
    }
}

pub(super) fn write_escapes(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout();
    queue!(out, BeginSynchronizedUpdate)?;
    out.write_all(bytes)?;
    execute!(out, EndSynchronizedUpdate)
}

impl<W: Write> Drop for Term<W> {
    fn drop(&mut self) {
        restore();
    }
}

/// The alternate screen, the window title, mouse and paste reporting, and the keyboard enhancement flags (when
/// supported). Raw mode is already on.
fn enter_screen(out: &mut impl Write) -> io::Result<()> {
    execute!(out, EnterAlternateScreen, EnableBracketedPaste, cursor::Hide)?;
    write_mouse(out, true)?;
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        // Disambiguated escape codes report Shift+Enter and Alt+Enter apart from Enter.
        execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        ENHANCED.store(true, Ordering::SeqCst);
    }
    write_title_enter(out, &title_for(env::current_dir().ok().as_deref()))?;
    TITLED.store(true, Ordering::SeqCst);
    Ok(())
}

/// The window title: `spidair - <cwd>`, without control characters, at most [`TITLE_MAX`] characters.
fn title_for(cwd: Option<&Path>) -> String {
    let text = match cwd {
        Some(cwd) => format!("spidair - {}", cwd.display()),
        None => "spidair".to_owned(),
    };
    text.chars().filter(|c| !c.is_control()).take(TITLE_MAX).collect()
}

/// Saves the window title on the terminal's stack (xterm `CSI 22;0 t`), then sets it with OSC 0 (icon and window)
/// and OSC 2 (window).
fn write_title_enter(out: &mut impl Write, title: &str) -> io::Result<()> {
    write!(out, "\x1b[22;0t\x1b]0;{title}\x07\x1b]2;{title}\x07")?;
    out.flush()
}

/// Restores the window title saved by [`write_title_enter`] (xterm `CSI 23;0 t`).
fn write_title_restore(out: &mut impl Write) -> io::Result<()> {
    write!(out, "\x1b[23;0t")
}

/// Mouse reporting: button events (1000), button-event motion (1002, so a drag arrives while a button is held, for the
/// in-app selection) and SGR coordinates (1006). Not 1003, which reports every pointer move with no button down and
/// would wake the UI thread for each one; crossterm's `EnableMouseCapture` sets it, so it is not used.
fn write_mouse(out: &mut impl Write, on: bool) -> io::Result<()> {
    let set = if on { 'h' } else { 'l' };
    write!(out, "\x1b[?1000{set}\x1b[?1002{set}\x1b[?1006{set}")?;
    // Pixel positions (1016) where the terminal knows them and reports its window size in pixels: the pen of the PDF tab
    // draws where the pointer is, not at the middle of a cell. The app turns each position back into a cell for the rest.
    if on {
        // The probe runs once (raw mode is on): the terminal's reply to the pixel-mouse request and its cell size. Only a
        // terminal the environment says draws kitty graphics is asked: the pen needs those pictures, and the probe reads
        // the terminal's input for up to 300 ms, which would swallow keys typed at a terminal that does not answer.
        if crate::panel::image::env_hint(|key| env::var(key).ok(), cfg!(windows)).kitty {
            let _ = crate::panel::image::detect();
        }
        let pixels = crate::panel::image::pixel_mouse_supported() && crate::panel::cell::cell_px_known().is_some();
        crate::panel::cell::set_pixel_mouse(pixels);
        if pixels {
            write!(out, "\x1b[?1016h")?;
        }
    } else if crate::panel::cell::pixel_mouse_on() {
        write!(out, "\x1b[?1016l")?;
        crate::panel::cell::set_pixel_mouse(false);
    }
    out.flush()
}

/// Puts the terminal back as it was; does nothing when it is not in app mode.
fn restore() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let enhanced = ENHANCED.swap(false, Ordering::SeqCst);
    let titled = TITLED.swap(false, Ordering::SeqCst);
    let mut out = io::stdout();
    write_restore(&mut out, enhanced, titled);
    terminal::disable_raw_mode().ok();
}

/// The UI's panic hook: the terminal goes back to the normal screen, then the report goes to stderr and the panic log.
#[expect(
    clippy::print_stderr,
    reason = "the panic hook runs after the terminal is restored: the report is the last thing the operator sees"
)]
fn report_panic(info: &std::panic::PanicHookInfo<'_>) {
    restore();
    let report = panic_report(info);
    eprintln!("{report}");
    if let Some(path) = PANIC_LOG.get() {
        append_report(path, &report);
    }
}

/// The report of a panic: the thread, the location, the message and a backtrace (forced, so the log has it without
/// `RUST_BACKTRACE`). Written after the terminal is restored, so it reaches the normal screen.
fn panic_report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
    let location = info
        .location()
        .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_owned());
    let backtrace = std::backtrace::Backtrace::force_capture();
    format!("spidair: panic in thread '{thread}' at {location}: {message}\n{backtrace}")
}

/// Appends a panic report to `path`; a log that cannot be written is skipped (the report is on stderr).
fn append_report(path: &Path, report: &str) {
    spidair_types::append_log_line(path, report).ok();
}

/// The sequences that give the terminal back, in the order they must run: the keyboard flags, paste reporting, mouse
/// reporting, the alternate screen, the cursor, then the window title. Raw mode is left to the caller: disabling it
/// needs the terminal, which a test's buffer is not. Every step is best effort: a failing one must not keep the
/// others from running.
fn write_restore(out: &mut impl Write, enhanced: bool, titled: bool) {
    if enhanced {
        queue!(out, PopKeyboardEnhancementFlags).ok();
    }
    queue!(out, DisableBracketedPaste).ok();
    write_mouse(out, false).ok();
    queue!(out, LeaveAlternateScreen).ok();
    queue!(out, cursor::Show).ok();
    if titled {
        write_title_restore(out).ok();
    }
    out.flush().ok();
}

#[cfg(test)]
#[expect(
    clippy::excessive_nesting,
    reason = "the test screen is a small VT parser; its loops and matches nest"
)]
mod tests {
    #[test]
    fn a_panic_report_is_appended_to_the_log_after_earlier_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("spidair.log");
        std::fs::write(&log, "spidair: earlier line\n").unwrap();
        append_report(&log, "spidair: panic in thread 'spidair-ui' at src/x.rs:1:2: boom");
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            text,
            "spidair: earlier line\nspidair: panic in thread 'spidair-ui' at src/x.rs:1:2: boom\n"
        );
    }

    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use ratatui::Terminal;
    use ratatui::TerminalOptions;
    use ratatui::Viewport;
    use ratatui::backend::{CrosstermBackend, TestBackend};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message};
    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::Theme;

    /// Output the test can take the bytes of, frame by frame.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    /// Bytes of one frame by kind: CSI sequences by their final byte, everything else is text.
    #[derive(Default, Debug)]
    struct Split {
        total: usize,
        cup: usize,
        sgr: usize,
        sync: usize,
        cursor_vis: usize,
        scroll: usize,
        other_csi: usize,
        text: usize,
    }

    fn split(bytes: &[u8]) -> Split {
        let mut s = Split {
            total: bytes.len(),
            ..Split::default()
        };
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'[') {
                let start = i;
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                let fin = bytes.get(i).copied().unwrap_or(0);
                let n = i + 1 - start;
                let body = &bytes[start..i];
                match fin {
                    b'H' => s.cup += n,
                    b'm' => s.sgr += n,
                    b'S' => s.scroll += n,
                    b'h' | b'l' if body.starts_with(b"\x1b[?2026") => s.sync += n,
                    b'h' | b'l' if body.starts_with(b"\x1b[?25") => s.cursor_vis += n,
                    _ => s.other_csi += n,
                }
                i += 1;
            } else {
                s.text += 1;
                i += 1;
            }
        }
        s
    }

    /// A minimal VT screen: the sequences the backend writes (CUP, SGR, DECSTBM, SU, ED, EL, OSC) and text.
    struct Screen {
        w: usize,
        h: usize,
        rows: Vec<Vec<char>>,
        row: usize,
        col: usize,
        region: (usize, usize),
    }

    impl Screen {
        fn new(w: usize, h: usize) -> Self {
            Self {
                w,
                h,
                rows: vec![vec![' '; w]; h],
                row: 0,
                col: 0,
                region: (0, h - 1),
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            let text = String::from_utf8_lossy(bytes);
            let cs: Vec<char> = text.chars().collect();
            let mut i = 0;
            while i < cs.len() {
                match cs[i] {
                    '\x1b' if cs.get(i + 1) == Some(&'[') => {
                        let start = i + 2;
                        let mut j = start;
                        while j < cs.len() && !('\x40'..='\x7e').contains(&cs[j]) {
                            j += 1;
                        }
                        let params: String = cs[start..j].iter().collect();
                        self.csi(&params, cs.get(j).copied().unwrap_or('\0'));
                        i = j + 1;
                    }
                    '\x1b' if cs.get(i + 1) == Some(&']') => {
                        let mut j = i + 2;
                        while j < cs.len() && cs[j] != '\x07' {
                            j += 1;
                        }
                        i = j + 1;
                    }
                    '\x1b' => i += 2,
                    '\r' => {
                        self.col = 0;
                        i += 1;
                    }
                    c if c.is_control() => i += 1,
                    c => {
                        if self.row < self.h && self.col < self.w {
                            self.rows[self.row][self.col] = c;
                        }
                        self.col += 1;
                        i += 1;
                    }
                }
            }
        }

        fn blank_row(&self) -> Vec<char> {
            vec![' '; self.w]
        }

        fn csi(&mut self, params: &str, fin: char) {
            let nums: Vec<usize> = params
                .trim_start_matches('?')
                .split(';')
                .filter_map(|p| p.parse().ok())
                .collect();
            let p1 = nums.first().copied().unwrap_or(0);
            match fin {
                'H' => {
                    self.row = p1.max(1) - 1;
                    self.col = nums.get(1).copied().unwrap_or(1).max(1) - 1;
                }
                'r' => {
                    self.region = match nums.as_slice() {
                        [] => (0, self.h - 1),
                        [t, b, ..] => (t - 1, b - 1),
                        [t] => (t - 1, self.h - 1),
                    };
                    self.row = 0;
                    self.col = 0;
                }
                'S' => {
                    let n = p1.max(1);
                    let (top, bottom) = self.region;
                    for y in top..=bottom {
                        self.rows[y] = if y + n <= bottom {
                            self.rows[y + n].clone()
                        } else {
                            self.blank_row()
                        };
                    }
                }
                'J' if p1 == 2 => self.rows = vec![self.blank_row(); self.h],
                'K' if p1 == 0 => {
                    for c in &mut self.rows[self.row][self.col..] {
                        *c = ' ';
                    }
                }
                _ => {}
            }
        }

        /// Panics unless every cell shows what `expected` (ratatui's frame) has there.
        fn assert_shows(&self, expected: &Buffer, frame: usize) {
            for (y, line) in self.rows.iter().enumerate() {
                for (x, &got) in line.iter().enumerate() {
                    let at = (u16::try_from(x).unwrap(), u16::try_from(y).unwrap());
                    let sym = expected[at].symbol();
                    if sym.is_empty() {
                        continue;
                    }
                    assert_eq!(UnicodeWidthStr::width(sym), 1, "wide cell in the test content");
                    let want = sym.chars().next().unwrap_or(' ');
                    assert_eq!(got, want, "frame {frame}: cell ({x},{y}) differs");
                }
            }
        }
    }

    /// Deltas of a markdown reply: 32 characters every 10 ms (the bench's server), `n` deltas.
    fn reply_deltas(n: usize) -> Vec<String> {
        let mut text = String::new();
        let mut k = 0;
        while text.len() < n * 32 {
            let _ = write!(
                text,
                "## Section {k}\n\nThe **parser** reads `input-{k}.json`, checks every field and writes the result; \
                 errors go to the log with their line number.\n\n- first item of {k}\n- second item with `code`\n\n"
            );
            k += 1;
        }
        text.as_bytes()
            .chunks(32)
            .take(n)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect()
    }

    /// A streamed reply drawn at 60 fps through a real [`Term`] onto a [`Sink`].
    struct Stream {
        term: Term<Sink>,
        sink: Sink,
        app: App,
        now: Instant,
        deltas: Vec<String>,
        next: usize,
        frame: usize,
        size: (u16, u16),
    }

    impl Stream {
        fn new(width: u16, height: u16, frames: usize) -> Self {
            let sink = Sink::default();
            let area = Rect::new(0, 0, width, height);
            let term = Term {
                terminal: Terminal::with_options(
                    ScrollBackend::new(CrosstermBackend::new(sink.clone()), area),
                    TerminalOptions {
                        viewport: Viewport::Fixed(area),
                    },
                )
                .unwrap(),
            };
            let mut app = App::new(Theme::default());
            let now = Instant::now();
            app.handle_agent(&AgentEvent::AgentStart, now);
            let reply = AssistantMessage {
                content: vec![ContentBlock::text("")],
                ..AssistantMessage::default()
            };
            app.handle_agent(
                &AgentEvent::MessageStart {
                    message: Box::new(Message::Assistant(reply)),
                },
                now,
            );
            app.handle_agent(
                &AgentEvent::MessageUpdate {
                    assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
                },
                now,
            );
            Self {
                term,
                sink,
                app,
                now,
                deltas: reply_deltas(frames * 16 / 10 + 5),
                next: 0,
                frame: 0,
                size: (width, height),
            }
        }

        /// Draws the next frame (16 ms later); returns the frame's bytes and whether the screen matches ratatui's.
        fn step(&mut self, screen: &mut Screen) -> Split {
            while self.next < self.deltas.len() && self.next * 10 <= self.frame * 16 {
                let delta = self.deltas[self.next].clone();
                let ev = AgentEvent::MessageUpdate {
                    assistant_message_event: AssistantEvent::TextDelta {
                        content_index: 0,
                        delta,
                    },
                };
                self.app.handle_agent(&ev, self.now);
                self.next += 1;
            }
            self.app.tick(self.now);
            self.app.fix_draw_clock(Some(self.now));
            self.term.draw(&mut self.app).unwrap();
            let bytes = self.sink.take();
            screen.feed(&bytes);
            let mut expected = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
            expected.draw(|f| self.app.draw(f)).unwrap();
            screen.assert_shows(expected.backend().buffer(), self.frame);
            self.frame += 1;
            self.now += Duration::from_millis(16);
            split(&bytes)
        }
    }

    #[test]
    fn streamed_frames_match_and_scroll() {
        let mut stream = Stream::new(120, 40, 200);
        let mut screen = Screen::new(120, 40);
        let mut scrolls = 0;
        for _ in 0..200 {
            scrolls += stream.step(&mut screen).scroll;
        }
        assert!(scrolls > 0, "the transcript scrolls, so the scroll region is used");
    }

    #[test]
    fn streamed_frame_bytes() {
        let mut stream = Stream::new(120, 40, 260);
        let mut screen = Screen::new(120, 40);
        let frames: Vec<Split> = (0..260).map(|_| stream.step(&mut screen)).collect();
        let frames = &frames[60..];
        let n = frames.len();
        let sum = |f: fn(&Split) -> usize| frames.iter().map(f).sum::<usize>() / n;
        eprintln!(
            "PERF per frame: total {} cup {} sgr {} sync {} cursor {} scroll {} other_csi {} text {}",
            sum(|s| s.total),
            sum(|s| s.cup),
            sum(|s| s.sgr),
            sum(|s| s.sync),
            sum(|s| s.cursor_vis),
            sum(|s| s.scroll),
            sum(|s| s.other_csi),
            sum(|s| s.text)
        );
    }

    #[test]
    fn title_is_sanitised_and_capped() {
        let cwd = PathBuf::from("/a\x1b]0;evil\x07/b\u{9b}c\n");
        assert_eq!(title_for(Some(&cwd)), "spidair - /a]0;evil/bc");
        let long = PathBuf::from(format!("/{}", "x".repeat(500)));
        let title = title_for(Some(&long));
        assert_eq!(title.chars().count(), TITLE_MAX);
        assert!(title.starts_with("spidair - /xx"));
        assert_eq!(title_for(None), "spidair");
    }

    #[test]
    fn title_escape_bytes() {
        let mut out = Vec::new();
        write_title_enter(&mut out, "spidair - /x").unwrap();
        assert_eq!(out, b"\x1b[22;0t\x1b]0;spidair - /x\x07\x1b]2;spidair - /x\x07");
        let mut out = Vec::new();
        write_title_restore(&mut out).unwrap();
        assert_eq!(out, b"\x1b[23;0t");
    }

    #[test]
    fn mouse_reporting_is_buttons_and_drags_not_moves() {
        let mut out = Vec::new();
        write_mouse(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b[?1000h\x1b[?1002h\x1b[?1006h");
        let mut out = Vec::new();
        write_mouse(&mut out, false).unwrap();
        assert_eq!(out, b"\x1b[?1000l\x1b[?1002l\x1b[?1006l");
    }

    #[test]
    fn restore_gives_everything_back_in_order() {
        let mut out = Vec::new();
        write_restore(&mut out, true, true);
        let mut keyboard = Vec::new();
        // The legacy Windows console has no keyboard flags: its pop is an error and writes nothing, as in
        // `write_restore`.
        queue!(&mut keyboard, PopKeyboardEnhancementFlags).ok();
        assert!(
            out.starts_with(&keyboard),
            "the keyboard flags are popped first: {out:?}"
        );
        let at = |needle: &[u8]| {
            out.windows(needle.len())
                .position(|w| w == needle)
                .unwrap_or_else(|| panic!("{needle:?} missing from {out:?}"))
        };
        let paste = at(b"\x1b[?2004l");
        let mouse = at(b"\x1b[?1000l");
        let screen = at(b"\x1b[?1049l");
        let cursor = at(b"\x1b[?25h");
        let title = at(b"\x1b[23;0t");
        assert!(
            keyboard.len() <= paste && paste < mouse && mouse < screen && screen < cursor && cursor < title,
            "the restore order is keyboard, paste, mouse, screen, cursor, title: {out:?}"
        );
    }

    #[test]
    fn restore_without_flags_skips_their_sequences() {
        let mut out = Vec::new();
        write_restore(&mut out, false, false);
        assert!(!out.windows(3).any(|w| w == b"\x1b[<"), "no keyboard pop: {out:?}");
        assert!(!out.windows(7).any(|w| w == b"\x1b[23;0t"), "no title restore: {out:?}");
        assert!(
            out.windows(8).any(|w| w == b"\x1b[?1049l"),
            "the screen is still left: {out:?}"
        );
    }

    #[test]
    fn screen_model_scrolls_a_region() {
        let mut s = Screen::new(3, 4);
        s.feed(b"\x1b[1;1Haaa\x1b[2;1Hbbb\x1b[3;1Hccc\x1b[4;1Hddd");
        s.feed(b"\x1b[2;4r\x1b[1S");
        assert_eq!(s.rows[0], vec!['a'; 3]);
        assert_eq!(s.rows[1], vec!['c'; 3]);
        assert_eq!(s.rows[2], vec!['d'; 3]);
        assert_eq!(s.rows[3], vec![' '; 3]);
    }
}
