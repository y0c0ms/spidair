//! The engine in a `ConPTY`, as herdr's panes run it: the test writes the bytes a terminal or herdr's `send-text` sends for a
//! paste into the pseudo console's input, and reads the screen and the session the engine saves. Windows only.
//!
//! The console tests in `windows_console` write console key records (a model of the input, as `WriteConsoleInputW`
//! makes them). These write bytes: what `ConPTY` turns them into is the engine's real input. The engine runs with
//! `SPIDAIR_INPUT_TRACE=1`, so a failing test shows the events the engine read (`input-trace` lines of `spidair.log`).

#![cfg(windows)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use super::windows_console::{answered, engine_exe, user_messages, write_mock_config};
use crate::support::IsolateState;

/// How long any single step may take on a loaded runner before the test fails (the nextest override allows three of these).
const WAIT: Duration = Duration::from_secs(120);
/// How often the screen and the session are read while waiting.
const POLL: Duration = Duration::from_millis(100);
/// How long the paste is left alone before the test checks that nothing was sent: a submission would show by then.
const SETTLE: Duration = Duration::from_millis(1500);
/// The size of the pseudo console.
const COLS: u16 = 120;
const ROWS: u16 = 36;
/// The three lines of the paste tests: the prompt the editor must hold, and the prompt the Enter sends.
const THREE_LINES: &str = "line one\nline two\nline three";

/// The bracketed-paste markers a terminal puts around a paste (`ESC [ 200 ~` and `ESC [ 201 ~`).
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The gap between the pieces of a herdr `send-text` paste (a line sent, then the next one): longer than a burst's gap, so
/// each piece is read apart.
const HERDR_PIECE_GAP: Duration = Duration::from_millis(50);
/// The gap between the pieces of a paste that a loaded machine hands over late: past the reader's 100 ms paste window. GitHub
/// run 51625163989 had 123 ms between a CR and its LF.
const LATE_PIECE_GAP: Duration = Duration::from_millis(150);
/// The gap the split test writes its two halves with: a split inside a line, or between two lines, as a slow pipe gives.
const SPLIT_GAP: Duration = Duration::from_millis(30);
/// How long the split test waits after its paste before it checks that nothing was sent (a submit would show by then).
const SPLIT_SETTLE: Duration = Duration::from_millis(500);

/// The spidair engine in a pseudo console of its own, with the mock as its provider. `screen` is the terminal parser's
/// view of what the engine drew; `dir` is its agent dir (the session and `spidair.log`).
struct Conpty {
    child: Box<dyn Child + Send + Sync>,
    /// The pseudo console's input pipe: the bytes a terminal would send. Shared with the pump, which answers the
    /// cursor position requests of the console.
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Kept open: dropping the master ends the pseudo console.
    _master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    /// Every byte the engine wrote, in order: what the screen parser does not draw is in it too.
    raw: Arc<Mutex<Vec<u8>>>,
    dir: tempfile::TempDir,
    _runtime: tokio::runtime::Runtime,
    mock: MockAnthropic,
}

impl Conpty {
    /// Starts the engine in a new pseudo console, answering from `script`, with its input trace on.
    fn start(script: Vec<Reply>) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockAnthropic::start(script));
        let dir = tempfile::Builder::new().prefix("windows-conpty").tempdir().unwrap();
        let root = dir.path();
        for sub in ["home", "agent", "cwd"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        write_mock_config(&root.join("agent"), &mock.base_url());
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(engine_exe());
        cmd.cwd(root.join("cwd"));
        cmd.isolate_state(root);
        cmd.env("SPIDAIR_AGENT_DIR", root.join("agent"));
        cmd.env("SPIDAIR_BOOT", "0");
        cmd.env("SPIDAIR_INPUT_TRACE", "1");
        for var in ["USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA"] {
            cmd.env(var, root.join("home"));
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            NonZeroU16::new(ROWS).unwrap(),
            NonZeroU16::new(COLS).unwrap(),
            0,
        )));
        let input = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let output = pair.master.try_clone_reader().unwrap();
        let raw = Arc::new(Mutex::new(Vec::new()));
        let pump_screen = Arc::clone(&screen);
        let pump_raw = Arc::clone(&raw);
        let pump_input = Arc::clone(&input);
        thread::spawn(move || pump(output, &pump_screen, &pump_raw, &pump_input));
        Self {
            child,
            input,
            _master: pair.master,
            screen,
            raw,
            dir,
            _runtime: runtime,
            mock,
        }
    }

    fn agent(&self) -> std::path::PathBuf {
        self.dir.path().join("agent")
    }

    fn screen(&self) -> String {
        let parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        parser.screen().contents()
    }

    /// Writes `bytes` to the pseudo console's input in one write.
    fn write(&mut self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

    /// What a failure shows: the screen, the last bytes the engine wrote (escapes visible), the session's user messages,
    /// the mock's requests and the engine's log.
    fn report(&self) -> String {
        let agent = self.agent();
        let log = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default();
        let raw = self.raw.lock().unwrap_or_else(PoisonError::into_inner);
        let tail = &raw[raw.len().saturating_sub(3000)..];
        format!(
            "screen:\n{}\nengine output (last bytes): {:?}\nsession user messages: {:?}\nmock requests: {}\nspidair.log:\n{log}",
            self.screen(),
            String::from_utf8_lossy(tail),
            user_messages(&agent),
            self.mock.requests().len(),
        )
    }
}

impl Drop for Conpty {
    fn drop(&mut self) {
        // After a clean exit this fails harmlessly; after a failed test it stops the engine.
        let _ = self.child.kill();
    }
}

/// Reads the pseudo console's output until it ends, into the screen parser and `raw`. The console asks where the cursor
/// is (`ESC [ 6 n`) before it draws anything, and waits for the terminal's answer: the answer is written to the input,
/// as a terminal would write it.
fn pump(
    mut output: Box<dyn Read + Send>,
    screen: &Mutex<vt100::Parser>,
    raw: &Mutex<Vec<u8>>,
    input: &Mutex<Box<dyn Write + Send>>,
) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = output.read(&mut buf) {
        if n == 0 {
            break;
        }
        raw.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(&buf[..n]);
        let answer = {
            let mut parser = screen.lock().unwrap_or_else(PoisonError::into_inner);
            parser.process(&buf[..n]);
            let (row, col) = parser.screen().cursor_position();
            buf[..n]
                .windows(4)
                .any(|w| w == b"\x1b[6n")
                .then(|| format!("\x1b[{};{}R", row + 1, col + 1))
        };
        if let Some(answer) = answer {
            write_input(input, answer.as_bytes());
        }
    }
}

/// Writes `bytes` to the pseudo console's input, as a key press or an answer.
fn write_input(input: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) {
    let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
    input.write_all(bytes).unwrap();
    input.flush().unwrap();
}

/// Waits until `ready` holds, or fails the test with `what` and the engine's report after [`WAIT`].
fn wait_until(what: &str, engine: &Conpty, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !ready() {
        assert!(
            Instant::now() < end,
            "timed out waiting for {what}\n{}",
            engine.report()
        );
        thread::sleep(POLL);
    }
}

/// Writes a paste in `pieces` (one write each, `gap` apart, as a terminal or herdr sends it), then checks that it is one
/// editor buffer: nothing is sent while it is in the editor, and on Enter the one prompt is the three lines, newlines kept.
fn assert_pieces_are_one_editor_buffer(pieces: &[&[u8]], gap: Duration) {
    let mut engine = Conpty::start(vec![Reply::Text("paste answer".into())]);
    let agent = engine.agent();
    wait_until("the engine's footer", &engine, || engine.screen().contains("claud"));
    for (i, piece) in pieces.iter().enumerate() {
        if i > 0 {
            thread::sleep(gap);
        }
        engine.write(piece);
    }
    wait_until("the paste in the editor or sent", &engine, || {
        engine.screen().contains("line three") || !user_messages(&agent).is_empty()
    });
    thread::sleep(SETTLE);
    let sent = user_messages(&agent);
    assert!(
        sent.is_empty() && engine.mock.requests().is_empty(),
        "the paste sent no prompt and no model request before Enter; sent: {sent:?}\n{}",
        engine.report()
    );
    engine.write(b"\r");
    wait_until("the paste's answer", &engine, || answered(&agent, "paste answer"));
    let users = user_messages(&agent);
    assert_eq!(
        users,
        [THREE_LINES],
        "the paste is one prompt of three lines\n{}",
        engine.report()
    );
}

/// Writes a paste in one write and checks it is one editor buffer (see [`assert_pieces_are_one_editor_buffer`]).
fn assert_paste_is_one_editor_buffer(paste: &[u8]) {
    assert_pieces_are_one_editor_buffer(&[paste], Duration::ZERO);
}

/// Whether the editor's box shows `line`: a cell of the screen between box borders (`│`) starts with it. A transcript
/// prompt is drawn with `❯`, not in a box, so only the editor matches.
fn editor_shows(screen: &str, line: &str) -> bool {
    screen
        .lines()
        .any(|row| row.split('│').any(|cell| cell.trim_start().starts_with(line)))
}

/// Whether the engine's input trace ends on a wait that returned nothing: every read key has been applied.
fn engine_idle(agent: &Path) -> bool {
    let log = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default();
    log.lines()
        .rev()
        .find(|line| line.contains("input-trace"))
        .is_some_and(|line| line.contains("returned 0 messages"))
}

/// Waits until the editor shows the three lines of [`THREE_LINES`] and the engine has applied them. The Enter after it is then
/// a key of its own: sent while the text is still being read, it would be a line end in the read of the text (a paste's
/// newline, not a submit), and the split would never be sent. The engine answers the wait within [`WAIT`] or the test fails.
fn wait_until_typed(engine: &Conpty) {
    let agent = engine.agent();
    wait_until("the split's three lines in the editor, applied", engine, || {
        let screen = engine.screen();
        THREE_LINES.split('\n').all(|line| editor_shows(&screen, line)) && engine_idle(&agent)
    });
}

/// A bracketed paste with CRLF line ends, written in one write: the probe the operator ran through `ConPTY`.
#[test]
fn conpty_bracketed_paste_with_crlf_is_one_editor_buffer() {
    let paste = [PASTE_START, b"line one\r\nline two\r\nline three", PASTE_END].concat();
    assert_paste_is_one_editor_buffer(&paste);
}

/// A bracketed paste with LF line ends, written in one write: the shape herdr's `send-text` writes for a bracketed
/// paste (the text wrapped in the markers, one write to the pane).
#[test]
fn conpty_herdr_send_text_with_lf_is_one_editor_buffer() {
    let paste = [PASTE_START, b"line one\nline two\nline three", PASTE_END].concat();
    assert_paste_is_one_editor_buffer(&paste);
}

/// Three lines with CRLF line ends and no markers, in one write: a terminal without bracketed paste.
#[test]
fn conpty_plain_burst_with_crlf_is_one_editor_buffer() {
    assert_paste_is_one_editor_buffer(b"line one\r\nline two\r\nline three");
}

/// A herdr `send-text` of a paste with LF line ends, in three pieces 50 ms apart: `line one\n`, `line two\n`, `line three`.
/// The line feeds are newlines, so the pieces are one editor buffer and nothing is sent. Before the line-feed fix the first
/// piece's line end submitted `line one`.
#[test]
fn a_herdr_send_text_paste_in_pieces_is_one_editor_buffer() {
    assert_pieces_are_one_editor_buffer(
        &[
            b"line one\n".as_slice(),
            b"line two\n".as_slice(),
            b"line three".as_slice(),
        ],
        HERDR_PIECE_GAP,
    );
}

/// A CRLF paste in late pieces, cut between a CR and its LF and inside a line: each CRLF is one line break, and the piece with
/// two characters before its line end does not submit.
#[test]
fn a_crlf_paste_in_late_pieces_is_one_editor_buffer() {
    assert_pieces_are_one_editor_buffer(
        &[
            b"line one\r".as_slice(),
            b"\nline tw".as_slice(),
            b"o\r\nline three".as_slice(),
        ],
        LATE_PIECE_GAP,
    );
}

/// The three-line paste split at every offset, the two halves written 30 ms apart: each split is one editor buffer, nothing
/// is sent while it is in the editor, and on Enter the prompt is the three lines. One engine serves every split (one turn
/// each), so the test stays inside its pty time limit.
#[test]
fn a_three_line_paste_split_at_every_offset_is_one_editor_buffer() {
    let payload = THREE_LINES.as_bytes();
    let splits: Vec<usize> = (1..payload.len()).collect();
    let script = (0..splits.len())
        .map(|k| Reply::Text(format!("split answer {k}")))
        .collect();
    let mut engine = Conpty::start(script);
    let agent = engine.agent();
    wait_until("the engine's footer", &engine, || engine.screen().contains("claud"));
    for (k, &at) in splits.iter().enumerate() {
        engine.write(&payload[..at]);
        thread::sleep(SPLIT_GAP);
        engine.write(&payload[at..]);
        wait_until_typed(&engine);
        thread::sleep(SPLIT_SETTLE);
        let sent = user_messages(&agent);
        assert_eq!(
            sent.len(),
            k,
            "the split at byte {at} sent no prompt before Enter: {sent:?}\n{}",
            engine.report()
        );
        engine.write(b"\r");
        wait_until("the split's answer", &engine, || {
            answered(&agent, &format!("split answer {k}"))
        });
    }
    let users = user_messages(&agent);
    assert!(
        users.len() == splits.len() && users.iter().all(|user| user == THREE_LINES),
        "every split is the three lines: {users:?}\n{}",
        engine.report()
    );
}

/// The most time a paste of 100 KB may take with a release build on a free machine, from its first byte to its marker in the editor. On
/// winvm1 it took 28 s when the console was asked for one key record at a time, and takes 1.4 s now.
const PASTE_BUDGET: Duration = Duration::from_secs(3);

/// Writes `paste` in one write to a new engine and returns how long it took to stand in the editor, where a long paste is drawn as
/// its `marker`, not its text. The paste is one buffer there, nothing is sent before Enter, and the Enter sends it whole, as `prompt`.
fn assert_big_paste_is_one_prompt(paste: &[u8], prompt: &str, marker: &str) -> Duration {
    let mut engine = Conpty::start(vec![Reply::Text("big paste answer".into())]);
    let agent = engine.agent();
    wait_until("the engine's footer", &engine, || engine.screen().contains("claud"));
    let written = Instant::now();
    engine.write(paste);
    wait_until("the paste's marker in the editor", &engine, || {
        engine.screen().contains(marker)
    });
    let took = written.elapsed();
    thread::sleep(SETTLE);
    let sent = user_messages(&agent);
    assert!(
        sent.is_empty() && engine.mock.requests().is_empty(),
        "the paste of {} bytes sent no prompt before Enter: {sent:?}\n{}",
        paste.len(),
        engine.report()
    );
    engine.write(b"\r");
    wait_until("the paste's answer", &engine, || answered(&agent, "big paste answer"));
    let users = user_messages(&agent);
    assert!(
        users.len() == 1 && users[0] == prompt,
        "the paste is one prompt of {} bytes; the prompt sent has {} bytes\n{}",
        prompt.len(),
        users.first().map_or(0, String::len),
        engine.report()
    );
    println!("{} bytes pasted in {took:?}", paste.len());
    took
}

/// A 64 KB bracketed paste in one write, with a line end in it: the prompt holds all of it, nothing is sent before Enter, and
/// the Enter sends it whole. The markers are what Windows Terminal and `WezTerm` send through `ConPTY`; the unix twin is
/// `bracketed_paste_of_64k_arrives_in_full_without_more_keys` (`tty_input_pty.rs`).
#[test]
fn a_64_kb_paste_is_one_editor_buffer() {
    let payload = format!("{}\nline two", "x".repeat(64 * 1024 - 9));
    assert_eq!(payload.len(), 64 * 1024);
    let marker = format!("[paste #1 {} chars]", payload.len());
    assert_big_paste_is_one_prompt(
        &[PASTE_START, payload.as_bytes(), PASTE_END].concat(),
        &payload,
        &marker,
    );
}

/// Timing: 100 KB in 20 lines, and in one line with no line end in it (minified code), are in the editor within [`PASTE_BUDGET`], each as
/// one paste that sends nothing. From 25 lines on a paste would be offered as a file first. Not in CI: a debug build takes 7 s, and on
/// a loaded machine up to 54 s. Run this test program on Windows with `NEXTEST_BIN_EXE_spidair` set to a release `spidair.exe` and
/// `--ignored --nocapture --test-threads 1 a_100_kb_paste`.
#[test]
#[ignore = "timing; run with a release spidair.exe on a free machine"]
fn a_100_kb_paste_is_in_the_editor_within_its_budget() {
    for lines in [20, 1] {
        let lines = vec!["y".repeat(100 * 1024 / lines - 2); lines];
        let prompt = lines.join("\n");
        let paste = [PASTE_START, lines.join("\r\n").as_bytes(), PASTE_END].concat();
        let marker = format!("[paste #1 {} chars]", prompt.len());
        let took = assert_big_paste_is_one_prompt(&paste, &prompt, &marker);
        assert!(took < PASTE_BUDGET, "100 KB in {} line(s) took {took:?}", lines.len());
    }
}

/// Links to a Windows path with spaces and accents, in the three spellings an answer may use (`C:\…`, `C:/…`, and Git Bash's
/// `/c/…`), each wrapped over two rows: alt+l goes to it and Enter opens it (issue #117). The unix twins, with the clicks, are in
/// `path_links_pty.rs`.
#[test]
fn a_spaced_and_accented_windows_path_is_a_link_in_every_spelling() {
    let folder = tempfile::Builder::new()
        .prefix("Os Meus Documentos ")
        .tempdir()
        .unwrap();
    let file = folder
        .path()
        .join("relatório final de dezembro com um nome comprido.txt");
    fs::write(&file, "content line of the report\r\n").unwrap();
    let native = file.to_string_lossy().into_owned();
    let slashed = native.replace('\\', "/");
    let (drive, rest) = slashed.split_once(':').unwrap();
    let git_bash = format!("/{}{rest}", drive.to_lowercase());
    for path in [native.clone(), slashed.clone(), git_bash] {
        let answer = format!("The report you asked for, the last one, is here: `{path}`.\n\nEnd of answer.");
        let mut engine = Conpty::start(vec![Reply::Text(answer)]);
        wait_until("the engine's footer", &engine, || engine.screen().contains("claud"));
        engine.write(b"where is it?");
        wait_until("the question in the editor", &engine, || {
            engine.screen().contains("where is it?")
        });
        thread::sleep(SETTLE);
        engine.write(b"\r");
        wait_until("the answer", &engine, || engine.screen().contains("End of answer."));
        // A link a moment after the answer: its path is looked up behind the screen.
        thread::sleep(SETTLE);
        engine.write(b"\x1bl");
        wait_until("the link has the keys", &engine, || {
            engine.screen().contains("links 1/1: ")
        });
        engine.write(b"\r");
        wait_until("the file", &engine, || {
            engine.screen().contains("content line of the report")
        });
    }
}
