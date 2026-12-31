//! Which image protocol the terminal speaks: kitty graphics and sixel, from the environment and from the terminal's
//! own replies to a query.
//!
//! The query is [`QUERY`]: a kitty graphics query, the cell size request `CSI 16 t`, then a DA1 request. Terminals
//! answer in order, so a kitty reply before the DA1 reply means kitty graphics works; DA1 lists sixel as attribute `4`;
//! the `CSI 16 t` reply gives the cell size in pixels ([`probed_cell_px`]). The reply is read with a timeout; without a
//! reply (no terminal, a terminal that stays silent) the environment decides kitty.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::mpsc;
use std::time::Duration;

#[cfg(unix)]
use super::live;
use super::live::Carrier;

/// Kitty graphics query (a 1x1 query image, id 31), then the cell size request `CSI 16 t`, the pixel-mouse mode request
/// (DECRQM `CSI ? 1016 $ p`), then DA1.
pub const QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[?1016$p\x1b[c";
/// How long the query waits for the terminal's reply.
const TIMEOUT: Duration = Duration::from_millis(300);

/// What the terminal can draw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the four flags are independent capabilities, each read on its own"
)]
pub struct Caps {
    /// Kitty graphics protocol.
    pub kitty: bool,
    /// Sixel graphics (detected; drawn with the half-block fallback).
    pub sixel: bool,
    /// Colours beyond the monochrome text: the environment has no `NO_COLOR` and no `dumb` terminal.
    pub color: bool,
    /// 24-bit colour. Without it the half blocks use the 256-colour palette.
    pub truecolor: bool,
}

/// Whether the terminal knows SGR-pixel mouse reporting (mode 1016), from its reply to the DECRQM in [`QUERY`]. Set once by
/// [`detect`].
static PIXEL_MOUSE: OnceLock<bool> = OnceLock::new();

/// Whether the terminal reported that it knows mode 1016 (pixel mouse positions), `false` when [`detect`] has not run, got no
/// reply, or the terminal does not know the mode.
pub fn pixel_mouse_supported() -> bool {
    PIXEL_MOUSE.get().copied().unwrap_or(false)
}

/// Parses the reply to `CSI ? 1016 $ p`: `CSI ? 1016 ; Ps $ y`. The terminal knows the mode when Ps is 1 (set) or 2 (reset);
/// 0 (not recognised), 3 and 4 (fixed or permanently off) are not usable.
pub(crate) fn parse_pixel_mouse(reply: &[u8]) -> bool {
    let Some(at) = find(reply, b"\x1b[?1016;") else {
        return false;
    };
    let rest = &reply[at + 8..];
    matches!(rest, [b'1' | b'2', b'$', b'y', ..])
}

/// The cell size the terminal reported to the query (`CSI 16 t`), as (width, height) in pixels; `None` when there was no
/// reply to it. Set once by [`detect`].
static PROBED_CELL: OnceLock<Option<(u16, u16)>> = OnceLock::new();

/// The cell size in pixels the terminal reported to [`QUERY`], or `None` when [`detect`] has not run or got no reply.
pub fn probed_cell_px() -> Option<(u16, u16)> {
    PROBED_CELL.get().copied().flatten()
}

/// Parses the reply to `CSI 16 t`, `ESC [ 6 ; height ; width t`, to (width, height) in pixels. `None` without such a
/// reply, with a non-number, or with a zero side.
pub fn parse_cell_size(reply: &[u8]) -> Option<(u16, u16)> {
    let at = find(reply, b"\x1b[6;")?;
    let (height, rest) = take_number(&reply[at + 4..])?;
    let (width, rest) = take_number(rest.strip_prefix(b";")?)?;
    (rest.first() == Some(&b't') && width > 0 && height > 0).then_some((width, height))
}

/// The leading decimal number of `s` and the bytes after it; `None` without digits or beyond `u16`.
fn take_number(s: &[u8]) -> Option<(u16, &[u8])> {
    let n = s.iter().take_while(|b| b.is_ascii_digit()).count();
    let value = std::str::from_utf8(&s[..n]).ok()?.parse::<u16>().ok()?;
    Some((value, &s[n..]))
}

/// What the environment says before any query.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EnvHint {
    /// `TERM` is `xterm-kitty`, or `KITTY_WINDOW_ID` is set, or `TERM_PROGRAM` is ghostty or `WezTerm`; or the pane is
    /// herdr (`TERM_PROGRAM` is `herdr` or `HERDR_ENV` is `1`) off Windows. herdr draws a pane's kitty graphics on its
    /// outer terminal (its `kitty_graphics` option, on by default), and its panes keep `TERM=xterm-256color`, so the name
    /// alone does not show it. On Windows herdr's panes pass no graphics at all (`ConPTY` drops them), so herdr is not a
    /// kitty terminal there; see `y0c0ms/spidair-private#52`.
    pub kitty: bool,
    /// Colours are wanted and the terminal is not `dumb`.
    pub color: bool,
    /// 24-bit colour: `COLORTERM` is `truecolor` or `24bit`, or the terminal is Windows Terminal (`WT_SESSION`), ghostty,
    /// `WezTerm` or iTerm2. Other terminals get the 256-colour palette.
    pub truecolor: bool,
}

/// Reads the environment through `get` (a closure over the real environment in production, a map in tests). `windows`
/// is whether the process runs on Windows, where herdr passes no graphics.
pub fn env_hint(get: impl Fn(&str) -> Option<String>, windows: bool) -> EnvHint {
    let term = get("TERM");
    let program = get("TERM_PROGRAM");
    let herdr = program.as_deref() == Some("herdr") || get("HERDR_ENV").as_deref() == Some("1");
    let kitty = term.as_deref() == Some("xterm-kitty")
        || get("KITTY_WINDOW_ID").is_some()
        || matches!(program.as_deref(), Some("ghostty" | "WezTerm"))
        || (herdr && !windows);
    let color = get("NO_COLOR").is_none() && term.as_deref() != Some("dumb");
    let truecolor = matches!(get("COLORTERM").as_deref(), Some("truecolor" | "24bit"))
        || get("WT_SESSION").is_some()
        || matches!(program.as_deref(), Some("ghostty" | "WezTerm" | "iTerm.app"));
    EnvHint {
        kitty,
        color,
        truecolor,
    }
}

/// Parses the terminal's reply bytes to [`QUERY`]. The colour flags stay `false`: they come from the environment.
pub fn parse_reply(reply: &[u8]) -> Caps {
    let da1 = find_da1(reply);
    let kitty = find(reply, b"\x1b_G").is_some_and(|at| da1.is_none_or(|(end, _)| at < end));
    let sixel = da1.is_some_and(|(_, params)| params.split(|&b| b == b';').any(|p| p == b"4"));
    Caps {
        kitty,
        sixel,
        color: false,
        truecolor: false,
    }
}

/// How a picture's pixels may reach the terminal, as [`detect`] found: by shared memory or a file when the terminal read our
/// probe there (it runs on this computer), else in the stream.
pub fn carrier() -> Carrier {
    CARRIER.get().copied().unwrap_or_default()
}

static CARRIER: OnceLock<Carrier> = OnceLock::new();

/// Whether the terminal said that it draws sixel. [`Caps::sixel`] says it too, but not on Windows: there only the Browser tab's
/// painter uses it, the other pictures stay half blocks as before.
pub fn draws_sixel() -> bool {
    SIXEL.get().copied().unwrap_or(false)
}

static SIXEL: OnceLock<bool> = OnceLock::new();

/// The image ids of the two probes.
const MEMORY_PROBE: u32 = 32;
const FILE_PROBE: u32 = 33;

/// Puts one pixel where a terminal on this computer can read it, in both ways, and returns the questions to the terminal and
/// the files.
#[cfg(unix)]
fn ask_carriers() -> (Vec<u8>, Vec<std::path::PathBuf>) {
    let processes = std::path::Path::new("/proc");
    if processes.join("self").exists() {
        let dirs = ["/dev/shm".into(), std::env::temp_dir()];
        live::remove_left_behind(&dirs, |pid| processes.join(pid.to_string()).exists());
    }
    let (mut question, mut files) = (Vec::new(), Vec::new());
    for (carrier, id) in [(Carrier::Memory, MEMORY_PROBE), (Carrier::File, FILE_PROBE)] {
        if let Some((medium, name, path)) = live::write_shared(carrier, id, &[0; 3]) {
            question.extend_from_slice(super::kitty::ask_named(id, medium, &name).as_bytes());
            files.push(path);
        }
    }
    (question, files)
}

/// The way the terminal said OK to, the fastest first.
fn parse_carrier(reply: &[u8]) -> Carrier {
    let ok = |id: u32| find(reply, format!("\x1b_Gi={id};OK").as_bytes()).is_some();
    if ok(MEMORY_PROBE) {
        Carrier::Memory
    } else if ok(FILE_PROBE) {
        Carrier::File
    } else {
        Carrier::Stream
    }
}

/// Whether the terminal is asked what it can draw when the screen is taken. The question reads the terminal's input, so
/// on Windows it is asked of every terminal only for the Browser tab.
#[must_use]
pub fn asks_at_start(windows: bool, browser_tab: bool, hint: EnvHint) -> bool {
    hint.kitty || windows && browser_tab
}

/// Says before the screen is taken that the Browser tab is on: on Windows the terminal is asked only then.
pub fn browser_tab_is_on() {
    BROWSER_TAB.store(true, Ordering::Relaxed);
}

/// Whether [`browser_tab_is_on`] was said.
#[must_use]
pub fn has_browser_tab() -> bool {
    BROWSER_TAB.load(Ordering::Relaxed)
}

static BROWSER_TAB: AtomicBool = AtomicBool::new(false);

/// The terminal's image capabilities, probed once per process. Run it while the terminal is in raw mode: in
/// cooked mode the reply waits for a newline, the probe times out and the environment decides.
pub fn detect() -> Caps {
    static CAPS: OnceLock<Caps> = OnceLock::new();
    *CAPS.get_or_init(|| {
        let hint = env_hint(|key| std::env::var(key).ok(), cfg!(windows));
        match query_tty(TIMEOUT) {
            Some(reply) => {
                PROBED_CELL.get_or_init(|| parse_cell_size(&reply));
                // The Windows console turns every mouse report into cells: pixels would be read as those.
                PIXEL_MOUSE.get_or_init(|| !cfg!(windows) && parse_pixel_mouse(&reply));
                CARRIER.get_or_init(|| parse_carrier(&reply));
                let said = parse_reply(&reply);
                SIXEL.get_or_init(|| said.sixel);
                Caps {
                    kitty: said.kitty,
                    sixel: said.sixel && !cfg!(windows),
                    color: hint.color,
                    truecolor: hint.truecolor,
                }
            }
            None => Caps {
                kitty: hint.kitty,
                sixel: false,
                color: hint.color,
                truecolor: hint.truecolor,
            },
        }
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The first DA1 reply `ESC [ ? params c`: its position and its params.
fn find_da1(reply: &[u8]) -> Option<(usize, &[u8])> {
    let mut from = 0;
    while let Some(at) = find(&reply[from..], b"\x1b[?") {
        let start = from + at;
        let body = &reply[start + 3..];
        let n = body.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
        if body.get(n) == Some(&b'c') {
            return Some((start, &body[..n]));
        }
        from = start + 1;
    }
    None
}

/// Writes [`QUERY`] to the controlling terminal and returns the reply up to DA1, or `None` when there is no terminal
/// or no reply within `timeout`. A reply that comes later is still taken off the input, for [`LATE`], so it is not typed
/// into the prompt.
#[cfg(unix)]
fn query_tty(timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    // The questions about the carriers come first: the reply ends with the answer to the last one of `QUERY`.
    let (carriers, files) = ask_carriers();
    tty.write_all(&carriers).ok()?;
    tty.write_all(QUERY).ok()?;
    tty.flush().ok()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // The receiver may have timed out already; the reply is then dropped.
        let _ = tx.send(read_reply(tty, LATE));
    });
    let answer = rx.recv_timeout(timeout);
    for file in files {
        // A terminal that read one may have removed it.
        std::fs::remove_file(file).ok();
    }
    match answer {
        Ok(reply) if !reply.is_empty() => Some(reply),
        _ => None,
    }
}

/// How long a reply may still come after the query. Whoever reads the terminal in that time takes the keys too, so it ends:
/// a terminal that never answers had every later key taken from the app, Ctrl+C included.
#[cfg(unix)]
const LATE: Duration = Duration::from_secs(1);

/// The bytes of `tty` up to the DA1 reply, or those that came within `limit`. It never waits in a read.
#[cfg(unix)]
fn read_reply(mut tty: impl std::io::Read + std::os::fd::AsFd, limit: Duration) -> Vec<u8> {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    let until = std::time::Instant::now() + limit;
    let mut reply = Vec::new();
    let mut chunk = [0u8; 256];
    while find_da1(&reply).is_none() {
        let left = until.saturating_duration_since(std::time::Instant::now());
        let wait = PollTimeout::try_from(left).unwrap_or(PollTimeout::ZERO);
        let ready = poll(&mut [PollFd::new(tty.as_fd(), PollFlags::POLLIN)], wait);
        match ready {
            // A signal, such as a resize of the terminal. Past the limit the next poll does not wait.
            Err(nix::errno::Errno::EINTR) => continue,
            Ok(n) if n > 0 => {}
            _ => break,
        }
        match tty.read(&mut chunk) {
            Ok(n) if n > 0 => reply.extend_from_slice(&chunk[..n]),
            _ => break,
        }
    }
    reply
}

/// The same through the Windows console, which gives the answer as keys, character by character.
#[cfg(windows)]
fn query_tty(timeout: Duration) -> Option<Vec<u8>> {
    use crossterm_winapi::{Console, ConsoleMode, Handle};
    /// `ENABLE_VIRTUAL_TERMINAL_INPUT`: without it the console keeps the answers it does not know.
    const ANSWERS: u32 = 0x200;
    if !has_browser_tab() {
        return None;
    }
    let input = Handle::current_in_handle().ok()?;
    let mode = ConsoleMode::from(input.clone());
    let before = mode.mode().ok()?;
    mode.set_mode(before | ANSWERS).ok()?;
    let reply = ask_console(&Console::from(input), timeout);
    mode.set_mode(before).ok();
    reply.filter(|reply| !reply.is_empty())
}

#[cfg(windows)]
fn ask_console(console: &crossterm_winapi::Console, timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Write as _;

    use crossterm_winapi::InputRecord;
    let mut out = std::io::stdout();
    out.write_all(QUERY).ok()?;
    out.flush().ok()?;
    let until = std::time::Instant::now() + timeout;
    let mut reply = Vec::new();
    while find_da1(&reply).is_none() && std::time::Instant::now() < until {
        if console.number_of_console_input_events().ok()? == 0 {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let keys = console.read_console_input().ok()?;
        reply.extend(keys.iter().filter_map(|record| match record {
            InputRecord::KeyEvent(key) if key.key_down => u8::try_from(key.u_char).ok().filter(|byte| *byte != 0),
            _ => None,
        }));
    }
    Some(reply)
}

#[cfg(not(any(unix, windows)))]
fn query_tty(_timeout: Duration) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_way_the_terminal_can_read_is_taken() {
        assert_eq!(
            parse_carrier(b"\x1b_Gi=32;OK\x1b\\\x1b_Gi=33;OK\x1b\\"),
            Carrier::Memory
        );
        assert_eq!(
            parse_carrier(b"\x1b_Gi=32;EBADF:no\x1b\\\x1b_Gi=33;OK\x1b\\"),
            Carrier::File
        );
        assert_eq!(parse_carrier(b"\x1b_Gi=31;OK\x1b\\"), Carrier::Stream);
    }

    /// Whether this process is the copy of a test that runs in a terminal of its own.
    #[cfg(target_os = "linux")]
    fn in_a_terminal() -> bool {
        std::env::var_os("SPIDAIR_TEST_CAPS").is_some()
    }

    /// Runs the test `name` of this module as a child in a terminal (a pty) of its own; the terminal reads what the child
    /// asks about the probes and answers `reply`. Returns the child and the probe's file in `/dev/shm`, if one was asked.
    #[cfg(target_os = "linux")]
    fn ask_through_a_terminal(name: &str, reply: &[u8]) -> (std::process::Child, Option<std::path::PathBuf>) {
        use std::io::{Read as _, Write as _};
        let pty = nix::pty::openpty(None, None).unwrap();
        let child = std::process::Command::new("setsid")
            .args(["--ctty", "--wait"])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("SPIDAIR_TEST_CAPS", "1")
            .env("TERM", "dumb")
            .env_remove("TERM_PROGRAM")
            .env_remove("KITTY_WINDOW_ID")
            .env_remove("HERDR_ENV")
            .stdin(pty.slave)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut terminal = std::fs::File::from(pty.master);
        let mut asked = Vec::new();
        let mut chunk = [0; 4096];
        while find(&asked, b"\x1b[c").is_none() {
            let read = terminal.read(&mut chunk).unwrap();
            asked.extend_from_slice(&chunk[..read]);
        }
        let asked = String::from_utf8_lossy(&asked).into_owned();
        let name = asked
            .split("t=s,s=1,v=1,S=3,i=32;")
            .nth(1)
            .unwrap()
            .split('\x1b')
            .next()
            .unwrap();
        let name = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, name).unwrap();
        let memory = std::path::Path::new("/dev/shm").join(String::from_utf8(name).unwrap().trim_start_matches('/'));
        assert_eq!(std::fs::read(&memory).unwrap(), [0; 3], "one pixel");
        assert!(asked.contains("t=t,s=1,v=1,S=3,i=33;"), "{asked:?}");
        // The terminal is not in raw mode here: the answer goes on with its line.
        terminal.write_all(reply).unwrap();
        (child, Some(memory))
    }

    /// A copy of this test on a terminal of its own, which the first one plays: it reads the probe where it was put, and
    /// says that it can. The terminal reports kitty and sixel, and no pixel positions of the mouse.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_on_this_computer_is_found_to_read_shared_memory() {
        const NAME: &str = "panel::image::caps::tests::a_terminal_on_this_computer_is_found_to_read_shared_memory";
        if in_a_terminal() {
            assert_eq!(carrier(), Carrier::Stream, "until the terminal was asked");
            assert!(detect().kitty);
            assert!(detect().sixel, "the terminal said sixel, and this is not Windows");
            assert!(draws_sixel());
            assert!(!pixel_mouse_supported(), "the terminal did not say it reports pixels");
            assert_eq!(carrier(), Carrier::Memory);
            return;
        }
        let (mut child, memory) = ask_through_a_terminal(
            NAME,
            b"\x1b_Gi=32;OK\x1b\\\x1b_Gi=33;OK\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[?62;4c\n",
        );
        assert!(child.wait().unwrap().success());
        assert!(!memory.unwrap().exists(), "the probe is gone");
    }

    /// A terminal that says it reports the mouse in pixels is believed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_that_reports_the_mouse_in_pixels_is_believed() {
        const NAME: &str = "panel::image::caps::tests::a_terminal_that_reports_the_mouse_in_pixels_is_believed";
        if in_a_terminal() {
            let _ = detect();
            assert!(pixel_mouse_supported());
            return;
        }
        let (mut child, _) = ask_through_a_terminal(
            NAME,
            b"\x1b_Gi=32;OK\x1b\\\x1b_Gi=33;OK\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[?1016;2$y\x1b[?62;4c\n",
        );
        assert!(child.wait().unwrap().success());
    }

    /// A terminal without sixel is not taken for one with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_terminal_without_sixel_says_so() {
        const NAME: &str = "panel::image::caps::tests::a_terminal_without_sixel_says_so";
        if in_a_terminal() {
            let caps = detect();
            assert!(caps.kitty);
            assert!(!caps.sixel && !draws_sixel(), "no sixel was reported");
            return;
        }
        let (mut child, _) = ask_through_a_terminal(
            NAME,
            b"\x1b_Gi=32;OK\x1b\\\x1b_Gi=33;OK\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\n",
        );
        assert!(child.wait().unwrap().success());
    }

    /// The reader waited in `read` for a reply that never came, and took every key typed from then on.
    #[cfg(unix)]
    #[test]
    fn a_terminal_that_does_not_answer_keeps_its_keys() {
        use std::io::{Read as _, Write as _};
        let (mut terminal, app) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut keys = app.try_clone().unwrap();
        let started = std::time::Instant::now();
        assert_eq!(read_reply(app, Duration::from_millis(50)), b"");
        assert!(started.elapsed() < Duration::from_secs(5));
        terminal.write_all(b"x").unwrap();
        let mut key = [0u8; 1];
        keys.read_exact(&mut key).unwrap();
        assert_eq!(&key, b"x", "the key after it is the app's");

        let (mut terminal, app) = std::os::unix::net::UnixStream::pair().unwrap();
        terminal.write_all(b"\x1b_Gi=31;OK\x1b\\").unwrap();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            terminal.write_all(b"\x1b[?62;4c").unwrap();
            terminal
        });
        let reply = read_reply(app, Duration::from_secs(5));
        assert!(
            parse_reply(&reply).kitty && parse_reply(&reply).sixel,
            "a slow answer is read whole"
        );
        late.join().unwrap();
    }

    /// A resize signals the process while it waits: the answer was then given up, and typed into the prompt.
    #[cfg(unix)]
    #[test]
    fn an_answer_in_pieces_is_read_whole_while_the_window_is_resized() {
        use std::io::Write as _;
        use std::os::unix::thread::JoinHandleExt as _;
        let resized = std::sync::Arc::new(AtomicBool::new(false));
        // Without a handler the signal is ignored and interrupts nothing.
        signal_hook::flag::register(signal_hook::consts::SIGWINCH, std::sync::Arc::clone(&resized)).unwrap();
        let (mut terminal, app) = std::os::unix::net::UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || read_reply(app, Duration::from_secs(10)));
        // The mode report is not the end of the answer, and neither is half of DA1.
        for piece in [&b"\x1b[?1016;2$y"[..], b"\x1b[?6", b"2;4c"] {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(10));
                nix::sys::pthread::pthread_kill(reader.as_pthread_t(), nix::sys::signal::Signal::SIGWINCH).unwrap();
            }
            // A reader that gave up has closed its end; the assertion below says so.
            terminal.write_all(piece).ok();
        }
        assert_eq!(reader.join().unwrap(), b"\x1b[?1016;2$y\x1b[?62;4c");
        assert!(resized.load(Ordering::SeqCst));
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_that_closes_in_its_answer_is_not_waited_for() {
        use std::io::Write as _;
        let (mut terminal, app) = std::os::unix::net::UnixStream::pair().unwrap();
        terminal.write_all(b"\x1b[?6").unwrap();
        drop(terminal);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(read_reply(app, Duration::from_secs(60))));
        let reply = rx.recv_timeout(Duration::from_secs(10));
        assert_eq!(reply.as_deref(), Ok(&b"\x1b[?6"[..]), "it ends at once, with what came");
    }

    /// The file the child of [`the_controlling_terminal_is_asked`] writes its answer to.
    #[cfg(unix)]
    const ASKS_ENV: &str = "SPIDAIR_TEST_ASKS_THE_TERMINAL";

    /// The query goes to the controlling terminal, so the test runs itself again in a terminal of its own and plays that
    /// terminal: one that answers, and one that stays silent.
    #[cfg(unix)]
    #[test]
    fn the_controlling_terminal_is_asked() {
        use std::io::{Read as _, Write as _};
        if let Some(out) = std::env::var_os(ASKS_ENV) {
            crossterm::terminal::enable_raw_mode().unwrap();
            let silent = query_tty(Duration::from_millis(50));
            // The next query is not answered to the reader of the first.
            std::thread::sleep(LATE);
            let answered = query_tty(Duration::from_secs(20));
            std::fs::write(
                out,
                format!("{silent:?} {:?}", answered.map(|reply| parse_reply(&reply))),
            )
            .unwrap();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let pty = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let mut command = portable_pty::CommandBuilder::new(std::env::current_exe().unwrap());
        let name = "panel::image::caps::tests::the_controlling_terminal_is_asked";
        command.args(["--exact", name, "--nocapture"]);
        command.env(ASKS_ENV, &out);
        let mut child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        let (mut screen, mut keys) = (
            pty.master.try_clone_reader().unwrap(),
            pty.master.take_writer().unwrap(),
        );
        // Ends with the child, whose exit closes the terminal.
        let mut seen = Vec::new();
        let mut chunk = [0u8; 256];
        let mut answered = false;
        while let Ok(n @ 1..) = screen.read(&mut chunk) {
            seen.extend_from_slice(&chunk[..n]);
            // The first question stays without an answer.
            if !answered && seen.windows(QUERY.len()).filter(|part| *part == QUERY).count() == 2 {
                keys.write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4c").unwrap();
                answered = true;
            }
        }
        child.wait().unwrap();
        let caps = Caps {
            kitty: true,
            sixel: true,
            ..Caps::default()
        };
        assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("None {:?}", Some(caps)));
    }

    #[test]
    fn the_pixel_mouse_reply_is_usable_when_the_mode_is_known() {
        assert!(parse_pixel_mouse(b"\x1b[?1016;2$y\x1b[?62;4c"), "reset: known");
        assert!(parse_pixel_mouse(b"\x1b[?1016;1$y"), "set: known");
        assert!(!parse_pixel_mouse(b"\x1b[?1016;0$y"), "not recognised");
        assert!(!parse_pixel_mouse(b"\x1b[?1016;4$y"), "permanently off");
        assert!(!parse_pixel_mouse(b"\x1b[?62;4c"), "no reply to the request");
    }

    #[test]
    fn kitty_reply_before_da1_with_sixel() {
        let caps = parse_reply(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4;22c");
        assert_eq!(
            caps,
            Caps {
                kitty: true,
                sixel: true,
                color: false,
                truecolor: false,
            }
        );
    }

    #[test]
    fn sixel_only_without_kitty_reply() {
        let caps = parse_reply(b"\x1b[?62;4c");
        assert_eq!(
            caps,
            Caps {
                kitty: false,
                sixel: true,
                color: false,
                truecolor: false,
            }
        );
    }

    #[test]
    fn plain_da1_is_none() {
        assert_eq!(parse_reply(b"\x1b[?62;22c"), Caps::default());
        assert_eq!(parse_reply(b""), Caps::default());
        assert_eq!(parse_reply(b"\x1b[?6"), Caps::default(), "unfinished DA1 reply");
    }

    #[test]
    fn kitty_reply_after_da1_does_not_count() {
        let caps = parse_reply(b"\x1b[?62c\x1b_Gi=31;OK\x1b\\");
        assert!(!caps.kitty);
    }

    #[test]
    fn kitty_reply_without_da1_counts() {
        assert!(parse_reply(b"\x1b_Gi=31;OK\x1b\\").kitty);
    }

    #[test]
    fn da1_skips_non_matching_escapes() {
        // A stray `ESC [ ?` that is not a DA1 reply (letters, not params) is passed over.
        let caps = parse_reply(b"\x1b[?25h\x1b[?4c");
        assert!(caps.sixel);
    }

    #[test]
    fn query_asks_the_cell_size_before_da1() {
        assert!(
            QUERY.ends_with(b"\x1b[16t\x1b[?1016$p\x1b[c"),
            "CSI 16 t, the pixel-mouse request, then DA1 last"
        );
    }

    #[test]
    fn cell_size_reply_is_height_then_width() {
        assert_eq!(parse_cell_size(b"\x1b[6;40;20t"), Some((20, 40)));
        // The reply comes between the kitty reply and DA1, and parses next to them.
        let reply = b"\x1b_Gi=31;OK\x1b\\\x1b[6;32;16t\x1b[?62;4c";
        assert_eq!(parse_cell_size(reply), Some((16, 32)));
        assert!(parse_reply(reply).kitty && parse_reply(reply).sixel);
    }

    #[test]
    fn cell_size_reply_refuses_what_is_not_a_size() {
        assert_eq!(parse_cell_size(b""), None);
        assert_eq!(parse_cell_size(b"\x1b[?62c"), None, "DA1 only");
        assert_eq!(parse_cell_size(b"\x1b[6;0;20t"), None, "zero height");
        assert_eq!(parse_cell_size(b"\x1b[6;40;0t"), None, "zero width");
        assert_eq!(parse_cell_size(b"\x1b[6;40;20"), None, "no final t");
        assert_eq!(parse_cell_size(b"\x1b[6;;20t"), None, "no height");
        assert_eq!(parse_cell_size(b"\x1b[6;70000;20t"), None, "beyond u16");
    }

    /// The environment `pairs` makes, as the closure `env_hint` reads.
    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| (*v).to_owned())
    }

    /// The caps the environment gives with no query reply, as `detect` builds them: `windows` is the platform.
    fn env_caps(pairs: &'static [(&'static str, &'static str)], windows: bool) -> Caps {
        let hint = env_hint(env_of(pairs), windows);
        Caps {
            kitty: hint.kitty,
            sixel: false,
            color: hint.color,
            truecolor: hint.truecolor,
        }
    }

    #[test]
    fn with_the_browser_tab_off_windows_asks_the_terminals_it_asked_before() {
        let hint = |kitty| EnvHint {
            kitty,
            color: true,
            truecolor: true,
        };
        let (kitty, other) = (hint(true), hint(false));
        assert!(!asks_at_start(true, false, other), "typed keys are not read away");
        assert!(asks_at_start(true, true, other));
        assert!(asks_at_start(true, false, kitty) && asks_at_start(false, false, kitty));
        assert!(!asks_at_start(false, true, other) && !asks_at_start(false, false, other));
    }

    #[test]
    fn env_hint_reads_kitty_and_colour() {
        assert_eq!(
            env_hint(env_of(&[("TERM", "xterm-kitty")]), false),
            EnvHint {
                kitty: true,
                color: true,
                truecolor: false,
            }
        );
        assert!(env_hint(env_of(&[("KITTY_WINDOW_ID", "3")]), false).kitty);
        assert!(env_hint(env_of(&[("TERM_PROGRAM", "ghostty")]), false).kitty);
        assert!(env_hint(env_of(&[("TERM_PROGRAM", "WezTerm")]), false).kitty);
        assert!(!env_hint(env_of(&[("TERM_PROGRAM", "Apple_Terminal")]), false).kitty);
        assert!(!env_hint(env_of(&[("HERDR_ENV", "0")]), false).kitty);
        assert!(!env_hint(env_of(&[("TERM", "dumb")]), false).color);
        assert!(!env_hint(env_of(&[("NO_COLOR", "1")]), false).color);
    }

    #[test]
    fn herdr_passes_kitty_on_linux_and_macos_but_not_on_windows() {
        let herdr_by_program = &[("TERM", "xterm-256color"), ("TERM_PROGRAM", "herdr")];
        let herdr_by_env = &[("TERM", "xterm-256color"), ("HERDR_ENV", "1")];
        for pairs in [herdr_by_program, herdr_by_env] {
            assert!(
                env_hint(env_of(pairs), false).kitty,
                "herdr off Windows keeps kitty: {pairs:?}"
            );
            assert!(
                !env_hint(env_of(pairs), true).kitty,
                "herdr on Windows: none: {pairs:?}"
            );
        }
    }

    #[test]
    fn caps_decision_table_for_each_terminal() {
        // herdr on Windows: its panes pass no graphics, and the query is not run there, so no protocol.
        let herdr_windows = env_caps(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "herdr")], true);
        assert_eq!((herdr_windows.kitty, herdr_windows.sixel), (false, false));
        assert!(
            herdr_windows.color,
            "herdr on Windows still gets colour for half blocks"
        );
        // herdr on Linux: kitty, as before.
        let herdr_linux = env_caps(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "herdr")], false);
        assert!(herdr_linux.kitty);
        // WezTerm on Windows is a plain terminal with kitty graphics.
        let wezterm_windows = env_caps(&[("TERM_PROGRAM", "WezTerm")], true);
        assert!(wezterm_windows.kitty);
        // conhost (no TERM_PROGRAM, no TERM): no protocol, colour from the environment.
        let conhost = env_caps(&[], true);
        assert_eq!(
            conhost,
            Caps {
                kitty: false,
                sixel: false,
                color: true,
                truecolor: false,
            }
        );
        // Windows Terminal: no protocol here, but 24-bit colour.
        let windows_terminal = env_caps(&[("WT_SESSION", "1")], true);
        assert_eq!((windows_terminal.kitty, windows_terminal.truecolor), (false, true));
    }

    #[test]
    fn truecolor_from_colorterm_or_known_terminals_only() {
        assert!(env_hint(env_of(&[("COLORTERM", "truecolor")]), false).truecolor);
        assert!(env_hint(env_of(&[("COLORTERM", "24bit")]), false).truecolor);
        assert!(env_hint(env_of(&[("TERM_PROGRAM", "WezTerm")]), false).truecolor);
        assert!(!env_hint(env_of(&[("COLORTERM", "yes")]), false).truecolor);
        assert!(!env_hint(env_of(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "herdr")]), false).truecolor);
    }
}
