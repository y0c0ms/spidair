//! `/rewind` in the terminal UI, end to end: the `spidair` binary in a pseudo-terminal against the Anthropic mock. The
//! agent's edits (`write` calls) are checkpointed; `/rewind` lists the turns, shows a turn's diff, restores it, and asks
//! before it overwrites a file changed outside the agent. Each test works in its own temp dirs, and the screen is read
//! through a terminal parser, as the user sees it.
//!
//! Unix only (pseudo-terminals). The harness is the one of `interactive_commands_pty`, trimmed to what these tests use.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::json;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

const COLS: u16 = 120;
const ROWS: u16 = 36;
const WAIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);
const MODEL: &str = "claude-sonnet-4-5";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const DOWN: &[u8] = b"\x1b[B";

/// A temp home, agent dir and working dir with `a.txt` = "one", and the mock with its script.
struct Harness {
    root: tempfile::TempDir,
    cwd: PathBuf,
    agent: PathBuf,
    mock: MockAnthropic,
    _runtime: tokio::runtime::Runtime,
}

impl Harness {
    fn new(script: Vec<Reply>) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockAnthropic::start(script));
        let root = tempfile::Builder::new().prefix("rewind-pty").tempdir().unwrap();
        let (home, agent, cwd) = (
            root.path().join("home"),
            root.path().join("agent"),
            root.path().join("cwd"),
        );
        for dir in [&home, &agent, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let cwd = cwd.canonicalize().unwrap();
        std::fs::write(cwd.join("a.txt"), "one\n").unwrap();
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self {
            root,
            cwd,
            agent,
            mock,
            _runtime: runtime,
        }
    }

    /// Starts `spidair` in the pty, in the working dir, and waits for its footer.
    fn spawn(&self) -> Term {
        let size = PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut cmd = CommandBuilder::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        cmd.cwd(&self.cwd);
        cmd.env("HOME", self.root.path().join("home"));
        cmd.isolate_state(&self.root.path().join("home"));
        cmd.env("SPIDAIR_AGENT_DIR", &self.agent);
        cmd.env("TERM", "xterm-256color");
        cmd.env("SPIDAIR_BOOT", "0");
        for var in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_OAUTH_TOKEN",
            "SPIDAIR_CONFIG",
            "SPIDAIR_SUBAGENT_DEPTH",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            cmd.env_remove(var);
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
        let (pump_screen, pump_input) = (Arc::clone(&screen), Arc::clone(&input));
        thread::spawn(move || pump(crate::interactive_pty::whole_frames(output), &pump_screen, &pump_input));
        let term = Term {
            child,
            input,
            _master: pair.master,
            screen,
        };
        term.wait_for(MODEL);
        term
    }
}

/// A running `spidair` in a pty: its input, and its screen as the terminal parser sees it.
struct Term {
    child: Box<dyn Child + Send + Sync>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Kept open: dropping the master ends the pty.
    _master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
}

impl Term {
    fn screen(&self) -> String {
        let parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        parser.screen().contents()
    }

    fn send(&mut self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

    /// Types `text` and presses Enter.
    fn type_line(&mut self, text: &str) {
        self.send(text.as_bytes());
        self.send(ENTER);
    }

    /// Waits until the screen has not changed for `quiet`.
    fn wait_settled(&self, quiet: Duration) {
        let deadline = Instant::now() + WAIT;
        let mut last = self.screen();
        let mut changed_at = Instant::now();
        loop {
            thread::sleep(POLL);
            let screen = self.screen();
            if screen != last {
                last = screen;
                changed_at = Instant::now();
            } else if changed_at.elapsed() >= quiet {
                return;
            }
            assert!(Instant::now() < deadline, "the screen kept changing:\n{last}");
        }
    }

    /// Waits until the screen shows `text`; panics with the screen when it does not within [`WAIT`].
    fn wait_for(&self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let screen = self.screen();
            if screen.contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{text:?} not on the screen within {WAIT:?}:\n{screen}"
            );
            thread::sleep(POLL);
        }
    }

    /// Ctrl+C twice: the app exits.
    fn quit(&mut self) {
        self.send(b"\x03");
        self.wait_for("ctrl+c again to quit");
        self.send(b"\x03");
        thread::sleep(Duration::from_millis(300));
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        // After a clean exit this fails harmlessly; after a failed test it stops the child.
        let _ = self.child.kill();
    }
}

/// Reads the pty's output until it ends: into `screen`, and the terminal's answers to the queries in it to `input`.
fn pump(mut output: Box<dyn Read + Send>, screen: &Mutex<vt100::Parser>, input: &Mutex<Box<dyn Write + Send>>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = output.read(&mut buf) {
        if n == 0 {
            break;
        }
        let reply = {
            let mut parser = screen.lock().unwrap_or_else(PoisonError::into_inner);
            parser.process(&buf[..n]);
            terminal_answers(&buf[..n], parser.screen())
        };
        if !reply.is_empty() {
            write_input(input, &reply);
        }
    }
}

fn write_input(input: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) {
    let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
    input.write_all(bytes).unwrap();
    input.flush().unwrap();
}

/// The cursor position and device attributes queries, answered as a real terminal does (crossterm waits for them).
fn terminal_answers(chunk: &[u8], screen: &vt100::Screen) -> Vec<u8> {
    let contains = |needle: &[u8]| chunk.windows(needle.len()).any(|w| w == needle);
    let mut reply = Vec::new();
    if contains(b"\x1b[6n") {
        let (row, col) = screen.cursor_position();
        reply.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
    }
    if contains(b"\x1b[c") {
        reply.extend_from_slice(b"\x1b[?62c");
    }
    reply
}

/// The `write` call the mock scripts for one run: `content` goes to `path`, then the run answers `then_text`.
fn write_then(path: &str, content: &str, then_text: &str) -> Reply {
    Reply::ToolUse {
        id: format!("toolu_write_{path}"),
        name: "write".into(),
        input: json!({"path": path, "content": content}),
        then_text: then_text.into(),
    }
}

/// `/rewind` with the first turn chosen: the turn's menu is on the screen.
fn open_first_turn(term: &mut Term) {
    term.type_line("/rewind");
    term.wait_for("Rewind to which turn?");
    term.send(ENTER);
}

#[test]
fn rewind_with_no_turns_says_so() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn();
    term.type_line("/rewind");
    term.wait_for("rewind: no checkpoints yet.");
    assert!(!term.screen().contains("Rewind to which turn?"), "{}", term.screen());
    term.quit();
}

#[test]
fn rewind_lists_the_turns_shows_the_diff_and_restores_the_files() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));

    term.type_line("/rewind");
    term.wait_for("Rewind to which turn?");
    // The list: the turn's number, its file count and its prompt.
    term.wait_for("#1 · 1 file(s) · ");
    assert!(term.screen().contains("change a"), "{}", term.screen());
    term.send(ENTER);
    term.wait_for("Turn #1: change a");

    // The diff: the file's lines before and after the turn.
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("Diff of turn #1");
    term.wait_for("-one");
    term.wait_for("+two");
    term.send(ESC);
    term.wait_for("Turn #1: change a");

    // The restore: `a.txt` is back as it was before the turn.
    term.send(ENTER);
    term.wait_for("Restored 1 files: a.txt");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "one\n");
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[test]
fn a_file_changed_outside_asks_first_and_cancel_changes_nothing() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    std::fs::write(h.cwd.join("a.txt"), "by the user\n").unwrap();

    open_first_turn(&mut term);
    term.wait_for("Turn #1: change a");
    term.send(ENTER);
    let title = "Overwrite 1 files changed outside the agent?";
    term.wait_for(title);
    // Below the title only: the transcript above already shows `a.txt`.
    let screen = term.screen();
    let below = screen.split_once(title).map_or("", |(_, below)| below);
    assert!(below.contains("a.txt"), "the prompt names the changed file:\n{screen}");
    term.send(b"n");
    term.wait_for("rewind: cancelled, nothing changed");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "by the user\n");
    term.quit();
}

#[test]
fn enter_at_the_overwrite_prompt_cancels_because_no_is_the_default() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    std::fs::write(h.cwd.join("a.txt"), "by the user\n").unwrap();

    open_first_turn(&mut term);
    term.wait_for("Turn #1: change a");
    term.send(ENTER);
    term.wait_for("Overwrite 1 files changed outside the agent?");
    // The cursor starts on No, so Enter answers no.
    term.send(ENTER);
    term.wait_for("rewind: cancelled, nothing changed");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "by the user\n");
    term.quit();
}

#[test]
fn esc_at_the_overwrite_prompt_changes_nothing() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    std::fs::write(h.cwd.join("a.txt"), "by the user\n").unwrap();

    open_first_turn(&mut term);
    term.wait_for("Turn #1: change a");
    term.send(ENTER);
    term.wait_for("Overwrite 1 files changed outside the agent?");
    term.send(ESC);
    term.wait_for("rewind: cancelled, nothing changed");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "by the user\n");
    term.quit();
}

#[test]
fn a_file_changed_outside_is_overwritten_when_confirmed() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    std::fs::write(h.cwd.join("a.txt"), "by the user\n").unwrap();

    open_first_turn(&mut term);
    term.wait_for("Turn #1: change a");
    term.send(ENTER);
    term.wait_for("Overwrite 1 files changed outside the agent?");
    term.send(b"y");
    term.wait_for("Restored 1 files: a.txt");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "one\n");
    term.quit();
}

#[test]
fn esc_at_the_turn_list_changes_nothing() {
    let h = Harness::new(vec![write_then("a.txt", "two\n", "Changed a.")]);
    let mut term = h.spawn();
    term.type_line("change a");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));
    term.type_line("/rewind");
    term.wait_for("Rewind to which turn?");
    term.send(ESC);
    term.wait_for("rewind: cancelled, nothing changed");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "two\n");
    term.quit();
}

#[test]
fn rewind_after_new_points_at_the_new_sessions_checkpoints() {
    let h = Harness::new(vec![
        write_then("a.txt", "two\n", "Changed a."),
        write_then("b.txt", "new\n", "Made b."),
    ]);
    let mut term = h.spawn();
    term.type_line("first prompt");
    term.wait_for("Changed a.");
    term.wait_settled(Duration::from_millis(300));

    term.type_line("/new");
    term.wait_for("New session started");
    // /new starts a new conversation: its first request is not compared with the first session's last one.
    h.mock.new_session();
    term.type_line("second prompt");
    term.wait_for("Made b.");
    term.wait_settled(Duration::from_millis(300));

    // Only the new session's turn is listed: the first session's turn (which edited a.txt) is not.
    term.type_line("/rewind");
    term.wait_for("Rewind to which turn?");
    term.wait_for("#1 · 1 file(s) · ");
    assert!(term.screen().contains("second prompt"), "{}", term.screen());
    assert!(!term.screen().contains("first prompt"), "{}", term.screen());
    term.send(ENTER);
    term.wait_for("Turn #1: second prompt");
    term.send(ENTER);
    term.wait_for("Restored 1 files: b.txt");
    assert!(!h.cwd.join("b.txt").exists());
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "two\n");
    term.quit();
}
