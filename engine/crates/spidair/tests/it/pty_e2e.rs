//! The `spidair` binary in a pseudo-terminal, end to end, against the Anthropic mock (the same mechanism as
//! `tools/tui-bench.py --app`: a temp agent dir whose models.json sets the anthropic base URL, `--no-session`). The
//! screen is read through `vt100`, so the checks see what a user sees. Each test has its own temp dirs and mock, so
//! the tests run in parallel. Every wait has a timeout, and a failing test kills its child.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

const COLS: u16 = 120;
const ROWS: u16 = 36;
/// How long any single wait may take before the test fails.
const WAIT: Duration = Duration::from_secs(15);
/// How often the screen is read while waiting.
const POLL: Duration = Duration::from_millis(20);
/// The built-in Anthropic model the footer shows.
const MODEL: &str = "claude-sonnet-4-5";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
const ENTER: &[u8] = b"\r";
const CTRL_C: &[u8] = b"\x03";
const CTRL_D: &[u8] = b"\x04";
/// The footer's hint after the first Ctrl+C while idle; the second within two seconds quits (Node's rule).
/// Shared by the frame hint (" ctrl+c again to quit · prompt kept ") and the narrow-terminal notice.
const QUIT_HINT: &str = "ctrl+c again to quit";
/// Esc: aborts the running turn.
const ESC: &[u8] = b"\x1b";

/// A temp root with the agent dir and working dir, and a mock Anthropic serving `script`. The mock runs on its own
/// runtime, which lives as long as the harness.
struct Harness {
    root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
    mock: MockAnthropic,
    _runtime: tokio::runtime::Runtime,
}

impl Harness {
    fn new(script: Vec<Reply>) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockAnthropic::start(script));
        let root = tempfile::Builder::new().prefix("pty-e2e").tempdir().unwrap();
        let (agent, cwd) = (root.path().join("agent"), root.path().join("cwd"));
        for dir in [root.path().join("home"), agent.clone(), cwd.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self {
            root,
            agent,
            cwd,
            mock,
            _runtime: runtime,
        }
    }

    /// Starts `spidair --no-session` in the pty, in the working dir.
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
        cmd.arg("--no-session");
        cmd.cwd(&self.cwd);
        cmd.env("HOME", self.root.path().join("home"));
        cmd.isolate_state(&self.root.path().join("home"));
        cmd.env("SPIDAIR_AGENT_DIR", &self.agent);
        cmd.env("TERM", "xterm-256color");
        // The boot animation is for people at a terminal; these tests script the first screen.
        cmd.env("SPIDAIR_BOOT", "0");
        for var in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_OAUTH_TOKEN",
            "SPIDAIR_CONFIG",
            "SPIDAIR_SUBAGENT_DEPTH",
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
        thread::spawn(move || pump(output, &pump_screen, &pump_input));
        Term {
            child,
            input,
            master: pair.master,
            screen,
        }
    }
}

/// A running `spidair` in a pty: its input, its size, and its screen as the terminal parser sees it.
struct Term {
    child: Box<dyn Child + Send + Sync>,
    /// Shared with the reader thread, which answers the terminal queries.
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
}

impl Term {
    fn screen(&self) -> String {
        let parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        parser.screen().contents()
    }

    fn send(&self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

    /// Types `text` and presses Enter.
    fn type_line(&self, text: &str) {
        self.send(text.as_bytes());
        self.send(ENTER);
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

    /// Waits until the screen has not changed for `quiet`; panics when it keeps changing for [`WAIT`].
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

    /// Panics when the child has exited.
    fn assert_alive(&mut self, when: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("spidair exited {when}: {status:?}\n{}", self.screen());
        }
    }

    /// Waits until the child exits; its status. Panics when it is still running after `within`.
    fn wait_exit(&mut self, within: Duration) -> ExitStatus {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "still running after {within:?}:\n{}",
                self.screen()
            );
            thread::sleep(POLL);
        }
    }

    /// Resizes the pty and the screen model, then sends SIGWINCH (the pty resize does that for the foreground group).
    fn resize(&self, cols: u16, rows: u16) {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        parser
            .screen_mut()
            .set_size(NonZeroU16::new(rows).unwrap(), NonZeroU16::new(cols).unwrap());
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        // After a clean exit this does nothing; after a failed test it stops the child and reaps it.
        let _ = self.child.kill();
        let _ = self.child.wait();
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

/// Writes `bytes` to the pty's input, as a key press or an answer.
fn write_input(input: &Mutex<Box<dyn Write + Send>>, bytes: &[u8]) {
    let mut input = input.lock().unwrap_or_else(PoisonError::into_inner);
    input.write_all(bytes).unwrap();
    input.flush().unwrap();
}

/// What a terminal answers to the queries in `chunk` (just parsed into `screen`): the cursor position (`ESC [ 6 n`)
/// and primary device attributes (`ESC [ c`). crossterm sends both at startup and waits for the answers.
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

/// The text of every user message in a request body (plain string or text blocks).
fn user_texts(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        })
        .collect()
}

/// The mock's requests once there are `count` of them; panics after [`WAIT`].
fn wait_for_requests(mock: &MockAnthropic, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + WAIT;
    loop {
        let requests = mock.requests();
        if requests.len() >= count {
            return requests;
        }
        assert!(
            Instant::now() < deadline,
            "{count} requests not made; {} made",
            requests.len()
        );
        thread::sleep(POLL);
    }
}

/// A reply that does not finish within a test: 4-character deltas, 50 ms apart, for minutes.
fn endless_reply() -> Reply {
    Reply::Slow {
        text: "alpha bravo charlie delta echo foxtrot golf hotel. ".repeat(2000),
        chunk_delay: Duration::from_millis(50),
    }
}

#[test]
fn start_draws_the_editor_and_the_footer() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn();
    // Footer: the model. Editor: its rules, and it takes typed text (echoed between the rules).
    term.wait_for(MODEL);
    term.wait_for("────");
    term.send(b"draft");
    term.wait_for("draft");
    term.assert_alive("at startup");
}

#[test]
fn a_prompt_round_trip_shows_the_answer_and_the_app_stays_responsive() {
    let h = Harness::new(vec![Reply::Text("The mock answers this prompt.".into())]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("hello from the test");
    term.wait_for("The mock answers this prompt.");
    let requests = wait_for_requests(&h.mock, 1);
    assert!(
        user_texts(&requests[0])
            .iter()
            .any(|t| t.contains("hello from the test"))
    );
    assert_eq!(h.mock.exhausted(), 0);
    // Still responsive: the editor takes typed text after the answer.
    term.send(b"probe");
    term.wait_for("probe");
    term.assert_alive("after the round trip");
}

#[test]
fn esc_during_a_stream_aborts_it_and_the_app_takes_another_prompt() {
    let h = Harness::new(vec![
        endless_reply(),
        Reply::Text("Second answer after the abort.".into()),
    ]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    // Esc at the prompt only shows the stop hint; the second one aborts the run (Ctrl+C does not, it only asks for a
    // second press to quit).
    term.send(ESC);
    term.wait_for("esc again to stop the run");
    term.send(ESC);
    term.assert_alive("after Esc");
    // The reply stops: the screen does not grow any more once it has settled.
    term.wait_settled(Duration::from_millis(500));
    let before = term.screen();
    thread::sleep(Duration::from_millis(800));
    assert_eq!(term.screen(), before, "the reply kept streaming after Esc");
    term.send(CTRL_C);
    term.wait_for(QUIT_HINT);
    term.assert_alive("after Ctrl+C");
    // A new prompt runs as a new request.
    term.type_line("again");
    term.wait_for("Second answer after the abort.");
    let requests = wait_for_requests(&h.mock, 2);
    assert!(user_texts(&requests[1]).iter().any(|t| t.contains("again")));
    term.assert_alive("after the second prompt");
}

#[test]
fn ctrl_d_on_an_empty_editor_quits_with_status_zero() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.send(CTRL_D);
    let status = term.wait_exit(Duration::from_secs(10));
    assert!(status.success(), "exit status {status:?}");
}

#[test]
fn a_resize_keeps_the_app_alive_and_redraws_it() {
    let h = Harness::new(vec![Reply::Text("Still answering after the resize.".into())]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    for (cols, rows) in [(60, 20), (200, 50), (COLS, ROWS)] {
        term.resize(cols, rows);
        thread::sleep(Duration::from_millis(200));
        term.assert_alive(&format!("after a resize to {cols}x{rows}"));
        term.wait_for(MODEL);
    }
    term.type_line("after resizing");
    term.wait_for("Still answering after the resize.");
    term.assert_alive("after the prompt");
}
