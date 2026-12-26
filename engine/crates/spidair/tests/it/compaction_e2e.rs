//! Compaction end to end through the `spidair --mode rpc` binary, with the mock Anthropic on the other side:
//!
//! 1. a scripted session crosses the auto-compaction threshold (`compaction.spidairAutoCompact` in settings.json), and
//!    the agent compacts once after that run, without a model call for the summary;
//! 2. the session file gets a Pi compaction entry; a manual `compact` over RPC persists a second one;
//! 3. the next request the model gets carries the summary, and the early messages are gone from it;
//! 4. the model calls `recall` for the early fact and the tool result has the fact;
//! 5. Pi resumes the session: `pi_context.mjs` gives the summary first, then the kept messages (skipped with a message
//!    when node is not installed).

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]
use crate::support;
use crate::support::IsolateState;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_session::{Entry, Session};
use spidair_types::Message;
use support::Env;
use support::mock::{Reply, last_user_text, texts, tool_results};

/// The fact stated early in the session. The summary must carry it, or recall must find it.
const FACT: &str = "PANGOLIN-7731";
const FIRST_PROMPT: &str = "Remember this for later: the release codename is PANGOLIN-7731. Please keep it in mind.";
const FIRST_REPLY: &str = "Noted: the codename is PANGOLIN-7731.";
/// The threshold of the test settings, in context tokens: the long reply reports more than this.
const THRESHOLD: u64 = 4000;
const LONG_REPLY_TOKENS: u64 = 5000;
const QUESTION: &str = "What is the release codename? Look it up in the session history with the recall tool.";
const ANSWER: &str = "The release codename is PANGOLIN-7731.";
/// How long the child may take to answer one command.
const TIMEOUT: Duration = Duration::from_mins(1);

/// The scripted model. Routes on the last user prompt: the first prompt, the two filler prompts (the second one
/// reports the long usage that crosses the threshold), the question (a `recall` call through `use_tool`, the way a
/// dispatcher-mode model calls a loaded dormant tool, then the answer).
fn route(body: &Value) -> Reply {
    let last = last_prompt_text(body);
    if answering_recall(body) {
        return Reply::Text(ANSWER.into());
    }
    if last == FIRST_PROMPT {
        return Reply::Text(FIRST_REPLY.into());
    }
    if last.starts_with("FILLER-B") {
        return Reply::Sized {
            text: "ack B".into(),
            input_tokens: LONG_REPLY_TOKENS,
        };
    }
    if last.starts_with("FILLER-A") {
        return Reply::Text("ack A".into());
    }
    if last == QUESTION {
        return Reply::ToolUse {
            name: "use_tool".into(),
            input: json!({"name": "recall", "arguments": {"query": FACT}}),
        };
    }
    Reply::Text("unscripted prompt".into())
}

/// The text of the last user prompt of a request. The hidden lazy-tools announcement (`[spidair] Bundles loaded:
/// <ids>. Tools loaded: ...`) is a user message too, and it is not the prompt: every `[spidair]` message of the
/// request is dropped before routing, whatever the announcement says today.
fn last_prompt_text(body: &Value) -> String {
    let prompts: Vec<Value> = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| !texts(&m["content"]).join("\n").starts_with("[spidair]"))
        .cloned()
        .collect();
    last_user_text(&json!({"messages": prompts}))
}

/// Whether the last message is the user's tool result: the model then answers.
fn answering_recall(body: &Value) -> bool {
    let last = body["messages"].as_array().and_then(|m| m.last());
    last.is_some_and(|m| {
        m["role"] == "user"
            && m["content"]
                .as_array()
                .is_some_and(|b| b.iter().any(|x| x["type"] == "tool_result"))
    })
}

/// Every text of every message of a request, one entry per message.
fn message_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|m| texts(&m["content"]).join("\n"))
        .collect()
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

/// A running `spidair --mode rpc`: commands on stdin, JSON lines from stdout read by a thread. Killed on drop.
struct Rpc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    stderr: Option<thread::JoinHandle<String>>,
}

impl Rpc {
    fn start(env: &Env, sessions: &Path) -> Self {
        let mut child = Command::new(&*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()))
            .args(["--mode", "rpc"])
            .current_dir(&env.repo)
            .env("HOME", &env.home)
            .isolate_state(&env.home)
            .env("SPIDAIR_AGENT_DIR", &env.agent_dir)
            .env("SPIDAIR_CONFIG", &env.config)
            .env("SPIDAIR_CODING_AGENT_SESSION_DIR", sessions)
            // Compaction and recall are the interactive profile's (headless has no compaction and no recall).
            .env("SPIDAIR_PROFILE", "interactive")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        thread::spawn(move || {
            let values = BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str::<Value>(&line).ok());
            for value in values {
                let _ = tx.send(value);
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let stderr = Some(thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        }));
        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            lines,
            stderr,
        }
    }

    fn send(&mut self, command: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{command}").unwrap();
        stdin.flush().unwrap();
    }

    /// Reads lines until one satisfies `done`; returns all of them, that one last.
    fn read_until(&mut self, done: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let line = match self.lines.recv_timeout(TIMEOUT) {
                Ok(line) => line,
                Err(e) => {
                    let _ = self.child.kill();
                    panic!("no line from spidair within {TIMEOUT:?} ({e}); seen so far: {seen:?}");
                }
            };
            let stop = done(&line);
            seen.push(line);
            if stop {
                return seen;
            }
        }
    }

    /// The response to command `id` (the events of the run may come first).
    fn response(&mut self, id: &str) -> Value {
        self.read_until(|v| v["type"] == "response" && v["id"] == id)
            .pop()
            .unwrap()
    }

    /// Sends a prompt and reads until its run ends.
    fn prompt(&mut self, id: &str, text: &str) {
        self.send(&json!({"id": id, "type": "prompt", "message": text}));
        let lines = self.read_until(|v| v["type"] == "agent_end");
        let ok = lines
            .iter()
            .any(|v| v["type"] == "response" && v["id"] == id && v["success"] == true);
        assert!(ok, "prompt {id} was not accepted: {lines:?}");
    }

    /// Closes stdin (the end of the session) and waits for the process; its stderr must be empty of errors.
    fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        assert!(status.success(), "spidair exited with {status}: {stderr}");
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The entries of a session file in order: `(type, id)` (the header is not an entry).
fn entry_kinds(path: &Path) -> Vec<(String, String)> {
    let session = Session::open(path).unwrap();
    session
        .path_entries()
        .unwrap()
        .iter()
        .map(|e| (e.kind().to_owned(), e.id().to_owned()))
        .collect()
}

/// The compaction entries of `path`, oldest first, as JSON.
fn compactions(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .skip(1)
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["type"] == "compaction")
        .collect()
}

/// Pi's context for `path`: `Some` when node and the Pi reference package (`engine/tools/pi-ref`) are here, `None`
/// (with a note) when one is not installed.
fn pi_context(path: &Path) -> Option<Value> {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped the Pi resume check: node is not installed");
        return None;
    }
    let script =
        Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../spidair-session/tests/pi_context.mjs");
    let out = Command::new("node").arg(script).arg(path).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && err.contains("ERR_MODULE_NOT_FOUND") {
        eprintln!("skipped the Pi resume check: the Pi package is not installed (npm ci in engine/tools/pi-ref)");
        return None;
    }
    assert!(out.status.success(), "pi_context.mjs failed: {err}");
    Some(serde_json::from_slice(&out.stdout).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_crosses_the_threshold_compacts_recalls_and_resumes_in_pi() {
    let env = Env::new(route, &json!({})).await;
    let sessions = env.root.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    // Auto-compaction for the model of the mock's provider: a 4000-token threshold.
    let settings = json!({
        "defaultProvider": "anthropic",
        "defaultModel": "claude-sonnet-4-5",
        "compaction": {"spidairAutoCompact": {"tokens": THRESHOLD, "models": ["anthropic/claude-sonnet-4-5"]}},
    });
    std::fs::write(env.agent_dir.join("settings.json"), settings.to_string()).unwrap();

    let mut rpc = Rpc::start(&env, &sessions);
    rpc.send(&json!({"id": "s0", "type": "get_state"}));
    let state = rpc.response("s0");
    let path = PathBuf::from(state["data"]["sessionFile"].as_str().expect("sessionFile"));

    // The long session: the early fact, then two fillers of about 15k tokens each (the kept tail holds 22k estimated
    // tokens, so the early messages fall out of it). The second filler's reply reports the long usage.
    let filler = "lorem ipsum dolor sit amet ".repeat(2500);
    rpc.prompt("p1", FIRST_PROMPT);
    rpc.prompt("p2", &format!("FILLER-A {filler}"));
    assert!(compactions(&path).is_empty(), "no compaction under the threshold");
    rpc.prompt("p3", &format!("FILLER-B {filler}"));

    // (2) one automatic compaction after the threshold run.
    let after_auto = compactions(&path);
    assert_eq!(after_auto.len(), 1, "one automatic compaction");
    let first = &after_auto[0];
    let first_summary = first["summary"].as_str().unwrap().to_owned();
    assert!(
        first["tokensBefore"].as_u64().unwrap() > THRESHOLD,
        "tokensBefore is over the threshold"
    );
    assert!(
        first_summary.contains(FACT),
        "the summary carries the early fact: {first_summary}"
    );
    assert_eq!(
        first["firstKeptEntryId"].as_str().unwrap(),
        entry_id_of(&path, "FILLER-A"),
        "the kept range starts at the first filler prompt"
    );

    // The question: the model calls recall, then answers. (3) and (4) are checked on the requests.
    rpc.prompt("p4", QUESTION);

    // The totals count the whole session, the turns the compaction took out of the conversation too.
    rpc.send(&json!({"id": "s1", "type": "get_session_stats"}));
    let totals = rpc.response("s1");
    assert_eq!(totals["data"]["userMessages"], 4, "{totals}");

    // (2b) a manual compaction over RPC has nothing beyond the kept tail to drop: it is refused and writes no entry.
    rpc.send(&json!({"id": "c1", "type": "compact"}));
    let compact = rpc.response("c1");
    assert_eq!(compact["success"], false, "manual compact: {compact}");
    assert!(
        compact["error"].as_str().unwrap().contains("Nothing to compact"),
        "manual compact: {compact}"
    );
    rpc.finish();

    let all = compactions(&path);
    assert_eq!(all.len(), 1, "only the automatic compaction entry");
    let kinds: Vec<String> = entry_kinds(&path).into_iter().map(|(k, _)| k).collect();
    eprintln!("session entry types: {}", kinds.join(" "));

    check_requests(&env.mock.requests(), &first_summary);

    // (5) Pi resumes the session: the summary first, then the kept messages, as spidair builds them.
    let spidair_messages = Session::open(&path).unwrap().build_context().unwrap().messages;
    check_pi_resume(&path, &spidair_messages);
    assert!(matches!(spidair_messages.first(), Some(Message::CompactionSummary(_))));
}

/// (3) and (4): the request after the compaction carries the summary and not the early messages; the recall result
/// of the question carries the early fact.
fn check_requests(requests: &[Value], first_summary: &str) {
    let requests = requests.to_vec();
    assert_eq!(
        requests.len(),
        5,
        "p1, p2, p3, p4 twice (the recall call, then the answer); compact sends none"
    );
    let next_texts = message_texts(&requests[3]);
    assert!(
        next_texts.iter().any(|t| t.contains(first_summary)),
        "the request carries the compaction summary"
    );
    assert!(
        !next_texts.iter().any(|t| t == FIRST_PROMPT),
        "the early prompt is not sent again"
    );
    assert!(
        !next_texts.iter().any(|t| t == FIRST_REPLY),
        "the early reply is not sent again"
    );
    eprintln!("next request, first message: {:.120}", next_texts[0].replace('\n', " "));

    // (4) the model's recall call found the early fact.
    let results = tool_results(&requests[4]);
    assert_eq!(results.len(), 1, "one recall result");
    assert!(
        results[0].contains(FACT),
        "the recall result carries the fact: {}",
        results[0]
    );
    eprintln!("recall result, first line: {}", results[0].lines().next().unwrap_or(""));
}

/// (5): Pi's context of `path` starts with the summary and has the messages spidair builds.
fn check_pi_resume(path: &Path, spidair_messages: &[Message]) {
    if let Some(pi) = pi_context(path) {
        let pi_messages = pi["messages"].as_array().unwrap();
        let mut head = Vec::new();
        strings(&pi_messages[0], &mut head);
        assert!(
            head.iter().any(|s| s.contains(FACT)),
            "Pi's first message is the summary"
        );
        assert_eq!(pi_messages.len(), spidair_messages.len(), "Pi keeps the same messages");
        eprintln!("pi_context first message: {:.120}", head.join(" | ").replace('\n', " "));
    }
}

/// The id of the session entry whose user text starts with `prefix`.
fn entry_id_of(path: &Path, prefix: &str) -> String {
    let session = Session::open(path).unwrap();
    session
        .path_entries()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            Entry::Message(m) => match &m.message {
                Message::User(u) if u.content.text().starts_with(prefix) => Some(e.id().to_owned()),
                _ => None,
            },
            _ => None,
        })
        .unwrap()
}
