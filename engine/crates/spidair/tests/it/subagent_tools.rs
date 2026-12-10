//! `--tools` accepts the subagent names (`subagent`, `contact_supervisor`, `job`) in every mode and refuses unknown
//! names. Rpc mode with stdin closed: the tool list is checked at startup and the process ends at once.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::json;

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Runs `spidair --mode rpc --no-session --tools <tools>` with an agent dir whose provider needs no network, stdin
/// closed.
fn run_with_tools(tools: &str) -> Output {
    let root = tempfile::tempdir().unwrap();
    let agent = root.path().join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    let models = json!({"providers": {"mock": {"baseUrl": "http://127.0.0.1:9/v1", "api": "openai-completions",
        "apiKey": "mock-key-not-a-secret", "models": [{"id": "m", "name": "Mock"}]}}});
    std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
    std::fs::write(
        agent.join("settings.json"),
        json!({"defaultProvider": "mock", "defaultModel": "m"}).to_string(),
    )
    .unwrap();
    Command::new(bin())
        .args(["--mode", "rpc", "--no-session", "--tools", tools])
        .env("SPIDAIR_AGENT_DIR", &agent)
        .env("HOME", root.path())
        .isolate_state(root.path())
        .current_dir(root.path())
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        // Pinned to a missing file: the flat defaults, whatever config the binary's location would find.
        .env("SPIDAIR_CONFIG", root.path().join("no-config.json"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn subagent_and_read_are_accepted() {
    let out = run_with_tools("subagent,read");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn contact_supervisor_is_accepted() {
    let out = run_with_tools("contact_supervisor");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn job_is_accepted() {
    let out = run_with_tools("job");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn bogus_name_exits_1_and_says_so() {
    let out = run_with_tools("bogus");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unknown tool in --tools: bogus"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
