//! External providers in the `spidair` binary in a pseudo-terminal, end to end, with the fake provider program
//! (`tools/fake-external-provider.mjs`, run by `node`): the approval question at startup, `/login` (a select, then a
//! masked input) and `/model` (pick a model, send a prompt). The screen is read through `vt100`, as a user sees it.
//! Tests are skipped with a message when `node` is not installed.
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

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

use crate::support::external_provider::Provider;

const COLS: u16 = 120;
const ROWS: u16 = 36;
/// How long any single wait may take before the test fails.
const WAIT: Duration = Duration::from_secs(15);
/// How often the screen is read while waiting.
const POLL: Duration = Duration::from_millis(20);
/// The token typed into the masked input: it must never show on the screen.
const TOKEN: &str = "s3cr3t-t0ken-xyz";

/// Whether `node` runs; the tests skip themselves when it does not.
fn node_available() -> bool {
    !Provider::fake().command_missing()
}

/// A temp root with a home (holding `providers.d/fake.json`), an agent dir and a working dir.
struct Harness {
    root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("login-external-pty").tempdir().unwrap();
        let home = root.path().join("home");
        let (agent, cwd) = (home.join(".config/spidair/agent"), root.path().join("cwd"));
        let providers = home.join(".config/spidair/providers.d");
        for dir in [providers.clone(), agent.clone(), cwd.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        Provider::fake().declare(&providers, None);
        Self { root, agent, cwd }
    }

    /// The trust.json entry the approval stores: `external-provider:fake:["node","<program>"]`.
    fn trust_key() -> String {
        Provider::fake().trust_key(None)
    }

    /// Writes the approval of the fake provider, as the terminal question would.
    fn approve(&self) {
        Provider::fake().approve(&self.agent, None);
    }

    fn trust(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.agent.join("trust.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Starts `spidair --no-session` in the pty, in the working dir.
    fn spawn(&self) -> Term {
        self.spawn_with(&["--no-session"])
    }

    /// Starts spidair with `args` in the pty.
    fn spawn_with(&self, args: &[&str]) -> Term {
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
        cmd.args(args);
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
            "ANTHROPIC_ADMIN_KEY",
            "OPENCODE_API_KEY",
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
        thread::spawn(move || pump(crate::interactive_pty::whole_frames(output), &pump_screen, &pump_input));
        Term {
            child,
            input,
            _master: pair.master,
            screen,
        }
    }
}

/// A running `spidair` in a pty: its input and its screen as the terminal parser sees it.
struct Term {
    child: Box<dyn Child + Send + Sync>,
    /// Shared with the reader thread, which answers the terminal queries.
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Kept alive so the pty stays open while the child runs.
    _master: Box<dyn MasterPty + Send>,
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
        write_input(&self.input, text.as_bytes());
        write_input(&self.input, b"\r");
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

    /// Panics when the child has exited.
    fn assert_alive(&mut self, when: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("spidair exited {when}: {status:?}\n{}", self.screen());
        }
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

const ENTER: &[u8] = b"\r";

#[test]
fn the_first_start_asks_for_approval_and_the_second_does_not() {
    if !node_available() {
        return;
    }
    let h = Harness::new();
    {
        let mut term = h.spawn();
        term.wait_for("Allow it? [y/N]");
        term.wait_for("wants to run:");
        assert!(h.trust().is_none(), "nothing is stored before the answer");
        term.type_line("y");
        term.wait_for("────");
        term.assert_alive("after the approval");
    }
    let trust = h.trust().expect("trust.json is written");
    assert_eq!(trust.get(Harness::trust_key()), Some(&json!(true)), "{trust}");
    assert!(Harness::trust_key().starts_with("external-provider:fake:["));
    let term = h.spawn();
    term.wait_for("────");
    assert!(!term.screen().contains("Allow it?"), "{}", term.screen());
}

/// A session file of about `bytes` bytes: a header and custom entries chained by their parent (it loads, and shows the
/// loading frame from 1 MB up).
fn big_session(dir: &std::path::Path, bytes: usize) -> PathBuf {
    use std::fmt::Write as _;
    let path = dir.join("big-session.jsonl");
    let pad = "x".repeat(1000);
    let mut text = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"big\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":\"{}\"}}\n",
        dir.display()
    );
    let mut parent = String::new();
    let mut i = 0;
    while text.len() < bytes {
        let parent_field = if parent.is_empty() {
            String::new()
        } else {
            format!("\"parentId\":\"{parent}\",")
        };
        writeln!(
            text,
            "{{\"type\":\"custom\",\"id\":\"e{i}\",{parent_field}\"timestamp\":\"2026-01-01T00:00:00Z\",\"customType\":\"fixture\",\"data\":{{\"pad\":\"{pad}\"}}}}"
        )
        .unwrap();
        parent = format!("e{i}");
        i += 1;
    }
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn the_question_of_a_big_session_start_is_asked_on_the_normal_screen_not_over_the_loading_frame() {
    if !node_available() {
        return;
    }
    let h = Harness::new();
    let session = big_session(h.root.path(), (1 << 20) + 200_000);
    let mut term = h.spawn_with(&["--session", session.to_str().unwrap()]);
    term.wait_for("Allow it? [y/N]");
    let screen = term.screen();
    assert!(
        screen.contains("wants to run:") && !screen.contains("elapsed") && !screen.contains("Loading session"),
        "the question is not drawn over the loading frame:\n{screen}"
    );
    term.type_line("y");
    term.wait_for("────");
    term.assert_alive("after the approval");
}

#[test]
fn login_signs_in_through_a_select_and_a_masked_input() {
    if !node_available() {
        return;
    }
    let h = Harness::new();
    h.approve();
    let term = h.spawn();
    term.wait_for("────");
    term.type_line("/login");
    term.wait_for("◇ fake");
    term.send(b"fake");
    term.wait_for("Sign in (external provider)");
    // The first Enter moves from the group list to its row, the second chooses the row.
    term.send(ENTER);
    term.send(ENTER);
    term.wait_for("Pick an account");
    term.wait_for("work");
    term.type_line("");
    term.wait_for("Enter a token");
    term.send(TOKEN.as_bytes());
    thread::sleep(Duration::from_millis(300));
    assert!(
        !term.screen().contains(TOKEN),
        "the token is masked:\n{}",
        term.screen()
    );
    term.send(ENTER);
    term.wait_for("Logged in to fake: Signed in as work");
    assert!(!term.screen().contains(TOKEN), "{}", term.screen());
    let auth = std::fs::read_to_string(h.agent.join("auth.json")).unwrap_or_default();
    assert!(!auth.contains("fake") && !auth.contains(TOKEN), "auth.json: {auth}");
}

#[test]
fn model_lists_the_external_models_and_a_prompt_is_answered() {
    if !node_available() {
        return;
    }
    let h = Harness::new();
    h.approve();
    let mut term = h.spawn();
    term.wait_for("────");
    term.type_line("/model");
    term.wait_for("fake · external");
    term.wait_for("echo-vision");
    term.send(b"echo");
    term.wait_for("2 matches");
    // The first Enter moves from the group list to its row, the second chooses it.
    term.send(ENTER);
    term.send(ENTER);
    term.assert_alive("after choosing the model");
    term.type_line("hello");
    term.wait_for("echo: hello");
    term.assert_alive("after the answer");
}
