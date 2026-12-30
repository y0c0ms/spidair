#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]
//! Prompt-cache control against a scripted server: the breakpoint cap on the wire, and the bust reasons and usage
//! recorded in the provider's `CacheStats`, over several requests of one provider.

use crate::common;

use std::sync::{Arc, Mutex};

use common::{Mock, Reply, collect, data, event, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, BustCause, CacheBust, CacheOptions, CacheStats, CacheUsage, provider_with_cache};
use spidair_types::{
    AssistantMessage, ContentBlock, Message, Secret, StopReason, StreamRequest, ThinkingLevel, ToolDef, UserMessage,
};

const ANTHROPIC: &str = "anthropic-messages";
const OPENAI: &str = "openai-completions";
/// About 3000 tokens: above the tail tolerance on its own.
const SYSTEM: &str = "sys";
const LONG: usize = 8_000;

fn key() -> Auth {
    Auth::ApiKey(Secret("test-key".into()))
}

fn anthropic_reply() -> Reply {
    Reply::Sse(vec![
        event(
            "message_start",
            &json!({"type": "message_start", "message": {"id": "msg_1", "model": "m1", "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "cache_creation_input_tokens": 0, "output_tokens": 1}}}),
        ),
        event(
            "content_block_start",
            &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        event(
            "content_block_delta",
            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}}),
        ),
        event("content_block_stop", &json!({"type": "content_block_stop", "index": 0})),
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ])
}

fn openai_reply() -> Reply {
    Reply::Sse(vec![
        data(
            &json!({"id": "c1", "model": "m1", "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]}),
        ),
        "data: [DONE]\n\n".to_owned(),
    ])
}

fn tool(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("{name} things"),
        parameters: json!({"type": "object", "properties": {}}),
        ..Default::default()
    }
}

fn user(text: &str) -> Message {
    UserMessage::new(text).into()
}

fn assistant(text: &str) -> Message {
    AssistantMessage {
        content: vec![ContentBlock::text(text)],
        api: ANTHROPIC.into(),
        provider: "test".into(),
        model: "m1".into(),
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    }
    .into()
}

/// A request for `api` at `url` with the default system prompt, two tools and `messages`.
fn request(api: &str, url: &str, messages: Vec<Message>) -> StreamRequest {
    let mut req = StreamRequest::new(model(api, url));
    req.system_prompt = SYSTEM.into();
    req.tools = vec![tool("read"), tool("bash")];
    req.messages = messages;
    req.session_id = Some("s1".into());
    req
}

/// A conversation whose first message is long (above the tail tolerance) and whose last message is short.
fn conversation(first: &str) -> Vec<Message> {
    vec![user(first), assistant("ok"), user("next question")]
}

fn long(c: char) -> String {
    c.to_string().repeat(LONG)
}

/// Sends each request in order through one provider; returns the bodies the server saw and the busts reported.
async fn run(
    api: &str,
    auth: Auth,
    max_breakpoints: usize,
    make: impl FnOnce(&str) -> Vec<StreamRequest>,
) -> (Vec<Value>, Vec<CacheBust>) {
    let (bodies, stats) = run_with_stats(api, auth, max_breakpoints, make).await;
    let busts = stats.recent().into_iter().filter_map(|s| s.bust).collect();
    (bodies, busts)
}

/// [`run`], returning the provider's stats instead of the busts.
async fn run_with_stats(
    api: &str,
    auth: Auth,
    max_breakpoints: usize,
    make: impl FnOnce(&str) -> Vec<StreamRequest>,
) -> (Vec<Value>, CacheStats) {
    let replies = (0..4)
        .map(|_| {
            if api == ANTHROPIC {
                anthropic_reply()
            } else {
                openai_reply()
            }
        })
        .collect();
    let mock = Mock::start(replies).await;
    let options = CacheOptions {
        max_breakpoints,
        ..CacheOptions::default()
    };
    let stats = options.stats.clone();
    let provider = provider_with_cache(&model(api, &mock.url), auth, options).unwrap();
    for req in make(&mock.url) {
        let events = collect(provider.as_ref(), req).await;
        assert_eq!(last(&events).0.error_message, None);
    }
    let bodies = mock.seen().into_iter().map(|s| s.body).collect();
    (bodies, stats)
}

/// Counts the `cache_control` markers anywhere in a body.
fn markers(v: &Value) -> usize {
    match v {
        Value::Array(items) => items.iter().map(markers).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(k, x)| usize::from(k == "cache_control") + markers(x))
            .sum(),
        _ => 0,
    }
}

fn has_marker(v: &Value) -> bool {
    markers(v) > 0
}

// ---- breakpoints on the wire ----

#[tokio::test]
async fn default_request_gets_system_last_tool_and_rolling_markers() {
    let (bodies, _) = run(ANTHROPIC, key(), 4, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    let b = &bodies[0];
    assert_eq!(markers(b), 3);
    assert!(has_marker(&b["system"][0]));
    assert!(!has_marker(&b["tools"][0]));
    assert!(has_marker(&b["tools"][1]));
    assert!(has_marker(&b["messages"][2]));
    assert!(!has_marker(&b["messages"][0]));
}

#[tokio::test]
async fn max_breakpoints_zero_sends_no_markers() {
    let (bodies, _) = run(ANTHROPIC, key(), 0, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    assert_eq!(markers(&bodies[0]), 0);
}

#[tokio::test]
async fn cap_lowered_to_two_keeps_the_rolling_marker_and_the_system_prompt() {
    let (bodies, _) = run(ANTHROPIC, key(), 2, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    let b = &bodies[0];
    assert_eq!(markers(b), 2);
    assert!(has_marker(&b["messages"][2]), "rolling marker stays");
    assert!(has_marker(&b["system"][0]), "system prompt stays");
    assert!(!has_marker(&b["tools"][1]), "the last tool gives way first");
}

#[tokio::test]
async fn oauth_request_with_four_markers_is_capped_and_keeps_rolling_first() {
    // Claude Code identity block and the system text are both marked on OAuth tokens: 4 markers before the cap.
    let oauth = || Auth::Bearer(Secret("sk-ant-oat-test".into()).into());
    let (wide, _) = run(ANTHROPIC, oauth(), 9, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    assert_eq!(markers(&wide[0]), 4, "above 4 is capped at 4, and four are present");
    let (three, _) = run(ANTHROPIC, oauth(), 3, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    let b = &three[0];
    assert_eq!(markers(b), 3);
    assert!(!has_marker(&b["tools"][1]), "tools go first");
    assert!(has_marker(&b["messages"][2]));
    let (two, _) = run(ANTHROPIC, oauth(), 2, |url| {
        vec![request(ANTHROPIC, url, conversation("hi"))]
    })
    .await;
    let b = &two[0];
    assert_eq!(markers(b), 2);
    assert!(has_marker(&b["messages"][2]), "rolling marker stays at cap 2");
    assert!(has_marker(&b["system"][0]), "the identity block keeps its marker");
    assert!(
        !has_marker(&b["system"][1]),
        "the system text gives way before the rolling marker"
    );
}

#[tokio::test]
async fn local_model_gets_no_markers_but_still_gets_the_stability_check() {
    let (bodies, busts) = run(OPENAI, key(), 4, |url| {
        let first = request(OPENAI, url, conversation(&long('x')));
        let mut second = request(OPENAI, url, conversation(&long('x')));
        second.system_prompt = format!("{SYSTEM} edited");
        vec![first, second]
    })
    .await;
    assert!(bodies.iter().all(|b| markers(b) == 0), "no markers on a local model");
    // The system prompt is a message in the OpenAI shape (index 0).
    assert_eq!(busts.len(), 1);
    assert!(
        busts[0]
            .reason
            .starts_with("message 0 of 4 (system) changed (first difference at char"),
        "{}",
        busts[0].reason
    );
}

// ---- busts, one reason each, over two requests ----

fn two_requests(first: Vec<Message>, second: Vec<Message>) -> impl FnOnce(&str) -> Vec<StreamRequest> {
    move |url| vec![request(ANTHROPIC, url, first), request(ANTHROPIC, url, second)]
}

#[tokio::test]
async fn a_normal_append_and_an_identical_request_are_not_busts() {
    let base = conversation(&long('x'));
    let mut appended = base.clone();
    appended.push(assistant("answer"));
    appended.push(user("one more"));
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        vec![
            request(ANTHROPIC, url, base.clone()),
            request(ANTHROPIC, url, appended),
            request(ANTHROPIC, url, base),
        ]
    })
    .await;
    assert!(busts.is_empty(), "{busts:?}");
}

#[tokio::test]
async fn editing_the_system_prompt_is_a_bust_with_the_reprocessed_tokens_and_warns_once() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.system_prompt = format!("{SYSTEM} edited");
        let third = second.clone();
        vec![first, second, third]
    })
    .await;
    assert_eq!(busts.len(), 1, "the same request again is not a new bust");
    assert!(
        busts[0]
            .reason
            .starts_with("system prompt changed (first difference at char"),
        "{}",
        busts[0].reason
    );
    // The mock reports 100 real input tokens for the first request, so the estimate of about 2000 is scaled down
    // to the real count (Node's scale, spidair#24). The unscaled count is covered by the unit tests.
    assert!(
        busts[0].reprocessed_tokens > 0 && busts[0].reprocessed_tokens < 500,
        "{}",
        busts[0].reprocessed_tokens
    );
}

#[tokio::test]
async fn reordering_tools_is_a_bust() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.tools.reverse();
        vec![first, second]
    })
    .await;
    assert_eq!(busts.len(), 1);
    assert_eq!(busts[0].reason, "tool list changed (tool order changed)");
}

#[tokio::test]
async fn a_changed_model_is_a_bust() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.model.id = "m2".into();
        vec![first, second]
    })
    .await;
    assert_eq!(busts.len(), 1);
    assert_eq!(busts[0].reason, "request settings changed (model: \"m1\" → \"m2\")");
}

#[tokio::test]
async fn an_edited_earlier_message_is_a_bust_that_names_the_message() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        vec![
            request(ANTHROPIC, url, conversation(&long('y'))),
            request(ANTHROPIC, url, conversation(&long('z'))),
        ]
    })
    .await;
    assert_eq!(busts.len(), 1);
    assert!(
        busts[0]
            .reason
            .starts_with("message 0 of 3 (user) changed (first difference at char 12 of"),
        "{}",
        busts[0].reason
    );
}

#[tokio::test]
async fn a_shorter_history_is_a_bust() {
    let (_, busts) = run(
        ANTHROPIC,
        key(),
        4,
        two_requests(
            vec![user(&long('x')), assistant("ok"), user(&long('y'))],
            vec![user(&long('x')), assistant("ok")],
        ),
    )
    .await;
    assert_eq!(busts.len(), 1);
    assert_eq!(busts[0].reason, "conversation shortened at message 2 (user)");
}

#[tokio::test]
async fn a_change_inside_the_tail_tolerance_is_not_reported() {
    let (_, busts) = run(
        ANTHROPIC,
        key(),
        4,
        two_requests(
            vec![user(&long('x')), assistant("ok"), user("short message")],
            vec![user(&long('x')), assistant("ok"), user("different but small")],
        ),
    )
    .await;
    assert!(busts.is_empty(), "{busts:?}");
}

#[tokio::test]
async fn max_tokens_sampling_and_effort_are_not_busts() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        // An effort model: the level is `output_config.effort`, and `thinking` is the same at every level.
        let effort_request = |level: ThinkingLevel| {
            let mut req = request(ANTHROPIC, url, conversation(&long('x')));
            req.model.compat = Some(json!({"forceAdaptiveThinking": true}));
            req.thinking = level;
            req
        };
        let first = effort_request(ThinkingLevel::Low);
        let mut second = effort_request(ThinkingLevel::High);
        second.max_tokens = Some(100);
        second.temperature = Some(0.7);
        vec![first, second]
    })
    .await;
    assert!(busts.is_empty(), "{busts:?}");
}

#[tokio::test]
async fn a_thinking_level_change_is_a_bust_that_names_the_thinking() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.thinking = ThinkingLevel::High;
        vec![first, second]
    })
    .await;
    assert_eq!(busts.len(), 1, "{busts:?}");
    assert!(busts[0].reason.starts_with("thinking changed ("), "{busts:?}");
}

#[tokio::test]
async fn a_single_text_block_and_the_same_text_as_a_string_are_one_prefix() {
    // The last user message is sent as a text block (it carries the marker); once it is no longer last it is a string.
    let text = long('X');
    let (_, busts) = run(
        ANTHROPIC,
        key(),
        4,
        two_requests(
            vec![UserMessage::new(vec![ContentBlock::text(text.clone())]).into()],
            vec![user(&text), assistant("ok"), user("next question")],
        ),
    )
    .await;
    assert!(busts.is_empty(), "{busts:?}");
}

#[tokio::test]
async fn multi_block_content_is_not_normalised_to_a_string() {
    let text = long('y');
    let (_, busts) = run(
        ANTHROPIC,
        key(),
        4,
        two_requests(
            vec![
                UserMessage::new(vec![ContentBlock::text(text.clone()), ContentBlock::text("b")]).into(),
                assistant("ok"),
                user("next"),
            ],
            vec![user(&format!("{text}b")), assistant("ok"), user("next")],
        ),
    )
    .await;
    assert_eq!(busts.len(), 1);
    assert!(
        busts[0].reason.starts_with("message 0 of 3 (user) changed"),
        "{}",
        busts[0].reason
    );
}

#[tokio::test]
async fn a_new_session_is_not_compared_with_the_last_one() {
    let (_, busts) = run(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.system_prompt = format!("{SYSTEM} edited");
        second.session_id = Some("s2".into());
        vec![first, second]
    })
    .await;
    assert!(busts.is_empty(), "{busts:?}");
}

// ---- the stats report ----

#[tokio::test]
async fn usage_and_busts_are_recorded_with_the_hit_rate_and_the_totals() {
    let (_, stats) = run_with_stats(ANTHROPIC, key(), 4, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut second = request(ANTHROPIC, url, conversation(&long('x')));
        second.system_prompt = format!("{SYSTEM} edited");
        vec![first, second]
    })
    .await;
    let recent = stats.recent();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].usage.cache_read, 90);
    assert_eq!(recent[0].usage.input, 10);
    assert_eq!(recent[1].usage.cache_write, 0);
    assert_eq!(recent[0].model, "m1");
    assert_eq!(stats.totals().requests, 2);
    assert_eq!(stats.totals().busts, 1);
    let report = stats.report();
    assert!(report.contains("Total 2 requests, 1 busts."), "{report}");
    assert!(report.contains("#1 m1  hit 90.0%"), "{report}");
    assert!(
        report.contains("BUST: system prompt changed (first difference at char"),
        "{report}"
    );
}

#[tokio::test]
async fn a_request_that_fails_keeps_its_entry_without_usage() {
    let stats = {
        let options = CacheOptions::default();
        let stats = options.stats.clone();
        let mock = Mock::start(vec![Reply::Status(400, vec![], "{}".into())]).await;
        let provider = provider_with_cache(&model(ANTHROPIC, &mock.url), key(), options).unwrap();
        let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, conversation("hi"))).await;
        assert!(last(&events).0.error_message.is_some());
        stats
    };
    let recent = stats.recent();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].usage, CacheUsage::default());
    assert!(stats.report().contains("hit n/a"));
}

/// Sends each request of `make` through one provider with `notify` set; returns the texts the notifier got.
async fn notified(api: &str, make: impl FnOnce(&str) -> Vec<StreamRequest>) -> (Vec<String>, CacheStats) {
    let texts = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&texts);
    let options = CacheOptions {
        notify: Some(Arc::new(move |text: &str, _: BustCause| {
            sink.lock().unwrap().push(text.to_owned());
        })),
        ..CacheOptions::default()
    };
    let stats = options.stats.clone();
    let mock = Mock::start((0..4).map(|_| anthropic_reply()).collect()).await;
    let provider = provider_with_cache(&model(api, &mock.url), key(), options).unwrap();
    for req in make(&mock.url) {
        let events = collect(provider.as_ref(), req).await;
        assert_eq!(last(&events).0.error_message, None);
    }
    let told = texts.lock().unwrap().clone();
    (told, stats)
}

#[tokio::test]
async fn a_bust_is_told_to_the_notifier_once_with_the_recorded_tokens_and_a_normal_append_is_not() {
    let (told, stats) = notified(ANTHROPIC, |url| {
        let first = request(ANTHROPIC, url, conversation(&long('x')));
        let mut appended = request(ANTHROPIC, url, conversation(&long('x')));
        appended.messages.push(assistant("answer"));
        appended.messages.push(user("more"));
        let mut edited = request(ANTHROPIC, url, conversation(&long('x')));
        edited.system_prompt = format!("{SYSTEM} edited");
        let again = edited.clone();
        vec![first, appended, edited, again]
    })
    .await;
    let recorded = stats.recent().into_iter().filter_map(|s| s.bust).collect::<Vec<_>>();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let bust = &recorded[0];
    assert_eq!(
        told,
        vec![format!(
            "Prompt cache will be busted: {}. About {} tokens will be reprocessed.",
            bust.reason, bust.reprocessed_tokens
        )],
        "one notice, the text of the recorded bust"
    );
    assert!(told[0].starts_with("Prompt cache will be busted: system prompt changed (first difference at char"));
}

#[tokio::test]
async fn forgetting_the_previous_request_after_a_compaction_is_not_a_bust() {
    let texts = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&texts);
    let options = CacheOptions {
        notify: Some(Arc::new(move |text: &str, _: BustCause| {
            sink.lock().unwrap().push(text.to_owned());
        })),
        ..CacheOptions::default()
    };
    let stats = options.stats.clone();
    let mock = Mock::start((0..2).map(|_| anthropic_reply()).collect()).await;
    let provider = provider_with_cache(&model(ANTHROPIC, &mock.url), key(), options).unwrap();
    let first = request(ANTHROPIC, &mock.url, conversation(&long('x')));
    collect(provider.as_ref(), first).await;
    // Compaction rewrites the conversation into a summary: the next request starts a new comparison.
    stats.forget_previous();
    let summary = request(
        ANTHROPIC,
        &mock.url,
        vec![user("summary of the earlier conversation"), user("next")],
    );
    collect(provider.as_ref(), summary).await;
    assert!(texts.lock().unwrap().is_empty(), "{:?}", texts.lock().unwrap());
    assert!(stats.recent().iter().all(|s| s.bust.is_none()));
}
