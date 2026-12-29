//! A resumed session keeps the prompt cache (docs/engine/changes/2026-12-11-resume-keeps-cache.md). Each step is a new process
//! on one session file, against the real binary and the Anthropic mock, which checks every request against the one before
//! it (the mock is one session here: no `new_session`). A lazy bundle loaded in one process must be declared where the
//! first process put it in the next one, with a compaction in between too. Only the first request after a compaction may
//! move the prefix, and it is declared.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::COMPACTION_SUMMARY_PREFIX;

use crate::support::resume::{Env, RpcStep, load_web};
use crate::support::session::holds_entry;

#[tokio::test]
async fn a_resumed_session_keeps_the_bundle_it_loaded_in_place() {
    // Run 1 loads the web bundle; runs 2 and 3 are new processes on the same session. Neither declares a tool move: the
    // mock fails the test on any request that moves the prefix without a declaration.
    let env = Env::new(vec![
        load_web("loaded"),
        Reply::Text("two".into()),
        Reply::Text("three".into()),
    ])
    .await;
    let session = env.path("session.jsonl");
    env.print_run(&session, "hi").await;
    env.print_run(&session, "again").await;
    env.print_run(&session, "more").await;
    assert_eq!(
        env.mock.requests().len(),
        4,
        "run 1: the load and its reply; runs 2 and 3: one request each"
    );
}

#[tokio::test]
async fn a_resume_after_a_compaction_keeps_the_bundle_in_place() {
    // One rpc process loads the web bundle, compacts, and answers two turns after the compaction. Its first request after
    // the compaction is the one declared move. A new process (print run) then resumes the session: its first request must
    // not move the prefix, although the first process had the loaded tool as a mid-conversation addition.
    // The compaction keeps a tail of 22,000 estimated tokens: the conversation must be longer than that before it.
    let large = "lorem ipsum dolor sit amet ".repeat(1000);
    let mut script = vec![load_web("loaded")];
    script.extend((0..6).map(|n| Reply::Text(format!("reply {n}"))));
    let env = Env::new(script).await;
    let session = env.path("session.jsonl");
    let mock = &env.mock;
    env.rpc(
        &session,
        vec![
            RpcStep::Prompt("enable the web tools".into()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Compact,
            RpcStep::Prompt("after the compaction".into()),
            RpcStep::Prompt("keep going".into()),
        ],
        |index| {
            if index == 5 {
                mock.expect_bust("compaction");
            }
        },
    )
    .await;
    env.print_run(&session, "again").await;
    assert_eq!(
        env.mock.requests().len(),
        9,
        "the load and its reply; four turns; two after the compaction; the resumed run"
    );
}

/// A manual compaction writes its summary entry into the session, and a new process resuming that session sends the
/// summary as the start of its context, without the early prompt the compaction dropped.
#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one compaction-then-resume scenario, in order")]
async fn a_compaction_then_a_resume_keeps_the_summary_in_the_context() {
    const FACT: &str = "PANGOLIN-7731";
    let first = format!("Remember this for later: the release codename is {FACT}.");
    // The interactive cut keeps a tail of 22,000 estimated tokens; four fillers of about 6,750 tokens each make the
    // early exchange fall out of the kept tail.
    let large = "lorem ipsum dolor sit amet ".repeat(1000);
    let env = Env::new(vec![
        Reply::Text(format!("Noted: the codename is {FACT}.")),
        Reply::Text("one".into()),
        Reply::Text("two".into()),
        Reply::Text("three".into()),
        Reply::Text("four".into()),
        Reply::Text(format!("The codename is {FACT}.")),
    ])
    .await;
    let session = env.path("session.jsonl");
    let mock = &env.mock;
    env.rpc(
        &session,
        vec![
            RpcStep::Prompt(first.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Prompt(large.clone()),
            RpcStep::Compact,
        ],
        |index| {
            if index == 5 {
                mock.expect_bust("compaction");
            }
        },
    )
    .await;

    let after_compaction = std::fs::read_to_string(&session).unwrap();
    assert!(
        holds_entry(&after_compaction, "compaction"),
        "the manual compaction appended a compaction entry:\n{after_compaction}"
    );
    let entries: Vec<Value> = after_compaction
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let compaction = entries
        .iter()
        .find(|entry| entry["type"] == "compaction")
        .expect("a compaction entry");
    let summary = compaction["summary"].as_str().expect("summary text");
    assert!(summary.contains(FACT), "the summary keeps the early fact: {summary}");
    assert!(
        compaction["firstKeptEntryId"].as_str().is_some(),
        "the compaction names its first kept entry: {compaction}"
    );

    // A new process on the same session: its first request starts from the summary, not from the dropped exchange.
    env.print_run(&session, "What is the release codename?").await;
    let requests = env.mock.requests();
    assert_eq!(
        requests.len(),
        6,
        "five prompts before the compaction and the resumed prompt"
    );
    let resumed = &requests[5];
    let texts = request_message_texts(resumed);
    assert!(
        texts
            .first()
            .is_some_and(|text| text.contains(COMPACTION_SUMMARY_PREFIX.trim_end())),
        "the resumed request starts with the compaction summary: {texts:#?}"
    );
    assert!(
        texts[0].contains(FACT),
        "the summary reaches the resumed request: {:.300}",
        texts[0]
    );
    assert!(
        !texts.iter().any(|text| text == &first),
        "the early prompt the compaction dropped is not sent again: {texts:#?}"
    );
    assert!(
        texts.iter().any(|text| text == "What is the release codename?"),
        "the resumed prompt is sent: {texts:#?}"
    );
    let after_resume = std::fs::read_to_string(&session).unwrap();
    assert!(
        holds_entry(&after_resume, "compaction"),
        "the compaction entry stays after the resume"
    );
    assert!(
        after_resume.contains("What is the release codename?"),
        "the resumed prompt was saved to the session"
    );
}

/// The text of each message of a request body (a string content or the text blocks of a content array).
fn request_message_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        })
        .collect()
}

/// The script's reply that loads `bundle` through `enable_tools`, then answers.
fn load_bundle(bundle: &str, then: &str) -> Reply {
    Reply::ToolUse {
        id: format!("toolu_{bundle}"),
        name: "enable_tools".into(),
        input: json!({"bundle": bundle}),
        then_text: then.into(),
    }
}

#[tokio::test]
async fn a_bundle_loaded_after_a_restart_is_declared_where_it_was_loaded_and_the_next_restart_keeps_it() {
    // Cache gate across a restart: process A loads `web`, process B resumes the file and loads `subagent` (a tool load
    // after a restart), process C resumes the file B wrote. The mock checks every request against the one before it, across
    // the processes (it is one session): neither restart may move the prefix, and B's load is a declared change, not a bust.
    let env = Env::new(vec![
        load_web("loaded"),
        load_bundle("subagent", "subagent loaded"),
        Reply::Text("three".into()),
    ])
    .await;
    let session = env.path("session.jsonl");
    env.print_run(&session, "hi").await;
    env.print_run(&session, "load the subagent tools").await;
    env.print_run(&session, "and now").await;
    let requests = env.mock.requests();
    assert_eq!(
        requests.len(),
        5,
        "A: the load and its reply; B: its load and its reply; C: one request"
    );
    let after_load = requests[3].to_string();
    assert!(
        after_load.contains("\"tool_addition\"") && after_load.contains("\"subagent\""),
        "B's load is declared as a tool addition after its tool result: {after_load}"
    );
    assert!(
        env.mock.cache_violations().is_empty(),
        "{:?}",
        env.mock.cache_violations()
    );
}

#[tokio::test]
async fn a_prompt_that_names_a_bundle_after_a_restart_is_a_change_not_a_new_fixed_tool() {
    // Two bugs in one scenario (the first is in origin/main: a restart declared the bundle its first prompt named in the
    // fixed tool list, so the first request after the restart moved the tools array, 13 tools to 14, and busted the cache;
    // process C then went back to 13). Process A loads `web` with `enable_tools`; process B resumes and its prompt names
    // `subagent`, which the engine loads before B's first request; process C resumes the file B wrote. Each request is
    // checked against the one before it across the processes: B's bundle is a declared addition, no tools change.
    let env = Env::new(vec![
        load_web("loaded"),
        Reply::Text("the subagent answer".into()),
        Reply::Text("three".into()),
    ])
    .await;
    let session = env.path("session.jsonl");
    env.print_run(&session, "hi").await;
    env.print_run(&session, "load the subagent tools").await;
    env.print_run(&session, "and now").await;
    let requests = env.mock.requests();
    assert_eq!(
        requests.len(),
        4,
        "A: the load and its reply; B: one request; C: one request"
    );
    let first_of_b = requests[2].to_string();
    assert!(
        first_of_b.contains("\"tool_addition\"") && first_of_b.contains("\"subagent\""),
        "the bundle B's prompt named is a tool addition of B's first request: {first_of_b}"
    );
    assert!(
        env.mock.cache_violations().is_empty(),
        "{:?}",
        env.mock.cache_violations()
    );
}

/// The `enable_tools` declaration of one request, as the provider sent it (its menu is part of the cached tool list).
fn enable_tools_declaration(request: &Value) -> Value {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "enable_tools")
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn the_enable_tools_menu_is_the_same_in_rpc_and_print_mode() {
    // The same bundles in every mode: an rpc run and a print run (each on its own session file, declared as a new
    // conversation) send byte-identical `enable_tools` declarations.
    let env = Env::new(vec![Reply::Text("rpc".into()), Reply::Text("print".into())]).await;
    env.rpc(&env.path("rpc.jsonl"), vec![RpcStep::Prompt("hi".into())], |_| {})
        .await;
    env.mock.new_session();
    env.print_run(&env.path("print.jsonl"), "hi").await;
    let requests = env.mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        enable_tools_declaration(&requests[0]),
        enable_tools_declaration(&requests[1]),
        "the menu differs between rpc and print mode"
    );
}

#[tokio::test]
async fn a_bundle_the_mode_cannot_serve_is_refused_with_its_reason() {
    // Print mode has no terminal to ask on: loading the `ask_user` bundle is a tool error that says so.
    let env = Env::new(vec![Reply::ToolUse {
        id: "toolu_ask".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "ask_user"}),
        then_text: "refused".into(),
    }])
    .await;
    env.print_run(&env.path("session.jsonl"), "ask me something").await;
    let requests = env.mock.requests();
    let answer = requests[1]["messages"].to_string();
    assert!(
        answer.contains("ask_user is not available in print mode"),
        "the refusal names the bundle and the mode: {answer}"
    );
}

/// A JSON value without its `cache_control` markers: the markers move to the newest block on every request, so they are
/// not part of the prompt the cache reads.
fn without_cache_control(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), without_cache_control(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_cache_control).collect()),
        other => other.clone(),
    }
}

/// The text inside `<tag>` … `</tag>` of a system prompt (one line, as the engine writes its working directory and date).
fn tagged<'a>(text: &'a str, tag: &str) -> &'a str {
    text.split(&format!("<{tag}>\n"))
        .nth(1)
        .and_then(|rest| rest.split(&format!("\n</{tag}>")).next())
        .unwrap()
}

/// `value` with every string's `from` replaced by `to` (the strings only: the JSON stays well formed for any path).
fn replace_in_strings(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(from, to)),
        Value::Array(items) => Value::Array(items.iter().map(|item| replace_in_strings(item, from, to)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), replace_in_strings(item, from, to)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `value` as the same machine would send it: the bash tool names `rg` among its searches when ripgrep is installed
/// (`ls, rg, find`) and `grep` otherwise. That text is the machine's, not the resume's, so both are read as `grep`.
fn machine_neutral(value: &Value) -> Value {
    replace_in_strings(value, "ls, rg, find", "ls, grep, find")
}

/// The saved request as this build offers it. `gemini_answer` exists only with the `gemini` feature (the release build
/// has it): it is named in the web line of the `enable_tools` menu and added by a `tool_addition` of the web bundle. A
/// build without the feature has neither, so the saved request is read without them. With the feature it is unchanged.
fn as_this_build_offers_it(mut request: Value) -> Value {
    if cfg!(feature = "gemini") {
        return request;
    }
    if let Some(menu) = request["tools"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|tool| tool["name"] == "enable_tools")
    {
        let description = menu["description"].as_str().unwrap().replace(", gemini_answer", "");
        menu["description"] = Value::from(description);
    }
    for message in request["messages"].as_array_mut().into_iter().flatten() {
        if let Some(content) = message["content"].as_array_mut() {
            content.retain(|item| item["tool"]["definition"]["name"] != "gemini_answer");
        }
    }
    request
}

/// `request` as the machine-neutral comparison sees it, with its operator rules section removed from the system prompt. The
/// section must appear once: it is the one change this build makes to the prompt, checked on its own.
fn neutral_without_operator_rules(request: &Value) -> Value {
    let mut neutral = machine_neutral(request);
    let system = neutral["system"][0]["text"].as_str().unwrap().to_owned();
    assert_eq!(
        system.matches("<operator_rules>").count(),
        1,
        "the operator rules appear once"
    );
    let start = system.find("<operator_rules>\n").unwrap();
    let end = system.find("</operator_rules>\n\n").unwrap() + "</operator_rules>\n\n".len();
    neutral["system"][0]["text"] = Value::String(format!("{}{}", &system[..start], &system[end..]));
    neutral
}

#[tokio::test]
async fn a_session_written_by_origin_main_keeps_its_prefix() {
    // The fixture is a session file and the last request that origin/main's build (7b3a9a5f, before this change) sent for
    // it: one print run that loaded the web bundle with enable_tools. A new process resumes that file: its first request
    // must keep the system prompt, the tool list and the messages of the saved request as a prefix.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/fixtures/origin-main");
    let env = Env::new(vec![Reply::Text("resumed".into())]).await;
    let session = env.path("session.jsonl");
    std::fs::copy(fixture.join("session.jsonl"), &session).unwrap();
    env.print_run(&session, "again").await;
    let requests = env.mock.requests();
    // The saved request names the working directory of the run that wrote it (in the system prompt): this run's is another
    // temporary directory, so that path is replaced before the comparison.
    let saved_text = std::fs::read_to_string(fixture.join("last_request.json")).unwrap();
    let parsed: Value = serde_json::from_str(&saved_text).unwrap();
    let saved_system = parsed["system"][0]["text"].as_str().unwrap();
    let now_system = requests[0]["system"][0]["text"].as_str().unwrap();
    // The working directory and the date are this run's: the saved request's are replaced by this run's.
    let mut saved = parsed.clone();
    for tag in ["cwd", "date"] {
        let (was, now) = (tagged(saved_system, tag), tagged(now_system, tag));
        saved = replace_in_strings(&saved, was, now);
    }
    let saved = as_this_build_offers_it(machine_neutral(&saved));
    // A session written before the operator rules gets them once, at this first request (see the change record).
    let first = neutral_without_operator_rules(&requests[0]);
    assert_eq!(
        without_cache_control(&first["system"]),
        without_cache_control(&saved["system"]),
        "the system prompt"
    );
    // The menu's deliberate differences: origin/main's print run had no `ask_user` line (the bundle was absent in
    // print mode), this build lists it in every mode; and this build adds the `usage` bundle (the quota report tool).
    // Its other lines and schema are as saved, and every other tool is as saved.
    let menu = |tools: &Value| -> Value {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "enable_tools")
            .unwrap()
            .clone()
    };
    let (old_menu, new_menu) = (menu(&saved["tools"]), menu(&first["tools"]));
    // The `web` line changed on purpose: `web_search` lost `mode=repos` and `reuse_scout` joined the bundle
    // (docs/CACHE-BUSTS.md H7, 2026-12-29); the rest of the menu is as it was.
    // The `web` line changed on purpose: `web_search` lost `mode=repos` and `reuse_scout` joined the bundle
    // (docs/CACHE-BUSTS.md H7, 2026-12-29); the rest of the menu is as it was.
    let other_lines = |menu: &Value| -> String {
        menu["description"]
            .as_str()
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("- ask_user (") && !line.starts_with("- web (") && *line != "- usage")
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(other_lines(&new_menu), other_lines(&old_menu), "the menu's other lines");
    // The bundle enum lists `ask_user` and `usage` too, for the same reason.
    let mut schema = without_cache_control(&new_menu["input_schema"]);
    if let Some(ids) = schema["properties"]["bundle"]["enum"].as_array_mut() {
        ids.retain(|id| id != "ask_user" && id != "usage");
    }
    assert_eq!(
        schema,
        without_cache_control(&old_menu["input_schema"]),
        "the menu's bundle enum"
    );
    let others = |tools: &Value| -> Vec<Value> {
        tools
            .as_array()
            .unwrap()
            .iter()
            // `ask` and `progress` changed their guidance on 2026-12-16 (docs/CACHE-BUSTS.md B6): one bust per session.
            // `web_search` lost mode=repos (engine/reuse-scout-spidair): its changed definition is set aside in
            // docs/CACHE-BUSTS.md, so the rest of the tool list is what this keeps.
            .filter(|tool| {
                !matches!(
                    tool["name"].as_str(),
                    Some("enable_tools" | "ask" | "progress" | "web_search")
                )
            })
            .map(without_cache_control)
            .collect()
    };
    assert_eq!(others(&first["tools"]), others(&saved["tools"]), "the other tools");
    let saved_messages = saved["messages"].as_array().unwrap();
    let messages = first["messages"].as_array().unwrap();
    assert!(
        messages.len() > saved_messages.len(),
        "the resumed request adds the new prompt"
    );
    assert_mid_convo_upgrade(&first, saved_messages, messages);
}

/// `messages` without the `web_search` `tool_addition` block: `web_search` lost `mode=repos`, a deliberate tool change
/// of engine/reuse-scout-spidair (docs/CACHE-BUSTS.md). The other tool additions stay as they were.
fn without_web_search_definition(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            let mut message = message.clone();
            if let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) {
                content.retain(|block| {
                    !(block["type"] == "tool_addition" && block["tool"]["definition"]["name"] == "web_search")
                });
            }
            without_cache_control(&message)
        })
        .collect()
}

/// The first request of a saved conversation sent by a build with the fixed effort, resumed by this build, on a model that
/// takes mid-conversation effort (Haiku 5.5 here). The request changes once, on purpose (docs/engine/changes/2026-12-17-
/// mid-convo-effort.md): the top-level effort becomes the constant `low`, and the reply made at medium gets its effort
/// marker. The saved conversation is kept after it.
fn assert_mid_convo_upgrade(first: &Value, saved_messages: &[Value], messages: &[Value]) {
    assert_eq!(
        first["output_config"],
        json!({"effort": "low"}),
        "the constant top-level effort"
    );
    assert_eq!(
        without_cache_control(&saved_messages[0]),
        without_cache_control(&messages[0]),
        "message 0 of origin/main's last request"
    );
    assert_eq!(
        messages[1],
        json!({"role": "system", "content": [], "output_config": {"effort": "medium"}}),
        "the reply made at medium is marked before it"
    );
    assert_eq!(
        without_cache_control(&saved_messages[1]),
        without_cache_control(&messages[2]),
        "message 1 of origin/main's last request"
    );
    // Every saved message, in order, once the effort markers (the one addition between them) are taken out and the
    // deliberate `web_search` definition change (mode=repos removed, engine/reuse-scout-spidair) is set aside.
    let is_effort_marker =
        |m: &&Value| m["role"] == "system" && m["content"] == json!([]) && m.get("output_config").is_some();
    let kept: Vec<Value> = without_web_search_definition(
        &messages
            .iter()
            .filter(|m| !is_effort_marker(m))
            .take(saved_messages.len())
            .cloned()
            .collect::<Vec<_>>(),
    );
    let saved: Vec<Value> = without_web_search_definition(saved_messages);
    assert_eq!(kept, saved, "the saved messages are the prefix of the resumed request");
}
