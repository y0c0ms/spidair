//! Pi comparison: one command script, replayed against Pi's node RPC mode (`pi --mode rpc`) and against
//! `spidair --mode rpc`, each with its own mock Anthropic server. Both event streams are normalised (values reduced to
//! their JSON types, except the enum-like strings in `EXACT_KEYS`) and compared:
//!
//! - the event `type` sequence (responses left out) must match, except the `KNOWN_SEQ` types;
//! - the key sets and value types of each event and each response, paired in order, must match, except `KNOWN_DIFFS`;
//! - the response `command` and `success` sequence must match.
//!
//! Every listed difference must actually occur (a stale entry fails too). Run with
//! `cargo test -p spidair --test rpc_pi_compare -- --nocapture` to see both normalised streams and the diff.
//!
//! The test skips (prints `skipped: ...` and passes) when `node` is not on PATH or the Pi CLI is missing. The Pi CLI is
//! `$SPIDAIR_PI_CLI` when set; otherwise `node_modules/@earendil-works/pi-coding-agent/dist/cli.js` under the repo root,
//! else under `$HOME/projects/spidair-dev` (the operator checkout: worktrees have no `node_modules`). Its `bin` is
//! `dist/bundle/cli.js`, but `dist/cli.js` is the file Pi's own RPC client starts, so that one is used.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

/// How long any single read or process exit may take before the test fails.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The mock's answer to the prompt: the same text on both sides.
const MOCK_TEXT: &str = "hello back";
/// The key of the models.json provider on both sides. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model both catalogues have.
const MODEL: &str = "claude-sonnet-4-5";
/// Keys whose string values are compared as they are (protocol enums and the mock's text), not reduced to a type.
const EXACT_KEYS: &[&str] = &[
    "type",
    "command",
    "success",
    "role",
    "stopReason",
    "level",
    "levels",
    "disposition",
    "thinkingLevel",
    "steeringMode",
    "followUpMode",
    "isError",
    "aborted",
    "delta",
    "text",
    "toolName",
];

/// A kind of event (or message role) that one side emits and the other does not. `event` is the event key: the type,
/// `message_start(role)` / `message_end(role)` for messages, or `message_update(subtype)` for streaming events.
struct KnownSeq {
    side: &'static str,
    event: &'static str,
    reason: &'static str,
}

/// A key-set or value-type difference of paired events or responses. `kind` is `only-in-pi`, `only-in-spidair` or
/// `differs`; `label` is the event key (see `KnownSeq`), or `response:<command>` for a response.
struct KnownDiff {
    label: &'static str,
    kind: &'static str,
    path: &'static str,
    reason: &'static str,
}

/// Pi's messages of these roles are not in spidair's streams and are left out of the comparison (events and the
/// `messages` arrays of responses and `agent_end`). Each is counted and reported.
const PI_ONLY_ROLES: &[(&str, &str)] = &[(
    "system",
    "Pi sends a system message with the run context (sections, tool definitions) before each run; spidair does not",
)];

/// Event kinds one side emits and the other does not.
const KNOWN_SEQ: &[KnownSeq] = &[
    KnownSeq {
        side: "spidair",
        event: "message_update(usage)",
        reason: "spidair emits its own usage stream event; Pi attaches usage to each message_update instead",
    },
    KnownSeq {
        side: "pi",
        event: "thinking_level_changed",
        reason: "Pi emits thinking_level_changed after set_thinking_level; spidair emits no event for it",
    },
];

/// Key-set and value-type differences between the two sides that are expected. `path` covers the path and everything
/// below it (`usage` covers `usage.cost.input`); `[]` is an array item.
const KNOWN_DIFFS: &[KnownDiff] = &[
    KnownDiff {
        label: "agent_end",
        kind: "only-in-pi",
        path: "willRetry",
        reason: "Pi reports whether the run will be retried; spidair has no automatic retry",
    },
    KnownDiff {
        label: "message_start(assistant)",
        kind: "only-in-pi",
        path: "message.responseId",
        reason: "Pi's message_start carries the provider's response id and model; spidair's carries them only at message_end",
    },
    KnownDiff {
        label: "message_start(assistant)",
        kind: "only-in-pi",
        path: "message.responseModel",
        reason: "as message.responseId",
    },
    KnownDiff {
        label: "message_start(assistant)",
        kind: "only-in-pi",
        path: "message.usage.cacheWrite1h",
        reason: "Pi's placeholder usage has the full usage shape; spidair's has the six base counts",
    },
    KnownDiff {
        label: "message_start(assistant)",
        kind: "only-in-pi",
        path: "message.usage.cost.totalFromProvider",
        reason: "as message.usage.cacheWrite1h",
    },
    KnownDiff {
        label: "message_start(assistant)",
        kind: "only-in-spidair",
        path: "message.thinkingLevel",
        reason: "spidair's message_start carries the thinking level; Pi's message_start does not",
    },
    KnownDiff {
        label: "message_update(text_start)",
        kind: "only-in-pi",
        path: "usage",
        reason: "Pi puts the usage so far on every message_update; spidair puts it on its usage events only",
    },
    KnownDiff {
        label: "message_update(text_delta)",
        kind: "only-in-pi",
        path: "usage",
        reason: "as message_update(text_start)",
    },
    KnownDiff {
        label: "message_update(text_end)",
        kind: "only-in-pi",
        path: "usage",
        reason: "as message_update(text_start)",
    },
    KnownDiff {
        label: "message_update(text_end)",
        kind: "only-in-pi",
        path: "assistantMessageEvent.content",
        reason: "Pi's text_end carries the full text; spidair's text_end carries only the index",
    },
    KnownDiff {
        label: "response:get_session_stats",
        kind: "only-in-pi",
        path: "data.contextUsage",
        reason: "spidair has no context estimate, so no contextUsage (state.rs)",
    },
    KnownDiff {
        label: "response:get_state",
        kind: "differs",
        path: "data.steeringMode",
        reason: "Pi's default is one-at-a-time; spidair delivers steering messages all at once and reports \"all\" (state.rs)",
    },
];

/// One command of the script. `settle` reads on until `agent_settled` after the command's response.
struct Step {
    command: Value,
    settle: bool,
}

fn script() -> Vec<Step> {
    let step = |command: Value| Step { command, settle: false };
    // The level is set before the first prompt: after a request, a model whose effort is fixed refuses a change
    // (`fixed_effort_refusal`, a deliberate divergence from Pi, which applies it), and this case compares the shape of an
    // applied change. The refusal has its own tests in the rpc crate.
    vec![
        step(json!({"id": "1", "type": "get_state"})),
        step(json!({"id": "5", "type": "set_thinking_level", "level": "low"})),
        Step {
            command: json!({"id": "2", "type": "prompt", "message": "hi"}),
            settle: true,
        },
        step(json!({"id": "3", "type": "get_messages"})),
        step(json!({"id": "4", "type": "get_state"})),
        step(json!({"id": "6", "type": "get_available_thinking_levels"})),
        step(json!({"id": "7", "type": "get_last_assistant_text"})),
        step(json!({"id": "8", "type": "get_session_stats"})),
        step(json!({"id": "9", "type": "abort"})),
    ]
}

/// The Pi CLI to run, or `None` (skip). `SPIDAIR_PI_CLI`, when set, is the only candidate.
fn pi_cli() -> Option<PathBuf> {
    let rel = "tools/pi-ref/node_modules/@earendil-works/pi-coding-agent/dist/cli.js";
    if let Some(explicit) = std::env::var_os("SPIDAIR_PI_CLI") {
        let explicit = PathBuf::from(explicit);
        return explicit.is_file().then_some(explicit);
    }
    // The package dir at run time (nextest sets it; a Windows archive has its own path), else the build's.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into());
    let mut candidates = vec![Path::new(&manifest).join("../../").join(rel)];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("projects/spidair-dev/engine").join(rel));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// `node --version`, or `None` when node is not on PATH.
fn node_version() -> Option<String> {
    let out = Command::new("node").arg("--version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The `version` of the Pi package that owns `cli` (`dist/cli.js` lives two levels below the package root).
fn pi_version(cli: &Path) -> String {
    let pkg = cli.parent().and_then(Path::parent).unwrap().join("package.json");
    let text = std::fs::read_to_string(pkg).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    v["version"].as_str().unwrap_or("?").to_owned()
}

/// The directories of one side: its agent dir (models.json, settings.json), its cwd and its HOME. Removed on drop.
struct Dirs {
    _root: tempfile::TempDir,
    agent: PathBuf,
    cwd: PathBuf,
    home: PathBuf,
}

impl Dirs {
    /// A fresh set of directories with a models.json that points the built-in Anthropic provider at `base_url`.
    fn new(base_url: &str) -> Self {
        let root = tempfile::Builder::new().prefix("rpc-pi-compare").tempdir().unwrap();
        let (agent, cwd, home) = (
            root.path().join("agent"),
            root.path().join("cwd"),
            root.path().join("home"),
        );
        for dir in [&agent, &cwd, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let models = json!({"providers": {"anthropic": {"baseUrl": base_url, "apiKey": DUMMY_KEY}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self {
            _root: root,
            agent,
            cwd,
            home,
        }
    }

    /// Applies the directories and a hermetic environment to `cmd`: no inherited API keys, no network checks, and
    /// none of the caller's `PI_*`/`SPIDAIR_*` settings (run inside spidair, `PI_MODEL`, `PI_PROVIDER` and the agent
    /// dirs would point the child at the operator's real provider and credentials instead of the mock).
    fn apply(&self, cmd: &mut Command, agent_env: &str) {
        for (key, _) in std::env::vars_os() {
            let key_str = key.to_string_lossy();
            if is_inherited_setting(&key_str) {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(&self.cwd)
            .env(agent_env, &self.agent)
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env("PI_OFFLINE", "1")
            .env("PI_SKIP_VERSION_CHECK", "1")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
    }
}

/// What one side produced.
struct Side {
    name: &'static str,
    lines: Vec<Value>,
    exit: Option<i32>,
    stderr: String,
    requests: usize,
}

/// Reads stdout lines on a thread, so the driver can wait with a timeout.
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

fn next_line(rx: &Receiver<String>, waiting_for: &str) -> Value {
    match rx.recv_timeout(TIMEOUT) {
        Ok(line) => serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}")),
        Err(RecvTimeoutError::Timeout) => panic!("timed out after {TIMEOUT:?} waiting for {waiting_for}"),
        Err(RecvTimeoutError::Disconnected) => panic!("stdout closed while waiting for {waiting_for}"),
    }
}

/// Sends each step and reads its response (and `agent_settled` when the step asks for it).
fn drive(stdin: &mut ChildStdin, rx: &Receiver<String>, steps: &[Step]) -> Vec<Value> {
    let mut out = Vec::new();
    for step in steps {
        writeln!(stdin, "{}", step.command).unwrap();
        stdin.flush().unwrap();
        let id = step.command["id"].as_str().unwrap();
        let (mut replied, mut settled) = (false, !step.settle);
        while !(replied && settled) {
            let line = next_line(rx, &format!("the reply to {id}"));
            replied |= line["type"] == "response" && line["id"] == id;
            settled |= line["type"] == "agent_settled";
            out.push(line);
        }
    }
    out
}

/// Runs one side: starts `cmd`, replays the script, closes stdin and collects everything it printed.
fn run_side(name: &'static str, mut cmd: Command, mock: &MockAnthropic) -> Side {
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

    let mut lines = drive(&mut stdin, &rx, &script());
    drop(stdin);
    loop {
        match rx.recv_timeout(TIMEOUT) {
            Ok(line) => lines.push(serde_json::from_str(&line).unwrap()),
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
    Side {
        name,
        lines,
        exit,
        stderr: stderr.join().unwrap_or_default(),
        requests: mock.requests().len(),
    }
}

/// The normalised form of a value: the same shape, with scalars reduced to a type tag (`<string>`, `<number>`,
/// `<bool>`, `<null>`) unless their key is in `EXACT_KEYS`. Arrays keep one normalised entry per item.
fn normalise(v: &Value, key: &str) -> Value {
    match v {
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), normalise(x, k))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(|x| normalise(x, key)).collect()),
        Value::String(s) if EXACT_KEYS.contains(&key) => Value::String(s.clone()),
        Value::String(_) => json!("<string>"),
        Value::Number(_) => json!("<number>"),
        Value::Bool(_) => json!("<bool>"),
        Value::Null => json!("<null>"),
    }
}

/// Every path of a normalised value with its leaf (`a.b[].c` to `<string>`). Empty containers are leaves `{}` and `[]`.
fn flatten(v: &Value, path: &str, out: &mut BTreeMap<String, String>) {
    let join = |k: &str| {
        if path.is_empty() {
            k.to_owned()
        } else {
            format!("{path}.{k}")
        }
    };
    match v {
        Value::Object(m) if m.is_empty() => {
            out.insert(path.to_owned(), "{}".into());
        }
        Value::Object(m) => m.iter().for_each(|(k, x)| flatten(x, &join(k), out)),
        Value::Array(a) if a.is_empty() => {
            out.insert(path.to_owned(), "[]".into());
        }
        Value::Array(a) => a.iter().for_each(|x| flatten(x, &format!("{path}[]"), out)),
        Value::String(s) => {
            out.insert(path.to_owned(), s.clone());
        }
        other => {
            out.insert(path.to_owned(), other.to_string());
        }
    }
}

/// The key of an event for the comparison: its type, with the role of a message or the subtype of a streaming event.
fn event_key(line: &Value) -> String {
    let ty = line["type"].as_str().unwrap_or("?");
    match ty {
        "message_start" | "message_end" => format!("{ty}({})", line["message"]["role"].as_str().unwrap_or("?")),
        "message_update" => format!(
            "{ty}({})",
            line["assistantMessageEvent"]["type"].as_str().unwrap_or("?")
        ),
        _ => ty.to_owned(),
    }
}

/// The label of a line in the report: its event key, or `response:<command>`.
fn label(line: &Value) -> String {
    match line["type"].as_str() {
        Some("response") => format!("response:{}", line["command"].as_str().unwrap_or("?")),
        _ => event_key(line),
    }
}

/// What the comparison removed from one side, for the report.
#[derive(Default)]
struct Removed {
    events: BTreeMap<String, usize>,
    messages: BTreeMap<String, usize>,
}

/// The lines of a side that take part in the comparison: known-only events are dropped, and Pi-only message roles are
/// removed from events and from the `messages` arrays of responses and `agent_end`.
fn comparable(side: &Side) -> (Vec<Value>, Removed) {
    let mut removed = Removed::default();
    let mut out = Vec::new();
    for line in &side.lines {
        let key = event_key(line);
        if line["type"] != "response" && KNOWN_SEQ.iter().any(|k| k.side == side.name && k.event == key) {
            *removed.events.entry(key).or_default() += 1;
        } else if side.name == "pi" && is_pi_only_message(line) {
            let role = line["message"]["role"].as_str().unwrap_or("").to_owned();
            *removed.messages.entry(role).or_default() += 1;
        } else {
            let mut line = line.clone();
            if side.name == "pi" {
                filter_messages(&mut line, &mut removed.messages);
            }
            out.push(line);
        }
    }
    (out, removed)
}

/// A message event (`message_start` / `message_end`) of a Pi-only role.
fn is_pi_only_message(line: &Value) -> bool {
    let is_message_event = line["type"].as_str().is_some_and(|t| t.starts_with("message_"));
    let role = line["message"]["role"].as_str().unwrap_or("");
    is_message_event && PI_ONLY_ROLES.iter().any(|(r, _)| *r == role)
}

/// Removes Pi-only roles from a `messages` array found in a response (`data.messages`) or in `agent_end`.
fn filter_messages(line: &mut Value, removed: &mut BTreeMap<String, usize>) {
    let array = if line["type"] == "agent_end" {
        line.get_mut("messages")
    } else {
        line.get_mut("data").and_then(|d| d.get_mut("messages"))
    };
    let Some(Value::Array(items)) = array else {
        return;
    };
    items.retain(|m| {
        let role = m["role"].as_str().unwrap_or("");
        let drop = PI_ONLY_ROLES.iter().any(|(r, _)| *r == role);
        if drop {
            *removed.entry(role.to_owned()).or_default() += 1;
        }
        !drop
    });
}

/// True when the known difference `k` names the difference `d`: same label and kind, and the path is `k.path` or below.
fn covers(k: &KnownDiff, d: &Diff) -> bool {
    k.label == d.label
        && k.kind == d.kind
        && (d.path == k.path || d.path.strip_prefix(k.path).is_some_and(|rest| rest.starts_with('.')))
}

/// One difference between the paired lines of the two sides.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Diff {
    label: String,
    kind: &'static str,
    path: String,
    detail: String,
}

fn diffs_of(pi: &Value, sp: &Value, label: &str, out: &mut Vec<Diff>) {
    let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
    flatten(&normalise(pi, ""), "", &mut a);
    flatten(&normalise(sp, ""), "", &mut b);
    let paths: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    for path in paths {
        let (kind, detail) = match (a.get(path), b.get(path)) {
            (Some(_), None) => ("only-in-pi", String::new()),
            (None, Some(_)) => ("only-in-spidair", String::new()),
            (Some(x), Some(y)) if x != y => ("differs", format!("pi={x} spidair={y}")),
            _ => continue,
        };
        out.push(Diff {
            label: label.to_owned(),
            kind,
            path: path.clone(),
            detail,
        });
    }
}

/// Non-response lines of a side, as (label, line) pairs in order.
fn events_of(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|l| l["type"] != "response").collect()
}

fn responses_of(lines: &[Value]) -> Vec<&Value> {
    lines.iter().filter(|l| l["type"] == "response").collect()
}

/// The (command, success) pairs of the responses, in order.
fn commands_of(lines: &[Value]) -> Vec<(String, Value)> {
    responses_of(lines)
        .into_iter()
        .map(|l| (label(l), l["success"].clone()))
        .collect()
}

/// Prints one normalised line per protocol line, in order.
fn print_stream(side: &Side) {
    println!("--- normalised stream: {} ({} lines) ---", side.name, side.lines.len());
    for line in &side.lines {
        println!("{:<30} {}", label(line), normalise(line, ""));
    }
}

/// Stale allowlist entries: each known event, role or difference must occur, or the list is out of date.
fn stale_entries(pi: &Side, sp: &Side, diffs: &[Diff]) -> Vec<String> {
    let mut problems = Vec::new();
    for k in KNOWN_SEQ {
        let side = if k.side == "pi" { pi } else { sp };
        if !side
            .lines
            .iter()
            .any(|l| l["type"] != "response" && event_key(l) == k.event)
        {
            problems.push(format!("stale KNOWN_SEQ: {} does not emit {}", k.side, k.event));
        }
    }
    for (role, _) in PI_ONLY_ROLES {
        let in_list = |items: &Value| items.as_array().is_some_and(|a| a.iter().any(|m| m["role"] == *role));
        let seen = pi
            .lines
            .iter()
            .any(|l| l["message"]["role"] == *role || in_list(&l["messages"]) || in_list(&l["data"]["messages"]));
        if !seen {
            problems.push(format!("stale PI_ONLY_ROLES: pi sends no {role} message"));
        }
    }
    for k in KNOWN_DIFFS {
        if !diffs.iter().any(|d| covers(k, d)) {
            problems.push(format!(
                "stale KNOWN_DIFFS: {} {} {} not observed",
                k.label, k.kind, k.path
            ));
        }
    }
    problems
}

/// Prints every difference with the reason it is known, or `UNEXPECTED`. Returns how many were unexpected.
fn report_diffs(diffs: &[Diff]) -> usize {
    println!("\n--- differences ({}) ---", diffs.len());
    let mut unexpected = 0;
    for d in diffs {
        let reason = if let Some(k) = KNOWN_DIFFS.iter().find(|k| covers(k, d)) {
            k.reason
        } else {
            unexpected += 1;
            "UNEXPECTED"
        };
        println!("{:<30} {:<16} {} {} [{reason}]", d.label, d.kind, d.path, d.detail);
    }
    unexpected
}

/// Compares the two sides and returns the problems (empty when they match, allowlist included).
fn compare(pi: &Side, sp: &Side) -> Vec<String> {
    let mut problems = Vec::new();
    let ((pi_lines, pi_removed), (sp_lines, sp_removed)) = (comparable(pi), comparable(sp));
    println!(
        "\nremoved from pi (PI_ONLY_ROLES): events {:?}, messages {:?}",
        pi_removed.events, pi_removed.messages
    );
    for k in KNOWN_SEQ.iter().filter(|k| k.side == sp.name) {
        let n = sp_removed.events.get(k.event).copied().unwrap_or(0);
        println!("removed from {} (KNOWN_SEQ): {} x{n} ({})", sp.name, k.event, k.reason);
    }

    // 1. Event key sequences.
    let seq = |lines: &[Value]| events_of(lines).into_iter().map(event_key).collect::<Vec<_>>();
    let (pi_seq, sp_seq) = (seq(&pi_lines), seq(&sp_lines));
    println!("\npi       events: {}", pi_seq.join(" "));
    println!("spidair  events: {}", sp_seq.join(" "));
    if pi_seq != sp_seq {
        problems.push(format!(
            "event sequences differ:\n  pi:      {pi_seq:?}\n  spidair: {sp_seq:?}"
        ));
    }

    // 2. Key sets and value types of paired events and responses.
    let mut diffs = Vec::new();
    for (a, b) in events_of(&pi_lines).into_iter().zip(events_of(&sp_lines)) {
        diffs_of(a, b, &label(a), &mut diffs);
    }
    for (a, b) in responses_of(&pi_lines).into_iter().zip(responses_of(&sp_lines)) {
        diffs_of(a, b, &label(a), &mut diffs);
    }
    diffs.sort();

    // 3. Response commands and success flags (exact).
    let (pi_cmds, sp_cmds) = (commands_of(&pi_lines), commands_of(&sp_lines));
    if pi_cmds != sp_cmds {
        problems.push(format!(
            "response command/success sequences differ:\n  pi:      {pi_cmds:?}\n  spidair: {sp_cmds:?}"
        ));
    }

    let unexpected = report_diffs(&diffs);
    if unexpected > 0 {
        problems.push(format!(
            "{unexpected} unexpected difference(s), marked UNEXPECTED above"
        ));
    }
    problems.extend(stale_entries(pi, sp, &diffs));
    problems
}

/// Prints each side's stderr (first 2000 characters), when it wrote any.
fn print_stderr(side: &Side) {
    if !side.stderr.is_empty() {
        println!(
            "{} stderr:\n{}",
            side.name,
            side.stderr.chars().take(2000).collect::<String>()
        );
    }
}

#[test]
fn pi_and_spidair_event_shapes_match() {
    let Some(cli) = pi_cli() else {
        println!("skipped: Pi CLI not found (set SPIDAIR_PI_CLI, or run npm install in the operator checkout)");
        return;
    };
    let Some(node) = node_version() else {
        println!("skipped: node is not on PATH");
        return;
    };
    println!("pi: {} (node {node}), CLI {}", pi_version(&cli), cli.display());

    let rt = tokio::runtime::Runtime::new().unwrap();
    let pi_mock = rt.block_on(MockAnthropic::start(vec![Reply::Text(MOCK_TEXT.into())]));
    let sp_mock = rt.block_on(MockAnthropic::start(vec![Reply::Text(MOCK_TEXT.into())]));

    let pi_dirs = Dirs::new(&pi_mock.base_url());
    let mut pi_cmd = Command::new("node");
    pi_cmd.arg(&cli).args([
        "--mode",
        "rpc",
        "--no-session",
        "--offline",
        "--no-context-files",
        "--no-skills",
    ]);
    pi_dirs.apply(&mut pi_cmd, "PI_CODING_AGENT_DIR");
    let pi = run_side("pi", pi_cmd, &pi_mock);

    let sp_dirs = Dirs::new(&sp_mock.base_url());
    let bin = std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
    let mut sp_cmd = Command::new(bin);
    // Pi's full prompt and tool set: the interactive profile, not the headless one a piped rpc run resolves to.
    sp_cmd.args(["--mode", "rpc", "--no-session", "--no-context-files", "--no-skills"]);
    sp_cmd.env("SPIDAIR_PROFILE", "interactive");
    sp_dirs.apply(&mut sp_cmd, "SPIDAIR_AGENT_DIR");
    let sp = run_side("spidair", sp_cmd, &sp_mock);

    println!("requests to the mock: pi {}, spidair {}", pi.requests, sp.requests);
    println!(
        "mock script exhausted: pi {}, spidair {}",
        pi_mock.exhausted(),
        sp_mock.exhausted()
    );
    println!("exit: pi {:?}, spidair {:?}", pi.exit, sp.exit);
    print_stream(&pi);
    print_stream(&sp);

    let mut problems = compare(&pi, &sp);
    if pi.exit != Some(0) || sp.exit != Some(0) {
        problems.push(format!("exit codes: pi {:?}, spidair {:?}", pi.exit, sp.exit));
    }
    print_stderr(&pi);
    print_stderr(&sp);

    assert!(
        problems.is_empty(),
        "Pi and spidair RPC streams differ:\n{}",
        problems.join("\n")
    );
}

/// Settings a child must not inherit from the caller: harness settings and provider credentials.
fn is_inherited_setting(key: &str) -> bool {
    const PREFIXES: [&str; 2] = ["PI_", "SPIDAIR_"];
    const SUFFIXES: [&str; 4] = ["_API_KEY", "_OAUTH_TOKEN", "_AUTH_TOKEN", "_BASE_URL"];
    PREFIXES.iter().any(|p| key.starts_with(p)) || SUFFIXES.iter().any(|s| key.ends_with(s))
}
