//! `McpServer` against the fake stdio server (`spidair-mcp-fake-server`). Streamable HTTP is not covered here: the fake
//! server speaks stdio only.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_mcp::McpError;
use spidair_mcp::client::McpServer;
use spidair_mcp::config::{McpConfig, ServerSpec};
use spidair_types::{CancelToken, ContentBlock};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The fake server: nextest's runtime path first (an archived run happens on another machine, where the build's path
/// does not exist), else the build's.
fn fake() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair-mcp-fake-server")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-mcp-fake-server").to_owned())
}

/// Upper bound for any test that could otherwise hang.
const GUARD: Duration = Duration::from_secs(40);

fn fake_spec() -> ServerSpec {
    ServerSpec::Stdio {
        command: fake(),
        args: Vec::new(),
        env: BTreeMap::new(),
    }
}

fn fake_server() -> McpServer {
    McpServer::new("fake", fake_spec())
}

/// A fake server with the extra tools (`structured`, `big`, `audio`, `blob`).
fn fake_server_with_extra_tools() -> McpServer {
    McpServer::new(
        "fake",
        ServerSpec::Stdio {
            command: fake(),
            args: Vec::new(),
            env: BTreeMap::from([("FAKE_MCP_EXTRA".to_owned(), "1".to_owned())]),
        },
    )
}

async fn call(server: &McpServer, tool: &str, arguments: Value) -> Result<spidair_mcp::client::CallResult, McpError> {
    tokio::time::timeout(GUARD, server.call_tool(tool, arguments, &CancelToken::new()))
        .await
        .unwrap_or_else(|_| panic!("call_tool did not finish within the guard"))
}

fn first_text(content: &[ContentBlock]) -> String {
    match content {
        [ContentBlock::Text(text)] => text.text.clone(),
        other => panic!("expected one text block, got {other:?}"),
    }
}

#[tokio::test]
async fn new_does_no_io_and_missing_command_is_connect_error() {
    // Construction is synchronous and must not start anything; the missing binary shows up on first use only.
    let server = McpServer::new(
        "ghost",
        ServerSpec::Stdio {
            command: "/nonexistent/spidair-no-such-server".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    );
    assert_eq!(server.name(), "ghost");

    let first = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("list_tools hung");
    match first {
        Err(McpError::Connect { server, message }) => {
            assert_eq!(server, "ghost");
            assert!(message.contains("cannot start"), "{message}");
        }
        other => panic!("expected Connect error, got {other:?}"),
    }

    // The failed connect left no session behind: the second call tries to connect again and fails the same way.
    let second = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("second list_tools hung");
    assert!(
        matches!(second, Err(McpError::Connect { ref server, .. }) if server == "ghost"),
        "{second:?}"
    );
}

#[tokio::test]
async fn list_tools_returns_the_five_fake_tools() {
    let server = fake_server();
    let tools = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("list_tools hung")
        .expect("list_tools");

    let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["add", "echo", "fail", "image", "slow"]);

    let by_name = |name: &str| tools.iter().find(|t| t.name == name).expect("tool present");
    assert_eq!(by_name("echo").description, "Echo the text back");
    assert_eq!(by_name("add").description, "Add two numbers");

    let echo = &by_name("echo").input_schema;
    assert_eq!(echo["type"], "object");
    assert_eq!(echo["properties"]["text"]["type"], "string");
    assert_eq!(echo["required"], json!(["text"]));

    let add = &by_name("add").input_schema;
    assert_eq!(add["properties"]["a"]["type"], "number");
    assert_eq!(add["properties"]["b"]["type"], "number");

    let slow = &by_name("slow").input_schema;
    assert_eq!(slow["properties"]["ms"]["type"], "integer");
}

#[tokio::test]
async fn call_echo_returns_the_input_text() {
    let server = fake_server();
    let result = call(&server, "echo", json!({"text": "hello spidair"}))
        .await
        .expect("echo");
    assert!(!result.is_error);
    assert_eq!(first_text(&result.content), "hello spidair");
}

#[tokio::test]
async fn call_add_returns_the_sum() {
    let server = fake_server();
    let result = call(&server, "add", json!({"a": 2, "b": 3})).await.expect("add");
    assert!(!result.is_error);
    assert_eq!(first_text(&result.content), "5");
}

#[tokio::test]
async fn tool_error_is_a_result_not_an_mcp_error() {
    let server = fake_server();
    let result = call(&server, "fail", json!({})).await.expect("fail is an Ok result");
    assert!(result.is_error);
}

#[tokio::test]
async fn image_tool_returns_one_png_block() {
    let server = fake_server();
    let result = call(&server, "image", json!({})).await.expect("image");
    assert!(!result.is_error);
    match result.content.as_slice() {
        [ContentBlock::Image(image)] => {
            assert_eq!(image.mime_type, "image/png");
            assert_ne!(image.data, "");
        }
        other => panic!("expected one image block, got {other:?}"),
    }
}

#[tokio::test]
async fn unknown_tool_is_a_call_error_naming_the_tool() {
    let server = fake_server();
    let err = call(&server, "nope", json!({})).await.expect_err("unknown tool");
    match err {
        McpError::Call { tool, .. } => assert_eq!(tool, "nope"),
        other => panic!("expected Call error, got {other:?}"),
    }
}

#[tokio::test]
async fn non_object_arguments_are_rejected_before_sending() {
    let server = fake_server();
    let err = call(&server, "echo", json!(["not", "an", "object"]))
        .await
        .expect_err("array arguments");
    assert!(
        matches!(err, McpError::Call { ref tool, ref message } if tool == "echo" && message == "arguments must be a JSON object"),
        "{err:?}"
    );
}

#[tokio::test]
async fn cancel_stops_a_slow_call_and_the_session_survives() {
    let server = fake_server();
    let cancel = CancelToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
    });

    let started = Instant::now();
    let outcome = tokio::time::timeout(GUARD, server.call_tool("slow", json!({"ms": 5000}), &cancel))
        .await
        .expect("cancelled call hung");
    let elapsed = started.elapsed();
    assert!(matches!(outcome, Err(McpError::Cancelled)), "{outcome:?}");
    assert!(elapsed < Duration::from_secs(2), "cancel took {elapsed:?}");

    // The same connection still answers after the cancel.
    let echo = call(&server, "echo", json!({"text": "still here"}))
        .await
        .expect("echo after cancel");
    assert_eq!(first_text(&echo.content), "still here");
}

#[tokio::test]
async fn config_round_trip_starts_the_fake_server() {
    let text = json!({
        "mcpServers": {
            "fake": {
                "command": fake(),
                "args": [],
                "env": {"FOO": "bar"}
            }
        }
    })
    .to_string();
    let config = McpConfig::parse(&text).expect("config parses");
    let spec = config.servers.get("fake").expect("server fake").clone();
    assert_eq!(
        spec,
        ServerSpec::Stdio {
            command: fake(),
            args: Vec::new(),
            env: BTreeMap::from([("FOO".to_owned(), "bar".to_owned())]),
        }
    );

    let server = McpServer::new("fake", spec);
    let tools = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("list_tools hung")
        .expect("list_tools through config");
    assert_eq!(tools.len(), 5);
}

#[tokio::test]
async fn stdio_server_that_exits_at_once_is_an_error_not_a_hang() {
    let server = McpServer::new(
        "quitter",
        ServerSpec::Stdio {
            command: "true".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    );
    let outcome = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("list_tools hung on a server that exited");
    assert!(
        matches!(outcome, Err(McpError::Connect { ref server, .. }) if server == "quitter"),
        "{outcome:?}"
    );
}

/// `sleep` reads nothing and writes nothing: `initialize` is never answered. The clock is paused, so it runs ahead to
/// the next deadline.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_initialize_is_given_up_after_30_seconds() {
    let server = McpServer::new(
        "mute",
        ServerSpec::Stdio {
            command: "sleep".into(),
            args: vec!["60".into()],
            env: BTreeMap::new(),
        },
    );
    let listed = tokio::time::timeout(Duration::from_secs(31), server.list_tools())
        .await
        .expect("still waiting after 31 s");
    let Err(McpError::Connect { server: name, message }) = listed else {
        panic!("{listed:?}")
    };
    assert_eq!((name.as_str(), message.as_str()), ("mute", "no answer within 30 s"));
}

#[tokio::test]
async fn a_failed_http_connect_keeps_the_query_string_out_of_the_error_and_the_fault() {
    // Nothing listens on port 1: the connect fails, and its error text names the URL, query and all.
    let spec = ServerSpec::Http {
        url: "http://127.0.0.1:1/mcp?key=SECRET-QUERY-7".into(),
        headers: BTreeMap::new(),
    };
    let server = McpServer::new("web", spec);
    let err = server.list_tools().await.expect_err("nothing listens there");
    let fault = server.fault().expect("the failure is kept for the panel");
    // The returned error goes further than the panel's: a tool call's result, the model and the saved session.
    for text in [err.to_string(), fault.message] {
        assert!(!text.contains("SECRET-QUERY-7"), "{text}");
        assert!(text.contains("127.0.0.1:1/mcp"), "{text}");
    }
}

/// A user and password in the URL are credentials too: not in the error, the fault or the config's `Debug`.
#[tokio::test]
async fn a_password_in_the_url_is_never_shown() {
    let spec = ServerSpec::Http {
        url: "http://who:SECRET-PASS-9@127.0.0.1:1/mcp?key=SECRET-QUERY-9".into(),
        headers: BTreeMap::new(),
    };
    assert!(!format!("{spec:?}").contains("SECRET"), "{spec:?}");
    let server = McpServer::new("web", spec);
    let err = server.list_tools().await.expect_err("nothing listens there");
    let fault = server.fault().expect("kept for the panel");
    for text in [err.to_string(), fault.message] {
        assert!(!text.contains("SECRET"), "{text}");
    }
}

/// A server that echoes what it was sent in its error: a token in it is not shown to the model or the panel.
#[tokio::test]
async fn a_bearer_token_in_a_servers_error_is_cut_out() {
    let server = fake_server();
    let err = server
        .call_tool("Bearer SECRET-TOKEN-5", json!({}), &CancelToken::new())
        .await
        .expect_err("the fake server has no such tool");
    // The message is the server's; the error names the tool that was asked for beside it.
    let McpError::Call { message, .. } = &err else {
        panic!("{err:?}")
    };
    assert!(message.contains("unknown tool"), "{message}");
    assert!(!message.contains("SECRET"), "{message}");
}

/// `r` in `/mcp` while a call is stuck: the reconnect ends the call, and the call's clean-up ended the new connection.
#[tokio::test]
async fn a_call_that_fails_with_its_connection_leaves_the_next_one_alone() {
    let server = std::sync::Arc::new(fake_server());
    for round in 0..10 {
        server.list_tools().await.expect("connected");
        let stuck = std::sync::Arc::clone(&server);
        let stuck =
            tokio::spawn(async move { stuck.call_tool("slow", json!({"ms": 5000}), &CancelToken::new()).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        server.disconnect().await;
        let listed = tokio::time::timeout(GUARD, server.list_tools()).await.expect("no hang");
        assert!(listed.is_ok(), "round {round}: {listed:?}");
        stuck.await.unwrap().expect_err("its connection is gone");
        assert!(server.connected(), "round {round}: the new connection was closed");
    }
}

/// The start of the engine waits for the list of a server it has no cache of: there was no screen and no message.
#[tokio::test]
async fn a_server_that_never_lists_its_tools_is_given_up() {
    let spec = ServerSpec::Stdio {
        command: fake(),
        args: Vec::new(),
        env: BTreeMap::from([("FAKE_MCP_SILENT_LIST".to_owned(), "1".to_owned())]),
    };
    let server = McpServer::new("silent", spec).with_list_limit(Duration::from_secs(1));
    let listed = tokio::time::timeout(GUARD, server.list_tools())
        .await
        .expect("given up");
    let Err(McpError::Protocol { server: name, message }) = listed else {
        panic!("{listed:?}")
    };
    assert_eq!(
        (name.as_str(), message.as_str()),
        ("silent", "no answer to tools/list within 1 s")
    );
    assert!(!server.connected());
    assert!(server.fault().is_some(), "the panel says why");
}

/// A server that dies under a call: that call fails, and the next one gets a new server.
#[tokio::test]
async fn a_server_that_dies_is_started_again_by_the_next_call() {
    let server = fake_server();
    call(&server, "die", json!({})).await.expect_err("it died");
    assert!(!server.connected(), "the dead connection is forgotten");
    let echoed = call(&server, "echo", json!({"text": "back"}))
        .await
        .expect("a new server");
    assert!(!echoed.is_error);
}

/// `/mcp` turns a server off and on again.
#[tokio::test]
async fn a_server_turned_off_is_disconnected_and_refuses_until_it_is_on_again() {
    let server = fake_server();
    server.list_tools().await.expect("listed");
    server.set_enabled(true).await;
    assert!(server.connected(), "on again changes nothing for one that is on");
    server.set_enabled(false).await;
    assert!(!server.connected() && !server.enabled());
    let refused = call(&server, "echo", json!({"text": "x"}))
        .await
        .expect_err("it is off");
    assert!(matches!(refused, McpError::Disabled { .. }), "{refused}");
    server.set_enabled(true).await;
    call(&server, "echo", json!({"text": "x"})).await.expect("it is on");
}

/// `/mcp` shows a server with a fault as failed, whatever else it does.
#[tokio::test]
async fn a_call_that_succeeds_ends_the_fault_of_an_earlier_one() {
    let server = fake_server();
    call(&server, "nope", json!({})).await.expect_err("unknown tool");
    assert!(server.fault().is_some(), "the panel shows the failure");
    call(&server, "echo", json!({"text": "x"})).await.expect("echo");
    assert_eq!(server.fault().map(|fault| fault.message), None);
}

/// A model may leave out the arguments of a tool that takes none.
#[tokio::test]
async fn a_tool_without_parameters_can_be_called_without_arguments() {
    let server = fake_server();
    let result = call(&server, "image", Value::Null).await.expect("called");
    assert!(matches!(result.content.as_slice(), [ContentBlock::Image(_)]));
}

/// A server whose answer is only in `structuredContent`, with an empty `content`: the JSON is the tool output.
#[tokio::test]
async fn structured_content_is_the_result_when_the_content_is_empty() {
    let server = fake_server_with_extra_tools();
    let result = call(&server, "structured", json!({})).await.expect("called");
    assert!(!result.is_error);
    assert_eq!(first_text(&result.content), r#"{"n":1}"#);
}

/// A very large text result is cut at the built-in tools' limit, and audio and binary resources are a short line, not
/// base64 the model has to read.
#[tokio::test]
async fn a_large_result_is_cut_and_audio_and_blobs_hold_no_base64() {
    let server = fake_server_with_extra_tools();
    let big = call(&server, "big", json!({})).await.expect("called");
    let text = first_text(&big.content);
    assert!(text.len() < 60 * 1024, "cut: {} bytes", text.len());
    assert!(
        text.contains("[Output cut at 51200 of 1048576 bytes.]"),
        "{}",
        &text[text.len() - 80..]
    );
    let audio = call(&server, "audio", json!({})).await.expect("called");
    let said = first_text(&audio.content);
    assert!(
        said.starts_with("[Audio omitted: audio/wav audio, 8 bytes of base64 data.]"),
        "{said}"
    );
    assert!(!said.contains("QUJDRA=="), "{said}");
    let blob = call(&server, "blob", json!({})).await.expect("called");
    let said = first_text(&blob.content);
    assert!(said.contains("Binary resource omitted: application/pdf"), "{said}");
    assert!(!said.contains("QUJDRA=="), "{said}");
    let resource = call(&server, "resource", json!({})).await.expect("called");
    assert_eq!(
        first_text(&resource.content),
        "the resource text",
        "a text resource is its text"
    );
}

/// A streamable HTTP server whose call `a` answers after a second and call `b` fails at once with HTTP 500.
struct SlowAndFailing;

impl Respond for SlowAndFailing {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
            return ResponseTemplate::new(400);
        };
        let id = body["id"].clone();
        match body["method"].as_str() {
            Some("initialize") => {
                let version = body["params"]["protocolVersion"].clone();
                let result = json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake", "version": "0"}
                });
                ResponseTemplate::new(200).set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": result}))
            }
            Some(method) if method.starts_with("notifications/") => ResponseTemplate::new(202),
            Some("tools/list") => {
                let tools = json!([
                    {"name": "a", "inputSchema": {"type": "object"}},
                    {"name": "b", "inputSchema": {"type": "object"}}
                ]);
                ResponseTemplate::new(200)
                    .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
            }
            Some("tools/call") => match body["params"]["name"].as_str() {
                Some("a") => ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(800))
                    .set_body_json(json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"content": [{"type": "text", "text": "a done"}]}
                    })),
                _ => ResponseTemplate::new(500).set_body_string("boom"),
            },
            _ => ResponseTemplate::new(400),
        }
    }
}

/// One HTTP call that fails does not end the session of the other calls running on that server.
#[tokio::test]
async fn a_failed_http_call_does_not_end_the_other_call_on_the_same_server() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(SlowAndFailing)
        .mount(&server)
        .await;
    let spec = ServerSpec::Http {
        url: format!("{}/mcp", server.uri()),
        headers: BTreeMap::new(),
    };
    let mcp = McpServer::new("web", spec);
    let cancel = CancelToken::new();
    let (a, b) = tokio::join!(mcp.call_tool("a", json!({}), &cancel), async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        mcp.call_tool("b", json!({}), &cancel).await
    });
    assert!(b.is_err(), "the failing call is told it failed");
    let a = a.expect("the other call on the same server still returns its answer");
    assert_eq!(first_text(&a.content), "a done");
    assert!(mcp.connected(), "one failed request does not close the session");
}
