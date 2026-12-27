//! The engine's tools end to end, against the real binary: `web_search` as a background job whose result reaches the
//! next request, the command guard blocking a recursive delete outside the working directory, secret redaction of
//! a tool result, and the `--tools` / `web-search.json` rules for the web tools. The model is the Anthropic mock
//! of `spidair-rpc` (scripted replies, recorded request bodies); `web_search` talks to a `SearXNG` wiremock.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// How long one child may take.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model.
const MODEL: &str = "claude-sonnet-4-5";
/// The secret the redaction test prints. Named like a secret, longer than the redactor's minimum.
const SECRET: &str = "fake-token-7f3a9c21";
/// The guard's text for `rm -rf` outside the working directory (`spidair_guard` rule `rm.recursive-force-outside-cwd`).
const RM_BLOCKED: &str = "Blocked by the command guard (rm.recursive-force-outside-cwd): rm -rf outside the working \
directory. Delete only paths inside it or /tmp.";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Temp dirs and the mocks for one test. The dirs live under the target tmp dir, not `/tmp`: the guard treats
/// `/tmp` as a place where recursive deletes are allowed.
struct Env {
    root: tempfile::TempDir,
    model: MockAnthropic,
    search: MockServer,
}

impl Env {
    /// Starts the model mock with the script `script(root)` gives (the root is known only here) and a `SearXNG` mock
    /// that answers `web_search` with two hits; writes an agent dir (models and settings) pointing at them, a working
    /// dir and a home dir.
    async fn new(script: impl FnOnce(&Path) -> Vec<Reply>) -> Self {
        // The compile-time CARGO_TARGET_TMPDIR names the build host's target dir; a nextest archive replayed on another
        // machine (CI's Windows partitions) has no such dir yet, so it is created first.
        let base = std::env::var("CARGO_TARGET_TMPDIR").unwrap_or_else(|_| env!("CARGO_TARGET_TMPDIR").to_owned());
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::Builder::new().prefix("tools-e2e").tempdir_in(&base).unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let model = MockAnthropic::start(script(root.path())).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": model.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();

        let search = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "htmd markdown"))
            .and(query_param("format", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "htmd: HTML to Markdown", "url": "https://github.com/letmutex/htmd",
                 "content": "An HTML to Markdown converter."},
                {"title": "Markdown in Rust", "url": "https://example.test/markdown-in-rust",
                 "content": "A guide."}
            ]})))
            .mount(&search)
            .await;
        Self { root, model, search }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// A child with the environment every test child gets: its own agent dir, home and cwd, the `SearXNG` mock, and
    /// no inherited key or config. `args` go before the piped stdio.
    fn spawn(&self, args: &[&str], env: &[(&str, &str)]) -> Child {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_SEARXNG_URL", self.search.uri())
            // No job grace: these tests follow a job from its receipt to its delivery, and the mock search answers
            // within the grace, which would make it a plain tool result.
            .env("SPIDAIR_JOB_GRACE_MS", "0")
            // The web tools are the interactive tool set; the headless profile offers four tools.
            .env("SPIDAIR_PROFILE", "interactive")
            .env_remove("SPIDAIR_CONFIG")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.spawn().unwrap()
    }

    /// Runs print mode with one prompt and returns (exit status, stdout, stderr).
    async fn print(&self, args: &[&str], env: &[(&str, &str)]) -> (ExitStatus, String, String) {
        let mut child = self.spawn(&[&["-p", "--no-session"], args].concat(), env);
        drop(child.stdin.take());
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status, text(&out.stdout), text(&out.stderr))
    }
}

/// #72: the restart variables a restart's engine was started with never reach its children. A print run started with all
/// of them carries on as an ordinary start: its bash command sees none of them, so a spidair the command starts (or any
/// child) cannot take itself for the restart and continue another session's run.
#[tokio::test(flavor = "multi_thread")]
async fn a_bash_command_of_a_restart_engine_sees_no_restart_variable() {
    let env = Env::new(|_| {
        vec![
            Reply::ToolUse {
                id: "toolu_env_1".into(),
                name: "bash".into(),
                input: json!({"command": "env | grep SPIDAIR_RESTART; echo end"}),
                then_text: "Checked.".into(),
            },
            Reply::Text("done".into()),
        ]
    })
    .await;
    let (status, _, stderr) = env
        .print(
            &["hi"],
            &[
                ("SPIDAIR_RESTARTED", "a7fd557c"),
                ("SPIDAIR_RESTART_TO", "b8ce668d"),
                ("SPIDAIR_RESTART_AGENT", "1"),
                ("SPIDAIR_RESTART_REASON", "the reason of another session"),
                ("SPIDAIR_RESTART_PREFLIGHT", "1.0"),
                ("SPIDAIR_RESTART_DRAFT", "a draft of another session"),
            ],
        )
        .await;
    assert!(status.success(), "{stderr}");
    let requests = env.model.requests();
    let (output, is_error) = tool_result(&requests[1], "toolu_env_1");
    assert!(!is_error, "{output}");
    assert!(output.contains("end"), "the command ran: {output}");
    assert!(
        !output.contains("SPIDAIR_RESTART"),
        "no restart variable reaches a child of the engine: {output}"
    );
    assert_eq!(
        all_text(&requests[0]).matches("another session").count(),
        0,
        "the reason of another session is not the run's instructions"
    );
}

/// The tool names offered in the first request.
fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

/// Every `text` string under `value`, in order, joined with newlines.
fn all_text(value: &Value) -> String {
    let mut out = Vec::new();
    collect_text(value, &mut out);
    out.join("\n")
}

fn collect_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(t)) = map.get("text") {
                out.push(t.clone());
            }
            map.values().for_each(|v| collect_text(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_text(v, out)),
        _ => {}
    }
}

/// The text and `is_error` of the tool result for `tool_use_id` in one request.
fn tool_result(request: &Value, tool_use_id: &str) -> (String, bool) {
    let block = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == tool_use_id)
        .unwrap_or_else(|| panic!("no tool_result {tool_use_id} in {request}"));
    let text = match &block["content"] {
        Value::String(s) => s.clone(),
        other => all_text(other),
    };
    (text, block["is_error"].as_bool().unwrap())
}

/// The user messages of one request whose text contains `needle`.
fn messages_with(request: &Value, needle: &str) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(all_text)
        .filter(|t| t.contains(needle))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn first_request_keeps_the_web_tools_and_job_dormant() {
    // The web bundle loads when a prompt names it (see web_search_runs_as_a_job...); until then only the core tools
    // and the entry points are declared. `job` is a dormant bundle of its own too (Rust's bash has no
    // auto-background threshold, so only an explicit `background: true` starts a job).
    let env = Env::new(|_| vec![Reply::Text("ok".into())]).await;
    let (status, stdout, stderr) = env.print(&["hi"], &[]).await;
    assert!(status.success(), "{stderr}");
    assert_eq!(stdout, "ok\n");
    let requests = env.model.requests();
    assert_eq!(requests.len(), 1);
    let names = tool_names(&requests[0]);
    for t in ["web_search", "fetch_content", "get_search_content", "job"] {
        assert!(!names.contains(&t.to_owned()), "{t} must stay dormant: {names:?}");
    }
    for t in ["bash", "read", "tool_search", "enable_tools"] {
        assert!(names.contains(&t.to_owned()), "{t} missing from {names:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn web_search_runs_as_a_job_and_its_result_reaches_the_next_request() {
    // Line mode: the agent stays up after the run, so a job that finishes later starts a new run and still delivers.
    // (Print mode ends and shuts down after its run, which cancels a job still running.)
    let env = Env::new(|_| {
        vec![
            // The web bundle is loaded by the prompt; a dispatcher-mode model calls its tool through `use_tool`.
            Reply::ToolUse {
                id: "toolu_web_1".into(),
                name: "use_tool".into(),
                input: json!({"name": "web_search", "arguments": {"query": "htmd markdown"}}),
                then_text: "Searching.".into(),
            },
            Reply::Text("Here is what I found.".into()),
        ]
    })
    .await;
    let mut child = env.spawn(&[], &[]);
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"search the web for an html to markdown crate\n")
        .await
        .unwrap();
    // Quit once a request carries the job result. The job may finish before the model is called again (its result
    // then rides in that request) or while the agent is idle (it then starts a new run): either way one request has it.
    let started = Instant::now();
    while !env
        .model
        .requests()
        .iter()
        .any(|r| !messages_with(r, "Background job ").is_empty())
    {
        assert!(
            started.elapsed() < TIMEOUT,
            "no request with the job result: {:?}",
            env.model.requests().len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stdin.write_all(b"/quit\n").await.unwrap();
    drop(stdin);
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");

    let requests = env.model.requests();
    // The prompt named the web bundle. A dispatcher-mode model (not native) gets it through `use_tool`: the loaded
    // tools are declared only after a compaction, so no request names `web_search`.
    for request in &requests {
        let names = tool_names(request);
        assert!(!names.contains(&"web_search".to_owned()), "{names:?}");
    }
    assert!(tool_names(&requests[1]).contains(&"use_tool".to_owned()));
    // The receipt: the call ends at once with the job's id and the delivery hint.
    let (receipt, is_error) = tool_result(&requests[1], "toolu_web_1");
    assert!(!is_error, "{receipt}");
    assert!(receipt.contains("[background job "), "{receipt}");
    assert!(receipt.contains("the result arrives as a message"), "{receipt}");
    // The job result: the header of the delivery, then the hits (titles and URLs).
    let delivered: Vec<String> = requests
        .iter()
        .flat_map(|r| messages_with(r, "Background job "))
        .collect();
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    assert_eq!(env.search.received_requests().await.unwrap().len(), 1);
    let text = &delivered[0];
    // The job is labelled with the tool the model called: `use_tool` (the dispatcher path) runs `web_search` inside
    // it. The raw call id is not in the text the model reads, and the result starts on its own line.
    assert!(text.contains("(use_tool) done:\n"), "{text}");
    assert!(!text.contains("toolu_web_1"), "{text}");
    assert!(text.contains("htmd: HTML to Markdown"), "{text}");
    assert!(text.contains("https://github.com/letmutex/htmd"), "{text}");
    assert!(text.contains("https://example.test/markdown-in-rust"), "{text}");
    assert!(text.contains("Results for \"htmd markdown\" (searxng"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn guard_blocks_rm_outside_the_cwd_and_the_sentinel_survives() {
    // The sentinel is outside the cwd and outside /tmp: the guard must block the delete.
    let env = Env::new(|root| {
        let command = format!("rm -rf {}", root.join("sentinel").display());
        vec![
            Reply::ToolUse {
                id: "toolu_rm_1".into(),
                name: "bash".into(),
                input: json!({"command": command}),
                then_text: "I could not delete it.".into(),
            },
            Reply::Text("unused".into()),
        ]
    })
    .await;
    let sentinel = env.path("sentinel");
    std::fs::create_dir_all(sentinel.join("keep")).unwrap();
    std::fs::write(sentinel.join("keep/data.txt"), "precious").unwrap();

    let (status, stdout, stderr) = env.print(&["delete the sentinel"], &[]).await;
    assert!(status.success(), "{stderr}");
    assert_eq!(stdout, "I could not delete it.\n");
    let requests = env.model.requests();
    let (text, is_error) = tool_result(&requests[1], "toolu_rm_1");
    assert!(is_error);
    assert_eq!(text, RM_BLOCKED);
    assert_eq!(
        std::fs::read_to_string(sentinel.join("keep/data.txt")).unwrap(),
        "precious"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_in_a_tool_result_is_redacted_before_the_model_sees_it() {
    let env = Env::new(|_| {
        vec![
            Reply::ToolUse {
                id: "toolu_env_1".into(),
                name: "bash".into(),
                input: json!({"command": "printf '%s\\n' \"$FAKE_API_TOKEN\""}),
                then_text: "The token is redacted.".into(),
            },
            Reply::Text("unused".into()),
        ]
    })
    .await;
    let (status, stdout, stderr) = env.print(&["print the token"], &[("FAKE_API_TOKEN", SECRET)]).await;
    assert!(status.success(), "{stderr}");
    assert!(
        !stdout.contains(SECRET) && !stderr.contains(SECRET),
        "secret printed: {stdout}{stderr}"
    );
    let requests = env.model.requests();
    let (text, is_error) = tool_result(&requests[1], "toolu_env_1");
    assert!(!is_error);
    assert_eq!(text, "[REDACTED:FAKE_API_TOKEN]\n");
    assert!(!requests[1].to_string().contains(SECRET), "secret in the next request");
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_flag_removes_the_web_tools() {
    let env = Env::new(|_| vec![Reply::Text("ok".into())]).await;
    let (status, _, stderr) = env.print(&["--tools", "read", "hi"], &[]).await;
    assert!(status.success(), "{stderr}");
    let requests = env.model.requests();
    assert_eq!(tool_names(&requests[0]), ["read"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_activation_off_removes_the_web_tools_and_leaves_job_dormant() {
    // The web tools are dormant anyway, so the prompt names the web bundle and the model calls one of its tools.
    let env = Env::new(|_| {
        vec![
            Reply::ToolUse {
                id: "toolu_web_1".into(),
                name: "use_tool".into(),
                input: json!({"name": "web_search", "arguments": {"query": "htmd markdown"}}),
                then_text: "No web tool.".into(),
            },
            Reply::Text("unused".into()),
        ]
    })
    .await;
    std::fs::write(env.path("agent/web-search.json"), r#"{"toolActivation":"off"}"#).unwrap();
    let (status, _, stderr) = env.print(&["search the web for an html to markdown crate"], &[]).await;
    assert!(status.success(), "{stderr}");
    let requests = env.model.requests();
    let (refusal, is_error) = tool_result(&requests[1], "toolu_web_1");
    assert!(is_error, "web_search ran: {refusal}");
    assert!(refusal.starts_with("\"web_search\" is not a loaded tool"), "{refusal}");
    let names = tool_names(&requests[0]);
    assert!(
        !names.contains(&"web_search".to_owned()) && !names.contains(&"fetch_content".to_owned()),
        "{names:?}"
    );
    // `job` is not a core tool either: it rides a dormant bundle in a run with a registry.
    assert!(!names.contains(&"job".to_owned()), "{names:?}");
    assert!(names.contains(&"bash".to_owned()), "{names:?}");
}
