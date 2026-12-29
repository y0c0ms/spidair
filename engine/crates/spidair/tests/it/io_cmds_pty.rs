//! The I/O commands and the interactive startup, end to end: the `spidair` binary in a pseudo-terminal, against the
//! Anthropic mock. `/export` writes what the session says, `/settings` changes `settings.json` on disk, `/copy`
//! reports an empty reply, and the subagent problems of an interactive start stay off stderr (they go to the log and
//! to a notice on the screen).
//!
//! Unix only (pseudo-terminals). Each test has its own temp dirs; the child's environment has no credentials.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

const COLS: u16 = 120;
const ROWS: u16 = 36;
const WAIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);
/// The built-in model the footer shows: the marker that the startup screen is up.
const READY: &str = "claude-sonnet-4-5";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const CTRL_C: &[u8] = b"\x03";
const LEFT: &[u8] = b"\x1b[D";

/// A temp home, agent dir and working dir, and the mock with its script.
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
        let root = tempfile::Builder::new().prefix("io-cmds-pty").tempdir().unwrap();
        let (home, agent, cwd) = (
            root.path().join("home"),
            root.path().join("agent"),
            root.path().join("cwd"),
        );
        for dir in [&home, &agent, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let cwd = cwd.canonicalize().unwrap();
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": "claude-sonnet-4-5"});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self {
            root,
            cwd,
            agent,
            mock,
            _runtime: runtime,
        }
    }

    /// Starts `spidair` with `args` and the extra environment `env`, in the working dir.
    fn spawn(&self, args: &[&str], env: &[(&str, &str)]) -> Term {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        cmd.args(args);
        cmd.cwd(&self.cwd);
        cmd.env("HOME", self.root.path().join("home"));
        cmd.isolate_state(&self.root.path().join("home"));
        cmd.env("SPIDAIR_AGENT_DIR", &self.agent);
        cmd.env("TERM", "xterm-256color");
        for var in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_OAUTH_TOKEN",
            "SPIDAIR_CONFIG",
            "SPIDAIR_SUBAGENT_DEPTH",
            "SPIDAIR_BOOT",
            "SPIDAIR_CODING_AGENT_SESSION_DIR",
            "TERM_PROGRAM",
            "HERDR_ENV",
        ] {
            cmd.env_remove(var);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            NonZeroU16::new(ROWS).unwrap(),
            NonZeroU16::new(COLS).unwrap(),
            0,
        )));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let input = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
        let output = pair.master.try_clone_reader().unwrap();
        let (pump_screen, pump_raw, pump_input) = (Arc::clone(&screen), Arc::clone(&raw), Arc::clone(&input));
        thread::spawn(move || {
            pump(
                crate::interactive_pty::whole_frames(output),
                &pump_screen,
                &pump_raw,
                &pump_input,
            );
        });
        Term {
            child,
            input,
            _master: pair.master,
            screen,
            raw,
        }
    }
}

/// A running `spidair` in a pty: its input, its screen as the terminal parser sees it, and every byte it wrote.
struct Term {
    child: Box<dyn Child + Send + Sync>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Kept open: dropping the master ends the pty.
    _master: Box<dyn MasterPty + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
}

impl Term {
    fn screen(&self) -> String {
        self.screen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .screen()
            .contents()
    }

    /// Whether any cell on the screen now has the text colour `colour`.
    fn draws_in(&self, colour: vt100::Color) -> bool {
        let parser = self.screen.lock().unwrap_or_else(PoisonError::into_inner);
        (0..ROWS).any(|row| {
            (0..COLS).any(|col| {
                parser
                    .screen()
                    .cell(row, col)
                    .is_some_and(|cell| cell.fgcolor() == colour)
            })
        })
    }

    fn raw(&self) -> Vec<u8> {
        self.raw.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn send(&mut self, bytes: &[u8]) {
        write_input(&self.input, bytes);
    }

    /// Types `text` and presses Enter.
    fn type_line(&mut self, text: &str) {
        self.send(text.as_bytes());
        thread::sleep(POLL);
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

    /// Waits until the screen no longer shows `text`.
    fn wait_gone(&self, text: &str) {
        let deadline = Instant::now() + WAIT;
        while self.screen().contains(text) {
            assert!(
                Instant::now() < deadline,
                "{text:?} still on the screen:\n{}",
                self.screen()
            );
            thread::sleep(POLL);
        }
    }

    /// Ctrl+C twice on an idle app: it exits with status 0.
    fn quit(&mut self) {
        self.send(CTRL_C);
        self.wait_for("ctrl+c again to quit");
        self.send(CTRL_C);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "exit status {status:?}");
                return;
            }
            assert!(Instant::now() < deadline, "still running:\n{}", self.screen());
            thread::sleep(POLL);
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        // After a clean exit this fails harmlessly; after a failed test it stops the child.
        let _ = self.child.kill();
    }
}

/// Reads the pty's output until it ends: into the screen and the raw bytes, and the terminal's answers to the queries
/// in it into `input`.
/// Presses Esc and lets the terminal read it alone: two Escs in one write read as Alt+Esc.
fn esc(term: &mut Term) {
    term.send(ESC);
    thread::sleep(Duration::from_millis(150));
}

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

/// The answers crossterm waits for at startup: the cursor position (`ESC [ 6 n`) and primary device attributes.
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

/// The first `.jsonl` under `dir` (the session file), searched recursively.
fn find_session_file(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_session_file(&path) {
                return Some(found);
            }
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            return Some(path);
        }
    }
    None
}

/// Waits until `path` exists.
fn wait_file(path: &Path) {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        assert!(Instant::now() < deadline, "{} was not written", path.display());
        thread::sleep(POLL);
    }
}

/// Waits until a session file with a message in it exists, and returns it.
fn wait_for_session(agent: &Path) -> PathBuf {
    let deadline = Instant::now() + WAIT;
    loop {
        let found = find_session_file(agent);
        if let Some(file) = found.filter(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("\"message\""))) {
            return file;
        }
        assert!(Instant::now() < deadline, "no session file with a message");
        thread::sleep(POLL);
    }
}

#[test]
fn an_unported_agent_tool_goes_to_the_log_and_not_to_the_screen() {
    let h = Harness::new(vec![]);
    let agents = h.agent.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    // `teleport` is not an engine tool: the definition loads, the tool name is dropped with a problem line.
    std::fs::write(
        agents.join("spidair-lead.md"),
        "---\nname: lead\ndescription: test\ntools: read, teleport\n---\nYou lead.\n",
    )
    .unwrap();
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    thread::sleep(Duration::from_millis(500));
    term.quit();
    let raw = String::from_utf8_lossy(&term.raw()).into_owned();
    assert!(
        !raw.contains("not in the Rust engine"),
        "a known unported tool is not shown at every start:\n{raw}"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap();
    assert!(
        log.contains("spidair: agent tools: lead: tool teleport is not in the Rust engine; dropped"),
        "{log}"
    );
}

#[test]
fn export_writes_the_html_page_and_the_session_copy() {
    let h = Harness::new(vec![Reply::Text("Answer one & two".into())]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("hello <there>");
    term.wait_for("Answer one & two");
    let session = wait_for_session(&h.agent);

    term.type_line("/export report.html");
    wait_file(&h.cwd.join("report.html"));
    let html = std::fs::read_to_string(h.cwd.join("report.html")).unwrap();
    assert!(html.contains("hello &lt;there&gt;"), "the user message is in the page");
    assert!(
        html.contains("Answer one &amp; two"),
        "the reply is in the page, escaped"
    );
    assert!(html.starts_with("<!DOCTYPE html>"));

    term.type_line("/export copy.jsonl");
    wait_file(&h.cwd.join("copy.jsonl"));
    assert_eq!(
        std::fs::read(h.cwd.join("copy.jsonl")).unwrap(),
        std::fs::read(&session).unwrap(),
        "the JSONL export is the session file"
    );
    term.quit();
}

/// Down: the cursor moves to the next row of the Settings tab.

#[test]
fn settings_change_the_boot_animation_on_disk_and_the_env_shows_through() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("/settings");
    term.wait_for("Harness · every session");
    // `/settings` gives the tab the keys. `/` opens the filter; "boot" leaves the boot animation row, Enter ends the
    // filter and keeps it, and the next Enter flips the row. The notice says when it takes effect.
    term.send(b"/");
    term.send(b"boot");
    term.send(ENTER);
    term.wait_for("Boot animation");
    term.send(ENTER);
    term.wait_for("Saved tui.bootAnimation: false. Takes effect at the next start.");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(h.agent.join("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["tui"]["bootAnimation"], json!(false));
    assert_eq!(saved["defaultProvider"], json!("anthropic"), "other keys are kept");
    // The tab stays open after a change. The first Esc clears the kept filter, the second gives the keys back to the
    // prompt (the frame stops saying `esc to prompt`), and the saved notice fades before the quit hint, a notice too.
    esc(&mut term);
    esc(&mut term);
    term.wait_gone("esc to prompt");
    term.wait_gone("Saved tui.bootAnimation");
    term.quit();

    // A new start reads the file back, and the tab says SPIDAIR_BOOT overrides the setting (its help line, on the row).
    let mut term = h.spawn(&[], &[("SPIDAIR_BOOT", "1")]);
    term.wait_for(READY);
    term.type_line("/settings");
    term.wait_for("Harness · every session");
    term.send(b"/");
    term.send(b"boot");
    term.send(ENTER);
    // The help wraps in the panel: it names the variable whole.
    term.wait_for("The start-up animation.");
    term.wait_for("SPIDAIR_BOOT");
    let screen = term.screen();
    let value = screen
        .lines()
        .find_map(|line| line.split_once("Boot animation").map(|(_, rest)| rest.trim()))
        .expect("the Boot animation row");
    assert!(
        value.split_whitespace().any(|word| word == "off"),
        "the row shows the saved value:\n{screen}"
    );
    esc(&mut term);
    esc(&mut term);
    term.wait_gone("esc to prompt");
    term.quit();
}

#[test]
fn alt_zero_shows_the_settings_tab_from_the_chat_and_its_keys_go_back() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    // The tab's key is alt+0 (ESC then 0), whatever tabs come before it: the column opens on the Settings tab.
    term.send(b"\x1b0");
    term.wait_for("Session · this session only");
    term.wait_for("Harness · every session");
    term.send(ESC);
    term.wait_gone("esc to prompt");
    term.quit();
}

#[test]
fn a_theme_moves_the_whole_screen_as_the_cursor_moves_and_esc_restores_the_saved_one() {
    // The accent of the user theme below: no colour of the built-in themes is this one.
    const ACCENT: &str = "38;2;18;52;86";
    let h = Harness::new(vec![]);
    // The built-in dark theme with its accent changed: `themes/loud.json` is listed after the built-in choices.
    let dark = spidair_tui::theme::BUILTIN[0].1;
    let loud = dark
        .replace("\"name\": \"spidair-minimal\"", "\"name\": \"loud\"")
        .replace("\"accent\": 12,", "\"accent\": \"#123456\",");
    assert!(
        loud.contains("#123456") && loud.contains("\"loud\""),
        "the test theme is edited"
    );
    std::fs::create_dir_all(h.agent.join("themes")).unwrap();
    std::fs::write(h.agent.join("themes").join("loud.json"), loud).unwrap();
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("/settings");
    term.wait_for("Harness · every session");
    assert!(
        !String::from_utf8_lossy(&term.raw()).contains(ACCENT),
        "no loud accent before the change"
    );
    // `/` then "theme" leaves the Theme row, and Enter ends the filter. Left from the saved dark theme wraps to loud.
    term.send(b"/");
    term.send(b"theme");
    term.send(ENTER);
    term.wait_for("Theme");
    term.send(LEFT);
    term.wait_for("‹ loud ›");
    let drawn = |term: &Term| String::from_utf8_lossy(&term.raw()).contains(ACCENT);
    assert!(
        drawn(&term),
        "the screen is drawn in the loud accent as the cursor moves"
    );
    let accent = vt100::Color::Rgb(18, 52, 86);
    assert!(term.draws_in(accent), "the accent is on the screen:\n{}", term.screen());
    // Esc restores the saved theme (dark) at once; the next Esc clears the kept filter and the one after gives the keys
    // back to the prompt.
    term.send(ESC);
    term.wait_for("‹ dark ›");
    let deadline = Instant::now() + WAIT;
    while term.draws_in(accent) {
        assert!(
            Instant::now() < deadline,
            "the loud accent is still on the screen after Esc:\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
    esc(&mut term);
    esc(&mut term);
    term.wait_gone("esc to prompt");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(h.agent.join("settings.json")).unwrap()).unwrap();
    assert!(
        saved.get("theme").is_none_or(|t| t != &json!("loud")),
        "nothing was saved: {saved}"
    );
    term.quit();
}

#[test]
fn settings_opens_its_tab_in_the_column_with_both_sections() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    // A notice in the chat, so the column is drawn beside text the operator can see.
    term.type_line("/copy");
    term.wait_for("No agent messages to copy yet.");
    term.type_line("/settings");
    term.wait_for("Session · this session only");
    term.wait_for("Harness · every session");
    // The column is narrow at this width: the label is cut after its first words.
    term.wait_for("Thinking level (th");
    let screen = term.screen();
    let session = screen.find("Session · this session only").expect("the Session heading");
    let harness = screen.find("Harness · every session").expect("the Harness heading");
    assert!(session < harness, "Session comes first:\n{screen}");
    assert!(
        !screen.contains("saved to settings.json"),
        "no overlay footer:\n{screen}"
    );
    // Esc gives the keys back (the frame stops saying `esc to prompt`); the tab stays in the column.
    term.send(ESC);
    term.wait_gone("esc to prompt");
    // The saved notice is shown until it fades; the quit hint is a notice too, shown after it.
    term.wait_gone("Saved tui.bootAnimation");
    term.quit();
}

#[test]
fn copy_before_any_reply_says_there_is_nothing_to_copy() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("/copy");
    term.wait_for("No agent messages to copy yet.");
    term.quit();
}

#[test]
fn trust_saves_the_decision_to_the_trust_store_and_shows_it_next_time() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("/trust");
    term.wait_for("Project trust · saved decision: none");
    // Typing filters the choices: "Do not trust" is the only one with "do not" in it.
    term.type_line("do not");
    term.wait_for("Saved. It decides about project agents, at the next start.");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(h.agent.join("trust.json")).unwrap()).unwrap();
    assert_eq!(
        saved[h.cwd.to_str().unwrap()],
        json!(false),
        "keyed by the folder, as Pi's store"
    );
    // The next /trust starts from the saved decision.
    term.type_line("/trust");
    term.wait_for(&format!("untrusted ({})", h.cwd.display()));
    term.send(ESC);
    term.wait_gone("Project trust");
    term.quit();
}

#[test]
fn changelog_lists_the_entries_of_the_named_file_and_esc_closes_it() {
    let h = Harness::new(vec![]);
    let file = h.root.path().join("CHANGELOG.md");
    std::fs::write(
        &file,
        "# Changelog\n\n## [1.2.0] - 2026-01-02\n\n- shipped the widget\n\n## [1.1.0] - 2026-01-01\n\n- first release\n",
    )
    .unwrap();
    let mut term = h.spawn(&[], &[("SPIDAIR_CHANGELOG", file.to_str().unwrap())]);
    term.wait_for(READY);
    term.type_line("/changelog");
    term.wait_for("What's New (esc to close)");
    term.wait_for("shipped the widget");
    term.wait_for("## [1.1.0] - 2026-01-01");
    term.send(ESC);
    term.wait_gone("What's New");
    term.quit();
}

/// A changelog longer than the dialog is read to its end: Page Down is the report's, not the transcript's.
#[test]
fn a_long_changelog_pages_down_to_its_last_entry() {
    let h = Harness::new(vec![]);
    let file = h.root.path().join("CHANGELOG.md");
    let lines: Vec<String> = (1..=25).map(|i| format!("- change number {i:02}")).collect();
    std::fs::write(&file, format!("## 2026-01-02\n\n{}\n", lines.join("\n"))).unwrap();
    let mut term = h.spawn(&[], &[("SPIDAIR_CHANGELOG", file.to_str().unwrap())]);
    term.wait_for(READY);
    term.type_line("/changelog");
    term.wait_for("change number 01");
    term.wait_for("pgup/pgdn");
    for _ in 0..3 {
        term.send(b"\x1b[6~");
    }
    term.wait_for("change number 25");
    term.send(ESC);
    term.wait_gone("What's New");
    term.quit();
}

#[test]
fn the_saved_model_list_starts_the_session_and_ctrl_p_opens_the_files_search() {
    // `enabledModels` is what the `/model` panel's favourites save. A start reads it: the session starts on the first
    // listed model (the saved default is not in the list). Ctrl+P is the Files search from anywhere (2026-12-19), so it
    // opens the search field rather than walking the list; models change on `/model` and Ctrl+L.
    let h = Harness::new(vec![]);
    let file = h.agent.join("settings.json");
    let mut settings: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    settings["enabledModels"] = json!(["anthropic/claude-opus-4-6", "anthropic/claude-sonnet-4-6"]);
    std::fs::write(&file, settings.to_string()).unwrap();
    let mut term = h.spawn(&[], &[]);
    term.wait_for("claude-opus-4-6");
    term.send(b"\x10");
    term.wait_for("Files · search");
    term.quit();
}

#[test]
fn bug_offline_upload_says_to_export_instead() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[], &[("PI_OFFLINE", "1")]);
    term.wait_for(READY);
    term.type_line("/bug it broke");
    term.wait_for("Include the session transcript?");
    term.send(ENTER);
    term.wait_for("Upload to Pi's makers");
    term.send(b"\x1b[B");
    term.send(ENTER);
    term.wait_for("Uploading bug reports requires online mode. Use Export as Zip instead.");
    let zips = std::fs::read_dir(&h.cwd).unwrap().flatten().count();
    assert_eq!(zips, 0, "an offline upload writes nothing into the working dir");
    term.quit();
}

/// The unpacked bytes of the deflated entry `name` of the zip archive `zip`, read at its local file header.
fn zip_entry(zip: &[u8], name: &str) -> Vec<u8> {
    let number = |at: usize, len: usize| {
        zip[at..at + len]
            .iter()
            .rev()
            .fold(0_usize, |n, &byte| (n << 8) | usize::from(byte))
    };
    let header = (0..zip.len().saturating_sub(30))
        .find(|&at| {
            zip[at..].starts_with(b"PK\x03\x04")
                && number(at + 26, 2) == name.len()
                && zip[at + 30..].starts_with(name.as_bytes())
        })
        .unwrap_or_else(|| panic!("no {name} entry in the archive"));
    let start = header + 30 + name.len() + number(header + 28, 2);
    let packed = &zip[start..start + number(header + 18, 4)];
    let mut data = Vec::new();
    flate2::read::DeflateDecoder::new(packed)
        .read_to_end(&mut data)
        .unwrap();
    data
}

#[test]
fn bug_export_zips_the_session_transcript_into_the_working_dir() {
    let h = Harness::new(vec![Reply::Text("Answer for the report".into())]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("hello");
    term.wait_for("Answer for the report");
    wait_for_session(&h.agent);

    term.type_line("/bug it broke");
    term.wait_for("Include the session transcript?");
    term.send(ENTER);
    term.wait_for("Export as Zip");
    term.send(ENTER);
    term.wait_for("Bug report exported to:");
    let zip = std::fs::read_dir(&h.cwd)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("pi-bug-report-"))
        })
        .expect("the archive is in the working dir");
    let bytes = std::fs::read(&zip).unwrap();
    for name in ["report.json", "diagnostics.json"] {
        assert!(
            bytes.windows(name.len()).any(|w| w == name.as_bytes()),
            "{name} is in the archive"
        );
    }
    let session = find_session_file(&h.agent).expect("the session file");
    assert_eq!(
        String::from_utf8_lossy(&zip_entry(&bytes, "session.jsonl")),
        String::from_utf8_lossy(&std::fs::read(&session).unwrap()),
        "the archive holds the session file"
    );
    term.quit();
}

/// `/loop 2` on the real binary: the first round starts at once with the loop prompt, the second follows the first's
/// end with nothing typed, and the count ends it with the notice; the model sees exactly two requests. The footer's
/// loop segment shows while it runs and is gone after.
#[test]
fn loop_runs_its_rounds_and_stops_at_the_count() {
    let h = Harness::new(vec![
        // Slow, so the loop is still in its first round while the footer is read.
        Reply::Slow {
            text: "Round one done".into(),
            chunk_delay: Duration::from_millis(500),
        },
        Reply::Text("Round two done".into()),
        Reply::Text("A third round must not run".into()),
    ]);
    let mut term = h.spawn(&[], &[]);
    term.wait_for(READY);
    term.type_line("/loop 2 count the rounds");
    term.wait_for("Loop mode enabled");
    term.wait_for("\u{21bb} loop 1/2");
    term.wait_for("Round one done");
    term.wait_for("Round two done");
    term.wait_for("Loop limit reached. Loop mode disabled.");
    // Give a wrongly scheduled third round the time to show up before counting.
    thread::sleep(Duration::from_millis(600));
    let screen = term.screen();
    assert!(!screen.contains("A third round must not run"), "{screen}");
    assert!(
        !screen.contains("\u{21bb} loop"),
        "the footer segment is gone after the stop:\n{screen}"
    );
    term.quit();
    let requests = h.mock.requests();
    assert_eq!(requests.len(), 2, "two rounds, two model requests");
    let first = requests[0].to_string();
    assert!(
        first.contains("count the rounds"),
        "the loop prompt carries the operator's text: {first}"
    );
}

/// `/share` on the real binary with a stand-in for `gh`: what goes out is on the screen first, Enter at the question uploads
/// nothing, and a yes uploads the conversation on screen without the prompt that was taken back.
#[test]
fn share_shows_what_goes_out_and_uploads_it_only_on_a_yes() {
    use std::os::unix::fs::PermissionsExt as _;
    /// Keys typed within a second of the last ones go to the prompt, not to a question that just opened.
    const HOLD: Duration = Duration::from_millis(1300);
    let h = Harness::new(vec![
        Reply::Text("First answer".into()),
        Reply::Text("Second answer".into()),
    ]);
    let bin = h.root.path().join("bin");
    let uploaded = h.root.path().join("uploaded.html");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = auth ] && exit 0\ncp \"$4\" {}\necho https://gist.example/abc\n",
        uploaded.display()
    );
    std::fs::write(bin.join("gh"), script).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let mut term = h.spawn(&[], &[("PATH", &path)]);
    term.wait_for(READY);
    term.type_line("taken-back-words");
    term.wait_for("First answer");
    term.type_line("/revert");
    term.wait_for("Reverted to before your last prompt");
    // The text is back in the editor: ctrl+u empties it.
    term.send(b"\x15");
    h.mock.expect_bust("the first prompt was taken back");
    term.type_line("what stays");
    term.wait_for("Second answer");

    term.type_line("/share");
    term.wait_for("What /share uploads");
    let shown = term.screen();
    assert!(shown.contains("You") && shown.contains("Second answer"), "{shown}");
    assert!(!shown.contains("taken-back-words"), "{shown}");
    thread::sleep(HOLD);
    term.send(ESC);
    term.wait_for("Upload this conversation?");
    assert!(!uploaded.exists(), "nothing goes out before the answer");
    thread::sleep(HOLD);
    term.send(ENTER);
    term.wait_for("nothing was uploaded");
    assert!(!uploaded.exists());

    term.type_line("/share");
    term.wait_for("What /share uploads");
    thread::sleep(HOLD);
    term.send(ESC);
    term.wait_for("Upload this conversation?");
    thread::sleep(HOLD);
    term.send(b"y");
    term.wait_for("https://gist.example/abc");
    let page = std::fs::read_to_string(&uploaded).unwrap();
    assert!(page.contains("what stays") && page.contains("Second answer"), "{page}");
    assert!(
        !page.contains("taken-back-words") && !page.contains("First answer"),
        "{page}"
    );
    assert!(
        !page.contains("&lt;workspace&gt;"),
        "the brief the engine added is not the user's text: {page}"
    );
    term.quit();
}
