//! A start with servers that are slow or silent, in a pty (issue #108): an MCP server that has to be asked for its tools, and an
//! external provider that has to be asked for its models. The app is there without them.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::conversation_switch_pty::{assert_continues, native_tool_changes};
use crate::interactive_pty::{ENTER, Harness, MODEL, user_texts, wait_for_requests};
use crate::night_sessions_kill::{complete_lines, the_session_file};
use crate::start_hang_pty::{PICTURE, wait_logged};

/// A stdio MCP server that shakes hands after `delay` and then lists `tools`, or never does (`None`).
fn mcp_server(h: &Harness, name: &str, delay: u32, answers: bool) {
    let info = json!({"jsonrpc": "2.0", "id": "ID", "result": {"protocolVersion": "2025-06-18",
        "capabilities": {"tools": {}}, "serverInfo": {"name": name, "version": "1"}}});
    let tools = json!({"jsonrpc": "2.0", "id": "ID", "result": {"tools": [
        {"name": "echo", "description": "Echo it.", "inputSchema": {"type": "object"}}]}});
    // The answer carries the request's id, which is a number.
    let reply = |message: &serde_json::Value| format!(r#"printf '%s\n' '{message}' | sed "s/\"ID\"/$id/""#);
    let list = if answers { reply(&tools) } else { ":".to_owned() };
    let script = format!(
        "sleep {delay}\nwhile read -r line; do\n  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n  \
         case \"$line\" in\n    *'\"initialize\"'*) {} ;;\n    *'\"tools/list\"'*) {list} ;;\n  esac\ndone\n",
        reply(&info)
    );
    let config = json!({"mcpServers": {name: {"command": "sh", "args": ["-c", script]}}});
    std::fs::write(h.agent.join("mcp.json"), config.to_string()).unwrap();
}

/// A new server that never lists its tools: the app comes without it, names it, and the first message goes out.
#[test]
fn a_silent_mcp_server_does_not_hold_the_app() {
    let h = Harness::new(vec![Reply::Text("hello there".into())]);
    mcp_server(&h, "mute", 0, false);
    let mut term = h.spawn(&[]);
    term.wait_within(MODEL, PICTURE);
    term.wait_for("connecting to the MCP server mute");
    wait_logged(&term, "the MCP server mute");
    term.type_line("hi");
    term.wait_within("hello there", Duration::from_secs(20));
    assert!(
        term.screen().contains("Sent without the tools of the MCP server mute"),
        "{}",
        term.screen()
    );
    term.quit();
}

/// A slow new server: the first message waits for it, and its tools are on the menu as if they had been there at the start.
#[test]
fn the_first_message_has_the_tools_of_a_server_that_was_slow_to_start() {
    let h = Harness::new(vec![
        Reply::Text("hello there".into()),
        Reply::Text("second start answer".into()),
    ]);
    mcp_server(&h, "slow", 4, true);
    let mut term = h.spawn(&[]);
    term.wait_within(MODEL, PICTURE);
    term.type_line("hi");
    term.wait_for("\"hi\" waits for the MCP server slow");
    term.wait_for("hello there");
    let first = wait_for_requests(&h.mock, 1).remove(0);
    assert!(user_texts(&first).iter().any(|text| text.contains("hi")), "{first}");
    let tools = first["tools"].to_string();
    assert!(tools.contains("mcp__slow__echo"), "{tools}");
    term.quit();
    // The next start has the tools from the cache: the same menu, and nothing to wait for.
    let mut h2 = h.spawn(&[]);
    h2.wait_within(MODEL, PICTURE);
    h.mock.new_session();
    h2.type_line("again");
    // The server takes 4 s to answer, so a start that waits for it shows one of these lines before the reply.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let screen = h2.screen();
        assert!(
            !screen.contains("connecting to") && !screen.contains("waits for"),
            "the second start waits for the server:\n{screen}"
        );
        if screen.contains("second start answer") {
            break;
        }
        assert!(Instant::now() < deadline, "no answer to the second start:\n{screen}");
        thread::sleep(Duration::from_millis(20));
    }
    let second = wait_for_requests(&h.mock, 2).remove(1);
    let tools = second["tools"].to_string();
    assert!(tools.contains("mcp__slow__echo"), "{tools}");
}

/// `/resume` while a server that has to be asked is still silent: its tools were on the menu, but no turn accounted for the ones the
/// session had loaded, so they were declared at the end and the cached conversation after their turn was sent again.
#[test]
fn a_session_resumed_before_a_slow_server_answers_has_its_loads_in_place() {
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_load".into(),
            name: "enable_tools".into(),
            input: json!({"bundle": "mcp"}),
            then_text: "loaded".into(),
        },
        Reply::Text("one more".into()),
        Reply::Text("resumed answer".into()),
    ]);
    native_tool_changes(&h);
    mcp_server(&h, "slow", 0, true);
    let mut term = h.spawn(&[]);
    term.wait_within(MODEL, PICTURE);
    for (prompt, answer) in [("load them", "loaded"), ("go on", "one more")] {
        term.type_line(prompt);
        term.wait_for(answer);
        term.wait_settled(Duration::from_millis(400));
    }
    term.quit();
    let file = the_session_file(&h.agent);
    let header: serde_json::Value = serde_json::from_str(&complete_lines(&file)[0]).unwrap();

    // Another command line, so the list that was kept does not count: the server is asked again, and takes its time.
    mcp_server(&h, "slow", 6, true);
    let mut again = h.spawn(&[]);
    again.wait_within(MODEL, PICTURE);
    again.type_line(&format!("/resume {}", header["id"].as_str().unwrap()));
    again.wait_for("1 of ");
    again.wait_settled(Duration::from_millis(300));
    again.send(ENTER);
    again.wait_for("Resumed session");
    again.type_line("asked after the resume");
    again.wait_within("resumed answer", Duration::from_secs(30));
    let requests = wait_for_requests(&h.mock, 4);
    assert_continues(&requests[2], &requests[3]);
    again.quit();
}

/// An external provider that never says which models it has. Another model is the session's, so the app does not wait.
#[test]
fn a_silent_external_provider_does_not_hold_the_app() {
    let h = Harness::new(vec![Reply::Text("hello there".into())]);
    let home = h.agent.with_file_name("home");
    let declared = home.join(".config/spidair/providers.d");
    std::fs::create_dir_all(&declared).unwrap();
    let args = ["600"];
    std::fs::write(
        declared.join("mute.json"),
        json!({"command": "sleep", "args": args}).to_string(),
    )
    .unwrap();
    let trusted = format!("external-provider:mute:{}", json!(["sleep", args[0]]));
    std::fs::write(h.agent.join("trust.json"), json!({trusted: true}).to_string()).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_within(MODEL, PICTURE);
    wait_logged(&term, "the external provider mute");
    term.type_line("hi");
    term.wait_for("hello there");
    term.wait_within("external provider: mute:", Duration::from_secs(25));
    term.quit();
}
