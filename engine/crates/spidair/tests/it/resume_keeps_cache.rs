//! A resumed session keeps the prompt cache (docs/engine/changes/2026-12-11-resume-keeps-cache.md). Each step is a new process
//! on one session file, against the real binary and the Anthropic mock, which checks every request against the one before
//! it (the mock is one session here: no `new_session`). A lazy bundle loaded in one process must be declared where the
//! first process put it in the next one, with a compaction in between too. Only the first request after a compaction may
//! move the prefix, and it is declared.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

/// How long the child may take for a run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in model that declares tools mid-conversation (native), as in the lazy tools tests.
const MODEL: &str = "claude-haiku-5-5";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The mock and the agent dir of one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Env {
    async fn new(script: Vec<Reply>) -> Self {
        let root = tempfile::Builder::new().prefix("resume-cache-e2e").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        std::fs::write(
            root.path().join("agent/spidair-local.json"),
            r#"{"browser":"/nonexistent/chromium-for-tests"}"#,
        )
        .unwrap();
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// The command of the binary with the test's agent dir, home and profile, on `session`.
    fn command(&self, session: &Path) -> Command {
        let mut cmd = Command::new(bin());
        cmd.arg("--session")
            .arg(session)
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            .env("SPIDAIR_PROFILE", "interactive")
            .env("SPIDAIR_SEARXNG_URL", "http://127.0.0.1:9")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        cmd
    }

    /// One print run (a new process) on `session`: the prompt is answered, then the process exits.
    async fn print_run(&self, session: &Path, prompt: &str) {
        let out = self
            .command(session)
            .args(["-p", prompt])
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// One rpc process on `session`: `steps` are sent in order (a prompt waits for `agent_settled`, a compaction for its
    /// response), and `between` runs after each step, so the test can declare a bust before the next one.
    async fn rpc(&self, session: &Path, steps: Vec<RpcStep>, mut between: impl FnMut(usize)) {
        let mut child = self
            .command(session)
            .args(["--mode", "rpc"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for (index, step) in steps.into_iter().enumerate() {
            match step {
                RpcStep::Prompt(text) => send_prompt(&mut stdin, &mut lines, &text).await,
                RpcStep::Compact => send_compact(&mut stdin, &mut lines).await,
            }
            between(index);
        }
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
    }
}

/// One step of an rpc process.
enum RpcStep {
    Prompt(String),
    Compact,
}

/// Reads protocol lines until `agent_settled`. A failed response on the way fails the test.
async fn wait_settled<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) {
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(
            v["type"] != "response" || v["success"] != false,
            "prompt failed: {line}"
        );
        if v["type"] == "agent_settled" {
            return;
        }
    }
    panic!("stdout ended before agent_settled");
}

/// Sends one prompt and waits until its run settles (and any run an extension starts when this one settles).
async fn send_prompt<R: AsyncBufRead + Unpin>(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut Lines<R>,
    text: &str,
) {
    let line = format!("{}\n", json!({"type": "prompt", "message": text}));
    stdin.write_all(line.as_bytes()).await.unwrap();
    tokio::time::timeout(TIMEOUT, wait_settled(lines)).await.unwrap();
    while let Ok(Ok(Some(_))) = tokio::time::timeout(Duration::from_millis(1500), lines.next_line()).await {}
}

/// Sends the compaction and checks its response.
async fn send_compact<R: AsyncBufRead + Unpin>(stdin: &mut tokio::process::ChildStdin, lines: &mut Lines<R>) {
    let line = format!("{}\n", json!({"id": "c1", "type": "compact"}));
    stdin.write_all(line.as_bytes()).await.unwrap();
    let response = tokio::time::timeout(TIMEOUT, wait_response(lines, "c1")).await.unwrap();
    assert_eq!(response["success"], true, "compact: {response}");
}

/// Reads protocol lines until the response to `id`.
async fn wait_response<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>, id: &str) -> Value {
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["type"] == "response" && v["id"] == id {
            return v;
        }
    }
    panic!("stdout ended before the response to {id}");
}

/// The script's first reply: `enable_tools` loads the web bundle, then the model answers.
fn load_web(then: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_enable".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "web"}),
        then_text: then.into(),
    }
}

#[tokio::test]
async fn a_resumed_session_keeps_the_bundle_it_loaded_in_place() {
    // Run 1 loads the web bundle; runs 2 and 3 are new processes on the same session. Neither declares a tool move: the
    // mock fails the test on any request that moves the prefix without a declaration.
    let env = Env::new(vec![
        load_web("loaded"),
        Reply::Text("two".into()),
        Reply::Text("three".into()),
    ])
    .await;
    let session = env.path("session.jsonl");
    env.print_run(&session, "hi").await;
    env.print_run(&session, "again").await;
    env.print_run(&session, "more").await;
    assert_eq!(
        env.mock.requests().len(),
        4,
        "run 1: the load and its reply; runs 2 and 3: one request each"
    );
}

#[tokio::test]
async fn a_resume_after_a_compaction_keeps_the_bundle_in_place() {
    // One rpc process loads the web bundle, compacts, and answers two turns after the compaction. Its first request after
    // the compaction is the one declared move. A new process (print run) then resumes the session: its first request must
    // not move the prefix, although the first process had the loaded tool as a mid-conversation addition.
    // The compaction keeps a tail of 22,000 estimated tokens: the conversation must be longer than that before it.
    let large = "lorem ipsum dolor sit amet ".repeat(1000);
    let mut script = vec![load_web("loaded")];
    script.extend((0..6).map(|n| Reply::Text(format!("reply {n}"))));
    let env = Env::new(script).await;
    let session = env.path("session.jsonl");
    let mock = &env.mock;
    env.rpc(
        &session,
        vec![
            RpcStep::Prompt("enable the web tools".into()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Compact,
            RpcStep::Prompt("after the compaction".into()),
            RpcStep::Prompt("keep going".into()),
        ],
        |index| {
            if index == 5 {
                mock.expect_bust("compaction");
            }
        },
    )
    .await;
    env.print_run(&session, "again").await;
    assert_eq!(
        env.mock.requests().len(),
        9,
        "the load and its reply; four turns; two after the compaction; the resumed run"
    );
}

/// The `enable_tools` declaration of one request, as the provider sent it (its menu is part of the cached tool list).
fn enable_tools_declaration(request: &Value) -> Value {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "enable_tools")
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn the_enable_tools_menu_is_the_same_in_rpc_and_print_mode() {
    // The same bundles in every mode: an rpc run and a print run (each on its own session file, declared as a new
    // conversation) send byte-identical `enable_tools` declarations.
    let env = Env::new(vec![Reply::Text("rpc".into()), Reply::Text("print".into())]).await;
    env.rpc(&env.path("rpc.jsonl"), vec![RpcStep::Prompt("hi".into())], |_| {})
        .await;
    env.mock.new_session();
    env.print_run(&env.path("print.jsonl"), "hi").await;
    let requests = env.mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        enable_tools_declaration(&requests[0]),
        enable_tools_declaration(&requests[1]),
        "the menu differs between rpc and print mode"
    );
}

#[tokio::test]
async fn a_bundle_the_mode_cannot_serve_is_refused_with_its_reason() {
    // Print mode has no terminal to ask on: loading the `ask_user` bundle is a tool error that says so.
    let env = Env::new(vec![Reply::ToolUse {
        id: "toolu_ask".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "ask_user"}),
        then_text: "refused".into(),
    }])
    .await;
    env.print_run(&env.path("session.jsonl"), "ask me something").await;
    let requests = env.mock.requests();
    let answer = requests[1]["messages"].to_string();
    assert!(
        answer.contains("ask_user is not available in print mode"),
        "the refusal names the bundle and the mode: {answer}"
    );
}

/// A JSON value without its `cache_control` markers: the markers move to the newest block on every request, so they are
/// not part of the prompt the cache reads.
fn without_cache_control(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), without_cache_control(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_cache_control).collect()),
        other => other.clone(),
    }
}

/// The text inside `<tag>` … `</tag>` of a system prompt (one line, as the engine writes its working directory and date).
fn tagged<'a>(text: &'a str, tag: &str) -> &'a str {
    text.split(&format!("<{tag}>\n"))
        .nth(1)
        .and_then(|rest| rest.split(&format!("\n</{tag}>")).next())
        .unwrap()
}

/// `value` with every string's `from` replaced by `to` (the strings only: the JSON stays well formed for any path).
fn replace_in_strings(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(from, to)),
        Value::Array(items) => Value::Array(items.iter().map(|item| replace_in_strings(item, from, to)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), replace_in_strings(item, from, to)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `value` as the same machine would send it: the bash tool names `rg` among its searches when ripgrep is installed
/// (`ls, rg, find`) and `grep` otherwise. That text is the machine's, not the resume's, so both are read as `grep`.
fn machine_neutral(value: &Value) -> Value {
    replace_in_strings(value, "ls, rg, find", "ls, grep, find")
}

#[tokio::test]
async fn a_session_written_by_origin_main_keeps_its_prefix() {
    // The fixture is a session file and the last request that origin/main's build (7b3a9a5f, before this change) sent for
    // it: one print run that loaded the web bundle with enable_tools. A new process resumes that file: its first request
    // must keep the system prompt, the tool list and the messages of the saved request as a prefix.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/fixtures/origin-main");
    let env = Env::new(vec![Reply::Text("resumed".into())]).await;
    let session = env.path("session.jsonl");
    std::fs::copy(fixture.join("session.jsonl"), &session).unwrap();
    env.print_run(&session, "again").await;
    let requests = env.mock.requests();
    // The saved request names the working directory of the run that wrote it (in the system prompt): this run's is another
    // temporary directory, so that path is replaced before the comparison.
    let saved_text = std::fs::read_to_string(fixture.join("last_request.json")).unwrap();
    let parsed: Value = serde_json::from_str(&saved_text).unwrap();
    let saved_system = parsed["system"][0]["text"].as_str().unwrap();
    let now_system = requests[0]["system"][0]["text"].as_str().unwrap();
    // The working directory and the date are this run's: the saved request's are replaced by this run's.
    let mut saved = parsed.clone();
    for tag in ["cwd", "date"] {
        let (was, now) = (tagged(saved_system, tag), tagged(now_system, tag));
        saved = replace_in_strings(&saved, was, now);
    }
    let saved = machine_neutral(&saved);
    let first = machine_neutral(&requests[0]);
    let first = &first;
    assert_eq!(
        without_cache_control(&first["system"]),
        without_cache_control(&saved["system"]),
        "the system prompt"
    );
    // The menu is the one deliberate difference: origin/main's print run had no `ask_user` line (the bundle was absent in
    // print mode), this build lists it in every mode, so the menu is the same in rpc, print and interactive. Its other
    // lines and schema are as saved, and every other tool is as saved.
    let menu = |tools: &Value| -> Value {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "enable_tools")
            .unwrap()
            .clone()
    };
    let (old_menu, new_menu) = (menu(&saved["tools"]), menu(&first["tools"]));
    let without_ask_user: String = new_menu["description"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("- ask_user ("))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        without_ask_user,
        old_menu["description"].as_str().unwrap(),
        "the menu's other lines"
    );
    // The bundle enum lists `ask_user` too, for the same reason.
    let mut schema = without_cache_control(&new_menu["input_schema"]);
    if let Some(ids) = schema["properties"]["bundle"]["enum"].as_array_mut() {
        ids.retain(|id| id != "ask_user");
    }
    assert_eq!(
        schema,
        without_cache_control(&old_menu["input_schema"]),
        "the menu's bundle enum"
    );
    let others = |tools: &Value| -> Vec<Value> {
        tools
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| tool["name"] != "enable_tools")
            .map(without_cache_control)
            .collect()
    };
    assert_eq!(others(&first["tools"]), others(&saved["tools"]), "the other tools");
    let saved_messages = saved["messages"].as_array().unwrap();
    let messages = first["messages"].as_array().unwrap();
    assert!(
        messages.len() > saved_messages.len(),
        "the resumed request adds the new prompt"
    );
    for (index, (old, new)) in saved_messages.iter().zip(messages).enumerate() {
        assert_eq!(
            without_cache_control(old),
            without_cache_control(new),
            "message {index} of origin/main's last request"
        );
    }
}
