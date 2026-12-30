//! The cache warnings at a switch. A model switch, or a thinking change on an Anthropic model, in a session whose context the
//! next prompt would re-write: the warning comes at the switch (not only before the next request), with the tokens and the
//! dollars of that re-read. `cache-control.warn: false` shows none.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::interactive_pty::{ENTER, Harness, MODEL, Term, wait_for_requests};
use spidair_testkit::mock_anthropic::Reply;

const DOWN: &[u8] = b"\x1b[B";

/// The second model of the `/model` switch: priced like the first.
const ALT: &str = "claude-haiku-4-5";

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// The terminal is wider than the default 120 columns: a notice of this length is cut with `…` at 120.
const COLS: u16 = 200;

/// The screen with every run of whitespace (a wrap of a long notice) collapsed to one space.
fn flat(term: &Term) -> String {
    term.screen().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Points models.json at the mock: two models of one anthropic provider, both priced at `$3/M` input, the first one (and
/// the second) with thinking when `reasoning` is set.
fn price_models(h: &Harness, reasoning: bool) {
    let cost = || json!({"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75});
    let models = json!({"providers": {"anthropic": {
        "baseUrl": h.mock.base_url(),
        "apiKey": "test-key",
        "models": [{"id": MODEL, "reasoning": reasoning}, {"id": ALT, "reasoning": reasoning}],
        "modelOverrides": {MODEL: {"subagent": true, "cost": cost()}, ALT: {"subagent": true, "cost": cost()}}
    }}});
    fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
}

/// A session of one exchange answered just now, whose last response used `tokens` tokens of context: the next prompt
/// re-reads that context, and no idle question applies (the answer is recent).
fn recent_session(h: &Harness, tokens: u64) -> PathBuf {
    let now = now_ms();
    let header = json!({"type": "session", "version": 3, "id": "switch", "timestamp": "2026-11-26T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let user = json!({"type": "message", "id": "u0", "parentId": null, "timestamp": "2026-11-26T00:00:01.000Z",
        "message": {"role": "user", "content": format!("an earlier question {}", "q".repeat(8000)), "timestamp": now - 1000}});
    let answer = json!({"type": "message", "id": "a0", "parentId": "u0", "timestamp": "2026-11-26T00:00:02.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "an earlier answer"}],
            "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop", "timestamp": now,
            "usage": {"input": tokens - 100, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": tokens,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
    let mut text = [header, user, answer].map(|v: Value| v.to_string()).join("\n");
    text.push('\n');
    let path = h.agent.join("switch.jsonl");
    fs::write(&path, text).unwrap();
    path
}

/// Starts the app on `session` in a [`COLS`]-wide terminal.
fn spawn_on(h: &Harness, session: &Path, extra: &[(&str, &str)]) -> Term {
    h.spawn_sized(&["--session", session.to_str().unwrap()], extra, COLS, 36)
}

/// Switches to the second model with the `/model` panel.
fn switch_to_alt_model(term: &mut Term) {
    term.wait_for(MODEL);
    term.type_line("/model");
    term.wait_for("alt+s star");
    term.send(b"claude-haiku");
    term.wait_for("filter: claude-haiku");
    term.send(ENTER);
    term.wait_settled(std::time::Duration::from_millis(100));
    term.send(ENTER);
    term.wait_for(&format!("Model: anthropic/{ALT}"));
}

#[test]
fn a_model_switch_warns_at_the_switch_with_the_reread_tokens_and_dollars() {
    let h = Harness::new(vec![]);
    price_models(&h, false);
    let session = recent_session(&h, 50_100);
    let mut term = spawn_on(&h, &session, &[]);
    switch_to_alt_model(&mut term);
    // Nothing is sent: the warning is at the switch, not at the next prompt.
    term.wait_for("busted by the switch");
    let text = flat(&term);
    assert!(
        text.contains("Prompt cache will be busted by the switch to anthropic/claude-haiku-4-5"),
        "{text}"
    );
    assert!(text.contains("about 50100 tokens will be re-written"), "{text}");
    assert!(
        text.contains("$0.30"),
        "the write at $6/M (2x the $3 input, 1 h): {text}"
    );
    assert!(h.mock.requests().is_empty(), "no request was sent");
}

#[test]
fn a_thinking_change_before_any_request_applies_at_the_next_request_without_a_question() {
    // No request of the session has fixed the effort yet, so nothing is cached: the change costs nothing and is not asked.
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models(&h, true);
    let session = recent_session(&h, 50_100);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("Thinking level: low");
    let text = flat(&term);
    assert!(text.contains("applies from your next request"), "{text}");
    assert!(!text.contains("Switch now"), "no question: {text}");
    assert!(!text.contains("busted"), "no cache warning: {text}");
    assert!(h.mock.requests().is_empty(), "no request was sent by the change");
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(thinking_of(&requests[0])["budget_tokens"], 2048, "low");
}

/// The `anthropic` models of `price_models`, and the model of `reasoning`: `native` marks the model as one that takes
/// mid-conversation effort (`supportsMidConvoEffort`), so its level changes switch without a question.
pub(crate) fn price_models_with_native(h: &Harness, native: bool) {
    price_models_with_compat(h, &json!({"supportsMidConvoEffort": native}));
}

/// `price_models_with_native` with the compat flags of the model given.
fn price_models_with_compat(h: &Harness, compat: &Value) {
    let cost = || json!({"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75});
    let models = json!({"providers": {"anthropic": {
        "baseUrl": h.mock.base_url(),
        "apiKey": "[REDACTED:Generic Password Field]",
        "models": [{"id": MODEL, "reasoning": true, "compat": compat}, {"id": ALT, "reasoning": true}],
        "modelOverrides": {MODEL: {"subagent": true, "cost": cost()}, ALT: {"subagent": true, "cost": cost()}}
    }}});
    fs::write(h.agent.join("models.json"), models.to_string()).unwrap();
}

/// A session of one exchange answered just now at `thinking` (a `thinking_level_change` before it), whose last request read
/// `read` and wrote `write` cached tokens and was sent with the request settings `settings` (none when `None`).
pub(crate) fn answered_session(h: &Harness, id: &str, read: u64, write: u64, settings: Option<&str>) -> PathBuf {
    let now = now_ms();
    let header = json!({"type": "session", "version": 3, "id": id, "timestamp": "2026-11-26T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let level = json!({"type": "thinking_level_change", "id": "t0", "parentId": null, "timestamp": "2026-11-26T00:00:00.500Z",
        "thinkingLevel": "medium"});
    let user = json!({"type": "message", "id": "u0", "parentId": "t0", "timestamp": "2026-11-26T00:00:01.000Z",
        "message": {"role": "user", "content": "an earlier question", "timestamp": now - 1000}});
    let mut answer = json!({"type": "message", "id": "a0", "parentId": "u0", "timestamp": "2026-11-26T00:00:02.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "an earlier answer"}],
            "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop", "timestamp": now,
            "thinkingLevel": "medium",
            "usage": {"input": 100, "output": 100, "cacheRead": read, "cacheWrite": write, "totalTokens": read + write + 200,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
    if let Some(settings) = settings {
        answer["message"]["requestSettings"] = json!(settings);
    }
    let mut text = [header, level, user, answer].map(|v: Value| v.to_string()).join("\n");
    text.push('\n');
    let path = h.agent.join(format!("{id}.jsonl"));
    fs::write(&path, text).unwrap();
    path
}

/// The text of the body's messages' text blocks, as the mock received them.
fn sent_texts(body: &Value) -> String {
    body["messages"].to_string()
}

/// The `thinking` object of a request, as the mock received it.
fn thinking_of(body: &Value) -> Value {
    body["thinking"].clone()
}

#[test]
fn a_level_change_on_a_model_without_a_cache_safe_switch_asks_with_its_cost_and_switch_now_applies_it() {
    let h = Harness::new(vec![Reply::Text("ok".into()), Reply::Text("ok".into())]);
    price_models_with_native(&h, false);
    // 50,000 tokens read from the cache at the last request: a re-read at the 1 h cache-write price ($6/M) is $0.30.
    let session = answered_session(&h, "ask-level", 50_000, 0, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("Switch now");
    let text = flat(&term);
    assert!(
        text.contains("anthropic does not support changing the thinking effort mid-session"),
        "{text}"
    );
    assert!(text.contains("without re-reading the cached prompt"), "{text}");
    assert!(
        text.contains("Changing the thinking level to low costs about $0.30"),
        "{text}"
    );
    assert!(h.mock.requests().is_empty(), "nothing is sent by the question");
    term.send(ENTER);
    term.wait_for("Thinking level: low. It applies from your next request.");
    assert!(h.mock.requests().is_empty(), "the switch sends nothing by itself");
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    // Medium's budget is 8192 tokens and low's 2048: the request after the switch sends low.
    assert_eq!(
        thinking_of(&requests[0])["budget_tokens"],
        2048,
        "{}",
        thinking_of(&requests[0])
    );
    let session_text = fs::read_to_string(&session).unwrap();
    assert!(
        session_text.contains("\"thinkingLevel\":\"low\""),
        "the change is recorded in the session"
    );
}

#[test]
fn a_level_change_on_a_model_that_keeps_its_cache_is_applied_without_a_question() {
    // hy4-flash-free (opencode-go) keeps its cache on a plain level change (`levelChangeKeepsCache`, issue #47): the change
    // is applied at the next request, with no question and no re-read cost, and no text directive.
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_compat(&h, &json!({"levelChangeKeepsCache": true}));
    let session = answered_session(&h, "keeps-cache", 50_000, 0, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("Thinking level: low. It applies from your next request.");
    assert!(!term.screen().contains("Switch now"), "no question:\n{}", term.screen());
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(
        thinking_of(&requests[0])["budget_tokens"],
        2048,
        "the next request sends low"
    );
    assert!(
        !requests[0]["messages"].to_string().contains("[reasoning effort"),
        "the level is in the request, not in the text"
    );
}

#[test]
fn keep_the_current_level_changes_nothing_and_sends_nothing() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, false);
    let session = answered_session(&h, "keep-level", 50_000, 0, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("Switch now");
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("Thinking level: medium (kept)");
    assert!(h.mock.requests().is_empty(), "no request was sent");
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(
        thinking_of(&requests[0])["budget_tokens"],
        8192,
        "the level stays medium"
    );
}

/// The `output_config` markers of a request's messages.
fn has_markers(body: &Value) -> bool {
    body["messages"].to_string().contains("output_config")
}

/// Thinking off and on re-reads the conversation on Anthropic (measured), also on a model that switches between its levels
/// freely: it is asked, with the cost, and not refused. The agreed re-read is no cache bust to report.
#[test]
fn thinking_off_and_on_again_asks_with_the_cost_and_switch_now_applies_it() {
    let h = Harness::new(
        ["one-reply", "two-reply", "three-reply"]
            .map(|t| Reply::Text(t.into()))
            .into(),
    );
    price_models_with_native(&h, true);
    let session = answered_session(&h, "off-and-on", 50_000, 0, None);
    // Long enough that a change of the requests before it counts as a cache bust.
    let long = format!("an earlier question {}", "q".repeat(40_000));
    let text = fs::read_to_string(&session)
        .unwrap()
        .replace("an earlier question", &long);
    fs::write(&session, text).unwrap();
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking off");
    term.wait_for("Switch now");
    let text = flat(&term);
    for part in [
        "anthropic does not support turning thinking off mid-session without re-reading the cached prompt, about 50,000 tokens.",
        "Turning thinking off costs about $0.30",
        "Compact, then switch",
        "Keep the current level",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    term.send(ENTER);
    term.wait_for("Thinking level: off. It applies from your next request.");
    assert!(h.mock.requests().is_empty(), "the switch sends nothing by itself");
    term.type_line("first");
    // The session was written by another build: that question is another one.
    term.wait_for("Send now");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(thinking_of(&requests[0]), json!({"type": "disabled"}));
    assert!(!has_markers(&requests[0]));
    term.wait_for("one-reply");
    term.wait_settled(std::time::Duration::from_millis(100));

    term.type_line("/thinking high");
    term.wait_for("Turning thinking on (high) costs about");
    h.mock.expect_bust("thinking turned on, agreed to");
    term.send(ENTER);
    term.wait_for("Thinking level: high. It applies from your next request.");
    term.type_line("second");
    let requests = wait_for_requests(&h.mock, 2);
    assert_eq!(thinking_of(&requests[1])["type"], "adaptive");
    assert!(has_markers(&requests[1]));
    term.wait_for("two-reply");
    term.wait_settled(std::time::Duration::from_millis(100));
    term.type_line("third");
    let requests = wait_for_requests(&h.mock, 3);
    let sent = sent_texts(&requests[2]);
    assert!(!sent.contains("[engine notice]"), "the operator agreed to it: {sent}");
    assert!(!term.screen().contains("will be busted"), "{}", term.screen());
}

#[test]
fn keep_leaves_thinking_on_when_off_was_chosen() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "keep-on", 50_000, 0, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking off");
    term.wait_for("Switch now");
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("Thinking level: medium (kept)");
    assert!(h.mock.requests().is_empty(), "nothing was sent");
    let saved = fs::read_to_string(&session).unwrap();
    assert!(!saved.contains("\"thinkingLevel\":\"off\""), "{saved}");
}

#[test]
fn compact_then_switch_compacts_first_and_the_level_rides_on_the_rewrite() {
    let h = Harness::new(vec![Reply::Text("ok".into()), Reply::Text("summary".into())]);
    price_models_with_native(&h, false);
    // The exchanges, at medium: a request has fixed the effort, so the change is asked.
    let session = exchanges_session(&h);
    let text = fs::read_to_string(&session).unwrap().replace(
        "\"role\":\"assistant\"",
        "\"role\":\"assistant\",\"thinkingLevel\":\"medium\"",
    );
    let level = json!({"type": "thinking_level_change", "id": "t0", "parentId": null, "timestamp": "2026-11-26T00:00:00.500Z",
        "thinkingLevel": "medium"});
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lines.insert(1, level.to_string());
    fs::write(&session, format!("{}\n", lines.join("\n"))).unwrap();
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/thinking low");
    term.wait_for("Switch now");
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("Thinking level: low. It applies from your next request.");
    assert!(
        fs::read_to_string(&session)
            .unwrap()
            .contains("\"type\":\"compaction\""),
        "the compaction ran before the level was applied"
    );
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(
        thinking_of(requests.last().unwrap())["budget_tokens"],
        2048,
        "the rewrite sends low"
    );
}

#[test]
fn a_resumed_session_whose_settings_changed_asks_before_it_sends_and_not_now_keeps_the_prompt() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, true);
    // The session's last request read 40,000 and wrote 10,000 cached tokens, sent by a build without these settings.
    let session = answered_session(&h, "resume-ask", 40_000, 10_000, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    // A prompt that no other text on the screen or in the session contains.
    term.type_line("zebra quokka");
    term.wait_for("Not now");
    let text = flat(&term);
    assert!(text.contains("spidair or its settings changed"), "{text}");
    assert!(
        text.contains("costs about $0.30") && text.contains("about 50,000 tokens"),
        "{text}"
    );
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    term.wait_settled(std::time::Duration::from_millis(400));
    assert!(h.mock.requests().is_empty(), "Not now sends nothing");
    assert!(
        !term.screen().contains("Send now"),
        "the question is closed:\n{}",
        term.screen()
    );
    // Enter alone sends what the editor holds.
    term.send(ENTER);
    term.wait_for("Send now");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    // The last message of the request is the effort marker, not the prompt.
    let sent = sent_texts(&requests[0]);
    assert!(
        sent.contains("zebra quokka"),
        "the prompt was back in the editor: {sent}"
    );
}

#[test]
fn go_ahead_sends_the_resumed_prompt_with_the_settings_of_this_build() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "resume-go", 40_000, 10_000, None);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("hi");
    term.wait_for("Send now");
    term.send(ENTER);
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(
        thinking_of(&requests[0])["block_binding"],
        json!({"prefix_mismatch_behavior": "drop_block"}),
        "this build's thinking settings on the wire"
    );
    assert_eq!(
        requests[0]["output_config"],
        json!({"effort": "low"}),
        "the constant top-level effort"
    );
    // The answer records the settings it was sent with, so the next prompt of the session is not asked about again.
    wait_for_session_text(&session, "\"requestSettings\":\"mid-convo-effort-1/");
    term.wait_for("ok");
    term.type_line("again");
    let requests = wait_for_requests(&h.mock, 2);
    assert_eq!(requests.len(), 2, "the second prompt is sent without a question");
    assert!(
        !term.screen().contains("Send now"),
        "no second question:\n{}",
        term.screen()
    );
}

/// Waits until the session file contains `text` (the engine writes it after the answer).
fn wait_for_session_text(session: &Path, text: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !fs::read_to_string(session).unwrap().contains(text) {
        assert!(std::time::Instant::now() < deadline, "no {text} in the session file");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_model_switch_is_not_told_to_the_agent_as_a_cache_bust() {
    let h = Harness::new(vec![
        Reply::Text("alpha-reply".into()),
        Reply::Text("beta-reply".into()),
        Reply::Text("gamma-reply".into()),
    ]);
    price_models(&h, false);
    let session = recent_session(&h, 50_100);
    let mut term = spawn_on(&h, &session, &[]);
    // A request before the switch: without one there is no cache that the switch could bust.
    term.wait_for(MODEL);
    term.type_line("first");
    wait_for_requests(&h.mock, 1);
    term.wait_for("alpha-reply");
    term.wait_settled(std::time::Duration::from_millis(100));
    h.mock.expect_bust("the model switch");
    switch_to_alt_model(&mut term);
    term.type_line("hi");
    wait_for_requests(&h.mock, 2);
    // The bust of the request itself (the warning at the switch reads "busted by the switch").
    term.wait_for("will be busted:");
    term.wait_for("beta-reply");
    term.wait_settled(std::time::Duration::from_millis(100));
    // A notice for the agent rides on the request after the busted one.
    term.type_line("again");
    let requests = wait_for_requests(&h.mock, 3);
    assert!(
        !sent_texts(&requests[2]).contains("[engine notice]"),
        "the switch is on the screen only: {}",
        sent_texts(&requests[2])
    );
}

#[test]
fn cache_control_warn_false_shows_no_switch_warning() {
    let h = Harness::new(vec![]);
    price_models(&h, false);
    // The user settings of the run (`SPIDAIR_USER_SETTINGS`), as an operator sets `cache-control.warn` there.
    let user_settings = h.agent.join("user-settings.json");
    fs::write(&user_settings, json!({"cache-control": {"warn": false}}).to_string()).unwrap();
    let session = recent_session(&h, 50_100);
    let extra = [("SPIDAIR_USER_SETTINGS", user_settings.to_str().unwrap())];
    let mut term = spawn_on(&h, &session, &extra);
    switch_to_alt_model(&mut term);
    term.wait_settled(std::time::Duration::from_millis(400));
    assert!(!term.screen().contains("busted"), "no warning:\n{}", term.screen());
}

/// The issue's session (#35): an answer that used 431279 tokens, a model change, then a compaction whose kept messages
/// are the prompt and that answer. The next prompt follows the compaction: the stale usage is no size for a warning.
fn compacted_session(h: &Harness) -> PathBuf {
    let header = json!({"type": "session", "version": 3, "id": "compacted", "timestamp": "1970-01-01T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let user = json!({"type": "message", "id": "u0", "parentId": null, "timestamp": "1970-01-01T00:00:01.000Z",
        "message": {"role": "user", "content": "an earlier question", "timestamp": 1_000}});
    let answer = json!({"type": "message", "id": "a0", "parentId": "u0", "timestamp": "1970-01-01T00:00:02.000Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "an earlier answer"}],
            "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop", "timestamp": 2_000,
            "usage": {"input": 431_179, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 431_279,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
    let switch = json!({"type": "model_change", "id": "m1", "parentId": "a0", "timestamp": "1970-01-01T00:00:03.000Z",
        "provider": "anthropic", "modelId": MODEL});
    let compaction = json!({"type": "compaction", "id": "c1", "parentId": "m1", "timestamp": "1970-01-01T00:20:00.000Z",
        "summary": "the summary", "firstKeptEntryId": "u0", "tokensBefore": 431_279});
    let mut text = [header, user, answer, switch, compaction]
        .map(|v: Value| v.to_string())
        .join("\n");
    text.push('\n');
    let path = h.agent.join("compacted.jsonl");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_switch_after_a_compaction_warns_nothing_and_the_next_prompt_asks_nothing() {
    let h = Harness::new(vec![]);
    price_models(&h, false);
    let session = compacted_session(&h);
    let mut term = spawn_on(&h, &session, &[]);
    switch_to_alt_model(&mut term);
    term.type_line("hi");
    term.wait_settled(std::time::Duration::from_millis(400));
    let text = flat(&term);
    assert!(!text.contains("busted"), "no cache warning after a compaction: {text}");
    assert!(
        !text.contains("Compact first"),
        "no idle question after a compaction: {text}"
    );
}

/// Eight exchanges of 8,000 characters, the last one answered just now with a usage of 50,100 tokens: a compaction keeps
/// the last exchange and summarises the rest.
fn exchanges_session(h: &Harness) -> PathBuf {
    let now = now_ms();
    let header = json!({"type": "session", "version": 3, "id": "exchanges", "timestamp": "2026-11-26T00:00:00.000Z",
        "cwd": h.cwd.to_str().unwrap()});
    let mut lines = vec![header.to_string()];
    let mut parent: Value = Value::Null;
    for i in 0..8 {
        let (user_id, answer_id) = (format!("u{i}"), format!("a{i}"));
        let usage = if i == 7 { 50_100 } else { 1_000 };
        let user = json!({"type": "message", "id": user_id, "parentId": parent, "timestamp": "2026-11-26T00:00:01.000Z",
            "message": {"role": "user", "content": format!("an earlier question {i} {}", "q".repeat(8000)), "timestamp": now - 1000}});
        let answer = json!({"type": "message", "id": answer_id, "parentId": user_id, "timestamp": "2026-11-26T00:00:02.000Z",
            "message": {"role": "assistant", "content": [{"type": "text", "text": format!("an earlier answer {i} {}", "a".repeat(8000))}],
                "api": "anthropic-messages", "provider": "anthropic", "model": MODEL, "stopReason": "stop", "timestamp": now,
                "usage": {"input": usage - 100, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": usage,
                    "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}});
        lines.push(user.to_string());
        lines.push(answer.to_string());
        parent = Value::String(format!("a{i}"));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let path = h.agent.join("exchanges.jsonl");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn a_switch_right_after_an_in_process_compaction_warns_nothing() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models(&h, false);
    let session = exchanges_session(&h);
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for(MODEL);
    term.type_line("/compact");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !fs::read_to_string(&session)
        .unwrap()
        .contains("\"type\":\"compaction\"")
    {
        assert!(
            std::time::Instant::now() < deadline,
            "no compaction entry:\n{}",
            term.screen()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    switch_to_alt_model(&mut term);
    term.type_line("hi");
    term.wait_settled(std::time::Duration::from_millis(400));
    let text = flat(&term);
    assert!(!text.contains("busted"), "no cache warning after a compaction: {text}");
    assert!(
        !text.contains("Compact first"),
        "no idle question after a compaction: {text}"
    );
}

/// Appends `entries` to the session at `path`, each a child of the one before it (the first of the answer `a0`).
fn append_entries(path: &Path, entries: &[Value]) {
    let mut text = fs::read_to_string(path).unwrap();
    let mut parent = "a0".to_owned();
    for (i, entry) in entries.iter().enumerate() {
        let mut entry = entry.clone();
        let id = format!("later{i}");
        entry["id"] = json!(id);
        entry["parentId"] = json!(parent);
        entry["timestamp"] = json!("2026-11-26T00:00:03.000Z");
        text.push_str(&entry.to_string());
        text.push('\n');
        parent = id;
    }
    fs::write(path, text).unwrap();
}

/// Resumes `session` and sends one prompt; the `thinking` budget of its request.
fn resumed_budget(h: &Harness, session: &Path) -> Value {
    let mut term = spawn_on(h, session, &[]);
    term.wait_for("an earlier answer");
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    thinking_of(&requests[0])["budget_tokens"].clone()
}

#[test]
fn a_level_switched_just_before_quitting_is_sent_after_the_resume() {
    // The operator answered "Switch now" and quit: the session records low after a reply that was sent at medium.
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, false);
    let session = answered_session(&h, "switched-then-quit", 50_000, 0, None);
    append_entries(
        &session,
        &[json!({"type": "thinking_level_change", "thinkingLevel": "low"})],
    );
    assert_eq!(
        resumed_budget(&h, &session),
        2048,
        "low, not the medium of the last reply"
    );
}

#[test]
fn a_model_switched_just_before_quitting_is_sent_its_own_level_after_the_resume() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, false);
    let session = answered_session(&h, "model-then-quit", 50_000, 0, None);
    append_entries(
        &session,
        &[
            json!({"type": "thinking_level_change", "thinkingLevel": "low"}),
            json!({"type": "model_change", "provider": "anthropic", "modelId": ALT}),
        ],
    );
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for("an earlier answer");
    term.type_line("hi");
    let requests = wait_for_requests(&h.mock, 1);
    assert_eq!(requests[0]["model"], ALT, "the model switched to");
    assert_eq!(
        thinking_of(&requests[0])["budget_tokens"],
        2048,
        "the first model's medium does not bind the second"
    );
}

#[test]
fn a_resume_after_a_usage_limit_still_asks_before_it_re_writes_the_prompt() {
    let h = Harness::new(vec![Reply::Text("ok".into())]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "limit-then-resume", 40_000, 10_000, None);
    append_entries(
        &session,
        &[
            json!({"type": "message", "message": {"role": "assistant", "content": [], "api": "anthropic-messages",
            "provider": "anthropic", "model": MODEL, "stopReason": "error", "errorMessage": "429 usage limit reached",
            "thinkingLevel": "medium", "timestamp": now_ms(),
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}}),
        ],
    );
    let mut term = spawn_on(&h, &session, &[]);
    term.wait_for("an earlier answer");
    term.type_line("hi");
    term.wait_for("Send now");
    let text = flat(&term);
    assert!(
        text.contains("costs about $0.30") && text.contains("about 50,000 tokens"),
        "{text}"
    );
    assert!(h.mock.requests().is_empty(), "nothing is sent before the answer");
}

#[test]
fn a_prompt_after_a_revert_keeps_the_cached_prefix_and_shows_no_warning() {
    let h = Harness::new(vec![
        Reply::Text("the first answer".into()),
        Reply::Text("the second answer".into()),
        Reply::Text("the third answer".into()),
    ]);
    price_models(&h, false);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("the first prompt");
    term.wait_for("the first answer");
    term.wait_settled(std::time::Duration::from_millis(100));
    term.type_line("the second prompt");
    term.wait_for("the second answer");
    term.wait_settled(std::time::Duration::from_millis(100));
    let before = h.mock.cache_usage();
    assert_eq!(before.len(), 2);
    let kept_prefix = before[0].0 + before[0].1;

    term.type_line("/revert");
    term.wait_for("Reverted to before your last prompt");
    term.wait_settled(std::time::Duration::from_millis(200));
    for _ in 0.."the second prompt".len() {
        term.send(b"\x7f");
    }
    h.mock
        .expect_bust("the conversation moved back before the second prompt");
    term.type_line("a new prompt");
    term.wait_for("the third answer");
    term.wait_settled(std::time::Duration::from_millis(100));

    assert!(
        !flat(&term).contains("busted"),
        "no cache warning after a revert: {}",
        flat(&term)
    );
    let after = h.mock.cache_usage();
    assert_eq!(after.len(), 3);
    assert_eq!(after[2].0, kept_prefix, "the kept prefix is read from the cache");
}

#[test]
fn thinking_off_at_startup_is_refused_on_a_session_sent_with_thinking_on() {
    // Off removes the thinking parameter from every request, which re-reads the cached prompt on any model.
    let h = Harness::new(vec![]);
    price_models_with_native(&h, true);
    let session = answered_session(&h, "off-at-startup", 40_000, 10_000, None);
    let term = h.spawn_sized(
        &["--session", session.to_str().unwrap(), "--thinking", "off", "-p", "hi"],
        &[],
        COLS,
        36,
    );
    term.wait_for("turned off in the middle of this session");
    assert!(h.mock.requests().is_empty(), "no request was sent");
}
