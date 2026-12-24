//! Real Pi session message entries (secrets stripped) parse and serialise back to the same JSON.

use serde_json::{Value, json};
use spidair_types::{
    BRANCH_SUMMARY_PREFIX, COMPACTION_SUMMARY_PREFIX, ContentBlock, Message, StopReason, UserContent, convert_to_llm,
};

const FIXTURE: &str = include_str!("../fixtures/pi-messages.jsonl");

#[expect(clippy::unwrap_used, reason = "test helper: a bad fixture should fail loudly")]
fn messages() -> Vec<(Value, Message)> {
    FIXTURE
        .lines()
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            let raw = entry["message"].clone();
            let msg: Message = serde_json::from_value(raw.clone()).unwrap();
            (raw, msg)
        })
        .collect()
}

#[test]
fn every_fixture_round_trips_exactly() {
    for (raw, msg) in messages() {
        let back = serde_json::to_value(&msg).unwrap();
        assert_eq!(back, raw, "role {}", msg.role());
        // and through text, the way sessions are written
        let text = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), raw);
    }
}

#[test]
fn fixtures_parse_into_the_right_roles() {
    let roles: Vec<String> = messages().iter().map(|(_, m)| m.role().to_owned()).collect();
    for role in [
        "user",
        "assistant",
        "toolResult",
        "system",
        "custom",
        "bashExecution",
        "branchSummary",
        "compactionSummary",
        "futureRole",
    ] {
        assert!(roles.iter().any(|r| r == role), "no {role} fixture");
    }
    for (raw, msg) in messages() {
        assert_eq!(msg.timestamp(), raw["timestamp"].as_u64().unwrap());
        let known = !matches!(msg, Message::Other(_));
        assert_eq!(known, raw["role"] != "futureRole");
    }
}

#[test]
fn assistant_fields_are_typed() {
    let all = messages();
    let Some(Message::Assistant(a)) = all
        .iter()
        .map(|(_, m)| m)
        .find(|m| matches!(m, Message::Assistant(a) if a.content.len() == 3))
    else {
        panic!("no thinking+text+toolCall fixture")
    };
    assert!(matches!(a.content[0], ContentBlock::Thinking(_)));
    assert_eq!(a.stop_reason, StopReason::ToolUse);
    assert_eq!(a.usage.cache_write_1h, Some(615));
    assert_eq!(a.usage.total_tokens, 96974);
    assert_eq!(a.thinking_level.as_deref(), Some("high"));
    assert_eq!(a.duration_ms, Some(2301));
    assert_eq!(a.extra["providerThinkingLevel"], "high");
    let calls: Vec<_> = a.tool_calls().collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "subagent");
    assert_eq!(calls[0].arguments["action"], "status");
}

#[test]
fn user_content_keeps_both_forms() {
    let users: Vec<_> = messages()
        .into_iter()
        .filter_map(|(_, m)| match m {
            Message::User(u) => Some(u),
            _ => None,
        })
        .collect();
    assert!(users.iter().any(|u| matches!(u.content, UserContent::Text(_))));
    assert!(users.iter().any(|u| matches!(u.content, UserContent::Blocks(_))));
    let plain = users
        .iter()
        .find(|u| matches!(u.content, UserContent::Text(_)))
        .unwrap();
    assert_eq!(plain.content.text(), "plain string content");
    assert_eq!(plain.extra["attribution"], json!({"source": "editor"}));
}

#[test]
fn unknown_roles_blocks_and_fields_survive() {
    let unknown: Message = serde_json::from_value(json!({"role": "x", "a": 1})).unwrap();
    assert_eq!(unknown.role(), "x");
    assert_eq!(unknown.timestamp(), 0);
    let no_role: Message = serde_json::from_value(json!({"content": "?"})).unwrap();
    assert_eq!(no_role.role(), "");
    let all = messages();
    let gemini = all
        .iter()
        .find_map(|(_, m)| match m {
            Message::Assistant(a) if a.provider == "google" => Some(a),
            _ => None,
        })
        .unwrap();
    assert!(matches!(&gemini.content[2], ContentBlock::Other(v) if v["type"] == "audio"));
    assert_eq!(gemini.extra["futureField"], json!({"nested": true}));
    assert_eq!(gemini.response_model.as_deref(), Some("gemini-x-001"));
}

#[test]
fn convert_to_llm_matches_pi() {
    let all: Vec<Message> = messages().into_iter().map(|(_, m)| m).collect();
    let llm = convert_to_llm(&all);
    assert!(
        llm.iter()
            .all(|m| matches!(m.role(), "user" | "assistant" | "toolResult" | "system"))
    );
    // dropped: the `!!` bash execution and the unknown role
    assert_eq!(llm.len(), all.len() - 2);
    let texts: Vec<String> = llm
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(u.content.text()),
            _ => None,
        })
        .collect();
    let has = |s: &str| texts.iter().any(|t| t == s);
    assert!(has(
        "Ran `ls -la`\n```\ntotal 0\n```\n\n[Output truncated. Full output: /tmp/out.txt]"
    ));
    assert!(has(&format!("{BRANCH_SUMMARY_PREFIX}Tried X, went back.</summary>")));
    assert!(has(&format!(
        "{COMPACTION_SUMMARY_PREFIX}Earlier: set up the workspace.\n</summary>"
    )));
    assert!(has("block form"));
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("Subagent needs a supervisor decision."))
    );
}

#[test]
fn bash_execution_text_variants() {
    let bash = |v: Value| match serde_json::from_value::<Message>(v).unwrap() {
        Message::BashExecution(b) => b.to_text(),
        other => panic!("{other:?}"),
    };
    let template = json!({"role": "bashExecution", "command": "c", "output": "", "timestamp": 1});
    let mut failed = template.clone();
    failed["exitCode"] = json!(2);
    failed["truncated"] = json!(true);
    failed["fullOutputError"] = json!("disk full");
    assert_eq!(
        bash(failed),
        "Ran `c`\n(no output)\n\nCommand exited with code 2\n\n[Output truncated. Could not save the full output: disk full]"
    );
    let mut cut = template.clone();
    cut["truncated"] = json!(true);
    assert_eq!(bash(cut), "Ran `c`\n(no output)\n\n[Output truncated]");
    let mut cancelled = template;
    cancelled["cancelled"] = json!(true);
    cancelled["exitCode"] = json!(1);
    assert_eq!(bash(cancelled), "Ran `c`\n(no output)\n\n(command cancelled)");
}

#[test]
fn known_role_with_bad_fields_is_kept_raw() {
    // a user message without a timestamp is not valid Pi data: kept verbatim (and left out of the LLM context)
    let raw = json!({"role": "user", "content": "x"});
    let msg: Message = serde_json::from_value(raw.clone()).unwrap();
    assert!(matches!(msg, Message::Other(_)));
    assert_eq!(serde_json::to_value(&msg).unwrap(), raw);
    assert!(msg.to_llm().is_none());
    let block: ContentBlock = serde_json::from_value(json!({"type": "text"})).unwrap();
    assert!(matches!(block, ContentBlock::Other(_)));
}

#[test]
fn an_answer_brought_over_from_another_tool_says_so() {
    let answer = |extra: Value| -> spidair_types::AssistantMessage {
        let mut line = json!({
            "role": "assistant", "content": [{"type": "text", "text": "Done."}], "api": "anthropic-messages",
            "provider": "anthropic", "model": "claude", "stopReason": "stop", "timestamp": 1,
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2},
        });
        line.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap());
        match serde_json::from_value(line).unwrap() {
            Message::Assistant(a) => a,
            other => panic!("not an answer: {other:?}"),
        }
    };
    assert!(answer(json!({"importedFrom": "claude"})).is_imported());
    assert!(!answer(json!({})).is_imported(), "an answer of this engine");
}
