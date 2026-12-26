//! The `spidair` binary in a pseudo-terminal, against the Anthropic mock: interactive mode end to end. The screen is
//! read through a terminal parser (`vt100`), so the tests see what a user sees: the footer, the streamed reply, the
//! tool card, the abort label. Keys are bytes written to the pty; the mock records the requests the agent sends.
//!
//! Unix only (pseudo-terminals). Each test has its own temp dirs; the child's environment has no credentials of the
//! operator: the mock's models.json carries a dummy key, as the other e2e tests do.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::interactive_pty::emulate;
use crate::support::IsolateState;
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

const COLS: u16 = 120;
const ROWS: u16 = 36;
/// How long any single step may take before the test fails.
const WAIT: Duration = Duration::from_secs(15);
/// How often the screen is read while waiting.
const POLL: Duration = Duration::from_millis(20);
/// The built-in Anthropic model the footer shows.
const MODEL: &str = "claude-sonnet-4-5";
/// The branch of the temp repository the footer shows.
const BRANCH: &str = "pty-test";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
const ESC: &[u8] = b"\x1b";
const ENTER: &[u8] = b"\r";
const CTRL_C: &[u8] = b"\x03";
/// Ctrl+O: expand or collapse tool output (app.tools.expand).
const CTRL_O: &[u8] = b"\x0f";
/// The footer's hint after the first Ctrl+C while idle.
/// Shared by the frame hint (" ctrl+c again to quit · prompt kept ") and the narrow-terminal notice.
const QUIT_HINT: &str = "ctrl+c again to quit";

/// A temp home, agent dir and working dir (a git repository on [`BRANCH`]), and the mock with its script. The mock is
/// served by its own runtime, which lives as long as the harness.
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
        let root = tempfile::Builder::new().prefix("interactive-pty").tempdir().unwrap();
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
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        init_repo(&cwd);
        Self {
            root,
            cwd,
            agent,
            mock,
            _runtime: runtime,
        }
    }

    /// Starts `spidair` with `args` in the pty, in the working dir.
    fn spawn(&self, args: &[&str]) -> Term {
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
        thread::spawn(move || pump(output, &pump_screen, &pump_input));
        Term {
            child,
            input,
            _master: pair.master,
            screen,
        }
    }
}

/// `git init` on [`BRANCH`] with one commit (an unborn branch has no name to show). The git environment of the test
/// process is dropped, so the commands act on the temp dir only.
fn init_repo(dir: &Path) {
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=spidair test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["-c", &format!("init.defaultBranch={BRANCH}"), "init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
}

/// A running `spidair` in a pty: its input, and its screen as the terminal parser sees it.
struct Term {
    child: Box<dyn Child + Send + Sync>,
    /// Shared with the reader thread, which answers the terminal queries.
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

    /// Waits until the child has exited; its exit status.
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

    /// Ctrl+C twice, the second within the quit window: the app exits with status 0.
    fn quit(&mut self) {
        self.send(CTRL_C);
        self.wait_for(QUIT_HINT);
        self.send(CTRL_C);
        let status = self.wait_exit(Duration::from_secs(5));
        assert!(status.success(), "exit status {status:?}");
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
        let reply = emulate(|| {
            let mut parser = screen.lock().unwrap_or_else(PoisonError::into_inner);
            parser.process(&buf[..n]);
            terminal_answers(&buf[..n], parser.screen())
        });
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

/// What a terminal answers to the queries in `chunk` (the output just parsed into `screen`): the cursor position
/// (`ESC [ 6 n`), and primary device attributes (`ESC [ c`) without the keyboard enhancement protocol. crossterm sends
/// both at startup and waits for the answers, which a real terminal gives at once.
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

#[test]
fn startup_shows_the_model_the_cwd_and_the_branch_in_the_footer() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.wait_for(h.cwd.to_str().unwrap());
    term.wait_for(BRANCH);
    term.quit();
}

#[test]
fn a_typed_prompt_streams_the_reply_and_reaches_the_mock() {
    let h = Harness::new(vec![Reply::Text("Hi there, the mock answers.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("Hi there, the mock answers.");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(requests.len(), 1);
    assert!(user_texts(&requests[0]).iter().any(|t| t.contains("hello")));
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[test]
fn a_read_tool_call_shows_its_card_and_the_final_answer() {
    let h = Harness::new(vec![Reply::ToolUse {
        id: "toolu_read_1".into(),
        name: "read".into(),
        input: json!({"path": "notes.txt"}),
        then_text: "Read it: the answer is 42.".into(),
    }]);
    std::fs::write(h.cwd.join("notes.txt"), "fixture-token-7319\n").unwrap();
    // The workspace brief (on by default) inlines a named file's text into the typed prompt, which the transcript
    // shows; this test checks the read card, so the brief is switched off here (Node: workspace-brief DEFAULTS).
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "workspaceBrief": {"enabled": false}});
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("read notes.txt");
    term.wait_for("notes.txt");
    term.wait_for("Read it: the answer is 42.");
    // Node view-mode hides a read's body unless ctrl+o (extensions/view-mode/modes.ts:433; modes.test.ts:152-156).
    assert!(
        !term.screen().contains("fixture-token-7319"),
        "the read body shows collapsed"
    );
    term.send(CTRL_O);
    term.wait_for("fixture-token-7319");
    let requests = wait_for_requests(&h.mock, 2);
    // The second request carries the tool result: the file content went back to the model.
    assert!(requests[1].to_string().contains("fixture-token-7319"));
    assert_eq!(h.mock.exhausted(), 0);
    term.quit();
}

#[test]
fn escape_aborts_a_streaming_reply_and_the_text_stops() {
    let text = format!(
        "{}END-MARKER",
        "alpha bravo charlie delta echo foxtrot golf hotel. ".repeat(4)
    );
    let h = Harness::new(vec![Reply::Slow {
        text,
        chunk_delay: Duration::from_millis(50),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    term.send(ESC);
    term.wait_for("esc again to stop the run");
    term.send(ESC);
    term.wait_for("aborted");
    // The last grapheme of the received text is revealed a frame after the label: wait for the screen to settle.
    term.wait_settled(Duration::from_millis(300));
    let before = term.screen();
    thread::sleep(Duration::from_secs(1));
    assert_eq!(term.screen(), before, "the text kept growing after the abort");
    assert!(
        !before.contains("END-MARKER"),
        "the whole reply streamed before the abort"
    );
    assert!(term.child.try_wait().unwrap().is_none(), "the app exited on abort");
    term.quit();
}

#[test]
fn enter_while_a_reply_streams_steers_the_agent() {
    let slow = Reply::Slow {
        text: "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima. ".repeat(3),
        chunk_delay: Duration::from_millis(50),
    };
    let h = Harness::new(vec![slow, Reply::Text("Steered answer.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("go");
    term.wait_for("alpha");
    term.type_line("steer me");
    // The steer is sent after the streamed reply: the second request carries it.
    let requests = wait_for_requests(&h.mock, 2);
    assert!(user_texts(&requests[1]).iter().any(|t| t.contains("steer me")));
    term.wait_for("Steered answer.");
    term.quit();
}

#[test]
fn ctrl_c_twice_quits_with_status_zero() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.quit();
}

#[test]
fn a_session_written_by_this_run_is_listed_by_resume() {
    let h = Harness::new(vec![Reply::Text("Answer of the first run.".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("Answer of the first run.");
    // The panel reads the store as it opens (on its own thread), so the rows follow the first paint.
    term.type_line("/resume");
    term.wait_for("this folder");
    // A row is the first message, then its age and its message count.
    term.wait_for("the first prompt");
    let screen = term.screen();
    assert!(screen.contains("all spidair"), "{screen}");
    assert!(!screen.contains("No sessions"), "{screen}");
    // With the panel open the frame is hidden: Ctrl+C must still say a second press quits.
    term.quit();
}

#[test]
fn continue_shows_the_earlier_conversation_and_sends_it_to_the_model() {
    let h = Harness::new(vec![
        Reply::Text("Hi there from the first run.".into()),
        Reply::Text("Second answer.".into()),
    ]);
    let mut first = h.spawn(&[]);
    first.wait_for(MODEL);
    first.type_line("hello");
    first.wait_for("Hi there from the first run.");
    first.quit();

    let mut second = h.spawn(&["-c"]);
    second.wait_for("Hi there from the first run.");
    second.wait_for("hello");
    second.type_line("again");
    second.wait_for("Second answer.");
    let requests = wait_for_requests(&h.mock, 2);
    let body = requests[1].to_string();
    assert!(user_texts(&requests[1]).iter().any(|t| t.contains("hello")));
    assert!(
        body.contains("Hi there from the first run."),
        "the earlier reply was not sent"
    );
    second.quit();
}

/// `/todo`: the list the agent kept (the todo tool, a result on the session path) is shown as Node's `listText`;
/// `/todo clear` says so and empties it, and the clear is in the session, so a restart shows no list either.
/// `todo` rides the `todo` bundle now: the scripted model loads it with `enable_tools` on an earlier turn, and this
/// model does not declare tools mid-conversation, so the second turn calls the loaded tool through `use_tool`.
#[test]
fn todo_shows_the_list_the_agent_kept_and_clear_empties_it() {
    // `todo` is declared on every request now (Node keeps it out of the bundles), so the agent calls it directly:
    // no `enable_tools` bundle to load and no `use_tool` dispatcher around it.
    let script = || {
        vec![
            Reply::ToolUse {
                id: "toolu_todo_1".into(),
                name: "todo".into(),
                input: json!({
                    "action": "set",
                    "items": [{"text": "write tests", "status": "done"}, {"text": "ship it"}],
                }),
                then_text: "The plan is set.".into(),
            },
            Reply::Text("Done.".into()),
        ]
    };
    let h = Harness::new(script());
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("make a plan");
    term.wait_for("The plan is set.");
    term.wait_settled(Duration::from_millis(300));
    term.type_line("/todo");
    term.wait_for("[x] #1 write tests");
    term.wait_for("[ ] #2 ship it");
    term.type_line("/todo clear");
    term.wait_for("Todo list cleared.");
    term.type_line("/todo");
    term.wait_for("No todos.");
    term.quit();

    let mut again = h.spawn(&["-c"]);
    again.wait_for("The plan is set.");
    again.type_line("/todo");
    again.wait_for("No todos.");
    again.quit();
}

/// `/auto-compact`: a size is saved in the user settings file and written to the agent's settings.json (the
/// `compaction.spidairAutoCompact` record); `status` shows it, a bad argument is an error notice, `off` clears both.
#[test]
fn auto_compact_saves_the_size_and_writes_the_agent_settings() {
    let h = Harness::new(Vec::new());
    let user_file = h
        .root
        .path()
        .join("home")
        .join(".config")
        .join("spidair")
        .join("user-settings.json");
    let settings_file = h.agent.join("settings.json");
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("/auto-compact 800k");
    term.wait_for("Auto-compacts at 800,000 tokens");
    let user: Value = serde_json::from_str(&std::fs::read_to_string(&user_file).unwrap()).unwrap();
    assert_eq!(user["auto-compact"]["tokens"], json!(800_000));
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert_eq!(settings["defaultProvider"], json!("anthropic"), "other keys are kept");
    assert_eq!(settings["compaction"]["spidairAutoCompact"]["tokens"], json!(800_000));
    assert!(settings["compaction"]["spidairAutoCompact"]["models"].is_array());

    term.type_line("/auto-compact status");
    term.wait_for("Auto-compacts at 800,000 tokens");
    term.type_line("/auto-compact lots");
    term.wait_for("\"lots\" is not a size");
    term.type_line("/auto-compact off");
    term.wait_for("Auto-compact is off");
    let user: Value = serde_json::from_str(&std::fs::read_to_string(&user_file).unwrap()).unwrap();
    assert_eq!(user["auto-compact"]["tokens"], Value::Null);
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(&settings_file).unwrap()).unwrap();
    assert!(settings.get("compaction").is_none(), "{settings}");
    term.quit();
}

/// `/revert`: the last prompt goes back in the editor and its answer leaves the screen; the model gets no request for
/// it. A second `/revert` (after the editor is cleared) goes one prompt further back.
#[test]
fn revert_puts_the_last_prompt_back_in_the_editor_and_again_one_further() {
    let h = Harness::new(vec![
        Reply::Text("Answer to the first prompt.".into()),
        Reply::Text("Answer to the second prompt.".into()),
    ]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("Answer to the first prompt.");
    term.type_line("the second prompt");
    term.wait_for("Answer to the second prompt.");
    term.type_line("/revert");
    term.wait_for("Reverted to before your last prompt");
    let screen = term.screen();
    assert!(screen.contains("the second prompt"), "{screen}");
    assert!(!screen.contains("Answer to the second prompt."), "{screen}");
    assert_eq!(
        wait_for_requests(&h.mock, 2).len(),
        2,
        "reverting sends nothing to the model"
    );

    // Clear the editor (the prompt is 17 characters), then revert again.
    for _ in 0.."the second prompt".len() {
        term.send(b"\x7f");
    }
    term.type_line("/revert");
    term.wait_settled(Duration::from_millis(300));
    let screen = term.screen();
    assert!(screen.contains("the first prompt"), "{screen}");
    assert!(!screen.contains("Answer to the first prompt."), "{screen}");
    term.quit();
}

/// `/revert` during a reply: the queued steer leaves the queue and goes to the editor below the reverted prompt, a
/// notice counts it, and the run is aborted, so the model gets no request for the queued text.
#[test]
fn revert_during_a_reply_moves_the_queued_message_to_the_editor_and_sends_nothing() {
    let h = Harness::new(vec![Reply::Slow {
        text: "alpha bravo charlie delta echo foxtrot golf hotel. ".repeat(20),
        chunk_delay: Duration::from_millis(50),
    }]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("alpha");
    term.type_line("steer me");
    term.type_line("/revert");
    term.wait_for("1 queued message moved to the editor");
    term.wait_settled(Duration::from_millis(300));
    let screen = term.screen();
    assert!(screen.contains("the first prompt"), "{screen}");
    assert!(screen.contains("steer me"), "{screen}");
    wait_for_requests(&h.mock, 1);
    thread::sleep(Duration::from_secs(1));
    assert_eq!(h.mock.requests().len(), 1, "a queued message must not start a run");
    term.quit();
}
