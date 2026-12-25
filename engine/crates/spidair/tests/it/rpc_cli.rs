//! `spidair --mode rpc` as a process: JSON lines in, JSON lines out, the startup refusals.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// A temporary agent dir with a provider whose base URL nothing listens on: `get_state` never calls it.
struct AgentDir {
    _root: tempfile::TempDir,
    path: PathBuf,
}

impl AgentDir {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("spidair-rpc-cli").tempdir().unwrap();
        let path = root.path().join("agent");
        std::fs::create_dir_all(&path).unwrap();
        let models = json!({"providers": {"mock": {"baseUrl": "http://127.0.0.1:9/v1",
            "api": "openai-completions", "apiKey": "fake-key", "models": [{"id": "m", "name": "Mock"}]}}});
        std::fs::write(path.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "mock", "defaultModel": "m"});
        std::fs::write(path.join("settings.json"), settings.to_string()).unwrap();
        Self { _root: root, path }
    }

    /// Runs the binary with `args`, feeding `stdin` and closing it (EOF).
    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let bin = std::env::var_os("NEXTEST_BIN_EXE_spidair")
            .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
        let mut child = Command::new(bin)
            .args(args)
            .env("SPIDAIR_AGENT_DIR", &self.path)
            .isolate_state(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }
}

fn lines(out: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn get_state_answers_one_json_line_and_exits_on_eof() {
    let dir = AgentDir::new();
    let out = dir.run(
        &["--mode", "rpc", "--no-session"],
        "{\"type\":\"get_state\",\"id\":\"1\"}\n",
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let replies = lines(&out.stdout);
    assert_eq!(replies.len(), 1, "stdout must carry the protocol only: {replies:?}");
    let reply = &replies[0];
    assert_eq!(reply["type"], "response");
    assert_eq!(reply["id"], "1");
    assert_eq!(reply["command"], "get_state");
    assert_eq!(reply["success"], true);
    assert_eq!(reply["data"]["isStreaming"], false);
    assert!(reply["data"]["thinkingLevel"].is_string());
}

#[test]
fn rpc_mode_refuses_a_positional_prompt() {
    let dir = AgentDir::new();
    let out = dir.run(&["--mode", "rpc", "hello"], "");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--mode rpc takes no prompt"));
}

#[test]
fn rpc_mode_refuses_print_flag() {
    let dir = AgentDir::new();
    let out = dir.run(&["--mode", "rpc", "-p"], "");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}

#[test]
fn unknown_command_is_a_failed_response() {
    let dir = AgentDir::new();
    let out = dir.run(&["--mode", "rpc", "--no-session"], "{\"type\":\"nope\",\"id\":\"7\"}\n");
    assert_eq!(out.status.code(), Some(0));
    let replies = lines(&out.stdout);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(replies[0]["id"], "7");
    assert_eq!(replies[0]["success"], false);
    assert_eq!(replies[0]["error"], "Unknown command: nope");
}

#[test]
fn unknown_tool_in_tools_is_a_startup_error() {
    let dir = AgentDir::new();
    let out = dir.run(&["--mode", "rpc", "--no-session", "--tools", "read,teleport"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(String::from_utf8_lossy(&out.stderr).contains("teleport"));
}
