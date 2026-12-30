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
/// A second provider on the same mock and API, with one model: what `/model` switches to.
const ALT_PROVIDER: &str = "mock2";
const ALT_MODEL: &str = "mock-alt-model";
const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const DOWN: &[u8] = b"\x1b[B";
const CTRL_D: &[u8] = b"\x04";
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
        let mut providers = json!({"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}});
        providers[ALT_PROVIDER] = json!({"baseUrl": mock.base_url(), "api": "anthropic-messages",
            "apiKey": DUMMY_KEY, "models": [{"id": ALT_MODEL, "name": "Mock alt model"}]});
        let models = json!({ "providers": providers });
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
        thread::spawn(move || pump(crate::interactive_pty::whole_frames(output), &pump_screen, &pump_input));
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

    /// Waits until the bottom border of the prompt frame is in the last three rows and spans all `cols` columns. Only
    /// a redraw at this size draws that: a resized screen keeps its old cells from the top left.
    fn wait_for_prompt_frame(&self, cols: u16, rows: u16) {
        let deadline = Instant::now() + WAIT;
        loop {
            let drawn = bottom_border_spans(
                self.screen.lock().unwrap_or_else(PoisonError::into_inner).screen(),
                cols,
                rows,
            );
            if drawn {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no prompt frame for {cols}x{rows}:\n{}",
                self.screen()
            );
            thread::sleep(POLL);
        }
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

/// Whether a row of the last three is the prompt frame's bottom border, `cols` columns wide.
fn bottom_border_spans(screen: &vt100::Screen, cols: u16, rows: u16) -> bool {
    screen
        .rows(0, cols)
        .skip(usize::from(rows - 3))
        .any(|row| row.starts_with('╰') && row.ends_with('╯') && row.chars().count() == usize::from(cols))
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
    // Esc at the prompt only shows the stop hint; the second one aborts the run. Ctrl+C does not (Node's rule), it only
    // asks for a second press to quit.
    term.send(ESC);
    term.wait_for("esc again to stop the run");
    term.send(ESC);
    term.wait_for("aborted");
    term.assert_alive("after Esc");
    // The reply stops: the screen does not grow any more once it has settled.
    term.wait_settled(Duration::from_millis(500));
    let before = term.screen();
    thread::sleep(Duration::from_millis(800));
    assert_eq!(term.screen(), before, "the reply kept streaming after Esc");
    // The first Ctrl+C while idle only says that a second one quits.
    term.send(b"\x03");
    term.wait_for("ctrl+c again to quit");
    term.assert_alive("after the abort and one Ctrl+C");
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
        term.wait_for_prompt_frame(cols, rows);
    }
    term.type_line("after resizing");
    term.wait_for("Still answering after the resize.");
    term.assert_alive("after the prompt");
}

/// The text of every `tool_result` block in a request body (a string, or the text blocks joined).
fn tool_results(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter(|b| b["type"] == "tool_result")
        .map(|b| match &b["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
            _ => String::new(),
        })
        .collect()
}

/// The `thinking` object of a request body (absent when the request carries none).
fn thinking_of(body: &Value) -> Value {
    body["thinking"].clone()
}

/// A question of the `ask_user_question` tool's input.
fn question(text: &str, header: &str, labels: &[&str], multi_select: bool) -> Value {
    let options: Vec<Value> = labels
        .iter()
        .map(|label| json!({"label": label, "description": format!("The {label} option")}))
        .collect();
    json!({"question": text, "header": header, "options": options, "multiSelect": multi_select})
}

/// The two-question questionnaire of the ask tests: a single select, then a multi select.
fn questionnaire_input() -> Value {
    json!({"questions": [
        question("Which database should we use?", "Database", &["Postgres", "SQLite"], false),
        question("Which features should we enable?", "Features", &["Auth", "Billing", "Search"], true),
    ]})
}

/// The `ask_user_question` call the mock scripts (through `use_tool`: `ask_user_question` rides the `ask_user`
/// bundle, which the typed prompt loads, and this model does not declare tools mid-conversation), then its reply.
fn ask_then(then_text: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_ask_1".into(),
        name: "use_tool".into(),
        input: json!({"name": "ask_user_question", "arguments": questionnaire_input()}),
        then_text: then_text.into(),
    }
}

/// The footer's bottom rows, where the model shows.
fn footer_rows(screen: &str) -> String {
    let rows: Vec<&str> = screen.lines().collect();
    rows[rows.len().saturating_sub(4)..].join("\n")
}

#[test]
fn model_command_completes_and_switches_the_next_request_to_the_new_model() {
    let h = Harness::new(vec![Reply::Text("Answered by the new model.".into())]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    // Typing a slash shows the completion list with /model in it.
    term.send(b"/mo");
    term.wait_for("Select the model");
    // Completing the name closes the list; the argument is the model id.
    term.send(b"del ");
    term.type_line(ALT_MODEL);
    term.wait_for(&format!("Model: {ALT_PROVIDER}/{ALT_MODEL}"));
    // The footer shows the model in use now. The prompt frame's model segment is the model id alone (Node's frame; the
    // provider is in the "Model: provider/model" notice above).
    term.wait_settled(Duration::from_millis(100));
    let footer = format!("{ALT_MODEL} \u{F0142}");
    assert!(
        footer_rows(&term.screen()).contains(&footer),
        "footer does not show {footer:?}:\n{}",
        term.screen()
    );
    term.type_line("which model answers");
    term.wait_for("Answered by the new model.");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(requests[0]["model"], ALT_MODEL);
    term.assert_alive("after the switch and a prompt");
}

#[test]
fn model_panel_filters_to_the_model_and_switches_to_it() {
    let h = Harness::new(vec![Reply::Text("Answered from the picked model.".into())]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("/model");
    term.wait_for("alt+s star");
    // The panel lists the providers' models; typing filters them down to the one wanted.
    term.send(b"mock-alt");
    term.wait_for("filter: mock-alt");
    term.wait_for(ALT_MODEL);
    term.wait_settled(Duration::from_millis(100));
    assert!(
        !term.screen().contains("claude-fable-5"),
        "the filter did not narrow the panel"
    );
    // Enter on the provider moves to its models; Enter on the model switches and closes the panel.
    term.send(ENTER);
    term.wait_settled(Duration::from_millis(100));
    term.send(ENTER);
    term.wait_for(&format!("Model: {ALT_PROVIDER}/{ALT_MODEL}"));
    term.wait_settled(Duration::from_millis(100));
    assert!(!term.screen().contains("alt+s star"), "the panel closed");
    term.type_line("hi");
    term.wait_for("Answered from the picked model.");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(requests[0]["model"], ALT_MODEL);
    term.assert_alive("after the picker");
}

#[test]
fn ask_user_question_answers_reach_the_model_as_the_tool_result() {
    let h = Harness::new(vec![ask_then("Going with Postgres, Auth and Search.")]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    // The prompt names the `ask_user` bundle, so `ask_user_question` is loaded before this turn's request.
    term.type_line("ask me a question, then set up the project");
    // Question 1, single select: Enter picks the focused option (Postgres).
    term.wait_for("Which database should we use?");
    term.send(ENTER);
    // Question 2, multi select: Space toggles, Down moves, Enter on Next commits the question.
    term.wait_for("Which features should we enable?");
    term.send(b" ");
    term.send(DOWN);
    term.send(DOWN);
    term.send(b" ");
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    // The Submit tab lists the answers; Enter on "Submit answers" sends them.
    term.wait_for("Submit answers");
    term.send(ENTER);
    term.wait_for("Going with Postgres, Auth and Search.");
    let requests = wait_for_requests(&h.mock, 2);
    assert_eq!(
        tool_results(&requests[1]),
        [
            "User has answered your questions: \"Which database should we use?\"=\"Postgres\". \
             \"Which features should we enable?\"=\"Auth, Search\". \
             You can now continue with the user's answers in mind.",
        ]
    );
    assert_eq!(h.mock.exhausted(), 0);
    term.assert_alive("after the answers");
}

#[test]
fn ask_user_question_escape_tells_the_model_the_user_declined() {
    let h = Harness::new(vec![ask_then("Understood, I will decide myself.")]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    // The prompt names the `ask_user` bundle (see the test above).
    term.type_line("ask me a question, then set up the project");
    term.wait_for("Which database should we use?");
    term.send(ESC);
    term.wait_for("Understood, I will decide myself.");
    let requests = wait_for_requests(&h.mock, 2);
    assert_eq!(tool_results(&requests[1]), ["User declined to answer questions"]);
    term.assert_alive("after the cancel");
}

#[test]
fn thinking_command_asks_before_a_change_that_rereads_the_prompt_and_switch_now_applies_it() {
    let h = Harness::new(vec![
        Reply::Text("First answer, at the default level.".into()),
        Reply::Text("Second answer, at low.".into()),
    ]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("first");
    term.wait_for("First answer, at the default level.");
    term.type_line("/thinking low");
    // The model has no cache-safe switch and its request effort is fixed by the first request: the change is put first.
    term.wait_for("Switch now");
    term.send(ENTER);
    term.wait_for("Thinking level: low. It applies from your next request.");
    // The footer shows the level next to the model.
    assert!(term.screen().contains("◔ low"), "footer:\n{}", term.screen());
    // The change re-reads the cached prompt, so the mock is told of the bust before the request that makes it.
    h.mock.expect_bust("the thinking level changed");
    term.type_line("second");
    term.wait_for("Second answer, at low.");
    let requests = wait_for_requests(&h.mock, 2);
    // Medium is the default (budget 8192), low is 2048: the request after the switch sends low, and no text directive.
    assert_eq!(
        thinking_of(&requests[0]),
        json!({"type": "enabled", "budget_tokens": 8192, "display": "summarized"})
    );
    assert_eq!(
        thinking_of(&requests[1]),
        json!({"type": "enabled", "budget_tokens": 2048, "display": "summarized"})
    );
    assert!(
        !requests[1]["messages"].to_string().contains("[reasoning effort"),
        "the level is in the request, not in the text"
    );
    term.assert_alive("after the level change");
}

#[test]
fn thinking_command_keep_the_current_level_sends_nothing_and_keeps_the_footer() {
    let h = Harness::new(vec![
        Reply::Text("First answer, at the default level.".into()),
        Reply::Text("Second answer, at the default level.".into()),
    ]);
    let term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("first");
    term.wait_for("First answer, at the default level.");
    term.type_line("/thinking low");
    term.wait_for("Switch now");
    term.send(b"\x1b[B");
    term.send(b"\x1b[B");
    term.send(ENTER);
    term.wait_for("Thinking level: medium (kept)");
    assert!(!term.screen().contains("◔ low"), "footer:\n{}", term.screen());
    term.type_line("second");
    term.wait_for("Second answer, at the default level.");
    let requests = wait_for_requests(&h.mock, 2);
    assert_eq!(
        thinking_of(&requests[1]),
        json!({"type": "enabled", "budget_tokens": 8192, "display": "summarized"})
    );
}

#[test]
fn quit_command_exits_with_status_zero() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("/quit");
    let status = term.wait_exit(Duration::from_secs(10));
    assert!(status.success(), "exit status {status:?}");
}

#[test]
fn new_session_sends_only_the_new_message_to_the_model() {
    let h = Harness::new(vec![
        Reply::Text("Answer to the first question.".into()),
        Reply::Text("Answer in the new session.".into()),
    ]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("first question");
    term.wait_for("Answer to the first question.");
    term.type_line("/new");
    term.wait_for("New session started");
    // /new starts a new conversation: its first request is not compared with the first session's last one.
    h.mock.new_session();
    term.type_line("second question");
    term.wait_for("Answer in the new session.");
    let requests = wait_for_requests(&h.mock, 2);
    assert!(user_texts(&requests[0]).iter().any(|t| t.contains("first question")));
    assert_eq!(user_texts(&requests[1]), ["second question"]);
    assert!(
        !requests[1].to_string().contains("first question"),
        "the old history was sent"
    );
    term.assert_alive("after /new");
}

/// The `set_swarm_mode` call the mock scripts, through `use_tool`: it is dormant in its own single-tool bundle (the
/// bundle id is the tool name), which the model loads with `enable_tools` on the turn before.
fn set_swarm_mode_then(leads_mode: bool, then_text: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_swarm_1".into(),
        name: "use_tool".into(),
        input: json!({"name": "set_swarm_mode", "arguments": {"leadsMode": leads_mode}}),
        then_text: then_text.into(),
    }
}

#[test]
fn set_swarm_mode_tool_switches_the_tui_to_leads_and_answers_the_model() {
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_enable_swarm".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "set_swarm_mode"}),
            then_text: "The set_swarm_mode tool is loaded.".into(),
        },
        set_swarm_mode_then(true, "Leads are on."),
    ]);
    let mut term = h.spawn();
    term.wait_for(MODEL);
    term.type_line("hi");
    term.wait_for("The set_swarm_mode tool is loaded.");
    term.type_line("work with leads");
    // The tool does what `/leads on` does: the notice of the command (this harness runs without a session file), and
    // the answer the model gets.
    term.wait_for("Swarm mode: Leads (not saved: this session has no file).");
    term.wait_for("Leads are on.");
    let requests = wait_for_requests(&h.mock, 4);
    assert!(
        !requests[0]["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == "set_swarm_mode")),
        "set_swarm_mode is dormant: the first request does not declare it"
    );
    assert!(
        requests[0]["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == "enable_tools")),
        "the first request offers the entry point that loads it"
    );
    assert_eq!(
        tool_results(&requests[3]).last().map(String::as_str),
        Some("Swarm mode set for this session: Leads mode ON (4 layers: Me → Manager → Leads → Devs).")
    );
    assert_eq!(h.mock.exhausted(), 0);
    term.assert_alive("after set_swarm_mode");
}
