//! The orchestration flows the operator's daily session relies on, end to end against the real binary: the top-level
//! `spidair --mode rpc` process, the children the subagent runner starts from it (this same binary), and a routed
//! Anthropic mock that answers by role. Each test drives the session with prompts, as the model would be driven, and
//! reads back what the model saw (the mock's request bodies) and what the session reported (the rpc event lines).
//!
//! The four flows, all with an asynchronous child: a child that finishes after the parent's turn ended and wakes it
//! with its report, a child that asks its supervisor and continues with the answer, steering and the run controls,
//! and the dormant tool bundles (`enable_tools`, `use_tool`) with a background job that ends later (`job wait`, the
//! engine's `bg_wait`). The operator's `ask_user_question` flow is `pty_commands_e2e`'s (it needs a terminal).
//!
//! The mock's routing role is the first word of a run's first user message, so every prompt here starts with the role
//! it is for (`parent ...`, `child-slow ...`). Unix only: the sender of a pty-less session still runs a shell for
//! `bash`, and the tests' `sleep` children are started through it.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

use crate::support::mock::{Mock, Reply, last_user_text, role, run_ids, texts, tool_results, turns, user_text};

/// How long any single step may take before the test fails.
const TIMEOUT: Duration = Duration::from_secs(90);
/// How often a recorded request is looked for.
const POLL: Duration = Duration::from_millis(20);
/// The built-in Anthropic model the operator runs: it takes native mid-conversation tool changes, so a bundle a
/// prompt loads is declared at once and the model calls its tools directly (`claude-haiku-5-5` carries both compat
/// flags in `config_builtin_models.json`).
const NATIVE_MODEL: &str = "claude-haiku-5-5";
/// A model without native mid-conversation tool changes: the lazy registry offers `use_tool` as the dispatcher, so a
/// loaded bundle's tools are reached through it (the shape the operator's `use_tool` calls have).
const DISPATCHER_MODEL: &str = "claude-sonnet-4-5";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// How long the child of the "finishes later" flow sleeps: longer than the 1.5 s job grace (`cfg.job_grace`), so its
/// result cannot be answered inline and has to arrive as a message of its own.
const SLOW_SECS: u64 = 3;

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Temporary dirs, the routed mock, and the config the session reads. Removed on drop.
struct Env {
    /// Kept for its `Drop`: the agent, working and home dirs live as long as the test.
    _root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
    home: PathBuf,
    config: PathBuf,
    mock: Mock,
}

impl Env {
    /// The mock answering `route`, and an agent dir that points at it, with a native model marked `[sub]` so the
    /// subagent tool may run children on it.
    async fn new(route: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> Self {
        Self::with_model(route, NATIVE_MODEL).await
    }

    /// [`Env::new`] on `model`.
    async fn with_model(route: impl Fn(&Value) -> Reply + Send + Sync + 'static, model: &str) -> Self {
        let root = tempfile::Builder::new().prefix("switch-flows").tempdir().unwrap();
        let (agent, cwd, home) = (
            root.path().join("agent"),
            root.path().join("cwd"),
            root.path().join("home"),
        );
        for dir in [&agent, &cwd, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mock = Mock::start(route).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {model: {"subagent": true}}}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        // The workspace brief would inline files of the working dir into the prompt; these tests script every request.
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": model,
            "workspaceBrief": {"enabled": false}});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        // The flat defaults (a child may not spawn, every child has `contact_supervisor`), pinned to a file of our
        // own so the binary's location cannot bring a repo's config in.
        let config = root.path().join("spidair.config.json");
        std::fs::write(&config, json!({"subagents": {}}).to_string()).unwrap();
        Self {
            _root: root,
            agent,
            cwd,
            home,
            config,
            mock,
        }
    }

    /// The run directories of this session's children, one per launched run.
    fn runs(&self) -> Vec<String> {
        let dir = self.agent.join("subagents").join("runs");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut runs: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        runs.sort();
        runs
    }

    /// The output file of run `id` (the segments the runner wrote), or "" when it does not exist.
    fn output_of(&self, id: &str) -> String {
        std::fs::read_to_string(self.agent.join("subagents/runs").join(id).join("output.md")).unwrap_or_default()
    }

    /// The recorded requests of the mock once one satisfies `pred`; panics after [`TIMEOUT`].
    async fn until_request(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if let Some(body) = self.mock.requests().into_iter().find(&pred) {
                return body;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what}: no request in {TIMEOUT:?}; recorded:\n{}",
                self.requests_summary()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// One line per recorded request: the role, the prompt that started the run and the text of the last message,
    /// for a failing wait to say what the session did instead.
    fn requests_summary(&self) -> String {
        self.mock
            .requests()
            .iter()
            .map(|b| {
                format!(
                    "  {:?} first {:?} last {:?}",
                    role(b),
                    first_prompt(b),
                    last_user_text(b).lines().next().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The top-level session, in rpc mode with the interactive tool set.
    fn spawn(&self) -> Rpc {
        let mut cmd = Command::new(bin());
        cmd.args(["--mode", "rpc", "--no-session"])
            .env("SPIDAIR_PROFILE", "interactive")
            .env("SPIDAIR_AGENT_DIR", &self.agent)
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env("SPIDAIR_CONFIG", &self.config)
            .current_dir(&self.cwd)
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        // Drained, so a chatty child never blocks on a full pipe, and kept for a failing assertion's message.
        let log = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&log);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut sink = sink.lock().unwrap_or_else(PoisonError::into_inner);
                sink.push_str(&line);
                sink.push('\n');
            }
        });
        Rpc {
            child,
            stdin: Some(stdin),
            lines: BufReader::new(stdout).lines(),
            events: Vec::new(),
            log,
        }
    }
}

/// A running `spidair --mode rpc`: its stdin, its event lines, and every event read so far.
struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Lines<BufReader<ChildStdout>>,
    events: Vec<Value>,
    log: Arc<Mutex<String>>,
}

impl Rpc {
    /// Sends one protocol command.
    async fn send(&mut self, command: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(format!("{command}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }

    /// Sends a prompt and waits for the run it starts to settle. The session is waited for first: a job result that
    /// woke the parent would otherwise take the prompt as its follow-up, and the test would read one run as two.
    async fn prompt(&mut self, message: &str) {
        self.wait_idle().await;
        self.send(json!({"type": "prompt", "message": message})).await;
        // A fresh `agent_settled` for this prompt: the one of an earlier run is history.
        self.next_matching("agent_settled", |v| kind(v) == "agent_settled")
            .await;
    }

    /// Waits until no run is in flight (`get_state`'s `isStreaming`).
    async fn wait_idle(&mut self) {
        loop {
            self.send(json!({"type": "get_state"})).await;
            let state = self
                .next_matching("get_state", |v| kind(v) == "response" && v["command"] == "get_state")
                .await;
            if state["data"]["isStreaming"] != true {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Waits until the session has reported `what`: an event already read counts, so a test may look for an answer
    /// whose run settled before the last prompt returned.
    async fn until(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        if let Some(seen) = self.events.iter().find(|event| pred(event)) {
            return seen.clone();
        }
        self.next_matching(what, pred).await
    }

    /// Reads event lines until a new one satisfies `pred`.
    async fn next_matching(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let line = timeout(TIMEOUT, self.lines.next_line())
                .await
                .unwrap_or_else(|_| panic!("{what}: no event line in {TIMEOUT:?}\nstderr:\n{}", self.stderr()))
                .unwrap_or_else(|e| panic!("{what}: reading the events failed: {e}\nstderr:\n{}", self.stderr()))
                .unwrap_or_else(|| panic!("{what}: stdout ended\nstderr:\n{}", self.stderr()));
            if line.trim().is_empty() {
                continue;
            }
            let event: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad rpc line {line:?}: {e}"));
            assert!(
                event["type"] != "response" || event["success"] != false,
                "{what}: command failed: {line}"
            );
            self.events.push(event.clone());
            if pred(&event) {
                return event;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what}: not seen in {TIMEOUT:?}; last assistant texts: {:?}\nstderr:\n{}",
                self.events
                    .iter()
                    .map(assistant_text)
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>(),
                self.stderr()
            );
        }
    }

    /// Every event read so far.
    fn events(&self) -> &[Value] {
        &self.events
    }

    /// Closes stdin and waits for a clean exit.
    async fn finish(mut self) {
        drop(self.stdin.take());
        let waited = timeout(TIMEOUT, self.child.wait()).await.unwrap_or_else(|_| {
            panic!(
                "the session did not exit after stdin closed\nstderr:\n{}",
                self.stderr()
            )
        });
        let status = waited.unwrap();
        assert!(status.success(), "exit {status:?}\nstderr:\n{}", self.stderr());
    }

    fn stderr(&self) -> String {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The event type of an rpc line.
fn kind(event: &Value) -> &str {
    event["type"].as_str().unwrap_or_default()
}

/// The text of a `message_end` line ("" for another event, or a message with no text).
fn message_text(event: &Value) -> String {
    if kind(event) != "message_end" {
        return String::new();
    }
    texts(&event["message"]["content"]).join("\n")
}

/// The assistant text of a `message_end` line ("" for a user-side message or another event).
fn assistant_text(event: &Value) -> String {
    if event["message"]["role"] != "assistant" {
        return String::new();
    }
    message_text(event)
}

/// Whether the last message of `body` is a prompt (a user message that carries no tool result): the first request of
/// a run. A continuation request ends in a tool result; a run started by a delivered message ends in that message.
fn starts_a_run(body: &Value) -> bool {
    // The last turn with content: an effort marker (a directive-only system turn) comes after the prompt on a model that
    // takes mid-conversation effort.
    let Some(last) = body["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|m| m.get("output_config").is_none()))
    else {
        return false;
    };
    last["role"] == "user" && !is_tool_result(last)
}

/// The text that started the parent's current run: the last user-side message that is neither a tool result nor the
/// lazy registry's bundle announcement (a user message the registry appends after the prompt that loaded a bundle).
fn run_prompt(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "user")
        .filter(|m| !is_tool_result(m))
        .map(|m| texts(&m["content"]).join("\n"))
        .rfind(|text| !text.starts_with("[spidair] "))
        .unwrap_or_default()
}

/// Whether a message carries a tool result.
fn is_tool_result(message: &Value) -> bool {
    message["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
}

/// The text of the first user message of `body` (the prompt or task that started the run).
fn first_prompt(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["role"] == "user")
        .map(|m| texts(&m["content"]).join("\n"))
        .unwrap_or_default()
}

/// The ids of the runs this session launched in the background, in the order their receipts name them. The receipt is
/// the async call's answer ("Started run-x (delegate). The result arrives as a message."), which the lazy registry may
/// have prefixed with a bundle announcement.
fn launched_ids(body: &Value) -> Vec<String> {
    tool_results(body)
        .iter()
        .filter(|r| r.contains("The result arrives as a message"))
        .filter_map(|r| run_ids(r).into_iter().next())
        .collect()
}

/// The result the mock answers for a request no branch of a route handles: a visible failure, not a hang.
fn unrouted(body: &Value) -> Reply {
    Reply::Error {
        status: 400,
        body: format!(
            "unrouted request for role {:?} (turn {}, first prompt {:?})",
            role(body),
            turns(body),
            first_prompt(body)
        ),
    }
}

fn text(s: impl Into<String>) -> Reply {
    Reply::Text(s.into())
}

fn call(name: &str, input: Value) -> Reply {
    Reply::ToolUse {
        name: name.into(),
        input,
    }
}

/// A `sleep` command of the child's bash: `marker` goes to stdout after the sleep, so the result says which one ran.
fn sleep_command(secs: u64, marker: &str) -> Value {
    json!({"command": format!("sleep {secs}; echo {marker}")})
}

// ---- flow a: an asynchronous child that finishes after the parent's turn ended ----

/// The parent starts a child in the background and ends its turn; the child sleeps past the job grace, so its report
/// can only arrive as a `job_result` message, which starts a second run of the parent by itself.
fn later_child_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "parent" => {
            if user_text(body).contains("CHILD-REPORT-LATE") {
                text("PARENT-SAW-CHILD-REPORT")
            } else if turns(body) == 0 {
                call(
                    "subagent",
                    json!({"async": true, "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "child-slow sleep, then report"}),
                )
            } else {
                text("PARENT-WAITING: no result yet")
            }
        }
        "child-slow" => {
            if turns(body) == 0 {
                call("bash", sleep_command(SLOW_SECS, "slept"))
            } else {
                text("CHILD-REPORT-LATE: the child finished after the parent's turn ended")
            }
        }
        _ => unrouted(body),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_async_child_that_finishes_after_the_turn_wakes_the_parent() {
    let env = Env::new(later_child_route).await;
    let mut rpc = env.spawn();
    rpc.prompt("parent run a subagent in the background").await;
    let waiting = rpc
        .events()
        .iter()
        .any(|e| assistant_text(e).contains("PARENT-WAITING"));
    assert!(waiting, "the parent's first turn ended without the report");

    // The child outlived the grace: the call became a job (the receipt, not the result) and the parent moved on.
    let requests = env.mock.requests();
    let parent_turns: Vec<&Value> = requests.iter().filter(|b| role(b) == "parent").collect();
    assert!(
        user_text(parent_turns[1]).contains("[background job job-"),
        "the call was answered inline: {}",
        user_text(parent_turns[1])
    );
    // The report comes in a later turn: the first two requests (the call and its receipt) come before the child ends.
    assert!(
        parent_turns
            .iter()
            .take(2)
            .all(|b| !user_text(b).contains("CHILD-REPORT-LATE")),
        "the report was already in the first turn"
    );

    // No prompt goes in: the report arrives as its own message and starts a new run.
    rpc.until("the parent's second run", |e| {
        assistant_text(e).contains("PARENT-SAW-CHILD-REPORT")
    })
    .await;
    let delivery = env
        .until_request("the job result reached the model", |b| {
            role(b) == "parent"
                && user_text(b).contains("Background job job-")
                && user_text(b).contains("CHILD-REPORT-LATE")
        })
        .await;
    assert!(
        user_text(&delivery).contains("(subagent) done"),
        "the delivery does not name the tool and the end: {}",
        user_text(&delivery)
    );

    // The events: the job started and ended, and a second run began after the first one ended.
    let kinds: Vec<&str> = rpc.events().iter().map(kind).collect();
    let position = |k: &str| kinds.iter().position(|x| *x == k);
    assert_eq!(
        kinds.iter().filter(|k| **k == "agent_start").count(),
        2,
        "one run started on its own after the prompt"
    );
    assert!(position("job_started") < position("job_finished"), "{kinds:?}");
    rpc.finish().await;

    let runs = env.runs();
    assert_eq!(runs.len(), 1, "runs: {runs:?}");
    assert!(
        env.output_of(&runs[0]).contains("CHILD-REPORT-LATE"),
        "run output: {}",
        env.output_of(&runs[0])
    );
}

// ---- flow b: a running asynchronous child asks its supervisor and continues with the answer ----

/// The child asks a blocking question; the parent sees it in the delivered segment, answers with
/// `subagent action=reply`, and the child's report then reaches the parent in the same turn.
fn supervisor_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "parent" => {
            let seen = user_text(body);
            if seen.contains("CHILD-DONE-WITH-ANSWER") {
                text("PARENT-SAW-CHILD-DONE")
            } else if seen.contains("asks: CHILD-QUESTION") && launched_ids(body).len() == 1 {
                let id = run_ids(&seen).into_iter().next().unwrap_or_default();
                call(
                    "subagent",
                    json!({"action": "reply", "id": id, "message": "ANSWER: use the main branch"}),
                )
            } else if turns(body) == 0 {
                call(
                    "subagent",
                    json!({"async": true, "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "child-ask ask your supervisor first"}),
                )
            } else {
                text("PARENT-WAITING: no question yet")
            }
        }
        "child-ask" => {
            let seen = user_text(body);
            if seen.contains("ANSWER: use the main branch") {
                text("CHILD-DONE-WITH-ANSWER: used the main branch")
            } else if seen.contains("Sent to your supervisor") {
                // The question is out; the run waits there for the answer (the runner reports it as `waiting`).
                text("CHILD-WAITING: asked my supervisor")
            } else if turns(body) == 0 {
                // Long enough that the call is a job by the time the question comes: the notice is a delivered
                // segment, not the call's inline answer.
                call("bash", sleep_command(SLOW_SECS, "slept"))
            } else {
                call(
                    "contact_supervisor",
                    json!({"reason": "need_decision", "message": "CHILD-QUESTION: which branch should I use?"}),
                )
            }
        }
        _ => unrouted(body),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_async_child_asks_its_supervisor_and_continues_with_the_answer() {
    let env = Env::new(supervisor_route).await;
    let mut rpc = env.spawn();
    rpc.prompt("parent run a subagent that has to ask me something").await;

    // The question reaches the parent as the delivered segment of the asynchronous run: no prompt was typed.
    let notice = env
        .until_request("the question reached the parent", |b| {
            role(b) == "parent" && user_text(b).contains("asks: CHILD-QUESTION")
        })
        .await;
    let run = launched_ids(&notice).into_iter().next().unwrap_or_default();
    assert!(
        run.starts_with("run-"),
        "no run id in the notice: {}\nmessages: {}",
        user_text(&notice),
        Value::Array(notice["messages"].as_array().cloned().unwrap_or_default())
    );

    // The answer reached the child as its next prompt, and its report came back in the parent's tool result.
    env.until_request("the child got the answer", |b| {
        role(b) == "child-ask" && user_text(b).contains("ANSWER: use the main branch")
    })
    .await;
    env.until_request("the child's report reached the parent", |b| {
        role(b) == "parent" && user_text(b).contains("CHILD-DONE-WITH-ANSWER")
    })
    .await;
    rpc.until("the parent's final answer", |e| {
        assistant_text(e).contains("PARENT-SAW-CHILD-DONE")
    })
    .await;
    rpc.finish().await;

    // The run went through waiting and ended done, as the output file the parent can read says.
    let output = env.output_of(&run);
    assert!(output.contains("CHILD-QUESTION"), "run output: {output}");
    assert!(output.contains("## waiting"), "run output: {output}");
    assert!(output.contains("CHILD-DONE-WITH-ANSWER"), "run output: {output}");
}

// ---- flow c: steering a running asynchronous child, and the run controls ----

/// Two children: one works slowly and is steered while it runs, one never answers and is interrupted and stopped.
fn control_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "parent" => {
            if starts_a_run(body) {
                match run_prompt(body).split_whitespace().nth(1).unwrap_or_default() {
                    "start-steer" => call(
                        "subagent",
                        json!({"async": true, "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "child-steer run a slow command, then report"}),
                    ),
                    "start-hang" => call(
                        "subagent",
                        json!({"async": true, "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "child-hang wait for orders"}),
                    ),
                    "status" => call("subagent", json!({"action": "status"})),
                    "steer" => {
                        let id = launched_ids(body).into_iter().next().unwrap_or_default();
                        call(
                            "subagent",
                            json!({"action": "steer", "id": id, "message": "STEER-MARK: change of plan"}),
                        )
                    }
                    "interrupt" => {
                        let id = launched_ids(body).into_iter().nth(1).unwrap_or_default();
                        call("subagent", json!({"action": "interrupt", "id": id}))
                    }
                    "stop" => {
                        let id = launched_ids(body).into_iter().nth(1).unwrap_or_default();
                        call("subagent", json!({"action": "stop", "id": id}))
                    }
                    other => text(format!("PARENT-UNKNOWN-COMMAND {other}")),
                }
            } else {
                text(format!(
                    "PARENT-DID: {}",
                    last_user_text(body).lines().next().unwrap_or_default()
                ))
            }
        }
        "child-steer" => {
            if turns(body) == 0 {
                call("bash", sleep_command(SLOW_SECS, "slept"))
            } else if user_text(body).contains("STEER-MARK") {
                text("CHILD-STEERED: got the steer and finished")
            } else {
                text("CHILD-UNSTEERED: finished without a steer")
            }
        }
        "child-hang" => Reply::Hold,
        _ => unrouted(body),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_async_child_is_statused_steered_interrupted_and_stopped() {
    let env = Env::new(control_route).await;
    let mut rpc = env.spawn();
    rpc.prompt("parent start-steer run a subagent that works slowly").await;
    rpc.prompt("parent status now").await;
    let status = env
        .until_request("the status answer", |b| {
            role(b) == "parent" && tool_results(b).iter().any(|r| r.contains("delegate running"))
        })
        .await;
    let run = launched_ids(&status).into_iter().next().unwrap_or_default();
    let line = format!("{run} delegate running");
    assert!(
        tool_results(&status).iter().any(|r| r.contains(&line)),
        "the status does not list {run}: {:?}",
        tool_results(&status)
    );

    // The steer goes in while the child's sleep runs, and the child reads it as its next message.
    rpc.prompt("parent steer now").await;
    env.until_request("the child saw the steer", |b| {
        role(b) == "child-steer" && user_text(b).contains("STEER-MARK: change of plan")
    })
    .await;
    // The steered child reports, and the report arrives as the job result of its asynchronous call.
    env.until_request("the steered child's report", |b| {
        role(b) == "parent" && user_text(b).contains("CHILD-STEERED")
    })
    .await;

    // A second child never answers: it is interrupted mid-turn, then stopped for good.
    rpc.prompt("parent start-hang now").await;
    rpc.prompt("parent interrupt now").await;
    env.until_request("the interrupt's answer", |b| {
        role(b) == "parent" && tool_results(b).iter().any(|r| r.starts_with("Interrupted run-"))
    })
    .await;
    // That answer comes when the abort is sent. The run is interrupted once its child says so, and its report then wakes the
    // parent: a stop before that is the run's only end, and one during the parent's turn is refused.
    env.until_request("the interrupted child's report", |b| {
        role(b) == "parent" && user_text(b).contains("interrupted")
    })
    .await;
    rpc.prompt("parent stop now").await;
    let stopped = env
        .until_request("the stop's answer", |b| {
            role(b) == "parent" && tool_results(b).iter().any(|r| r.starts_with("Stopped run-"))
        })
        .await;
    let hung = launched_ids(&stopped).into_iter().nth(1).unwrap_or_default();
    assert!(
        user_text(&stopped).contains(&format!("Stopped {hung}.")),
        "the stop does not name {hung}: {}",
        user_text(&stopped)
    );
    rpc.finish().await;
    // The outputs of the runs the parent can read: the steered child ended done, the hung one was interrupted
    // mid-turn and then stopped for good.
    let outputs: Vec<String> = env.runs().iter().map(|id| env.output_of(id)).collect();
    assert!(
        outputs
            .iter()
            .any(|o| o.contains("## done") && o.contains("CHILD-STEERED")),
        "run outputs: {outputs:?}"
    );
    assert!(
        outputs
            .iter()
            .any(|o| o.contains("## interrupted") && o.contains("## stopped")),
        "run outputs: {outputs:?}"
    );
}

// ---- flow d: enable_tools, use_tool and a background job that ends later ----

/// Two runs of the parent. The first loads the `job` bundle with `enable_tools` and starts a background job that ends
/// after the turn, so its result arrives as a message of its own. The second starts another one and waits for it
/// through `use_tool`, the dispatcher this model gets (it takes no native mid-conversation tool changes).
///
/// The prompt of a run is its first user message, and it names the run's step (`one:` or `two:`): a run the job result
/// started has the result as its first message instead, which is what sends it to `PARENT-SAW-JOB-ONE`.
fn bundles_route(body: &Value) -> Reply {
    let result = last_user_text(body);
    match role(body).as_str() {
        "parent" => {
            let step = run_prompt(body)
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            if starts_a_run(body) {
                match step.as_str() {
                    "one:" => call("enable_tools", json!({"bundle": "job"})),
                    "two:" => call(
                        "bash",
                        json!({"command": "sleep 2; echo JOB-TWO-LATE", "background": true}),
                    ),
                    _ if user_text(body).contains("JOB-ONE-LATE") => text("PARENT-SAW-JOB-ONE"),
                    _ => text("PARENT-IDLE"),
                }
            } else {
                match step.as_str() {
                    // The bundle is loaded: start the job that outlives the turn.
                    "one:" if !result.starts_with("Moved to background as job") => call(
                        "bash",
                        json!({"command": "sleep 2; echo JOB-ONE-LATE", "background": true}),
                    ),
                    "one:" => text("PARENT-JOB-ONE-STARTED"),
                    // The second job is waited for through the dispatcher; its result is the call's own answer, not a
                    // later message (the receipt names the command, so that text is not proof of the result).
                    "two:" if result.starts_with("Job job-") => text("PARENT-WAITED-JOB-TWO"),
                    "two:" => call(
                        "use_tool",
                        json!({"name": "job", "arguments": {"action": "wait", "id": job_id(&result)}}),
                    ),
                    _ => text("PARENT-IDLE"),
                }
            }
        }
        _ => unrouted(body),
    }
}

/// The `job-...` id in `text`.
fn job_id(text: &str) -> String {
    text.match_indices("job-")
        .map(|(i, _)| {
            text[i..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
        })
        .find(|id| id.len() > "job-".len())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enable_tools_use_tool_and_a_background_job_that_ends_later() {
    let env = Env::with_model(bundles_route, DISPATCHER_MODEL).await;
    let mut rpc = env.spawn();
    rpc.prompt("parent one: use enable_tools, then run a slow command")
        .await;

    // The job bundle is dormant at the start and `use_tool` is the dispatcher this model gets.
    let first = env.mock.requests().into_iter().next().unwrap();
    let offered: Vec<String> = first["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect();
    assert!(offered.contains(&"use_tool".to_owned()), "tools: {offered:?}");
    assert!(!offered.contains(&"job".to_owned()), "job starts dormant: {offered:?}");

    // The job outlived the turn: its result came in as a message and started a run of its own.
    rpc.until("the job result woke the parent", |e| {
        assistant_text(e).contains("PARENT-SAW-JOB-ONE")
    })
    .await;
    let delivery = env
        .until_request("the job result reached the model", |b| {
            role(b) == "parent" && user_text(b).contains("(bash) done")
        })
        .await;
    assert!(
        user_text(&delivery).contains("JOB-ONE-LATE"),
        "the delivery does not carry the job's output: {}",
        user_text(&delivery)
    );

    // The second job is waited for through `use_tool`: its result is the tool's own answer, not a later message.
    rpc.prompt("parent two: start another slow command and wait for it")
        .await;
    let waited = env
        .until_request("the waited job's result reached the model", |b| {
            role(b) == "parent"
                && tool_results(b)
                    .iter()
                    .any(|r| r.starts_with("Job job-") && r.contains("JOB-TWO-LATE"))
        })
        .await;
    assert!(
        tool_results(&waited).iter().any(|r| r.starts_with("Job job-")),
        "the wait's answer: {:?}",
        tool_results(&waited)
    );
    rpc.until("the parent's last answer", |e| {
        assistant_text(e).contains("PARENT-WAITED-JOB-TWO")
    })
    .await;
    rpc.finish().await;
}

// ---- the built-in agents: a call by `worker`, and by its `developer` alias, runs a child (builtin-agents.md) ----

/// The parent starts one child on the built-in `worker` and one through its `developer` alias; both report.
fn builtin_worker_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "parent" => match turns(body) {
            0 => call(
                "subagent",
                json!({"tasks": [
                    {"agent": "worker", "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "builtin-worker report on the first half"},
                    {"agent": "developer", "model": "anthropic/claude-haiku-5-5", "thinking": "off", "task": "builtin-alias report on the second half"}
                ]}),
            ),
            // Both reports come back as job results; the parent answers only then.
            _ if !(user_text(body).contains("BUILTIN-REPORT") && user_text(body).contains("ALIAS-REPORT")) => {
                text("PARENT-WAITING: the workers are still running")
            }
            _ => text("PARENT-SAW-BOTH-BUILTINS"),
        },
        "builtin-worker" => text("BUILTIN-REPORT: the worker named directly ran"),
        "builtin-alias" => text("ALIAS-REPORT: the worker behind its alias ran"),
        _ => unrouted(body),
    }
}

/// The system prompt of a request, as text: the provider sends one string or a list of text blocks.
fn system(body: &Value) -> String {
    match &body["system"] {
        Value::String(text) => text.clone(),
        blocks @ Value::Array(_) => texts(blocks).join("\n"),
        _ => String::new(),
    }
}

/// The description of the `subagent` tool in a request.
fn subagent_description(body: &Value) -> String {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["name"] == "subagent")
        .and_then(|t| t["description"].as_str())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_by_the_builtin_worker_and_by_its_alias_runs_children() {
    let env = Env::new(builtin_worker_route).await;
    let mut rpc = env.spawn();
    rpc.prompt("parent run a subagent for each of the two halves").await;
    rpc.until("the parent's answer after both children", |e| {
        assistant_text(e).contains("PARENT-SAW-BOTH-BUILTINS")
    })
    .await;
    rpc.finish().await;

    // Two runs, each a `worker` (the alias resolves to it), each done and reporting.
    let runs = env.runs();
    assert_eq!(runs.len(), 2, "runs: {runs:?}\nrequests:\n{}", env.requests_summary());
    let outputs: Vec<String> = runs.iter().map(|id| env.output_of(id)).collect();
    for marker in ["BUILTIN-REPORT", "ALIAS-REPORT"] {
        assert_eq!(
            outputs.iter().filter(|o| o.contains(marker)).count(),
            1,
            "{marker} in {outputs:?}"
        );
    }
    assert!(outputs.iter().all(|o| o.contains("## done")), "{outputs:?}");

    // The child ran the vendored `worker` prompt: `systemPromptMode: replace` put the package's body in its system
    // prompt, tagged as the active agent.
    let bodies = env.mock.requests();
    let alias = bodies
        .iter()
        .find(|b| role(b) == "builtin-alias")
        .expect("the alias child never asked");
    let alias_system = system(alias);
    assert!(
        alias_system.contains("<active_agent name=\"worker\"/>"),
        "{alias_system}"
    );
    assert!(
        alias_system.contains("You are `worker`: the implementation subagent."),
        "the child did not get the vendored worker prompt: {alias_system}"
    );

    // What the model read: the seven built-ins with their aliases, so `worker` and `developer` need no list call.
    let parent = bodies
        .iter()
        .find(|b| role(b) == "parent")
        .expect("the parent never asked");
    let description = subagent_description(parent);
    for line in [
        "- worker: Implementation agent for normal tasks and approved oracle handoffs \
         (aliases: developer, coder, implementer, develop)",
        "- oracle: High-context decision-consistency oracle that protects inherited state and prevents drift \
         (aliases: advisor)",
        "- scout: Fast codebase recon that returns compressed context for handoff",
        "- delegate: Lightweight subagent that inherits the parent model with no default reads",
    ] {
        assert!(description.contains(line), "missing {line:?} in:\n{description}");
    }
    assert!(
        !description.contains("- claude-code"),
        "an agent the engine cannot run is not offered:\n{description}"
    );
}
