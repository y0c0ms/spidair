//! MCP servers end to end, against the real binary. The main session owns its servers from `mcp.json`; a subagent
//! reaches them only through its parent's broker, and only when its agent lists them in `mcp:`. `mcp refresh` lists a
//! server and rewrites its cache. The model is the routed Anthropic mock of the swarm tests. The fake stdio server of
//! `spidair-mcp` must be built (`cargo build -p spidair-mcp --bins`); without it these tests skip with a note.
//!
//! The MCP tests run in the interactive profile, where the `mcp` bundle is dormant and loads by its trigger. Headless
//! (`-p` with no terminal) has MCP off (`config/profiles.json`, `packages.mcp` false): one test checks that it offers
//! no MCP tool and starts no server.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};

use crate::support::Env;
use crate::support::mock::Reply;
use serde_json::{Value, json};

/// The profile of the MCP tests: interactive, where the `mcp` bundle is dormant and loads by trigger.
const INTERACTIVE: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "interactive")];
/// The headless profile, named.
const HEADLESS: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "headless")];

/// The text the model asks the echo tool to return: it must reach the child's next request through the broker.
const MARKER: &str = "marker-7731";

/// The fake stdio server of `spidair-mcp`, next to this test binary; `None` when it is not built.
fn fake_server() -> Option<PathBuf> {
    let name = format!("spidair-mcp-fake-server{}", std::env::consts::EXE_SUFFIX);
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().map(|dir| dir.join(&name)).find(|path| path.is_file())
}

/// Writes `mcp.json` in the agent dir with the fake server as `fake`, and the given agent files in its `agents` dir.
fn configure(env: &Env, server: &Path, agents: &[(&str, &str)]) {
    let mcp = json!({"mcpServers": {"fake": {"command": server.display().to_string()}}});
    std::fs::write(env.agent_dir.join("mcp.json"), mcp.to_string()).unwrap();
    for (name, md) in agents {
        std::fs::write(env.agent_dir.join("agents").join(format!("{name}.md")), md).unwrap();
    }
}

/// The names of the tools offered in a request.
fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// How many tool results the request already carries (its turn number, for a scripted route).
fn results(request: &Value) -> usize {
    let Some(messages) = request["messages"].as_array() else {
        return 0;
    };
    messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .count()
}

/// Whether some tool result in the request contains `text`.
fn has_result_with(request: &Value, text: &str) -> bool {
    request["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flatten()
            .any(|block| block["type"] == "tool_result" && block.to_string().contains(text))
    })
}

fn tool_use(name: &str, input: Value) -> Reply {
    Reply::ToolUse {
        name: name.into(),
        input,
    }
}

/// Whether the request is the parent's: it offers the dispatcher or the subagent tool.
/// The top session's request: its first user message is the prompt the test gave it. A tool list cannot tell it from a
/// child's: a child that may spawn (Simple mode, a depth-1 agent) offers `subagent` too.
fn is_parent(body: &Value) -> bool {
    crate::support::mock::first_user_text(body) == "delegate this"
}

/// Calls `name` the way the request allows: directly when it is declared, else through `use_tool` (a dormant MCP
/// tool is only declared once loaded; a non-native model reaches it through the dispatcher).
fn call_tool(names: &[String], name: &str, input: Value) -> Reply {
    if names.iter().any(|t| t == name) {
        tool_use(name, input)
    } else {
        tool_use("use_tool", json!({"name": name, "arguments": input}))
    }
}

/// The main session with the echo tool: a prompt naming MCP loads the dormant `mcp` bundle, so the echo is reached
/// through `use_tool`; the model asks for it once, then answers.
#[tokio::test(flavor = "multi_thread")]
async fn main_session_answers_with_its_own_mcp_server() {
    let Some(server) = fake_server() else {
        eprintln!("skipped: build spidair-mcp-fake-server first");
        return;
    };
    let env = Env::new(
        |body| match results(body) {
            0 => call_tool(&tool_names(body), "mcp__fake__echo", json!({"text": MARKER})),
            _ => Reply::Text("done".into()),
        },
        &json!({}),
    )
    .await;
    configure(&env, &server, &[]);
    let out = env.spidair_with(&["-p", "--no-session", "echo it with the mcp server"], INTERACTIVE);
    assert!(out.success, "{}", out.stderr);
    assert!(out.stdout.contains("done"), "{}", out.stdout);
    let requests = env.mock.requests();
    let first = tool_names(&requests[0]);
    assert!(first.contains(&"use_tool".to_owned()), "dispatcher mode: {first:?}");
    assert!(
        !first.contains(&"mcp__fake__echo".to_owned()),
        "the MCP tool is dormant until loaded: {first:?}"
    );
    assert!(
        has_result_with(&requests[1], MARKER),
        "the echo result reached the model"
    );
}

/// A parent with two subagents: `echoer` (lists `mcp: fake`) and `plain` (no `mcp:`). The echoer's echo goes through
/// the parent's broker and its answer reaches the parent; the plain child sees no MCP tool at all. The parent prompt
/// `delegate this` loads the dormant `subagent` bundle; the parent reaches it through `use_tool` (dispatcher mode).
/// Children have no lazy registry, so their MCP tools are declared directly.
// The broker is a unix socket on unix and a named pipe on Windows (`broker::endpoint_in`); the child reaches it through
// the endpoint in its environment on both. The fake server is a `.exe` (EXE_SUFFIX), so this runs on Windows too.
#[tokio::test(flavor = "multi_thread")]
async fn subagent_reaches_servers_only_through_its_parents_broker_and_only_when_listed() {
    let Some(server) = fake_server() else {
        eprintln!("skipped: build spidair-mcp-fake-server first");
        return;
    };
    let env = Env::new(
        |body| {
            let names = tool_names(body);
            if is_parent(body) {
                return match results(body) {
                    0 => call_tool(&names, "subagent", json!({"agent": "echoer", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "echo it"})),
                    1 => call_tool(&names, "subagent", json!({"agent": "plain", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "plain task"})),
                    _ => Reply::Text("parent done".into()),
                };
            }
            if names.iter().any(|t| t == "mcp__fake__echo") {
                return match results(body) {
                    0 => tool_use("mcp__fake__echo", json!({"text": MARKER})),
                    _ => Reply::Text("echo done".into()),
                };
            }
            Reply::Text("plain done".into())
        },
        &json!({}),
    )
    .await;
    configure(
        &env,
        &server,
        &[
            (
                "echoer",
                "---\nname: echoer\ndescription: echoes through MCP\nmcp: fake\n---\nYou echo.\n",
            ),
            (
                "plain",
                "---\nname: plain\ndescription: no servers\n---\nYou are plain.\n",
            ),
        ],
    );
    let out = env.spidair_with(&["-p", "--no-session", "delegate this"], INTERACTIVE);
    assert!(out.success, "{}\n{}", out.stdout, out.stderr);
    let requests = env.mock.requests();
    let parent_last = requests.iter().rfind(|r| is_parent(r)).unwrap();
    // A `subagent` call returns at once: the report comes to the parent as the job's message.
    assert!(
        parent_last.to_string().contains("echo done"),
        "the echoer's report reached the parent"
    );
    let echoer: Vec<&Value> = requests
        .iter()
        .filter(|r| {
            let n = tool_names(r);
            !is_parent(r) && n.contains(&"mcp__fake__echo".to_owned())
        })
        .collect();
    assert!(
        echoer.len() >= 2,
        "the echoer child asked for the echo and then reported"
    );
    assert!(
        has_result_with(echoer[1], MARKER),
        "the echo answer came back to the child through the broker"
    );
    let plain: Vec<&Value> = requests
        .iter()
        .filter(|r| {
            let n = tool_names(r);
            !is_parent(r) && !n.iter().any(|t| t.starts_with("mcp__"))
        })
        .collect();
    assert!(!plain.is_empty(), "the plain child ran with no MCP tool offered");
    assert!(plain.iter().all(|r| !has_result_with(r, MARKER)));
}

/// Headless `-p` (no terminal, the profile named) has MCP off: the run offers no `mcp__` tool and starts no server. The
/// server is a wrapper script that leaves a marker file when it starts, so a start is observable (unix only); a
/// positive control (`mcp refresh` lists the server, so it starts) shows the marker works.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn headless_print_offers_no_mcp_tool_and_starts_no_server() {
    use std::os::unix::fs::PermissionsExt;
    let Some(server) = fake_server() else {
        eprintln!("skipped: build spidair-mcp-fake-server first");
        return;
    };
    let env = Env::new(|_| Reply::Text("done".into()), &json!({})).await;
    let marker = env.root.path().join("server-started");
    let wrapper = env.root.path().join("wrapped-server.sh");
    let script = format!(
        "#!/bin/sh\necho started >> '{}'\nexec '{}' \"$@\"\n",
        marker.display(),
        server.display()
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    configure(&env, &wrapper, &[]);

    let control = env.spidair(&["mcp", "refresh", "fake"]);
    assert!(control.success, "{}", control.stderr);
    assert!(marker.exists(), "the control: listing the server starts it");
    std::fs::remove_file(&marker).unwrap();

    let out = env.spidair_with(&["-p", "--no-session", "echo it with the mcp server"], HEADLESS);
    assert!(out.success, "{}\n{}", out.stdout, out.stderr);
    let requests = env.mock.requests();
    let offered = tool_names(&requests[0]);
    assert!(
        offered.iter().all(|t| !t.starts_with("mcp__")),
        "headless offers no MCP tool: {offered:?}"
    );
    assert!(!marker.exists(), "headless -p starts no MCP server");
}

/// `mcp refresh <server>` lists the server and prints its name and tool count only.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_refresh_prints_the_name_and_count_only() {
    let Some(server) = fake_server() else {
        eprintln!("skipped: build spidair-mcp-fake-server first");
        return;
    };
    let env = Env::new(|_| Reply::Text("unused".into()), &json!({})).await;
    configure(&env, &server, &[]);
    let out = env.spidair(&["mcp", "refresh", "fake"]);
    assert!(out.success, "{}", out.stderr);
    // The fake server offers five tools. No tool name is printed.
    assert_eq!(out.stdout.trim_end(), "fake: 5 tools");
    assert!(!out.stdout.contains(MARKER) && !out.stderr.contains(MARKER));
    let missing = env.spidair(&["mcp", "refresh", "nope"]);
    assert!(!missing.success);
    assert!(
        missing.stderr.contains("no server named nope in mcp.json"),
        "{}",
        missing.stderr
    );
}
