//! Opt-in test against the operator's Kitbash MCP server. Run with `--run-ignored only -E 'test(live)'`.
//!
//! Only the read-only `kitbash` tool is called: it returns a rubric text and touches no network, disk or GitHub state.
//! Nothing from the server or the environment is printed; the test asserts and stays quiet.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use spidair_mcp::client::McpServer;
use spidair_mcp::config::ServerSpec;
use spidair_types::{CancelToken, ContentBlock};

/// The read-only planning tool of Kitbash: its description says it returns a rubric and looks nothing up.
const READ_ONLY_TOOL: &str = "kitbash";

#[tokio::test]
#[ignore = "live: needs the Kitbash MCP server at ~/.local/share/kitbash/build/index.js and node; run with --run-ignored"]
async fn live_kitbash_lists_tools_and_calls_a_read_only_one() {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("skip: HOME is not set");
        return;
    };
    let entry = home.join(".local/share/kitbash/build/index.js");
    if !entry.is_file() {
        eprintln!("skip: Kitbash entry point missing at {}", entry.display());
        return;
    }
    if std::process::Command::new("node").arg("--version").output().is_err() {
        eprintln!("skip: node is not on PATH");
        return;
    }

    let spec = ServerSpec::Stdio {
        command: "node".into(),
        args: vec![entry.to_string_lossy().into_owned()],
        env: BTreeMap::new(),
    };
    let server = McpServer::new("kitbash", spec);

    let tools = tokio::time::timeout(Duration::from_secs(60), server.list_tools())
        .await
        .expect("listing Kitbash tools hung")
        .expect("list Kitbash tools");
    assert!(!tools.is_empty(), "Kitbash lists no tools");
    assert!(tools.iter().all(|t| !t.name.is_empty()), "a tool has an empty name");
    let tool = tools
        .iter()
        .find(|t| t.name == READ_ONLY_TOOL)
        .expect("Kitbash has the read-only planning tool");

    let result = tokio::time::timeout(
        Duration::from_secs(60),
        server.call_tool(
            &tool.name,
            json!({"idea": "a small command-line todo list"}),
            &CancelToken::new(),
        ),
    )
    .await
    .expect("Kitbash call hung")
    .expect("call Kitbash tool");
    assert!(!result.is_error, "Kitbash reported a tool error");
    match result.content.first() {
        Some(ContentBlock::Text(text)) => assert!(!text.text.trim().is_empty(), "empty text from Kitbash"),
        other => panic!("expected a text block from Kitbash, got {other:?}"),
    }
}
