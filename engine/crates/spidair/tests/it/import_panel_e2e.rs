//! `/import-providers` end to end in the pty, through the real `spidair` binary: a Pi `auth.json` and an `OpenCode`
//! `auth.json` under a temp HOME hold fake keys; the panel imports from Pi, then from `OpenCode`. The keys must land in
//! spidair's `auth.json`, and must appear nowhere else: not in any frame the terminal showed (the raw output of the
//! whole run, and the screen after every chunk of it), not in `spidair.log`, not in the session files, not in any
//! other file under the temp root (the two source files and spidair's `auth.json` excepted).
//!
//! Unix only (pseudo-terminals). The child is killed and reaped by its guard, also on a panic; every wait has a
//! deadline.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::interactive_pty::emulate;
use crate::support::IsolateState;
use std::fs;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};

const COLS: u16 = 120;
const ROWS: u16 = 36;
const WAIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);
const PI_KEY: &str = "FAKE-KEY-PANEL-0001";
const OPENCODE_KEY: &str = "FAKE-KEY-PANEL-0002";
const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const DOWN: &[u8] = b"\x1b[B";
const CTRL_C: &[u8] = b"\x03";

/// What the terminal showed: every byte it received, and the screen after each chunk.
#[derive(Default)]
struct Record {
    raw: Vec<u8>,
    frames: Vec<String>,
}

struct Term {
    child: Box<dyn Child + Send + Sync>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    _master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    record: Arc<Mutex<Record>>,
}

impl Term {
    fn screen(&self) -> String {
        self.screen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .contents()
    }

    fn send(&self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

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

    /// Waits for the child to exit after Ctrl+C twice; kills it after the deadline.
    fn quit(&mut self) {
        self.send(CTRL_C);
        thread::sleep(Duration::from_millis(100));
        self.send(CTRL_C);
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if self.child.try_wait().unwrap().is_some() {
                return;
            }
            thread::sleep(POLL);
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pump(
    mut output: Box<dyn Read + Send>,
    screen: &Mutex<vt100::Parser>,
    input: &Mutex<Box<dyn Write + Send>>,
    record: &Mutex<Record>,
) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = output.read(&mut buf) {
        if n == 0 {
            break;
        }
        let reply = emulate(|| {
            let mut parser = screen.lock().unwrap_or_else(PoisonError::into_inner);
            parser.process(&buf[..n]);
            let mut rec = record.lock().unwrap_or_else(PoisonError::into_inner);
            rec.raw.extend_from_slice(&buf[..n]);
            rec.frames.push(parser.screen().contents());
            terminal_answers(&buf[..n], parser.screen())
        });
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

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string(value).unwrap()).unwrap();
}

/// Every file under `dir`, recursively.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Starts `spidair` in a pty with the temp HOME, an empty PATH and the temp agent dir.
fn spawn(home: &Path, bin: &Path, agent: &Path, cwd: &Path) -> Term {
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
    cmd.cwd(cwd);
    cmd.env("HOME", home);
    cmd.isolate_state(home);
    cmd.env("PATH", bin);
    cmd.env("SPIDAIR_AGENT_DIR", agent);
    cmd.env("TERM", "xterm-256color");
    cmd.env("SPIDAIR_BOOT", "0");
    // A start needs one model with credentials; this one is not a secret and nothing calls the API here.
    cmd.env("ANTHROPIC_API_KEY", "not-a-secret-start-key");
    for var in [
        "ANTHROPIC_OAUTH_TOKEN",
        "ANTHROPIC_ADMIN_KEY",
        "OPENCODE_API_KEY",
        "SPIDAIR_CONFIG",
        "SPIDAIR_SUBAGENT_DEPTH",
        "PI_CODING_AGENT_DIR",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "USERPROFILE",
        "CLOUDSDK_CONFIG",
        "GEMINI_DIRECT_DIR",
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
    let record = Arc::new(Mutex::new(Record::default()));
    let input = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
    let output = pair.master.try_clone_reader().unwrap();
    let (s, i, r) = (Arc::clone(&screen), Arc::clone(&input), Arc::clone(&record));
    thread::spawn(move || pump(crate::interactive_pty::whole_frames(output), &s, &i, &r));
    Term {
        child,
        input,
        _master: pair.master,
        screen,
        record,
    }
}

#[test]
fn importing_from_pi_and_opencode_copies_the_keys_and_shows_none() {
    let root = tempfile::Builder::new().prefix("import-panel-e2e").tempdir().unwrap();
    let home = root.path().join("home");
    let agent = root.path().join("agent");
    let cwd = root.path().join("cwd");
    let bin = root.path().join("bin"); // an empty PATH: no claude, opencode, gcloud or agy of this machine
    for dir in [&agent, &cwd, &bin] {
        fs::create_dir_all(dir).unwrap();
    }
    let pi_auth = home.join(".pi/agent/auth.json");
    let opencode_auth = home.join(".local/share/opencode/auth.json");
    write_json(&pi_auth, &json!({"mistral": {"type": "api_key", "key": PI_KEY}}));
    write_json(&opencode_auth, &json!({"groq": {"type": "api", "key": OPENCODE_KEY}}));

    let mut term = spawn(&home, &bin, &agent, &cwd);

    term.wait_for("────");
    for c in "/import-providers".chars() {
        term.send(c.to_string().as_bytes());
    }
    term.send(ENTER);
    term.wait_for("Import providers");
    term.wait_for("1 key");
    // Pi: the cursor starts on the first installed harness. One row, then "Import selected".
    term.send(ENTER);
    term.wait_for("[x] mistral");
    term.send(DOWN);
    term.wait_for("› Import selected (1)");
    term.send(ENTER);
    term.wait_for("mistral  added");
    // Back to the list (Esc), then OpenCode: Pi, then Down to OpenCode (Claude Code is not installed).
    term.send(ESC);
    term.wait_for("OpenCode");
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("[x] groq");
    term.send(DOWN);
    term.wait_for("› Import selected (1)");
    term.send(ENTER);
    term.wait_for("groq  added");
    // Esc back to the list, Esc closes the panel; then the app quits.
    term.send(ESC);
    term.wait_for("OpenCode");
    term.send(ESC);
    thread::sleep(Duration::from_millis(300));
    term.quit();

    // The keys were copied into spidair's auth.json.
    let auth: Value = serde_json::from_str(&fs::read_to_string(agent.join("auth.json")).unwrap()).unwrap();
    assert_eq!(auth["mistral"], json!({"type": "api_key", "key": PI_KEY}));
    assert_eq!(auth["groq"], json!({"type": "api_key", "key": OPENCODE_KEY}));

    assert_no_leak(&term, root.path(), &agent, &[&pi_auth, &opencode_auth]);
}

/// The keys are in no frame, no log, no session file and no file but the sources' and spidair's `auth.json`.
fn assert_no_leak(term: &Term, root: &Path, agent: &Path, sources: &[&PathBuf]) {
    let rec = term.record.lock().unwrap_or_else(PoisonError::into_inner);
    let raw = String::from_utf8_lossy(&rec.raw);
    assert!(
        rec.frames.iter().any(|f| f.contains("Import providers")),
        "frames were recorded"
    );
    for key in [PI_KEY, OPENCODE_KEY] {
        assert!(!raw.contains(key), "{key} in the terminal output");
        assert!(rec.frames.iter().all(|f| !f.contains(key)), "{key} in a frame");
        let stem = &key[..key.len() - 4];
        assert!(!raw.contains(stem), "the start of {key} in the terminal output");
    }

    // Not in the log, the session files or anywhere else under the root, but the three files that hold a key.
    let log = agent.join("spidair.log");
    if let Ok(text) = fs::read_to_string(&log) {
        assert!(!text.contains("FAKE-KEY-PANEL"), "a key in spidair.log");
    }
    let own_auth = agent.join("auth.json");
    let mut allowed: Vec<&PathBuf> = sources.to_vec();
    allowed.push(&own_auth);
    let mut all = Vec::new();
    files(root, &mut all);
    for file in all.iter().filter(|f| !allowed.contains(f)) {
        let bytes = fs::read(file).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("FAKE-KEY-PANEL"), "a key in {}", file.display());
    }
}
