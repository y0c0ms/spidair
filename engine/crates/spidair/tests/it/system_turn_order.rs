//! A request the API refuses with a 400 is logged to `spidair.log` with its error text, the role of each message (`role[i]`)
//! and the start of the body, redacted. The mock answers the 400; the process is a print run on a fresh session, as a
//! resumed session's first request is (the line names no session: the same record covers both).

#![allow(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::json;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::process::Command;

use crate::support::IsolateState;

/// The fake key the binary sees as a secret-named variable, and the prompt repeats: it must not reach the log.
const FAKE_KEY: &str = "FAKE_SYSORDER_KEY_0001";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

#[tokio::test]
async fn a_refused_request_is_logged_with_its_roles_and_a_redacted_body() {
    let refusal = json!({"type": "error", "error": {
        "type": "invalid_request_error",
        "message": "messages.1: role 'system' must follow a 'user' message or an 'assistant' message",
    }});
    let mock = MockAnthropic::start(vec![Reply::Error {
        status: 400,
        body: refusal.to_string(),
    }])
    .await;
    let root = tempfile::Builder::new().prefix("refusal-log").tempdir().unwrap();
    for dir in ["agent", "cwd", "home"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": "mock-key-not-a-secret"}}});
    std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
    std::fs::write(
        root.path().join("agent/settings.json"),
        json!({"defaultProvider": "anthropic", "defaultModel": "claude-opus-5-5"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        root.path().join("agent/spidair-local.json"),
        r#"{"browser":"/nonexistent/chromium-for-tests"}"#,
    )
    .unwrap();
    let out = Command::new(bin())
        .arg("--session")
        .arg(root.path().join("session.jsonl"))
        .args([
            "--model",
            "anthropic/claude-opus-5-5",
            "-p",
            &format!("hello, the key is {FAKE_KEY}"),
        ])
        .current_dir(root.path().join("cwd"))
        .env("SPIDAIR_AGENT_DIR", root.path().join("agent"))
        .env("HOME", root.path().join("home"))
        .isolate_state(&root.path().join("home"))
        .env("SPIDAIR_CONFIG", root.path().join("no-config.json"))
        .env("SPIDAIR_PROFILE", "interactive")
        .env("SPIDAIR_SEARXNG_URL", "http://127.0.0.1:9")
        .env("SPIDAIR_FAKE_API_KEY", FAKE_KEY)
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!out.status.success(), "the refusal fails the run: {out:?}");
    let log = std::fs::read_to_string(root.path().join("agent/spidair.log")).unwrap();
    let line = log
        .lines()
        .find(|line| line.contains("request refused (400):"))
        .unwrap_or_else(|| panic!("no refusal line in spidair.log:\n{log}"));
    assert!(
        line.contains("role 'system' must follow"),
        "the API's error text: {line}"
    );
    assert!(line.contains("| roles: role[0]=user"), "the roles by index: {line}");
    assert!(line.contains("| body ("), "the body's size: {line}");
    assert!(!line.contains(FAKE_KEY), "the secret is redacted: {line}");
    assert!(
        line.contains("[REDACTED:SPIDAIR_FAKE_API_KEY]"),
        "the redaction names it: {line}"
    );
}
