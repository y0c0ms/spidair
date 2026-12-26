//! The tool wrapper and loader, against the fake stdio MCP server (`tests/it/bin/fake_server.rs`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_mcp::bundle::bundles;
use spidair_mcp::config::McpConfig;
use spidair_mcp::error::McpError;
use spidair_mcp::tool::{SLOW_AFTER, tool_name, valid_tool_name};
use spidair_types::{CancelToken, ContentBlock, Error, Tool, ToolContext, ToolOutcome, ToolOutput};

/// The fake server: nextest's runtime path first (an archived run happens on another machine, where the build's path
/// does not exist), else the build's.
fn fake() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair-mcp-fake-server")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-mcp-fake-server").to_owned())
}

/// A config with one server named `fake` (plus any `extra` servers, given as JSON entries).
#[expect(clippy::expect_used, reason = "test helper: a bad fixture should fail the test")]
fn config(extra: Value) -> McpConfig {
    let mut servers = json!({"fake": {"command": fake()}});
    if let (Value::Object(map), Value::Object(more)) = (&mut servers, extra) {
        map.extend(more);
    }
    McpConfig::parse(&json!({ "mcpServers": servers }).to_string()).expect("config parses")
}

/// Loads every bundle of `cfg` (a fresh cache dir each time: every server is listed) and collects the tools and the
/// errors, as the old eager loader did.
#[expect(clippy::expect_used, reason = "test helper: a missing temp dir should fail the test")]
async fn load(cfg: &McpConfig) -> (Vec<Arc<dyn Tool>>, Vec<McpError>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth = dir.path().join("mcp-auth");
    let (mut tools, mut errors) = (Vec::new(), Vec::new());
    for bundle in bundles(cfg, dir.path(), &auth) {
        match bundle.load(false).await {
            Ok(mut more) => tools.append(&mut more),
            Err(e) => errors.push(e),
        }
    }
    (tools, errors)
}

fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a Arc<dyn Tool> {
    tools
        .iter()
        .find(|t| t.definition().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
}

fn ctx() -> ToolContext {
    ToolContext::default()
}

/// Loads the fake server alone and returns its tools; asserts there were no errors.
async fn fake_tools() -> Vec<Arc<dyn Tool>> {
    let (tools, errors) = load(&config(json!({}))).await;
    assert!(errors.is_empty(), "{errors:?}");
    tools
}

/// The fake server's tools, with `slow` noting in `file` that it started and that it was cancelled.
async fn fake_tools_noting_slow(file: &Path) -> Vec<Arc<dyn Tool>> {
    let spec = json!({"command": fake(), "env": {"FAKE_MCP_SLOW_FILE": file.display().to_string()}});
    let (tools, errors) = load(&config(json!({ "fake": spec }))).await;
    assert!(errors.is_empty(), "{errors:?}");
    tools
}

/// Waits until the fake server noted `state` in `file`.
async fn server_noted(file: &Path, state: &str) {
    let noted = async {
        while !std::fs::read_to_string(file).is_ok_and(|text| text == state) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(10), noted).await;
    assert!(waited.is_ok(), "the server never noted {state}");
}

fn done(outcome: ToolOutcome) -> ToolOutput {
    match outcome {
        ToolOutcome::Done(output) => output,
        ToolOutcome::Pending(job) => panic!("expected Done, got Pending {}", job.receipt),
    }
}

#[tokio::test]
async fn load_lists_the_fake_tools_with_schemas() {
    let tools = fake_tools().await;
    let mut names: Vec<String> = tools.iter().map(|t| t.definition().name).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "mcp__fake__add",
            "mcp__fake__echo",
            "mcp__fake__fail",
            "mcp__fake__image",
            "mcp__fake__slow"
        ]
    );
    let echo = find(&tools, "mcp__fake__echo").definition();
    assert_eq!(echo.description, "Echo the text back");
    assert_eq!(echo.parameters["required"], json!(["text"]));
    assert_eq!(echo.parameters["properties"]["text"]["type"], "string");
}

#[tokio::test]
async fn echo_returns_its_text() {
    let tools = fake_tools().await;
    let out = done(
        find(&tools, "mcp__fake__echo")
            .execute("c1".into(), json!({"text": "hi there"}), ctx())
            .await
            .expect("no engine error"),
    );
    assert_eq!(out.content, [ContentBlock::text("hi there")]);
    assert!(!out.is_error);
}

#[tokio::test]
async fn fail_is_a_tool_error_not_an_engine_error() {
    let tools = fake_tools().await;
    let out = done(
        find(&tools, "mcp__fake__fail")
            .execute("c1".into(), json!({}), ctx())
            .await
            .expect("no engine error"),
    );
    assert!(out.is_error);
}

#[tokio::test]
async fn image_comes_back_as_an_image_block() {
    let tools = fake_tools().await;
    let out = done(
        find(&tools, "mcp__fake__image")
            .execute("c1".into(), json!({}), ctx())
            .await
            .expect("no engine error"),
    );
    let images: Vec<_> = out
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image(image) => Some(image),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 1, "{:?}", out.content);
    assert_eq!(images[0].mime_type, "image/png");
    assert_ne!(images[0].data, "");
}

#[tokio::test]
async fn a_server_that_cannot_start_does_not_hide_the_others() {
    let cfg = config(json!({"broken": {"command": "/nonexistent/x"}}));
    let (tools, errors) = load(&cfg).await;
    assert_eq!(tools.len(), 5, "fake tools still load");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        matches!(&errors[0], McpError::Connect { server, .. } if server == "broken"),
        "{errors:?}"
    );
}

#[tokio::test]
async fn server_with_an_invalid_name_is_not_started() {
    // A tripwire: the command leaves a file when anything runs it.
    let dir = tempfile::tempdir().expect("tempdir");
    let ran = dir.path().join("ran");
    let cfg = config(json!({"bad name": {"command": "sh", "args": ["-c", format!("touch '{}'", ran.display())]}}));
    let (tools, errors) = load(&cfg).await;
    assert_eq!(tools.len(), 5, "only the valid server loads");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        matches!(&errors[0], McpError::Config(text) if text.contains("bad name")),
        "{errors:?}"
    );
    assert!(!ran.exists(), "the server command ran");
}

#[tokio::test]
async fn remote_tools_with_too_long_full_names_are_skipped() {
    // "mcp__" + 60 + "__echo" is 71 characters: every tool of this server breaks the 64 limit.
    let long = "a".repeat(60);
    let cfg = config(json!({ long.clone(): {"command": fake()}}));
    let (tools, errors) = load(&cfg).await;
    // Only the fake server's tools remain; the long-named server's five tools are left out without an error.
    assert_eq!(tools.len(), 5, "the fake server still loads");
    assert!(errors.is_empty(), "{errors:?}");
    assert!(tools.iter().all(|t| t.definition().name.starts_with("mcp__fake__")));
}

#[test]
fn tool_names_and_the_name_rule() {
    assert_eq!(tool_name("fs", "read"), "mcp__fs__read");
    assert!(valid_tool_name("mcp__fake__echo"));
    assert!(valid_tool_name("a-b_C9"));
    assert!(valid_tool_name(&"x".repeat(64)));
    assert!(!valid_tool_name(""));
    assert!(!valid_tool_name(&"x".repeat(65)));
    assert!(!valid_tool_name("a.b"));
    assert!(!valid_tool_name("a b"));
    assert!(!valid_tool_name("café"));
}

#[tokio::test]
async fn fast_call_is_done_with_its_result() {
    let tools = fake_tools().await;
    let started = Instant::now();
    let out = done(
        find(&tools, "mcp__fake__slow")
            .execute("c1".into(), json!({"ms": 300}), ctx())
            .await
            .expect("no engine error"),
    );
    assert_eq!(out.content, [ContentBlock::text("slept 300")]);
    assert!(started.elapsed() < SLOW_AFTER, "{:?}", started.elapsed());
}

#[tokio::test]
async fn slow_call_becomes_pending_and_cancelling_the_job_ends_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let noted = dir.path().join("slow");
    let tools = fake_tools_noting_slow(&noted).await;
    let slow = find(&tools, "mcp__fake__slow");
    let started = Instant::now();
    let ToolOutcome::Pending(job) = slow
        .execute("c1".into(), json!({"ms": 60000}), ctx())
        .await
        .expect("no engine error")
    else {
        panic!("expected Pending")
    };
    let waited = started.elapsed();
    assert!(waited + Duration::from_millis(200) >= SLOW_AFTER, "{waited:?}");
    assert!(waited < SLOW_AFTER + Duration::from_millis(1500), "{waited:?}");
    assert_eq!(
        job.receipt,
        "mcp__fake__slow is running; the result arrives as a message"
    );

    job.cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(3), job.result)
        .await
        .expect("job ends after cancel")
        .expect("job delivers a result");
    assert_eq!(result, ToolOutput::error("cancelled"));
    // The job's own answer says nothing about the remote call: the server must have been told.
    server_noted(&noted, "cancelled").await;

    // The server is still answering: the cancelled call did not take the connection down.
    let out = done(
        find(&tools, "mcp__fake__echo")
            .execute("c2".into(), json!({"text": "after"}), ctx())
            .await
            .expect("no engine error"),
    );
    assert_eq!(out.content, [ContentBlock::text("after")]);
}

#[tokio::test]
async fn pending_job_delivers_the_result_when_the_call_finishes() {
    let tools = fake_tools().await;
    let ToolOutcome::Pending(job) = find(&tools, "mcp__fake__slow")
        .execute("c1".into(), json!({"ms": 2500}), ctx())
        .await
        .expect("no engine error")
    else {
        panic!("expected Pending")
    };
    let result = tokio::time::timeout(Duration::from_secs(10), job.result)
        .await
        .expect("job finishes")
        .expect("job delivers a result");
    assert_eq!(result.content, [ContentBlock::text("slept 2500")]);
    assert!(!result.is_error);
}

#[tokio::test]
async fn cancel_during_a_fast_window_aborts_the_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let noted = dir.path().join("slow");
    let tools = fake_tools_noting_slow(&noted).await;
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    // Cancel once the server has the call.
    let started_at_server = noted.clone();
    tokio::spawn(async move {
        server_noted(&started_at_server, "started").await;
        trigger.cancel();
    });
    let started = Instant::now();
    let ctx = ToolContext {
        cancel,
        ..ToolContext::default()
    };
    let result = find(&tools, "mcp__fake__slow")
        .execute("c1".into(), json!({"ms": 60000}), ctx)
        .await;
    assert!(matches!(result, Err(Error::Aborted)), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "{:?}",
        started.elapsed()
    );
    // Returning `Aborted` is not enough: the call must be cancelled at the server.
    server_noted(&noted, "cancelled").await;
}

#[tokio::test]
async fn already_cancelled_context_aborts_at_once() {
    let tools = fake_tools().await;
    let cancel = CancelToken::new();
    cancel.cancel();
    let ctx = ToolContext {
        cancel,
        ..ToolContext::default()
    };
    let result = find(&tools, "mcp__fake__echo")
        .execute("c1".into(), json!({"text": "x"}), ctx)
        .await;
    assert!(matches!(result, Err(Error::Aborted)), "{result:?}");
}
