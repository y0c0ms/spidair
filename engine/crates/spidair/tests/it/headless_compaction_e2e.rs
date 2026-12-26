//! The headless compaction guard (`compact_headless.rs`) end to end: the `spidair -p --session <file>` binary with
//! `SPIDAIR_PROFILE=headless` against a scripted model. The model answers every request with one `bash` call that prints
//! 6000 characters, for [`TOOL_TURNS`] turns, then a final text answer.
//!
//! The mock reports each request's size as its usage (`input_tokens` = request body bytes / 4), which is how the agent
//! reads the context size of a reply. The test model has a `WINDOW` of `60_000` tokens and no compaction settings, so the
//! headless threshold is `60_000 - 16_384` = `THRESHOLD` (`43_616`, Pi's default reserve). One tool turn adds about
//! `6_200` body bytes, about `1_550` tokens, so the guard fires after roughly 27 turns. The kept tail is `20_000`
//! estimated tokens (about 13 results), and the next threshold compaction waits for the 4-response churn guard and then
//! about 14 more turns. Over 60 turns the guard compacts about three times and the context stays near the threshold. The
//! control run is the same script without the guard (the interactive profile has no threshold compaction): it grows
//! past `80_000` tokens.
//!
//! The mock is its own small server, not `support::mock`: that one reports 10 input tokens on a tool call, so a
//! tool-call turn could never cross a threshold.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Tool turns before the final answer: the run makes `TOOL_TURNS + 1` model requests, the summary makes none.
const TOOL_TURNS: usize = 60;
/// The context window of the test model (models.json, no override).
const WINDOW: u64 = 60_000;
/// The headless threshold: the window minus Pi's default reserve (`PI_RESERVE_TOKENS`, `16_384`).
const THRESHOLD: u64 = WINDOW - 16_384;
/// Turn `i` runs `echo turn-i` and prints `6000` characters: one tool result of about `1_550` tokens. The turn number makes
/// each call and result differ, so the agent's loop guard (it refuses a repeat of the same call and result) does not stop
/// the script.
fn command(index: usize) -> String {
    format!("echo turn-{index}; head -c 6000 /dev/zero | tr '\\0' 'x'")
}
const EARLY: &str = "EARLY-PROMPT-7731: start the long task; it takes many tool steps.";
const FINAL: &str = "FINAL-ANSWER-OK: all 60 steps are done.";
/// The first words of every guard summary (the digest's head line).
const SUMMARY_MARK: &str = "Compacted without a model:";
const MODEL: &str = "claude-60k";
const TIMEOUT: Duration = Duration::from_mins(1);

/// One request the mock got: the parsed body and the usage it reported (the body's size in bytes / 4).
#[derive(Clone)]
struct Recorded {
    body: Value,
    input_tokens: u64,
}

fn lock(requests: &Mutex<Vec<Recorded>>) -> MutexGuard<'_, Vec<Recorded>> {
    requests.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The scripted mock: a blocking server on a thread, one request per connection.
struct Mock {
    base_url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl Mock {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<Recorded>>> = Arc::default();
        let shared = Arc::clone(&requests);
        thread::spawn(move || {
            for sock in listener.incoming().flatten() {
                serve(sock, &shared);
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
        }
    }

    fn requests(&self) -> Vec<Recorded> {
        lock(&self.requests).clone()
    }
}

/// Records one request, then answers it: a `bash` call for the first [`TOOL_TURNS`] requests, the final text after.
fn serve(mut sock: TcpStream, requests: &Mutex<Vec<Recorded>>) {
    let Some((body, len)) = read_request(&mut sock) else {
        return;
    };
    let input_tokens = u64::try_from(len).unwrap() / 4;
    let index = {
        let mut recorded = lock(requests);
        recorded.push(Recorded { body, input_tokens });
        recorded.len() - 1
    };
    let events = if index < TOOL_TURNS {
        tool_events(index, input_tokens)
    } else {
        text_events(FINAL, input_tokens)
    };
    let mut out = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n".to_vec();
    out.extend(events.concat().as_bytes());
    let _ = sock.write_all(&out);
    let _ = sock.shutdown(Shutdown::Write);
}

fn read_more(sock: &mut TcpStream, buf: &mut Vec<u8>) -> Option<()> {
    let mut chunk = [0u8; 8192];
    let n = sock.read(&mut chunk).ok()?;
    if n == 0 {
        return None;
    }
    buf.extend_from_slice(&chunk[..n]);
    Some(())
}

/// Reads one request (the head, then `Content-Length` bytes of JSON). Returns the body and its length.
fn read_request(sock: &mut TcpStream) -> Option<(Value, usize)> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        read_more(sock, &mut buf)?;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        read_more(sock, &mut buf)?;
    }
    let body = serde_json::from_slice(&buf[head_end..head_end + len]).ok()?;
    Some((body, len))
}

fn event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

fn message_start(input_tokens: u64) -> String {
    event(
        "message_start",
        &json!({"type": "message_start", "message": {"id": "msg_mock", "model": "mock",
            "usage": {"input_tokens": input_tokens, "output_tokens": 1}}}),
    )
}

fn block_start(block: &Value) -> String {
    event(
        "content_block_start",
        &json!({"type": "content_block_start", "index": 0, "content_block": block}),
    )
}

fn block_delta(delta: &Value) -> String {
    event(
        "content_block_delta",
        &json!({"type": "content_block_delta", "index": 0, "delta": delta}),
    )
}

fn block_stop() -> String {
    event("content_block_stop", &json!({"type": "content_block_stop", "index": 0}))
}

fn message_end(stop_reason: &str) -> Vec<String> {
    vec![
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": 5}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ]
}

/// One `bash` tool call (see [`command`]), reporting `input_tokens` as the request's size.
fn tool_events(index: usize, input_tokens: u64) -> Vec<String> {
    let block = json!({"type": "tool_use", "id": format!("toolu_{index}"), "name": "bash", "input": {}});
    let mut events = vec![message_start(input_tokens), block_start(&block)];
    let input = json!({"command": command(index)}).to_string();
    events.push(block_delta(&json!({"type": "input_json_delta", "partial_json": input})));
    events.push(block_stop());
    events.extend(message_end("tool_use"));
    events
}

fn text_events(text: &str, input_tokens: u64) -> Vec<String> {
    let mut events = vec![
        message_start(input_tokens),
        block_start(&json!({"type": "text", "text": ""})),
        block_delta(&json!({"type": "text_delta", "text": text})),
        block_stop(),
    ];
    events.extend(message_end("end_turn"));
    events
}

/// The agent's files for one run: a models.json with the 60k-window model behind the mock, a settings.json (the
/// given `settings` plus the default model), a repo dir and a session file. Removed on drop.
struct Fixture {
    root: tempfile::TempDir,
    agent: PathBuf,
    repo: PathBuf,
    session: PathBuf,
    mock: Mock,
}

/// What one `spidair -p` run printed and left behind.
struct Run {
    success: bool,
    stdout: String,
    stderr: String,
    requests: Vec<Recorded>,
    session: PathBuf,
}

impl Fixture {
    fn new(settings: &Value) -> Self {
        let root = tempfile::Builder::new()
            .prefix("headless-compaction")
            .tempdir()
            .unwrap();
        let (agent, repo) = (root.path().join("agent"), root.path().join("repo"));
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let mock = Mock::start();
        let models = json!({"providers": {"anth": {"baseUrl": mock.base_url, "api": "anthropic-messages",
            "apiKey": "mock-key-not-a-secret",
            "models": [{"id": MODEL, "name": "Mock 60k", "contextWindow": WINDOW}]}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let mut merged = json!({"defaultProvider": "anth", "defaultModel": MODEL});
        merged
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        std::fs::write(agent.join("settings.json"), merged.to_string()).unwrap();
        let session = root.path().join("sessions/run.jsonl");
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        Self {
            root,
            agent,
            repo,
            session,
            mock,
        }
    }

    /// `spidair -p EARLY --session <file>`, with `SPIDAIR_PROFILE` set to `profile` (unset when `None`).
    fn run(&self, profile: Option<&str>) -> Run {
        let mut cmd = Command::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        cmd.args(["-p", EARLY, "--session"])
            .arg(&self.session)
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .isolate_state(self.root.path())
            .env("SPIDAIR_AGENT_DIR", &self.agent)
            .env_remove("SPIDAIR_PROFILE")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(profile) = profile {
            cmd.env("SPIDAIR_PROFILE", profile);
        }
        let mut child = cmd.spawn().unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let out_reader = thread::spawn(move || {
            let mut s = String::new();
            let _ = out.read_to_string(&mut s);
            s
        });
        let err_reader = thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("spidair did not finish within {TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(20));
        };
        Run {
            success: status.success(),
            stdout: out_reader.join().unwrap(),
            stderr: err_reader.join().unwrap(),
            requests: self.mock.requests(),
            session: self.session.clone(),
        }
    }
}

/// The entries of a session file after its header, as JSON.
fn session_entries(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .skip(1)
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The compaction entries of a session file, oldest first.
fn compactions(path: &Path) -> Vec<Value> {
    session_entries(path)
        .into_iter()
        .filter(|e| e["type"] == "compaction")
        .collect()
}

fn max_input(requests: &[Recorded]) -> u64 {
    requests.iter().map(|r| r.input_tokens).max().unwrap_or(0)
}

/// Every string leaf of a JSON value.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|i| strings(i, out)),
        Value::Object(map) => map.values().for_each(|i| strings(i, out)),
        _ => {}
    }
}

/// All the text of a JSON value, joined.
fn all_text(v: &Value) -> String {
    let mut out = Vec::new();
    strings(v, &mut out);
    out.join("\n")
}

/// With the guard, a 60-turn `-p` run under the headless profile stays under the threshold, makes exactly one request
/// per turn (the summary is made without a model), and the request after a compaction carries the summary and not the
/// early messages.
#[test]
fn headless_compaction_guard_keeps_a_long_print_run_under_the_threshold() {
    let fixture = Fixture::new(&json!({}));
    let run = fixture.run(Some("headless"));
    assert!(run.success, "spidair failed: {}", run.stderr);

    // (1) the final answer is the last thing printed.
    assert!(run.stdout.trim_end().ends_with(FINAL), "stdout: {}", run.stdout);

    // (2) N tool turns and the final answer: N + 1 requests.
    assert_eq!(
        run.requests.len(),
        TOOL_TURNS + 1,
        "one request per turn, the summary makes none"
    );

    // (4) the session holds the guard's compaction entries.
    let entries = compactions(&run.session);
    assert!(!entries.is_empty(), "the guard compacted at least once");
    for entry in &entries {
        let summary = entry["summary"].as_str().unwrap();
        assert!(summary.starts_with(SUMMARY_MARK), "summary: {summary}");
    }

    // (3) every request stays near the threshold: at most one turn (about 1_550 tokens) and some slack above it. A
    // guard that waits for the window itself goes past 60_000.
    let max = max_input(&run.requests);
    assert!(
        max <= THRESHOLD + 2_500,
        "largest request {max} tokens, threshold {THRESHOLD}"
    );

    // (5) the last request, sent after the last compaction, starts with its summary; the early prompt is only in the
    // summary (the digest lists the user requests), not in a message of its own.
    let last_summary = entries.last().unwrap()["summary"].as_str().unwrap();
    let messages = run.requests.last().unwrap().body["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        all_text(&messages[0]).contains(last_summary),
        "the request starts with the last summary"
    );
    assert!(
        !messages[1..].iter().any(|m| all_text(m).contains("EARLY-PROMPT-7731")),
        "the early prompt is not sent again as a message"
    );
    let filler = messages.iter().filter(|m| all_text(m).contains("xxxxxx")).count();
    assert!(
        filler < TOOL_TURNS,
        "early tool results are gone: {filler} filler messages in the last request"
    );
    eprintln!(
        "guard: {} requests, {} compactions, largest request {max} tokens, last request {} messages",
        run.requests.len(),
        entries.len(),
        messages.len()
    );
}

/// The control: the same script without the guard (interactive profile, no threshold compaction, and no overflow retry:
/// the interactive profile compacts an overflow by default, which this control switches off for the model) makes the same
/// requests and no compaction entry, and its context grows past `80_000` tokens. This is what the guard prevents.
#[test]
fn headless_compaction_control_without_the_guard_grows_past_80k() {
    let fixture =
        Fixture::new(&json!({"compaction": {"modelOverrides": {format!("anth/{MODEL}"): {"overflowRetry": false}}}}));
    let run = fixture.run(None);
    assert!(run.success, "spidair failed: {}", run.stderr);
    assert!(run.stdout.trim_end().ends_with(FINAL), "stdout: {}", run.stdout);
    assert_eq!(run.requests.len(), TOOL_TURNS + 1, "the same requests");
    assert!(compactions(&run.session).is_empty(), "no guard, no compaction entry");
    let max = max_input(&run.requests);
    assert!(max > 80_000, "uncompacted largest request {max} tokens");
    eprintln!("control: {} requests, largest request {max} tokens", run.requests.len());
}
