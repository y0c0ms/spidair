//! The real terminal: setup and restore (also on error and panic). The event loop that drives it is in [`super::run`].

use std::env;
use std::io::{self, Stdout, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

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
use ratatui::layout::Rect;

use super::{App, Handover};
use scroll::ScrollBackend;

mod panic;
mod scroll;

pub use self::panic::{GiveBackOnPanic, set_panic_log};

/// The terminal is in app mode; [`restore`] does something only then.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Keyboard enhancement flags were pushed and must be popped.
static ENHANCED: AtomicBool = AtomicBool::new(false);
/// The key releases are wanted (hold to speak is set up): they are asked for with the enhancement flags.
static RELEASES: AtomicBool = AtomicBool::new(false);
/// The focus is reported (while hold to speak records) and must be switched off.
static FOCUS: AtomicBool = AtomicBool::new(false);
/// The window title was pushed on the terminal's title stack and must be popped.
static TITLED: AtomicBool = AtomicBool::new(false);

/// Whether the app or the start's loading screen has the terminal now: a line printed then would land in its picture.
pub fn terminal_taken() -> bool {
    ACTIVE.load(Ordering::SeqCst)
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
        let pictures = self.terminal.backend().pictures();
        if app.take_resized() {
            // Not `Terminal::clear`: with a fixed viewport it asks the terminal its size, which a test's buffer has none of.
            ratatui::backend::Backend::clear_region(self.terminal.backend_mut(), ratatui::backend::ClearType::All)?;
            self.terminal.swap_buffers();
        }
        self.terminal.draw(|frame| {
            app.draw(frame);
            pictures.set(app.shows_picture());
        })?;
        // A sixel picture that moved or was removed leaves its old cells behind (they are blank in both frames), so the
        // screen is cleared and drawn once more, before the synchronized update ends.
        if app.take_full_repaint() {
            self.terminal.backend_mut().write_all(b"\x1b[2J")?;
            self.terminal.clear()?;
            self.terminal.draw(|frame| app.draw(frame))?;
        }
        // Kitty images go out after the frame, placed at the cells the frame left blank.
        let mut moves_off = false;
        if let Some(bytes) = app.take_kitty_write() {
            moves_off = bytes.windows(8).any(|part| part == b"\x1b[?1003l");
            let last = |escape: &[u8]| bytes.windows(escape.len()).rposition(|part| part == escape);
            debug_assert!(
                app.shows_picture() || last(b"\x1b_Ga=p,") <= last(b"\x1b_Ga=d,"),
                "a view places a picture and does not say so (`SideView::shows_picture`): a scroll would move it"
            );
            self.terminal.backend_mut().write_all(&bytes)?;
        }
        // Clipboard sequences of a copied selection (OSC 52), queued by the app's mouse handling.
        let copied = app.take_terminal_bytes();
        self.terminal.backend_mut().write_all(&copied)?;
        self.terminal
            .backend_mut()
            .write_all(app.voice_mouse_modes(moves_off))?;
        execute!(self.terminal.backend_mut(), EndSynchronizedUpdate)
    }

    /// Pushes the keyboard enhancement flags to the terminal when it says it has them (`supported`), and marks them on.
    pub(super) fn ask_keyboard(&mut self, supported: bool) -> io::Result<()> {
        enhance_keyboard(self.terminal.backend_mut(), supported)
    }

    /// Takes the terminal back after [`Term::suspend`]: app mode again, and the ratatui buffer is cleared so the next
    /// frame paints everything.
    pub(super) fn resume(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()?;
        ACTIVE.store(true, Ordering::SeqCst);
        enter_screen(self.terminal.backend_mut())?;
        let supported = terminal::supports_keyboard_enhancement().unwrap_or(false);
        self.ask_keyboard(supported)?;
        self.terminal.clear()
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

#[cfg(all(test, unix))]
impl Term {
    /// A terminal that was never taken, for a test of what needs one to hand over. A fixed viewport: nothing is asked of
    /// a terminal, so it is built where there is none (CI).
    pub(super) fn unentered() -> io::Result<Self> {
        let size = Rect::new(0, 0, 80, 24);
        let options = ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(size),
        };
        let backend = ScrollBackend::new(CrosstermBackend::new(io::stdout()), size);
        Ok(Self {
            terminal: Terminal::with_options(backend, options)?,
        })
    }
}

impl Term {
    /// Takes the terminal. A terminal that never says what its keyboard can do holds this for 2 s (crossterm's limit).
    pub(super) fn enter() -> io::Result<Self> {
        let mut term = Self::enter_unasked()?;
        let supported = terminal::supports_keyboard_enhancement().unwrap_or(false);
        term.ask_keyboard(supported)?;
        Ok(term)
    }

    /// [`Term::enter`] without the question to the terminal: for a first picture that waits for nothing. [`Term::ask_keyboard`]
    /// comes after it.
    pub(super) fn enter_unasked() -> io::Result<Self> {
        panic::hook();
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
pub(super) fn write_escapes(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout();
    queue!(out, BeginSynchronizedUpdate)?;
    out.write_all(bytes)?;
    execute!(out, EndSynchronizedUpdate)
}

impl<W: Write> Drop for Term<W> {
    fn drop(&mut self) {
        restore();
        panic::say();
    }
}

/// The alternate screen, the window title, mouse and paste reporting. Raw mode is already on.
fn enter_screen(out: &mut impl Write) -> io::Result<()> {
    execute!(out, EnterAlternateScreen, EnableBracketedPaste, cursor::Hide)?;
    write_mouse(out, true)?;
    write_title_enter(out, &title_for(env::current_dir().ok().as_deref()))?;
    TITLED.store(true, Ordering::SeqCst);
    Ok(())
}

/// The keyboard enhancement flags, when the terminal says it has them (`supported`). Raw mode is on.
fn enhance_keyboard(out: &mut impl Write, supported: bool) -> io::Result<()> {
    // Pushed twice they would have to be popped twice.
    if !ENHANCED.load(Ordering::SeqCst) && supported {
        // Disambiguated escape codes report Shift+Enter and Alt+Enter apart from Enter.
        let mut flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        flags.set(
            KeyboardEnhancementFlags::REPORT_EVENT_TYPES,
            RELEASES.load(Ordering::SeqCst),
        );
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
        ENHANCED.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// From now on the terminal is asked to report a key's release. The sequence that asks it now, for a terminal that has its
/// flags already.
pub(super) fn want_releases() -> &'static [u8] {
    let asked = RELEASES.swap(true, Ordering::SeqCst);
    if asked || !ENHANCED.load(Ordering::SeqCst) {
        return b"";
    }
    // Kitty's protocol: set the bits of 2 (event types), leave the others.
    b"\x1b[=2;2u"
}

/// The sequence that has the terminal report its focus, or no longer.
pub(super) fn report_focus(on: bool) -> &'static [u8] {
    FOCUS.store(on, Ordering::SeqCst);
    if on { b"\x1b[?1004h" } else { b"\x1b[?1004l" }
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
    if !on {
        // The Browser tab may have had every move reported (see `LiveBrowser`).
        write!(out, "\x1b[?1003l")?;
    }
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
    if FOCUS.swap(false, Ordering::SeqCst) {
        out.write_all(b"\x1b[?1004l").ok();
    }
    write_restore(&mut out, enhanced, titled);
    terminal::disable_raw_mode().ok();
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

// Unix only: on Windows crossterm's keyboard enhancement push writes nothing to the terminal, so there are no bytes for a
// test to see there. Two attributes: clippy's `allow-unwrap-in-tests` knows `cfg(test)`, not `cfg(all(test, unix))`.
#[cfg(test)]
#[cfg(unix)]
mod release_tests {
    use super::{ENHANCED, Ordering, RELEASES, ScrollBackend, Term, enhance_keyboard, want_releases};

    /// One test for the statics: a terminal that takes the flags is sent the push once, with the release reporting when
    /// it is wanted; one that does not is sent nothing; releases are added to flags pushed after they were asked for.
    #[test]
    fn the_flags_and_the_releases_are_asked_for_once() {
        ENHANCED.store(false, Ordering::SeqCst);
        RELEASES.store(false, Ordering::SeqCst);
        // A terminal that does not say it has them gets nothing and is not marked.
        let mut out = Vec::new();
        enhance_keyboard(&mut out, false).unwrap();
        assert!(out.is_empty() && !ENHANCED.load(Ordering::SeqCst), "{out:?}");
        // One that has them is sent the disambiguated escape codes, once.
        let mut out = Vec::new();
        enhance_keyboard(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b[>1u");
        assert!(ENHANCED.load(Ordering::SeqCst));
        let mut out = Vec::new();
        enhance_keyboard(&mut out, true).unwrap();
        assert!(out.is_empty(), "pushed twice they would need two pops: {out:?}");
        // The key releases are asked for once, and added to flags pushed after that.
        assert_eq!(want_releases(), b"\x1b[=2;2u");
        assert_eq!(want_releases(), b"", "once");
        ENHANCED.store(false, Ordering::SeqCst);
        let mut out = Vec::new();
        enhance_keyboard(&mut out, true).unwrap();
        assert_eq!(out, b"\x1b[>3u");
        RELEASES.store(false, Ordering::SeqCst);
        ENHANCED.store(false, Ordering::SeqCst);

        // Term::ask_keyboard writes the push to its own terminal: nothing when the terminal says it has no flags, the
        // push once when it says it has them.
        let seen = Seen::default();
        let mut term = term_over(seen.clone());
        term.ask_keyboard(false).unwrap();
        assert!(
            seen.take().is_empty() && !ENHANCED.load(Ordering::SeqCst),
            "nothing without support"
        );
        term.ask_keyboard(true).unwrap();
        assert_eq!(seen.take(), b"\x1b[>1u");
        assert!(ENHANCED.load(Ordering::SeqCst));
        term.ask_keyboard(true).unwrap();
        assert!(seen.take().is_empty(), "pushed once");
        ENHANCED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn ask_once_asks_the_terminal_once_and_a_resume_takes_it_back() {
        use std::sync::atomic::{AtomicUsize, Ordering as Atomic};
        let seen = Seen::default();
        let mut term = term_over(seen.clone());
        let mut asked = false;
        let calls = AtomicUsize::new(0);
        crate::app::opening::ask_once_with(&mut term, &mut asked, || {
            calls.fetch_add(1, Atomic::SeqCst);
            false
        })
        .unwrap();
        assert_eq!(calls.load(Atomic::SeqCst), 1, "one question");
        assert!(asked, "marked asked");
        crate::app::opening::ask_once_with(&mut term, &mut asked, || {
            calls.fetch_add(1, Atomic::SeqCst);
            false
        })
        .unwrap();
        assert_eq!(calls.load(Atomic::SeqCst), 1, "never asked twice");
        // The question the start makes marks the terminal asked, even when it says it has no flags.
        let mut asked = false;
        crate::app::opening::ask_once(&mut term, &mut asked).unwrap();
        assert!(asked, "ask_once marks the terminal asked");
        // A resume that succeeds puts the terminal on the screen; one that fails says so.
        if term.resume().is_ok() {
            assert!(!seen.take().is_empty(), "resume enters the screen");
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }

    #[derive(Clone, Default)]
    struct Seen(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Seen {
        fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock().expect("buffer"))
        }
    }

    impl std::io::Write for Seen {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A `Term` whose terminal is the buffer `seen`, never entered: asking for the keyboard flags writes there.
    fn term_over(seen: Seen) -> Term<Seen> {
        use ratatui::Terminal;
        use ratatui::TerminalOptions;
        use ratatui::Viewport;
        use ratatui::backend::CrosstermBackend;
        use ratatui::layout::Rect;
        let size = Rect::new(0, 0, 80, 24);
        let options = TerminalOptions {
            viewport: Viewport::Fixed(size),
        };
        let backend = ScrollBackend::new(CrosstermBackend::new(seen), size);
        Term {
            terminal: Terminal::with_options(backend, options).expect("a terminal over a buffer"),
        }
    }
}

#[cfg(test)]
mod gone_tests;

#[cfg(test)]
#[expect(
    clippy::excessive_nesting,
    reason = "the test screen is a small VT parser; its loops and matches nest"
)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crossterm::event::Event;
    use ratatui::Terminal;
    use ratatui::TerminalOptions;
    use ratatui::Viewport;
    use ratatui::backend::{Backend, ClearType, CrosstermBackend, TestBackend};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message};
    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::Theme;

    mod pictures;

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

    /// A minimal VT screen: the sequences the backend writes (CUP, SGR, DECSTBM, SU, ED, EL, OSC), text, and the pictures
    /// (see [`pictures`]), which a scroll moves with the rows they are on.
    struct Screen {
        w: usize,
        h: usize,
        rows: Vec<Vec<char>>,
        row: usize,
        col: usize,
        region: (usize, usize),
        saved: (usize, usize),
        /// What of which picture each cell shows, the one on top last.
        under: Vec<Vec<Vec<pictures::Part>>>,
        /// Cells written a second time within one [`Screen::feed`], over all feeds.
        rewritten: usize,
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
                saved: (0, 0),
                under: vec![vec![Vec::new(); w]; h],
                rewritten: 0,
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            let text = String::from_utf8_lossy(bytes);
            let cs: Vec<char> = text.chars().collect();
            let mut written = vec![false; self.w * self.h];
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
                    '\x1b' if matches!(cs.get(i + 1), Some('_' | 'P')) => {
                        let end = (i + 2..cs.len()).find(|&j| cs[j] == '\x1b').unwrap_or(cs.len());
                        let body: String = cs[i + 2..end].iter().collect();
                        self.picture(cs[i + 1], &body);
                        i = end + 2;
                    }
                    '\x1b' => {
                        match cs.get(i + 1) {
                            Some('7') => self.saved = (self.row, self.col),
                            Some('8') => (self.row, self.col) = self.saved,
                            _ => {}
                        }
                        i += 2;
                    }
                    '\r' => {
                        self.col = 0;
                        i += 1;
                    }
                    c if c.is_control() => i += 1,
                    c => {
                        if self.row < self.h && self.col < self.w {
                            self.rows[self.row][self.col] = c;
                            let again = std::mem::replace(&mut written[self.row * self.w + self.col], true);
                            self.rewritten += usize::from(again);
                            self.write_over();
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
                        (self.rows[y], self.under[y]) = if y + n <= bottom {
                            (self.rows[y + n].clone(), self.under[y + n].clone())
                        } else {
                            (self.blank_row(), vec![Vec::new(); self.w])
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

        /// Draws the app as it is; returns the frame's bytes.
        fn draw(&mut self, screen: &mut Screen) -> Vec<u8> {
            self.app.tick(self.now);
            self.app.fix_draw_clock(Some(self.now));
            self.term.draw(&mut self.app).unwrap();
            let bytes = self.sink.take();
            screen.feed(&bytes);
            bytes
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
            let bytes = self.draw(screen);
            let mut expected = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
            expected.draw(|f| self.app.draw(f)).unwrap();
            screen.assert_shows(expected.backend().buffer(), self.frame);
            self.frame += 1;
            self.now += Duration::from_millis(16);
            split(&bytes)
        }
    }

    /// A shrink and a grow that arrive together leave the size as the last frame had it, and the terminal has cut its
    /// picture meanwhile: the resize event alone must make the next frame paint every cell.
    #[test]
    fn a_resize_event_at_an_unchanged_size_paints_the_whole_screen_again() {
        let mut stream = Stream::new(60, 20, 1);
        let mut before = Screen::new(60, 20);
        stream.draw(&mut before);
        stream.app.handle_terminal(Event::Resize(60, 20), stream.now);
        let mut cut = Screen::new(60, 20);
        stream.draw(&mut cut);
        assert_eq!(cut.rows, before.rows);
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
        // A frame's bytes hold each changed cell once: a second write of a cell is bytes for nothing.
        assert_eq!(screen.rewritten, 0, "cells written twice in one frame");
    }

    #[test]
    fn a_resize_clears_the_text_and_keeps_the_pictures() {
        let mut stream = Stream::new(80, 20, 4);
        let backend = stream.term.terminal.backend_mut();
        backend.clear_region(ClearType::All).unwrap();
        Backend::flush(backend).unwrap();
        let bytes = stream.sink.take();
        let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"\x1b[H\x1b[J"), "the screen is erased: {bytes:?}");
        assert!(
            !has(b"\x1b[2J"),
            "and not with the sequence that frees the pictures: {bytes:?}"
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
        // The moves go off too: the Browser tab turns them on while it shows a page.
        assert_eq!(out, b"\x1b[?1003l\x1b[?1000l\x1b[?1002l\x1b[?1006l");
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
