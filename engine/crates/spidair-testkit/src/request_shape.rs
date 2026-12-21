//! The request shape the Anthropic Messages API checks on a `/v1/messages` body. The mock answers a body that breaks a rule
//! with the API's 400, so every test that talks to the mock checks its request shape. The property tests of the provider
//! check the same rules on the bodies of a random session ([`check`]).
//!
//! A rule is here because the API enforces it. The quoted API texts are the 400 messages the API answers with.
//! Not a rule here: consecutive user (or assistant) turns. The API combines them (its documentation: "Consecutive user or
//! assistant turns in your request will be combined into a single turn"), and the engine sends them on purpose (a notice
//! after a user prompt is a user turn), so a body with them is one the API accepts.

use serde_json::Value;

/// The most `cache_control` breakpoints one request may carry, across tools, system and messages.
const MAX_BREAKPOINTS: usize = 4;

/// Checks the body of one `/v1/messages` request. The error is the message the API would answer with.
pub fn check(body: &Value) -> Result<(), String> {
    let turns = body
        .get("messages")
        .and_then(Value::as_array)
        .filter(|turns| !turns.is_empty())
        .ok_or("messages: at least one message is required")?;
    if turns[0]["role"] != "user" {
        return Err("messages.0.role: the first message must use the \"user\" role".into());
    }
    for (i, turn) in turns.iter().enumerate() {
        check_turn(i, turn, i + 1 == turns.len())?;
    }
    check_system_turns(turns)?;
    check_tool_pairs(turns)?;
    check_images(turns)?;
    check_breakpoints(body)
}

/// The most images one request may carry before the side limit drops from 8000 to 2000 pixels.
const MANY_IMAGES: usize = 20;
/// The longest side of an image, in a request of any size.
const MAX_IMAGE_SIDE: u32 = 8000;
/// The longest side of an image in a request with more than [`MANY_IMAGES`] images.
const MANY_IMAGE_SIDE: u32 = 2000;
/// The base64 data of one image, in bytes.
const MAX_IMAGE_BASE64: usize = 5_000_000;

/// Every image of the request (in a user turn or a tool result) is within the side and byte limits, the side limit being
/// the smaller one when the request has more than [`MANY_IMAGES`] images. An image whose header does not read is not
/// checked, as the API does not check what it cannot read either.
fn check_images(turns: &[Value]) -> Result<(), String> {
    let mut images = Vec::new();
    for (i, turn) in turns.iter().enumerate() {
        for (j, block) in turn["content"].as_array().into_iter().flatten().enumerate() {
            collect_images(&format!("messages.{i}.content.{j}"), block, &mut images);
        }
    }
    let many = images.len() > MANY_IMAGES;
    for (path, data) in images {
        if data.len() > MAX_IMAGE_BASE64 {
            return Err(format!(
                "{path}.image.source.base64.data: image exceeds 5 MB maximum: {} bytes",
                data.len()
            ));
        }
        let Some((w, h)) = spidair_image::from_base64(data).and_then(|bytes| spidair_image::dimensions(&bytes)) else {
            continue;
        };
        if w.max(h) > MAX_IMAGE_SIDE {
            return Err(format!(
                "{path}.image.source.base64.data: At least one of the image dimensions exceed max allowed size: {MAX_IMAGE_SIDE} pixels"
            ));
        }
        if many && w.max(h) > MANY_IMAGE_SIDE {
            return Err(format!(
                "{path}.image.source.base64.data: At least one of the image dimensions exceed max allowed size for many-image requests: {MANY_IMAGE_SIDE} pixels"
            ));
        }
    }
    Ok(())
}

/// The base64 data of the image blocks in `block`: the block itself, or the blocks of a tool result, with their paths.
fn collect_images<'a>(path: &str, block: &'a Value, out: &mut Vec<(String, &'a str)>) {
    match block["type"].as_str() {
        Some("image") => {
            if let Some(data) = block["source"]["data"].as_str() {
                out.push((path.to_owned(), data));
            }
        }
        Some("tool_result") => {
            for (k, inner) in block["content"].as_array().into_iter().flatten().enumerate() {
                collect_images(&format!("{path}.content.{k}"), inner, out);
            }
        }
        _ => {}
    }
}

/// The role, the content and the block types of one turn.
fn check_turn(i: usize, turn: &Value, last: bool) -> Result<(), String> {
    let role = turn["role"].as_str().unwrap_or_default();
    if !matches!(role, "user" | "assistant" | "system") {
        return Err(format!(
            "messages.{i}.role: must be \"user\", \"assistant\" or \"system\""
        ));
    }
    // "all messages must have non-empty content except for the optional final assistant message"
    let empty = match &turn["content"] {
        Value::String(text) => text.is_empty(),
        Value::Array(blocks) => blocks.is_empty(),
        _ => true,
    };
    if empty && !(last && role == "assistant") && !is_directive(turn) {
        return Err(format!(
            "messages.{i}.content: all messages must have non-empty content except for the optional final assistant message"
        ));
    }
    // Thinking is an output of the model: the API takes it back only in an assistant turn.
    let thinking = turn["content"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|block| matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking")));
    if thinking && role != "assistant" {
        return Err(format!(
            "messages.{i}.content: thinking blocks are only allowed in assistant messages"
        ));
    }
    Ok(())
}

/// A mid-conversation text system turn (a tool change) is valid only between a user turn (or an assistant turn that ends
/// in a server tool result) and an assistant turn, or at the very end of the array. The first rule is the API's live 400
/// text ("role 'system' must follow a 'user' message or an 'assistant' message ending in a server tool result"). The second
/// (precede an assistant turn or end the array) is the engine's reading, not seen in a live 400: unverified. The engine never
/// produces a server tool result, so the second form is accepted only when the body carries one.
///
/// A directive-only system turn (`content: []` with `output_config.effort`, Pi's effort marker) is valid at any position: the
/// API accepts it with the `mid-conversation-output-config` beta (live, 2026-12-17; without the beta it answers `Extra inputs
/// are not permitted`). A tool change may precede one, and a directive-only turn may follow a tool change.
fn check_system_turns(turns: &[Value]) -> Result<(), String> {
    for (i, turn) in turns.iter().enumerate() {
        if turn["role"] != "system" || is_directive(turn) {
            continue;
        }
        let follows = i > 0
            && (turns[i - 1]["role"] == "user"
                || (turns[i - 1]["role"] == "assistant" && ends_in_server_tool_result(&turns[i - 1])));
        if !follows {
            return Err(format!(
                "messages.{i}: role 'system' must follow a 'user' message or an 'assistant' message ending in a server tool result"
            ));
        }
        let precedes = turns
            .get(i + 1)
            .is_none_or(|next| next["role"] == "assistant" || is_directive(next));
        if !precedes {
            return Err(format!(
                "messages.{i}: role 'system' must precede an 'assistant' message or end the array"
            ));
        }
    }
    Ok(())
}

/// A directive-only system turn: no content, the effort in `output_config` (Pi's effort marker).
fn is_directive(turn: &Value) -> bool {
    turn["role"] == "system" && turn.get("output_config").is_some()
}

/// True when the last block of an assistant turn is a server tool result (`web_search_tool_result` and its kin).
fn ends_in_server_tool_result(turn: &Value) -> bool {
    turn["content"]
        .as_array()
        .and_then(|blocks| blocks.last())
        .and_then(|block| block["type"].as_str())
        .is_some_and(|kind| kind.ends_with("_tool_result") && kind != "tool_result")
}

/// Every `tool_use` of an assistant turn is answered by a `tool_result` in the next turn, and every `tool_result`
/// answers a `tool_use` of the turn before it.
fn check_tool_pairs(turns: &[Value]) -> Result<(), String> {
    for (i, turn) in turns.iter().enumerate() {
        let uses = block_ids(turn, "tool_use", "id");
        let results = block_ids(turn, "tool_result", "tool_use_id");
        if !results.is_empty() {
            let before = i.checked_sub(1).map(|j| block_ids(&turns[j], "tool_use", "id"));
            let answers_use = before.is_some_and(|before| results.iter().all(|id| before.contains(id)));
            if turn["role"] != "user" || !answers_use {
                return Err(format!(
                    "messages.{i}: tool_result block(s) provided when previous message does not contain tool_use"
                ));
            }
        }
        if uses.is_empty() {
            continue;
        }
        let next = turns
            .get(i + 1)
            .map(|next| block_ids(next, "tool_result", "tool_use_id"));
        match next {
            Some(answers) if turns[i + 1]["role"] == "user" => {
                if let Some(id) = uses.iter().find(|id| !answers.contains(id)) {
                    return Err(format!(
                        "messages.{}: tool_use ids were found without tool_result blocks immediately after: {id}",
                        i + 1
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "messages.{}: tool_use ids were found without tool_result blocks immediately after",
                    i + 1
                ));
            }
        }
    }
    Ok(())
}

/// The `key` of every block of `turn` whose type is `kind`.
fn block_ids(turn: &Value, kind: &str, key: &str) -> Vec<String> {
    turn["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == kind)
        .filter_map(|block| block[key].as_str().map(str::to_owned))
        .collect()
}

/// At most [`MAX_BREAKPOINTS`] blocks carry `cache_control`, across the tools, the system prompt and the messages.
fn check_breakpoints(body: &Value) -> Result<(), String> {
    let found: usize = ["tools", "system", "messages"]
        .iter()
        .map(|key| count_breakpoints(body.get(*key).unwrap_or(&Value::Null)))
        .sum();
    if found > MAX_BREAKPOINTS {
        return Err(format!(
            "A maximum of {MAX_BREAKPOINTS} blocks with cache_control may be provided. Found {found}."
        ));
    }
    Ok(())
}

fn count_breakpoints(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.contains_key("cache_control")) + map.values().map(count_breakpoints).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(count_breakpoints).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(messages: Value) -> Value {
        let mut body = json!({"model": "m"});
        body["messages"] = messages;
        body
    }

    fn cc() -> Value {
        json!({"type": "ephemeral"})
    }

    #[test]
    fn a_body_opens_on_a_user_message() {
        assert!(check(&body(json!([{"role": "user", "content": "hi"}]))).is_ok());
        assert!(check(&body(json!([]))).unwrap_err().contains("at least one message"));
        let assistant_first = body(json!([{"role": "assistant", "content": "hi"}]));
        assert!(check(&assistant_first).unwrap_err().contains("messages.0.role"));
    }

    #[test]
    fn a_system_turn_follows_a_user_turn_or_a_server_tool_result_turn() {
        let after_user = body(json!([
            {"role": "user", "content": "a"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "assistant", "content": "c"},
        ]));
        assert!(check(&after_user).is_ok());
        let after_tool_results = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "assistant", "content": "c"},
        ]));
        assert!(check(&after_tool_results).is_ok());
        let after_server_result = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "web_search_tool_result", "tool_use_id": "s1", "content": []}]},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "assistant", "content": "c"},
        ]));
        assert!(check(&after_server_result).is_ok());
    }

    #[test]
    fn a_system_turn_between_two_user_turns_is_refused() {
        // The second rule (live 400, claude-opus-5-5 build 4fe60c82, 2026-12-12): a prompt followed by a queued or
        // compaction user turn, with a tool change anchored to the first one.
        let between_users = body(json!([
            {"role": "user", "content": "a"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": "c"},
            {"role": "assistant", "content": "d"},
        ]));
        let error = check(&between_users).unwrap_err();
        assert!(error.contains("messages.1"), "{error}");
        assert!(
            error.contains("must precede an 'assistant' message or end the array"),
            "{error}"
        );
        let after_tool_results = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": "c"},
        ]));
        assert!(check(&after_tool_results).unwrap_err().contains("messages.3"));
    }

    #[test]
    fn a_system_turn_at_the_end_or_before_an_assistant_turn_after_a_user_run_is_accepted() {
        let run_then_assistant = body(json!([
            {"role": "user", "content": "a"},
            {"role": "user", "content": "b"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "assistant", "content": "c"},
        ]));
        assert!(check(&run_then_assistant).is_ok());
        let run_at_end = body(json!([
            {"role": "user", "content": "a"},
            {"role": "user", "content": "b"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
        ]));
        assert!(check(&run_at_end).is_ok());
    }

    #[test]
    fn a_system_turn_after_a_plain_assistant_turn_is_refused() {
        // The live 400 (claude-opus-5-5, 2026-12-11): role[47]=assistant role[48]=system.
        let after_assistant = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": "c"},
        ]));
        let error = check(&after_assistant).unwrap_err();
        assert!(error.contains("must follow a 'user' message"), "{error}");
        assert!(error.contains("messages.2"), "{error}");
        let after_tool_tool_use = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
        ]));
        assert!(check(&after_tool_tool_use).unwrap_err().contains("messages.2"));
    }

    #[test]
    fn a_system_turn_after_a_system_turn_is_refused() {
        let back_to_back = body(json!([
            {"role": "user", "content": "a"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "system", "content": [{"type": "tool_removal"}]},
            {"role": "user", "content": "c"},
        ]));
        // The first system turn is followed by a system turn, which the API refuses as "must precede": the position
        // rule is checked first for it.
        let error = check(&back_to_back).unwrap_err();
        assert!(error.contains("must precede an 'assistant' message"), "{error}");
        assert!(error.contains("messages.1"), "{error}");
        let after_system = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "assistant", "content": "c"},
        ]));
        assert!(check(&after_system).unwrap_err().contains("must follow"));
    }

    #[test]
    fn a_system_turn_after_a_plain_user_turn_is_accepted_and_a_leading_one_is_not() {
        let after_plain_user = body(json!([
            {"role": "user", "content": "a"},
            {"role": "system", "content": [{"type": "tool_addition"}]},
        ]));
        assert!(check(&after_plain_user).is_ok());
        let leading = body(json!([
            {"role": "user", "content": "a"},
        ]));
        assert!(check(&leading).is_ok());
        let mut opening_system = body(json!([
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": "a"},
        ]));
        assert!(check(&opening_system).unwrap_err().contains("messages.0.role"));
        opening_system["messages"][0]["role"] = json!("user");
        assert!(check(&opening_system).is_ok());
    }

    #[test]
    fn consecutive_user_turns_are_accepted_as_the_api_combines_them() {
        // The engine sends a notice as a user turn right after a user prompt; the API combines the two.
        let combined = body(json!([
            {"role": "user", "content": "a"},
            {"role": "user", "content": "b"},
        ]));
        assert!(check(&combined).is_ok());
    }

    #[test]
    fn a_tool_use_is_answered_in_the_next_user_turn() {
        let answered = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
        ]));
        assert!(check(&answered).is_ok());
        let unanswered = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": "b"},
        ]));
        assert!(check(&unanswered).unwrap_err().contains("without tool_result"));
        let system_between = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "system", "content": [{"type": "tool_addition"}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
        ]));
        assert!(
            check(&system_between)
                .unwrap_err()
                .contains("role 'system' must follow")
        );
    }

    #[test]
    fn a_tool_result_answers_a_tool_use_of_the_turn_before() {
        let orphan = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t9", "content": "ok"}]},
        ]));
        assert!(check(&orphan).unwrap_err().contains("does not contain tool_use"));
    }

    #[test]
    fn a_late_tool_result_is_accepted_only_right_after_its_call() {
        // Two panes: the other pane's user turn sits between the call and its result, so the call was answered
        // with a synthetic error result (the request conversion's rule), which the late result replaces in place.
        let late = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": "from the other pane"},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "done"}]},
        ]));
        assert!(check(&late).unwrap_err().contains("without tool_result"));
        let in_place = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "read", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "done"}]},
            {"role": "user", "content": "from the other pane"},
        ]));
        assert!(check(&in_place).is_ok());
    }

    #[test]
    fn only_the_final_assistant_turn_may_be_empty() {
        let empty_final_assistant = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": ""},
        ]));
        assert!(check(&empty_final_assistant).is_ok());
        let empty_middle = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": []},
            {"role": "user", "content": "c"},
        ]));
        assert!(check(&empty_middle).unwrap_err().contains("non-empty content"));
        let empty_final_user = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": "b"},
            {"role": "user", "content": ""},
        ]));
        assert!(check(&empty_final_user).unwrap_err().contains("non-empty content"));
    }

    #[test]
    fn at_most_four_breakpoints_across_tools_system_and_messages() {
        let four = json!({
            "model": "m",
            "tools": [{"name": "read", "cache_control": cc()}],
            "system": [{"type": "text", "text": "s", "cache_control": cc()}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "a", "cache_control": cc()}]},
                {"role": "assistant", "content": "b"},
                {"role": "user", "content": [{"type": "text", "text": "c", "cache_control": cc()}]},
            ],
        });
        assert!(check(&four).is_ok());
        let mut five = four;
        five["messages"][1]["content"] = json!([{"type": "text", "text": "b", "cache_control": cc()}]);
        assert!(check(&five).unwrap_err().contains("Found 5"));
    }

    #[test]
    fn thinking_blocks_are_for_assistant_turns() {
        let valid = body(json!([
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "thinking", "thinking": "t", "signature": "s"}]},
        ]));
        assert!(check(&valid).is_ok());
        let in_user = body(json!([
            {"role": "user", "content": [{"type": "redacted_thinking", "data": "d"}]},
        ]));
        assert!(check(&in_user).unwrap_err().contains("only allowed in assistant"));
    }
}
