//! `/usage` in the `spidair` binary in a pseudo-terminal, end to end. No provider is connected (no credentials, no
//! `auth.json`), so the report is the no-provider notice and nothing is fetched. The models.json declares one custom
//! provider with a dummy key at `http://127.0.0.1:9` (nothing listens there; no prompt is sent) so that spidair starts
//! without refusing for missing credentials. The screen is read through `vt100`, as a user sees it.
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
use serde_json::json;

const COLS: u16 = 120;
const ROWS: u16 = 36;
/// How long any single wait may take before the test fails.
const WAIT: Duration = Duration::from_secs(15);
/// How often the screen is read while waiting.
const POLL: Duration = Duration::from_millis(20);
/// The no-provider notice of `cmd_usage.rs` (`format_report` of no results, one line).
const NO_PROVIDER: &str = "Usage: no connected providers found";

/// The dummy key of the custom provider in models.json: never sent anywhere (no prompt is sent).
const DUMMY_KEY: &str = "mock-key-not-a-secret";

/// A temp root with a home, an agent dir (no `auth.json`) and a working dir.
struct Harness {
    root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("usage-pty").tempdir().unwrap();
        let (agent, cwd) = (root.path().join("agent"), root.path().join("cwd"));
        for dir in [root.path().join("home"), agent.clone(), cwd.clone()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let models = json!({"providers": {"local": {"baseUrl": "http://127.0.0.1:9", "api": "openai-completions",
            "apiKey": DUMMY_KEY, "models": [{"id": "m", "name": "Local"}]}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "local", "defaultModel": "m"});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self { root, agent, cwd }
    }

    /// Starts `spidair --no-session` in the pty, in the working dir, with no provider credentials in its environment.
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

#[test]
fn usage_with_no_provider_shows_the_notice_and_the_app_stays_up() {
    let h = Harness::new();
    let mut term = h.spawn();
    // Editor: its rules are drawn once the app is up.
    term.wait_for("────");
    term.type_line("/usage");
    term.wait_for(NO_PROVIDER);
    term.assert_alive("after /usage");
    // The notice does not take the editor: typed text still shows.
    term.send(b"probe");
    term.wait_for("probe");
    term.assert_alive("after the notice");
}
