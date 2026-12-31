//! The engine on a Windows console, against the Anthropic mock. The test allocates a console and starts the engine on
//! it (its standard streams are that console's buffers, so the engine is a terminal), writes key records into the
//! console's input as a keyboard does, and reads the session file the engine saved. Windows only.
//!
//! The engine runs under its launcher, the same binary, which holds the console and starts the engine as its child (see
//! `spidair/src/launcher.rs`). `/restart` makes the engine exit, and the launcher starts the new build on the same console.
//! The old engine is gone before the new one starts, so only the new engine reads the keys: every key typed after the
//! hand-over is in the new engine's session, once. A pasted block with newlines is one prompt.

#![cfg(windows)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::console::{ConsoleInput, child_pids, ignore_ctrl_c};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use crate::support::IsolateState;
use crate::support::session::{holds_entry, session_files_text};

/// How long any single step may take on a loaded runner before the test fails.
const WAIT: Duration = Duration::from_secs(120);
/// How often the session file is read while waiting.
const POLL: Duration = Duration::from_millis(100);
/// The gap between two keys of a fast typist (the console gets one record pair per key).
const FAST_KEY_GAP: Duration = Duration::from_millis(5);
/// The reader's paste window (`PASTE_CONTINUES_FOR` in spidair-tui's inbox.rs, 100 ms on Windows): a read that starts within
/// it after a paste's read is the paste's continuation, so an Enter sent sooner is a newline of that paste. The margin covers
/// the reader's processing of the paste.
const PASTE_WINDOW: Duration = Duration::from_millis(150);
/// The pause between a restart's Enter and the keys typed after it: longer than a read's gap, so the keys are not read with
/// the Enter.
const RESTART_TYPE_DELAY: Duration = Duration::from_millis(50);
/// How long a shell answer may take once its job is interrupted: the job runs 30 s, so an answer after 20 s is no interrupt.
const LINE_WAIT: Duration = Duration::from_secs(20);
/// The console's virtual key of the arrow up, of `C` and of `7`, and its control-key masks (`LEFT_ALT_PRESSED`,
/// `LEFT_CTRL_PRESSED`): the keys that reach the Jobs tab (`alt+6`, the sixth view), its shell (`↑`, `enter`) and its
/// `ctrl+c`.
const VK_UP: u16 = 0x26;
const VK_C: u16 = 0x43;
const VK_6: u16 = 0x36;
const LEFT_ALT_PRESSED: u32 = 0x0002;
const LEFT_CTRL_PRESSED: u32 = 0x0008;
/// How long the screen must stay the same before a line is typed into the shell after a Ctrl+C: the console drops the
/// keys typed in the instant after a `^C` (see the Jobs-shell change record).
const SETTLE: Duration = Duration::from_millis(400);
/// The built-in Anthropic model the engine asks for.
const MODEL: &str = "claude-sonnet-4-5";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The process image of the engine, for the child count.
const ENGINE_IMAGE: &str = "spidair.exe";

/// The console is process-wide: one test at a time in this binary.
static CONSOLE: Mutex<()> = Mutex::new(());

/// A spidair on a console this test allocated, with an isolated agent dir and the mock as its provider.
struct Engine {
    child: Child,
    console: ConsoleInput,
    dir: tempfile::TempDir,
    _runtime: tokio::runtime::Runtime,
    mock: MockAnthropic,
}

impl Engine {
    /// Starts the engine (the binary this test was built with) on a new console, answering from `script`.
    fn start(script: Vec<Reply>) -> Self {
        let console = ConsoleInput::allocate().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(MockAnthropic::start(script));
        let dir = tempfile::Builder::new().prefix("windows-console").tempdir().unwrap();
        let root = dir.path();
        for sub in ["home", "agent", "cwd"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        write_mock_config(&root.join("agent"), &mock.base_url());
        let child = spawn(&engine_exe(), root, &root.join("cwd"));
        Self {
            child,
            console,
            dir,
            _runtime: runtime,
            mock,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn agent(&self) -> PathBuf {
        self.root().join("agent")
    }
}

impl Engine {
    /// Ends the engine and the process tree under it (a restarted engine is the child of the one started here).
    fn stop(&self) {
        Command::new("taskkill")
            .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
            .output()
            .ok();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The engine binary: `SPIDAIR_SMOKE_BINARY` (the release workflow's unpacked archive), else the one nextest names (nextest
/// runs the test from an archive, so its path is not the build's).
pub(super) fn engine_exe() -> PathBuf {
    std::env::var_os("SPIDAIR_SMOKE_BINARY")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_spidair"))
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Writes the agent dir's config: the mock as the one provider, and the model the engine asks for.
pub(super) fn write_mock_config(agent: &Path, base_url: &str) {
    let models = json!({"providers": {"anthropic": {
        "baseUrl": base_url,
        "apiKey": DUMMY_KEY,
        "modelOverrides": {MODEL: {"subagent": true}}
    }}});
    fs::write(agent.join("models.json"), models.to_string()).unwrap();
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
    fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
}

/// Starts `exe` with its standard streams on the test's console (the input and output buffers), not on the pipes the
/// test runner gives this process, so the engine is a terminal. The agent dir, home and working dir are under `root`.
fn spawn(exe: &Path, root: &Path, cwd: &Path) -> Child {
    let open = |name: &str| OpenOptions::new().read(true).write(true).open(name).unwrap();
    Command::new(exe)
        .isolate_state(root)
        .current_dir(cwd)
        .env("SPIDAIR_AGENT_DIR", root.join("agent"))
        .env("SPIDAIR_BOOT", "0")
        // The raw events and the loop's steps go to spidair.log, so a failed step shows what the console delivered.
        .env("SPIDAIR_INPUT_TRACE", "1")
        .env("USERPROFILE", root.join("home"))
        .env("HOME", root.join("home"))
        .env("APPDATA", root.join("home"))
        .env("LOCALAPPDATA", root.join("home"))
        .stdin(Stdio::from(open("CONIN$")))
        .stdout(Stdio::from(open("CONOUT$")))
        .stderr(Stdio::from(open("CONOUT$")))
        .spawn()
        .unwrap()
}

/// The (role, text) of every message of every session file under the agent dir, in file order.
pub(super) fn messages(agent: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    collect_jsonl(&agent.join("sessions"), &mut files);
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if entry.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            let message = &entry["message"];
            let role = message["role"].as_str().unwrap_or_default().to_owned();
            let text = match &message["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<String>(),
                _ => String::new(),
            };
            out.push((role, text));
        }
    }
    out
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
}

/// The user messages of the session, in order.
pub(super) fn user_messages(agent: &Path) -> Vec<String> {
    messages(agent)
        .into_iter()
        .filter(|(role, _)| role == "user")
        .map(|(_, text)| text)
        .collect()
}

/// Whether the session holds an assistant message with `text`.
pub(super) fn answered(agent: &Path, text: &str) -> bool {
    messages(agent)
        .iter()
        .any(|(role, t)| role == "assistant" && t.contains(text))
}

/// Waits until `ready` holds, or fails the test with `what` after [`WAIT`]. The failure says what the console shows,
/// what the session holds, how many requests the mock got and what the engine logged: a stalled step is then visible.
fn wait_until(what: &str, engine: &Engine, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !ready() {
        if Instant::now() >= end {
            let agent = engine.agent();
            let log = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default();
            panic!(
                "timed out waiting for {what}\nscreen: {}\nsession user messages: {:?}\nmock requests: {}\n\
                 spidair.log:\n{log}",
                engine.console.screen_text(),
                user_messages(&agent),
                engine.mock.requests().len(),
            );
        }
        thread::sleep(POLL);
    }
}

/// Whitespace is dropped on both sides, so a prompt that wraps or is indented still shows each line as one run.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Waits until each line is on the screen, in the prompt.
fn wait_in_prompt(engine: &Engine, lines: &[&str]) {
    for line in lines {
        wait_until(&format!("{line:?} in the prompt"), engine, || {
            squeezed(&engine.console.screen_text()).contains(&squeezed(line))
        });
    }
}

/// Presses Enter for typed text, once `shown` is on the screen: the Enter is a key of its own, not in the read of the
/// text's last key. A fixed delay is not a wait for the text.
fn submit(engine: &Engine, shown: &str) {
    wait_in_prompt(engine, &[shown]);
    engine.console.write_keys("\r").unwrap();
}

/// Presses Enter after a paste, once every line of it is in the editor. The lines on the screen mean the paste was read, but
/// the reader's paste window is still open then: an Enter read within it is the paste's newline (CI run 50547441050, and the
/// race-wide run of 2026-12-20, where the Enter came at once and no prompt was sent).
fn submit_paste(engine: &Engine, lines: &[&str]) {
    wait_in_prompt(engine, lines);
    press_after_paste(engine);
}

/// Presses Enter after a typed slash command. The command on the screen does not mean all its keys were read: the list that
/// opens at the `/` names it too. An Enter in the read of the last keys is a paste's newline, and no command runs (CI runs
/// 51423348759 and 51430225661), so the Enter waits for the paste window to pass.
fn submit_command(engine: &Engine, command: &str) {
    wait_in_prompt(engine, &[command]);
    press_after_paste(engine);
}

/// The paste's Enter, once the reader's paste window has passed: see [`submit_paste`].
fn press_after_paste(engine: &Engine) {
    thread::sleep(PASTE_WINDOW);
    engine.console.write_keys("\r").unwrap();
}

/// The console lock, held for a whole test.
fn console_lock() -> MutexGuard<'static, ()> {
    CONSOLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `/restart <copy of this build>`: the hand-over starts the new build on the console once the old engine has exited. The
/// keys typed after the hand-over reach the new engine's session exactly once, and the launcher's one child is the new
/// engine (`restart_leaves_one_engine_under_the_launcher` checks the old one has gone).
#[test]
fn restart_hands_the_console_over_and_fast_typing_reaches_the_new_engine() {
    let _console = console_lock();
    let engine = Engine::start(vec![
        Reply::Text("restart first answer".into()),
        Reply::Text("restart after answer".into()),
    ]);
    let agent = engine.agent();

    engine
        .console
        .type_keys("restart first question", FAST_KEY_GAP)
        .unwrap();
    submit(&engine, "restart first question");
    wait_until("the first answer", &engine, || answered(&agent, "restart first answer"));

    let candidate_dir = engine.root().join("candidate");
    fs::create_dir_all(&candidate_dir).unwrap();
    let candidate = candidate_dir.join(ENGINE_IMAGE);
    fs::copy(engine_exe(), &candidate).unwrap();
    engine
        .console
        .write_keys(&format!("/restart {}", candidate.display()))
        .unwrap();
    submit_command(&engine, "/restart");
    // The new engine has started once it has written its restart entry. Its preflight child is a process too, so the
    // child count alone would say the restart began while the old engine still reads the keys.
    wait_until("the new engine's restart entry", &engine, || {
        holds_entry(&session_files_text(&agent), "engine_restart")
    });
    let pids = child_pids(engine.child.id(), ENGINE_IMAGE).unwrap();
    assert_eq!(
        pids.len(),
        1,
        "the launcher's only engine child is the new engine: {pids:?}"
    );

    // Typed at once after the hand-over, one key record pair per key: nothing else may take them.
    let after = "after the restart, every key lands in one session: abcdefghijklmnopqrstuvwxyz 0123456789";
    engine.console.type_keys(after, FAST_KEY_GAP).unwrap();
    submit(&engine, "0123456789");
    wait_until("the new engine's answer", &engine, || {
        answered(&agent, "restart after answer")
    });

    let users = user_messages(&agent);
    assert!(
        users.iter().any(|text| text.trim() == after),
        "every key typed after the hand-over is in the session as typed; user messages: {users:?}"
    );
    let log = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default();
    // The restart's preflight child opens the session too, before the hand-over, while this engine still holds it: its
    // warning is in the log before the new engine's own start line. Only what follows that start line is the new engine's.
    let new_engine = log.rsplit("spidair: start ").next().unwrap_or_default();
    assert!(
        !new_engine.contains("open in another pane"),
        "the new engine does not find the session open in another spidair (the old one is its parent): {new_engine:.300}"
    );
    assert_eq!(
        users.iter().filter(|text| text.contains("after the restart")).count(),
        1,
        "the prompt is saved once: {users:?}"
    );
    let requests = engine.mock.requests();
    let last = requests.last().map_or_else(String::new, Value::to_string);
    assert!(
        last.contains("restart first answer"),
        "the new engine resumes the session: {last:.300}"
    );
}

/// A block pasted with newlines (one write, as a terminal sends a paste) is one prompt: the first line is not submitted
/// on its own, and the block goes to the model as one message.
#[test]
fn a_pasted_block_with_newlines_is_one_prompt() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("paste answer".into())]);
    let agent = engine.agent();

    let block = "paste line one\npaste line two\npaste line three";
    engine.console.write_keys(block).unwrap();
    // The paste is in the prompt before the Enter that submits it: the Enter comes after, as a separate key (an Enter in
    // the same burst would be part of the paste, a trailing newline).
    wait_until("the paste in the editor", &engine, || {
        engine.console.screen_text().contains("paste line three")
    });
    submit_paste(&engine, &["paste line one", "paste line two", "paste line three"]);
    wait_until("the paste's answer", &engine, || answered(&agent, "paste answer"));

    let users = user_messages(&agent);
    assert_eq!(users.len(), 1, "the paste is one prompt: {users:?}");
    assert!(
        users[0].starts_with(block),
        "the block arrives whole, newlines kept: {users:?}"
    );
    let requests = engine.mock.requests();
    assert_eq!(requests.len(), 1, "one model request for the block");
    assert!(
        requests[0].to_string().contains("paste line three"),
        "the model sees the last line of the block"
    );
}

/// The bracketed-paste markers a terminal puts around a paste (`ESC [ 200 ~` and `ESC [ 201 ~`).
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";
/// The gap between two writes of one paste (a terminal sends a paste in pieces): longer than a burst's gap, so each piece
/// is read as its own burst.
const PIECE_GAP: Duration = Duration::from_millis(50);
/// The three lines of the paste tests, and the prompt they must make in the editor.
const THREE_LINES: &str = "line one\nline two\nline three";

/// Writes a paste (one write per piece, as the console gets it) and checks that it is one editor buffer: nothing is sent
/// while it is in the editor, and on Enter the one prompt is the three lines, newlines kept.
fn assert_paste_is_one_editor_buffer(engine: &Engine, pieces: &[String]) {
    let agent = engine.agent();
    for piece in pieces {
        engine.console.write_keys(piece).unwrap();
        thread::sleep(PIECE_GAP);
    }
    wait_until("the paste in the editor", engine, || {
        engine.console.screen_text().contains("line three")
    });
    let sent = user_messages(&agent);
    assert!(sent.is_empty(), "the paste sent no prompt: {sent:?}");
    assert!(engine.mock.requests().is_empty(), "no model request before Enter");
    press_after_paste(engine);
    wait_until("the paste's answer", engine, || answered(&agent, "paste answer"));
    let users = user_messages(&agent);
    assert_eq!(users, [THREE_LINES], "the paste is one prompt of three lines");
}

/// A bracketed paste with CRLF line ends in one write, as `ConPTY` delivers it (the markers arrive as key records): one
/// editor buffer of three lines, nothing submitted.
#[test]
fn a_conpty_bracketed_paste_with_crlf_is_one_editor_buffer() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("paste answer".into())]);
    let paste = format!("{PASTE_START}line one\r\nline two\r\nline three{PASTE_END}");
    assert_paste_is_one_editor_buffer(&engine, &[paste]);
}

/// A paste from a terminal that sends no markers: one write of text with CRLF line ends is one editor buffer of three
/// lines, nothing submitted.
#[test]
fn a_plain_burst_with_crlf_is_one_editor_buffer() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("paste answer".into())]);
    assert_paste_is_one_editor_buffer(&engine, &["line one\r\nline two\r\nline three".to_owned()]);
}

/// Two typed prompts, each with its Enter in the same write as its last key (the console read that held a typed key and the
/// Enter of the prompt, as the work PC's trace shows: `00` then Enter, one read). Each Enter submits its prompt; before the
/// fix the read was a paste and its Enter a newline, so the prompt stayed in the editor.
#[test]
fn a_typed_key_and_enter_in_one_read_submit_the_prompt() {
    let _console = console_lock();
    let engine = Engine::start(vec![
        Reply::Text("typed first answer".into()),
        Reply::Text("typed second answer".into()),
    ]);
    let agent = engine.agent();
    engine.console.write_keys("00\r").unwrap();
    wait_until("the first answer", &engine, || answered(&agent, "typed first answer"));
    engine.console.write_keys("0\r").unwrap();
    wait_until("the second answer", &engine, || answered(&agent, "typed second answer"));
    assert_eq!(user_messages(&agent), ["00", "0"], "each Enter submits its own prompt");
}

/// The gap between two keys of a typist: 12 ms. The reader takes each key in its own read once the one before has been taken
/// and the gap has passed.
const TYPING_GAP: Duration = Duration::from_millis(12);

/// The key events the engine's input trace has logged so far: a key is a press and a release, so two `raw Key(` lines.
fn raw_key_events(agent: &Path) -> usize {
    fs::read_to_string(agent.join("spidair.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("raw Key("))
        .count()
}

/// Text typed as a typist types it, 12 ms per key, then Enter 12 ms after the last key, submits once with that text. Each key
/// is written on its own, and the next is written only once the engine's reader has taken it (its input trace shows the press
/// and the release) and the typing gap has passed. So each key is its own read, and the Enter is a key of its own. (A read
/// that holds the text and the Enter is a paste by the read-content rule; that is what the burst tests replay.)
#[test]
fn text_typed_at_twelve_ms_per_key_then_enter_submits_once() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("typed text answer".into())]);
    let agent = engine.agent();
    let text = "pt: @{[]}\\€ end";
    let keys: Vec<char> = text.chars().chain(std::iter::once('\r')).collect();
    for (typed, key) in keys.iter().enumerate() {
        engine.console.write_keys(&key.to_string()).unwrap();
        let taken = 2 * (typed + 1);
        wait_until(&format!("the reader to take key {}", typed + 1), &engine, || {
            raw_key_events(&agent) >= taken
        });
        thread::sleep(TYPING_GAP);
    }
    wait_until("the typed text's answer", &engine, || {
        answered(&agent, "typed text answer")
    });
    assert_eq!(user_messages(&agent), [text], "submitted once, with the text");
    assert_eq!(engine.mock.requests().len(), 1, "one model request");
}

/// The same text in one write with its newline (0 ms between the keys, one read) is a paste: the newline stays in the
/// editor and nothing is sent until the Enter that follows it.
#[test]
fn text_and_newline_in_one_read_stay_a_paste_until_enter() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("pasted text answer".into())]);
    let agent = engine.agent();
    engine.console.write_keys("pt: @{[]}\\€ end\r").unwrap();
    wait_until("the paste in the editor", &engine, || {
        engine.console.screen_text().contains("pt: @{[]}\\€ end")
    });
    assert!(user_messages(&agent).is_empty(), "the paste sent nothing");
    submit_paste(&engine, &["pt: @{[]}\\€ end"]);
    wait_until("the pasted text's answer", &engine, || {
        answered(&agent, "pasted text answer")
    });
    assert_eq!(user_messages(&agent).len(), 1, "one prompt");
}

/// A line copied with its CRLF, in one read of 12 characters, is one paste: the newline is not submitted.
#[test]
fn a_single_line_with_crlf_in_one_read_is_one_editor_buffer() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("line answer".into())]);
    let agent = engine.agent();
    engine.console.write_keys("single line\r\n").unwrap();
    wait_until("the line in the editor", &engine, || {
        engine.console.screen_text().contains("single line")
    });
    assert!(
        user_messages(&agent).is_empty(),
        "the line with its newline sent nothing"
    );
    submit_paste(&engine, &["single line"]);
    wait_until("the line's answer", &engine, || answered(&agent, "line answer"));
    let users = user_messages(&agent);
    assert_eq!(users.len(), 1, "one prompt: {users:?}");
    assert!(users[0].starts_with("single line"), "the line is the prompt: {users:?}");
}

/// `/revert` on a console: the last prompt is back in the editor, so sending it again starts the branch before its
/// answer. The model's request carries the prompt and not the reverted answer.
#[test]
fn revert_puts_the_last_prompt_back_and_the_resent_prompt_leaves_its_answer_out() {
    let _console = console_lock();
    let engine = Engine::start(vec![
        Reply::Text("revert first answer".into()),
        Reply::Text("revert second answer".into()),
    ]);
    let agent = engine.agent();

    engine.console.type_keys("revert first question", FAST_KEY_GAP).unwrap();
    submit(&engine, "revert first question");
    wait_until("the first answer", &engine, || answered(&agent, "revert first answer"));

    engine.console.type_keys("/revert", FAST_KEY_GAP).unwrap();
    submit_command(&engine, "/revert");
    thread::sleep(Duration::from_secs(2));
    // The editor holds the prompt again: sending it (Enter) is the resend.
    submit(&engine, "revert first question");
    wait_until("the resent prompt's answer", &engine, || {
        answered(&agent, "revert second answer")
    });

    let requests = engine.mock.requests();
    assert_eq!(requests.len(), 2, "one request for each send");
    let resent = requests[1].to_string();
    assert!(
        resent.contains("revert first question"),
        "the resent prompt is in the request: {resent:.300}"
    );
    assert!(
        !resent.contains("revert first answer"),
        "the reverted answer is not in the request: {resent:.300}"
    );
}

/// `/resume <id>` of a session another folder records, in a console: the running engine moves into that folder and the
/// next answer sees the session's earlier turn; the turn is saved in the same session file.
#[test]
fn resume_of_a_session_of_another_folder_continues_it_there() {
    let _console = console_lock();
    let mut engine = Engine::start(vec![
        Reply::Text("folder a answer".into()),
        Reply::Text("folder b answer".into()),
    ]);
    let agent = engine.agent();

    engine.console.type_keys("folder a question", FAST_KEY_GAP).unwrap();
    // Enter once the text is in the prompt, not a fixed delay after it: on a loaded runner the engine can read the text and
    // the Enter in one batch, which takes the Enter for a newline of a paste; then no prompt is sent (CI run 50547441050,
    // partition 3: 120 s without an answer, the engine's log shows the Enter read 1 ms after the last character).
    wait_until("the question in the prompt", &engine, || {
        engine.console.screen_text().contains("folder a question")
    });
    submit(&engine, "folder a question");
    wait_until("the first answer", &engine, || answered(&agent, "folder a answer"));

    // The first engine stops; a second one starts in another folder on the same agent dir.
    engine.stop();
    let folder_b = engine.root().join("work-b");
    fs::create_dir_all(&folder_b).unwrap();
    // The log is appended to: what the new engine writes is what follows the old engine's lines.
    let logged_before = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default().len();
    engine.child = spawn(&engine_exe(), engine.root(), &folder_b);
    // The new engine has drawn its editor (its reader is up): the keys typed from here are read by it, not by the burst of
    // a still-starting engine.
    wait_until("the other folder's engine drawn", &engine, || {
        let log = fs::read_to_string(agent.join("spidair.log")).unwrap_or_default();
        log.get(logged_before..).is_some_and(|new| new.contains("draw "))
    });

    // The panel opens with this folder's sessions (none here); Tab moves to the machine's, where the session is, and
    // Enter opens its row. Each key waits for what it acts on: the sessions are read after the panel opens, and on a loaded
    // runner an Enter after a fixed second came before the row, opened nothing, and the question went into the panel's
    // filter (CI runs 50669835903 and 51345651865).
    let screen = |engine: &Engine| engine.console.screen_text();
    engine.console.type_keys("/resume", FAST_KEY_GAP).unwrap();
    submit_command(&engine, "/resume");
    wait_until("the resume panel", &engine, || {
        screen(&engine).contains("this folder 0")
    });
    engine.console.write_keys("\t").unwrap();
    wait_until("the session's row", &engine, || {
        let shown = screen(&engine);
        shown.contains("all spidair 1") && shown.contains("folder a question")
    });
    engine.console.write_keys("\r").unwrap();
    wait_until("the resumed session", &engine, || {
        let shown = screen(&engine);
        !shown.contains("this folder 0") && shown.contains("folder a answer")
    });
    engine.console.type_keys("folder b question", FAST_KEY_GAP).unwrap();
    submit(&engine, "folder b question");
    wait_until("the answer in the other folder", &engine, || {
        answered(&agent, "folder b answer")
    });

    let requests = engine.mock.requests();
    let last = requests.last().map_or_else(String::new, Value::to_string);
    assert!(
        last.contains("folder a answer"),
        "the answer sees the session's earlier turn: {last:.300}"
    );
    let mut files = Vec::new();
    collect_jsonl(&agent.join("sessions"), &mut files);
    assert_eq!(files.len(), 1, "the turn is saved in the session's own file: {files:?}");
    assert!(user_messages(&agent).iter().any(|t| t.contains("folder b question")));
}

/// Asks for a restart on a copy of this build, typed as `/restart <copy>` and submitted. The request is not waited for.
fn request_restart(engine: &Engine) {
    let candidate_dir = engine.root().join("candidate");
    fs::create_dir_all(&candidate_dir).unwrap();
    let candidate = candidate_dir.join(ENGINE_IMAGE);
    fs::copy(engine_exe(), &candidate).unwrap();
    engine
        .console
        .write_keys(&format!("/restart {}", candidate.display()))
        .unwrap();
    submit_command(engine, "/restart");
}

/// pt-PT and de-DE symbols typed with `AltGr` (Control and Alt on each symbol), in one write: `@ { [ ] } \ € | ~` are typed
/// into the prompt, none runs as a chord, and the prompt is sent as typed.
#[test]
fn altgr_symbols_are_typed_into_the_prompt() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("altgr answer".into())]);
    let agent = engine.agent();
    // Not ending in a backslash: Enter after one is a newline in the prompt, not a submit.
    let text = "@{[]}\\€|~@€{[]}\\|~";
    engine.console.write_altgr_keys(text).unwrap();
    wait_until("the symbols in the prompt", &engine, || {
        engine.console.screen_text().contains(text)
    });
    submit(&engine, text);
    wait_until("the answer", &engine, || answered(&agent, "altgr answer"));
    assert_eq!(user_messages(&agent), [text]);
}

/// `AltGr` symbols in a pasted block (one write, with a line end in it): the block is one prompt, its line ends are
/// newlines, and nothing is sent before Enter.
#[test]
fn altgr_symbols_in_a_pasted_block_are_one_prompt() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("altgr paste answer".into())]);
    let agent = engine.agent();
    let block = "fn main() {\n    let a = [1];\n}";
    engine.console.write_altgr_keys(block).unwrap();
    wait_until("the block in the prompt", &engine, || {
        engine.console.screen_text().contains("let a = [1];")
    });
    assert!(user_messages(&agent).is_empty(), "the block sent nothing before Enter");
    submit_paste(&engine, &["fn main() {", "let a = [1];"]);
    wait_until("the paste's answer", &engine, || answered(&agent, "altgr paste answer"));
    assert_eq!(user_messages(&agent), [block]);
}

/// Keys typed across a restart: 200 characters at 5 ms each, from the moment the restart is requested (not waiting for the
/// new engine). Every key is in the prompt once, whichever build read it: the keys the old engine read before the hand-over
/// are the draft the new engine starts with, the rest are read by the new engine. The prompt sent after the restart is the
/// 200 characters.
#[test]
fn keys_typed_across_a_restart_are_one_prompt_in_the_new_engine() {
    let _console = console_lock();
    let engine = Engine::start(vec![
        Reply::Text("draft first answer".into()),
        Reply::Text("draft after answer".into()),
    ]);
    let agent = engine.agent();

    engine.console.type_keys("draft first question", FAST_KEY_GAP).unwrap();
    submit(&engine, "draft first question");
    wait_until("the first answer", &engine, || answered(&agent, "draft first answer"));

    request_restart(&engine);
    // Typed on at once: the restart is preflighted before the hand-over, so these keys reach the old prompt first. Not in
    // the Enter's burst, which would make them one paste with the command in it.
    thread::sleep(RESTART_TYPE_DELAY);
    // Its end occurs once: the Enter waits for it on the screen. The end of a repeated alphabet is there from the first
    // cycle on, so the Enter came in one read with the last keys and was a newline of a paste (CI run 51541665858).
    let end = "0123456789";
    let typed: String = (0..190)
        .map(|i| char::from(b'a' + u8::try_from(i % 26).unwrap()))
        .chain(end.chars())
        .collect();
    engine.console.type_keys(&typed, FAST_KEY_GAP).unwrap();
    wait_until("the new engine's restart entry", &engine, || {
        holds_entry(&session_files_text(&agent), "engine_restart")
    });
    submit(&engine, end);
    wait_until("the new engine's answer", &engine, || {
        answered(&agent, "draft after answer")
    });

    let users = user_messages(&agent);
    assert_eq!(
        users.iter().filter(|text| **text == typed).count(),
        1,
        "the 200 keys are one prompt in the new session: {users:?}"
    );
}

/// `/restart`: the old engine process has ended and one engine process runs under the launcher, the new build. Once the
/// new engine has written its restart entry, nothing else of the old engine is left to read the console.
#[test]
fn restart_leaves_one_engine_under_the_launcher() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("one engine first answer".into())]);
    let agent = engine.agent();

    engine.console.type_keys("one engine question", FAST_KEY_GAP).unwrap();
    submit(&engine, "one engine question");
    wait_until("the first answer", &engine, || {
        answered(&agent, "one engine first answer")
    });
    let before = child_pids(engine.child.id(), ENGINE_IMAGE).unwrap();
    assert_eq!(before.len(), 1, "the launcher starts one engine: {before:?}");

    request_restart(&engine);
    wait_until("the new engine's restart entry", &engine, || {
        holds_entry(&session_files_text(&agent), "engine_restart")
    });
    let after = child_pids(engine.child.id(), ENGINE_IMAGE).unwrap();
    assert_eq!(after.len(), 1, "one engine process after the restart: {after:?}");
    assert_ne!(after, before, "the engine after the restart is a new process");
    assert!(
        !spidair_proctree::pid_alive(before[0]),
        "the engine before the restart has ended (pid {})",
        before[0]
    );
}

/// The Jobs tab's shell, under the launcher: `ctrl+c` in the focused shell interrupts its running job, and the next line
/// answers at once. The keys are the operator's: `alt+6` (the Jobs tab), `↑` and `enter` (the shell), and the console's
/// Ctrl+C. spidair is started with a Ctrl+C ignore, as from a program that has one: it must not hand it to the shell, or the
/// shell's `^C` never reaches its job.
#[test]
fn ctrl_c_in_the_jobs_shell_interrupts_its_job_through_the_launcher() {
    let _console = console_lock();
    ignore_ctrl_c().unwrap();
    let engine = Engine::start(Vec::new());
    let console = &engine.console;

    // A key read before the first frame finds no side column yet: Alt+7 then opens nothing, and the keys after it are a prompt.
    wait_until("the app's first screen", &engine, || {
        engine.console.screen_text().contains(MODEL)
    });
    let start = console.screen_text();
    console.press_key(VK_6, '6', LEFT_ALT_PRESSED).unwrap();
    wait_for_screen_to_settle(&engine, &start);
    console.press_key(VK_UP, '\0', 0).unwrap();
    console.write_keys("\r").unwrap();
    wait_for_screen_to_settle(&engine, &start);

    // The shell has started when it answers a product (the typed line does not contain the answer).
    type_shell_line(&engine, "echo (271*828)");
    wait_until("the shell's answer 224388", &engine, || {
        engine.console.screen_text().contains("224388")
    });

    // A job that runs 30 s: its first line is on the screen, so the job has started.
    let before_job = console.screen_text();
    type_shell_line(&engine, "echo (111*3); Start-Sleep -Seconds 30");
    wait_until("the job's first line", &engine, || {
        engine.console.screen_text().contains("333")
    });
    assert!(before_job.contains("224388"), "the shell answered before the job");

    // The clock starts at the interrupt: one that does nothing leaves the job its 30 s, and every wait below waits for them.
    let interrupted = Instant::now();
    console.press_key(VK_C, '\u{3}', LEFT_CTRL_PRESSED).unwrap();
    wait_for_screen_to_settle(&engine, &before_job);
    type_shell_line(&engine, "echo (123*456)");
    wait_until("the shell's answer after the interrupt", &engine, || {
        engine.console.screen_text().contains("56088")
    });
    assert!(
        interrupted.elapsed() < LINE_WAIT,
        "the line answered {:?} after ctrl+c: the job was not interrupted",
        interrupted.elapsed()
    );
    assert_eq!(
        child_pids(engine.child.id(), ENGINE_IMAGE).unwrap().len(),
        1,
        "the launcher's one engine is still running after the interrupt"
    );
}

/// Types `line` into the focused shell and presses Enter once the shell has echoed it (the screen changed and is still). An
/// Enter in the typed burst is a paste's newline, so the Enter is a key of its own.
fn type_shell_line(engine: &Engine, line: &str) {
    let before = engine.console.screen_text();
    engine.console.type_keys(line, FAST_KEY_GAP).unwrap();
    wait_for_screen_to_settle(engine, &before);
    engine.console.write_keys("\r").unwrap();
}

/// Waits until the screen has changed from `before` and has then stayed the same for [`SETTLE`]. The Windows console drops
/// the keys typed in the instant after a `^C`, so a line is typed once the pane is still.
fn wait_for_screen_to_settle(engine: &Engine, before: &str) {
    let end = Instant::now() + WAIT;
    let mut last = engine.console.screen_text();
    let mut since = Instant::now();
    while last == before || since.elapsed() < SETTLE {
        assert!(Instant::now() < end, "the screen did not settle; it shows: {last}");
        thread::sleep(POLL);
        let now = engine.console.screen_text();
        if now != last {
            last = now;
            since = Instant::now();
        }
    }
}

/// The engine's launcher holds the engine in a kill-on-close job: the launcher, killed alone (no `taskkill /T`), takes the
/// engine with it within five seconds. After a restart, the engine is the new build.
#[test]
fn a_restart_child_ends_when_its_parent_is_killed_alone() {
    let _console = console_lock();
    let engine = Engine::start(vec![Reply::Text("job first answer".into())]);
    let agent = engine.agent();

    engine.console.type_keys("job first question", FAST_KEY_GAP).unwrap();
    submit(&engine, "job first question");
    wait_until("the first answer", &engine, || answered(&agent, "job first answer"));

    request_restart(&engine);
    wait_until("the new engine's restart entry", &engine, || {
        holds_entry(&session_files_text(&agent), "engine_restart")
    });
    let parent = engine.child.id();
    assert_eq!(
        child_pids(parent, ENGINE_IMAGE).unwrap().len(),
        1,
        "the new engine is the old engine's child"
    );
    Command::new("taskkill")
        .args(["/PID", &parent.to_string(), "/F"])
        .output()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !child_pids(parent, ENGINE_IMAGE).unwrap().is_empty() {
        assert!(Instant::now() < end, "the new engine outlived its parent");
        thread::sleep(POLL);
    }
}
