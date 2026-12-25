//! Pi parity for the RPC items of the engine: `set_model` (the entries it writes and the thinking clamp), `new_session`,
//! `set_session_name`, `clear_queue` and `set_auto_retry`.
//!
//! Each case replays one script against Pi's RPC mode and against `spidair --mode rpc`. Each side has its own agent dir
//! (a models.json with a reasoning and a plain model, and settings that default to the reasoning one) and its own mock
//! Anthropic. The projection of a run is compared: the responses, reduced to what the item decides (see `project`), and
//! the entries of the session files it wrote (see `project_entry`). The two must be equal.
//!
//! The Pi side is live when node and the Pi CLI exist (`support/pi.rs`). Otherwise the reference is the recorded Pi
//! projection in `tests/fixtures/pi_parity/<case>.json`. `SPIDAIR_RECORD_PI=1` with Pi present rewrites those fixtures.
//! The test skips (prints `skipped: ...`) when neither is available.
//!
//! Run with `cargo test -p spidair --test rpc_pi_parity -- --nocapture` to see both projections on a mismatch.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use crate::support::pi::{apply_hermetic, node_version, pi_cli, pi_version};
use serde_json::{Value, json};

/// How long one side may take to answer a command, or to exit after its input closed.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The provider name in models.json (Pi's built-in Anthropic provider, with our models and the mock's base URL).
const PROVIDER: &str = "anthropic";
/// The reasoning model both sides start on (the settings' default).
const REASONER: &str = "parity-reasoner";
/// A model without reasoning.
const PLAIN: &str = "parity-plain";
/// The mock's reply text.
const REPLY: &str = "hello back";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";

/// One command of a script: its body (with `id` and `type`), and whether its reply waits for `agent_settled`.
struct Step {
    command: Value,
    settle: bool,
}

fn step(id: &str, mut body: Value) -> Step {
    body["id"] = json!(id);
    Step {
        command: body,
        settle: false,
    }
}

impl Step {
    /// The step starts a run: its reply is followed by `agent_settled`.
    fn settles(mut self) -> Self {
        self.settle = true;
        self
    }
}

/// The models.json of one side: the built-in Anthropic provider pointed at the mock, with a reasoning model and a plain
/// one. The provider's `api` is set because a provider with its own model list needs it.
fn models_json(base_url: &str) -> Value {
    let model = |id: &str, reasoning: bool| {
        json!({"id": id, "name": id, "reasoning": reasoning, "input": ["text"],
               "contextWindow": 200_000, "maxTokens": 8_192})
    };
    json!({"providers": {PROVIDER: {
        "baseUrl": base_url,
        "api": "anthropic-messages",
        "apiKey": DUMMY_KEY,
        "models": [model(REASONER, true), model(PLAIN, false)],
    }}})
}

/// The directories of one side. Removed on drop.
struct Dirs {
    _root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
    home: PathBuf,
}

impl Dirs {
    fn new(base_url: &str) -> Self {
        let root = tempfile::Builder::new().prefix("rpc-pi-parity").tempdir().unwrap();
        let (agent, cwd, home) = (
            root.path().join("agent"),
            root.path().join("cwd"),
            root.path().join("home"),
        );
        for dir in [&agent, &cwd, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(agent.join("models.json"), models_json(base_url).to_string()).unwrap();
        let settings = json!({"defaultProvider": PROVIDER, "defaultModel": REASONER});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self {
            _root: root,
            agent,
            cwd,
            home,
        }
    }
}

/// What one side answered and wrote.
struct Run {
    /// The responses in the order they came, with the events left out.
    responses: Vec<Value>,
    /// The session files' entries (header left out), file by file, in name order.
    files: Vec<Vec<Value>>,
    /// Requests the mock received.
    requests: usize,
    exit: Option<i32>,
    stderr: String,
}

impl Run {
    /// What the comparison looks at: the projected responses, the projected session files and the request count.
    fn projection(&self) -> Value {
        json!({
            "responses": self.responses.iter().map(project).collect::<Vec<_>>(),
            "files": self.files.iter().map(|f| f.iter().map(project_entry).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "requests": self.requests,
        })
    }
}

/// A response reduced to what the item decides. Fields that differ by design (Pi's whole model object, the id's value)
/// are reduced to their shape. `messageCount` and `get_messages` leave out Pi's `system` message (the run context Pi
/// writes before each run; spidair writes none, see `docs/engine/rpc.md`).
fn project(resp: &Value) -> Value {
    let data = &resp["data"];
    let mut out = json!({"command": resp["command"], "success": resp["success"]});
    if let Some(error) = resp.get("error") {
        out["error"] = error.clone();
    }
    let shaped = match resp["command"].as_str() {
        Some("get_state") => json!({
            "model": {"provider": data["model"]["provider"], "id": data["model"]["id"]},
            "thinkingLevel": data["thinkingLevel"],
            "sessionName": data["sessionName"],
            "sessionId": id_shape(&data["sessionId"]),
            "hasSessionFile": data["sessionFile"].is_string(),
        }),
        Some("set_model") if resp["success"] == true => json!({"provider": data["provider"], "id": data["id"]}),
        Some("new_session" | "clear_queue") => data.clone(),
        Some("get_messages") => json!({"roles": roles_without_system(&data["messages"])}),
        _ => Value::Null,
    };
    if !shaped.is_null() {
        out["data"] = shaped;
    }
    out
}

/// The roles of `messages`, without the `system` ones.
fn roles_without_system(messages: &Value) -> Value {
    let roles: Vec<&Value> = messages
        .as_array()
        .map(|a| a.iter().map(|m| &m["role"]).filter(|r| *r != "system").collect())
        .unwrap_or_default();
    json!(roles)
}

/// A session id as its shape: `uuid-v7` for a UUID version 7 (the value differs between the two sides by design).
fn id_shape(id: &Value) -> Value {
    match id.as_str() {
        Some(s) if is_uuid_v7(s) => json!("uuid-v7"),
        _ => id.clone(),
    }
}

fn is_uuid_v7(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            14 => *c == b'7',
            _ => c.is_ascii_hexdigit(),
        })
}

/// A session entry reduced to its type and the fields the item writes.
fn project_entry(entry: &Value) -> Value {
    let kind = entry["type"].as_str().unwrap_or("?");
    let mut out = json!({"type": kind});
    match kind {
        "model_change" => {
            out["provider"] = entry["provider"].clone();
            out["modelId"] = entry["modelId"].clone();
        }
        "thinking_level_change" => out["thinkingLevel"] = entry["thinkingLevel"].clone(),
        "session_info" => out["name"] = entry["name"].clone(),
        "message" => out["role"] = entry["message"]["role"].clone(),
        _ => {}
    }
    out
}

/// Starts `cmd`, sends each step and reads its reply (and `agent_settled` for a settling step), closes the input, and
/// reads the output to its end. Then reads what the agent dir holds.
fn run_side(name: &str, mut cmd: Command, steps: &[Step], mock: &MockAnthropic, agent_dir: &Path) -> Run {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let rx = line_reader(child.stdout.take().unwrap());
    let mut err = child.stderr.take().unwrap();
    let stderr = thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });

    let mut responses = Vec::new();
    for s in steps {
        let line = s.command.to_string();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let id = s.command["id"].as_str().unwrap();
        let (mut replied, mut settled) = (false, !s.settle);
        while !(replied && settled) {
            let out = next_line(&rx, &format!("{name}: the reply to {id}"));
            if out["type"] == "response" && out["id"] == id {
                replied = true;
                responses.push(out.clone());
            }
            settled |= out["type"] == "agent_settled";
        }
    }
    drop(stdin);
    loop {
        match rx.recv_timeout(TIMEOUT) {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => panic!("{name}: stdout still open {TIMEOUT:?} after stdin closed"),
        }
    }
    let deadline = Instant::now() + TIMEOUT;
    let exit = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status.code(),
            None if Instant::now() > deadline => {
                let _ = child.kill();
                panic!("{name}: did not exit after stdin closed");
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };
    Run {
        responses,
        files: session_files(agent_dir),
        requests: mock.requests().len(),
        exit,
        stderr: stderr.join().unwrap_or_default(),
    }
}

fn line_reader(stdout: ChildStdout) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// The next output line as JSON; a line that is not JSON fails the test.
fn next_line(rx: &Receiver<String>, waiting_for: &str) -> Value {
    match rx.recv_timeout(TIMEOUT) {
        Ok(line) => serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}")),
        Err(RecvTimeoutError::Timeout) => panic!("timed out after {TIMEOUT:?} waiting for {waiting_for}"),
        Err(RecvTimeoutError::Disconnected) => panic!("stdout closed while waiting for {waiting_for}"),
    }
}

/// The entries of every `.jsonl` file under `dir`, one list per file, in name order. The header is left out, and so is
/// Pi's `system` message (the run context): spidair writes none (see `docs/engine/rpc.md`, Known differences).
fn session_files(dir: &Path) -> Vec<Vec<Value>> {
    let mut paths = Vec::new();
    collect_jsonl(dir, &mut paths);
    paths.sort();
    paths
        .iter()
        .map(|p| {
            std::fs::read_to_string(p)
                .unwrap()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|v| v["type"] != "session" && !(v["type"] == "message" && v["message"]["role"] == "system"))
                .collect()
        })
        .collect()
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.map(|e| e.unwrap().path()) {
        if entry.is_dir() {
            collect_jsonl(&entry, out);
        } else if entry.extension().is_some_and(|e| e == "jsonl") {
            out.push(entry);
        }
    }
}

/// `count` text replies from the mock.
fn replies(count: usize) -> Vec<Reply> {
    (0..count).map(|_| Reply::Text(REPLY.into())).collect()
}

fn fixture_path(case: &str) -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("tests/fixtures/pi_parity")
        .join(format!("{case}.json"))
}

/// The spidair binary under test.
fn spidair_bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Runs `script` on spidair and on Pi (or the recorded Pi projection) and asserts the projections are equal. Returns
/// spidair's projection, for the checks a case adds.
fn compare_case(case: &str, script: &[Step], mock_replies: usize) -> Value {
    let pi_live = pi_cli().zip(node_version());
    let fixture = fixture_path(case);
    if pi_live.is_none() && !fixture.is_file() {
        println!("skipped {case}: Pi CLI or node not found, and no recorded fixture");
        return Value::Null;
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    let sp_mock = rt.block_on(MockAnthropic::start(replies(mock_replies)));
    let sp_dirs = Dirs::new(&sp_mock.base_url());
    let mut sp_cmd = Command::new(spidair_bin());
    sp_cmd.args(["--mode", "rpc", "--no-context-files", "--no-skills"]);
    // Pi's full prompt and tool set: the interactive profile, not the headless one a piped rpc run resolves to.
    sp_cmd.env("SPIDAIR_PROFILE", "interactive");
    apply_hermetic(
        &mut sp_cmd,
        "SPIDAIR_AGENT_DIR",
        &sp_dirs.agent,
        &sp_dirs.cwd,
        &sp_dirs.home,
    );
    let sp = run_side("spidair", sp_cmd, script, &sp_mock, &sp_dirs.agent);

    let expected = if let Some((cli, node)) = pi_live {
        let pi_mock = rt.block_on(MockAnthropic::start(replies(mock_replies)));
        let pi_dirs = Dirs::new(&pi_mock.base_url());
        let mut pi_cmd = Command::new("node");
        pi_cmd
            .arg(&cli)
            .args(["--mode", "rpc", "--offline", "--no-context-files", "--no-skills"]);
        apply_hermetic(
            &mut pi_cmd,
            "PI_CODING_AGENT_DIR",
            &pi_dirs.agent,
            &pi_dirs.cwd,
            &pi_dirs.home,
        );
        let pi = run_side("pi", pi_cmd, script, &pi_mock, &pi_dirs.agent);
        assert_eq!(pi.exit, Some(0), "pi exit ({}): {}", pi.stderr, case);
        let projection = pi.projection();
        if std::env::var_os("SPIDAIR_RECORD_PI").is_some() {
            let recorded = json!({
                "recordedFrom": format!("pi {} (node {node})", pi_version(&cli)),
                "projection": projection,
            });
            std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
            let text = format!("{}\n", serde_json::to_string_pretty(&recorded).unwrap());
            std::fs::write(&fixture, text).unwrap();
        }
        projection
    } else {
        let text = std::fs::read_to_string(&fixture).unwrap();
        let recorded: Value = serde_json::from_str(&text).unwrap();
        recorded["projection"].clone()
    };

    assert_eq!(sp.exit, Some(0), "spidair exit: {}", sp.stderr);
    let actual = sp.projection();
    assert_eq!(
        actual,
        expected,
        "{case}: spidair differs from Pi\n--- pi\n{}\n--- spidair\n{}",
        serde_json::to_string_pretty(&expected).unwrap(),
        serde_json::to_string_pretty(&actual).unwrap()
    );
    actual
}

#[test]
fn set_model_writes_its_entries_and_clamps_the_thinking_level() {
    let actual = compare_case(
        "set_model",
        &[
            step("1", json!({"type": "get_state"})),
            // The level is set before the first prompt: after a request, a model whose effort is fixed refuses a change
            // (`fixed_effort_refusal`, a deliberate divergence from Pi), and this case records an applied change.
            step("2", json!({"type": "set_thinking_level", "level": "high"})),
            step("3", json!({"type": "prompt", "message": "hi"})).settles(),
            step(
                "4",
                json!({"type": "set_model", "provider": PROVIDER, "modelId": PLAIN}),
            ),
            step("5", json!({"type": "get_state"})),
            step(
                "6",
                json!({"type": "set_model", "provider": PROVIDER, "modelId": "no-such-model"}),
            ),
            step("7", json!({"type": "get_state"})),
            step(
                "8",
                json!({"type": "set_model", "provider": PROVIDER, "modelId": REASONER}),
            ),
            step("9", json!({"type": "get_state"})),
        ],
        1,
    );
    // The switch is in the session file (the projections are equal, so Pi has it too), and the clamp to `off` is
    // written with it: the thinking change follows the model change.
    if !actual.is_null() {
        let file = actual["files"][0].as_array().expect("one session file");
        let switch = file
            .iter()
            .position(|e| e["type"] == "model_change" && e["modelId"] == PLAIN)
            .expect("a model_change to the plain model");
        assert_eq!(
            file[switch + 1],
            json!({"type": "thinking_level_change", "thinkingLevel": "off"})
        );
    }
}

/// Pending the lead's decision: Pi 1.6.1 resets the model and the thinking level to the settings defaults on
/// `new_session` (measured: after `set_model` to a non-default model and `set_thinking_level high`, `get_state` after
/// `new_session` reports the default model and `medium`). spidair keeps both. Run with `--ignored` to see the diff.
#[ignore = "pending lead decision: Pi resets model and thinking on new_session; spidair keeps them"]
#[test]
fn new_session_starts_empty_and_keeps_the_model_and_the_level() {
    compare_case(
        "new_session",
        &[
            step("1", json!({"type": "prompt", "message": "hi"})).settles(),
            step("2", json!({"type": "set_thinking_level", "level": "high"})),
            step("3", json!({"type": "get_state"})),
            step("4", json!({"type": "new_session"})),
            step("5", json!({"type": "get_state"})),
            step("6", json!({"type": "get_messages"})),
            step("7", json!({"type": "prompt", "message": "again"})).settles(),
            step("8", json!({"type": "get_state"})),
        ],
        2,
    );
}

#[test]
fn set_session_name_refuses_empty_and_shows_the_cleaned_name() {
    compare_case(
        "set_session_name",
        &[
            step("1", json!({"type": "prompt", "message": "hi"})).settles(),
            step("2", json!({"type": "set_session_name", "name": "   "})),
            step("3", json!({"type": "set_session_name", "name": "  Work\r\nnotes  "})),
            step("4", json!({"type": "get_state"})),
            step("5", json!({"type": "set_session_name", "name": ""})),
            step("6", json!({"type": "get_state"})),
        ],
        1,
    );
}

#[test]
fn clear_queue_returns_the_queued_texts() {
    compare_case(
        "clear_queue",
        &[
            step("1", json!({"type": "steer", "message": "first"})),
            step("2", json!({"type": "steer", "message": "second"})),
            step("3", json!({"type": "follow_up", "message": "later"})),
            step("4", json!({"type": "clear_queue"})),
            step("5", json!({"type": "clear_queue"})),
            step("6", json!({"type": "get_state"})),
        ],
        1,
    );
}

#[test]
fn set_auto_retry_off_succeeds() {
    // Enabling retry is a known difference (the engine has no retry): see docs/engine/rpc.md.
    compare_case(
        "set_auto_retry",
        &[
            step("1", json!({"type": "set_auto_retry", "enabled": false})),
            step("2", json!({"type": "get_state"})),
        ],
        0,
    );
}
