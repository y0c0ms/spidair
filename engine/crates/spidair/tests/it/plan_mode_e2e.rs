//! Plan mode end to end against the real binary (rpc mode, one process, the Anthropic mock routing by request). The model
//! is `claude-haiku-5-5`, which declares tools mid-conversation (native): the model loads the plan bundle with
//! `enable_tools` while planning, and `propose_plan` is declared on the next request as a tool addition, so the
//! request's tool list (the cached prefix) does not change. The plan's approval is answered by the rpc mode's headless
//! approver, so the result says the plan was recorded and plan mode stays on.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

use crate::support::mock as loop_mock;

/// How long the child may take for the run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The built-in model that declares tools mid-conversation (native).
const MODEL: &str = "claude-haiku-5-5";
/// Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The plan the model proposes. Its prompt names no bundle, so only the model's own `enable_tools` call loads the plan.
const PLAN: &str = "1. Read the migration files.\n2. Add the column in migrate.rs.\n3. Run the migration tests.";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The mock's route: `enable_tools` for the plan bundle, then `propose_plan` through its name, then the text that
/// ends the run (the plan's answer is in the request after the proposal).
fn plan_route(body: &Value) -> loop_mock::Reply {
    match loop_mock::tool_results(body).len() {
        0 => loop_mock::Reply::ToolUse {
            name: "propose_plan".to_owned(),
            input: json!({"plan": PLAN}),
        },
        _ => loop_mock::Reply::Text("Plan recorded.".to_owned()),
    }
}

/// The tools a request declares at its top level (the cached tool list), in order.
fn declared(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["defer_loading"] != Value::Bool(true))
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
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

/// Runs rpc mode with `--plan` against the route, sends one prompt, and returns the requests the mock recorded.
async fn plan_run(prompt: &str) -> Vec<Value> {
    let root = tempfile::Builder::new().prefix("plan-mode-e2e").tempdir().unwrap();
    for dir in ["agent", "cwd", "home"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    let mock = loop_mock::Mock::start(plan_route).await;
    let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
    std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
    std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
    let mut child = Command::new(bin())
        .args(["--mode", "rpc", "--no-session", "--plan"])
        .current_dir(root.path().join("cwd"))
        .env("SPIDAIR_AGENT_DIR", root.path().join("agent"))
        .env("HOME", root.path().join("home"))
        .isolate_state(&root.path().join("home"))
        .env("SPIDAIR_CONFIG", root.path().join("no-config.json"))
        .env("SPIDAIR_PROFILE", "interactive")
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = format!("{}\n", json!({"type": "prompt", "message": prompt}));
    stdin.write_all(line.as_bytes()).await.unwrap();
    tokio::time::timeout(TIMEOUT, wait_settled(&mut lines)).await.unwrap();
    drop(stdin);
    let status = child.wait().await.unwrap();
    assert!(status.success(), "exit {status:?}");
    mock.requests()
}

#[tokio::test]
async fn in_plan_mode_propose_plan_is_declared_from_the_first_request() {
    // Started with --plan: propose_plan is declared at once (no load), so the model proposes straight away. The plan gate
    // lets it through (it is a plan tool), and headless nobody answers, so the plan is recorded and plan mode stays on.
    let requests = plan_run("sketch the migration").await;
    assert_eq!(requests.len(), 2, "propose_plan, then the answer: {requests:?}");
    assert!(
        declared(&requests[0]).contains(&"propose_plan".to_owned()),
        "{:?}",
        declared(&requests[0])
    );
    // The declared list (the cached prefix) is the same in every request: nothing is added mid-session.
    assert_eq!(
        declared(&requests[1]),
        declared(&requests[0]),
        "the declared tool list does not change"
    );
    let answered = loop_mock::tool_results(&requests[1]);
    assert!(
        answered
            .iter()
            .any(|r| r == "no approver available: plan recorded, plan mode stays on"),
        "{answered:?}"
    );
}
