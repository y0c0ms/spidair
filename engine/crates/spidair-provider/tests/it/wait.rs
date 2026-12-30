//! Requests that wait for a usage window or a refusal (`StreamRequest::longest_wait`), against the scripted server.

use crate::common;

use std::time::{Duration, Instant};

use common::{Mock, Reply, collect, event, last, model};
use serde_json::json;
use spidair_provider::{Auth, BearerToken, MAX_RETRIES, provider_for};
use spidair_types::{
    AssistantEvent, CancelToken, RequestWait, Secret, StopReason, StreamRequest, UserMessage, WAIT_TOO_LONG_KEY,
    WaitReason, ids,
};

const ANTHROPIC: &str = "anthropic-messages";
const OPENAI: &str = "openai-completions";
const LIMIT: &str = r#"{"type":"error","error":{"type":"rate_limit_error","message":"over the limit"}}"#;

fn key() -> Auth {
    Auth::ApiKey(Secret("test-key".into()))
}

/// A request that may wait up to `hours`.
fn request(api: &str, url: &str, hours: u64) -> StreamRequest {
    let mut req = StreamRequest::new(model(api, url));
    req.messages = vec![UserMessage::new("hi").into()];
    req.longest_wait = Some(Duration::from_hours(hours));
    req
}

/// The answer of a request that passes.
fn answer(text: &str) -> Reply {
    Reply::Sse(vec![
        event(
            "message_start",
            &json!({"type": "message_start", "message": {"id": "m", "model": "m1", "usage": {"input_tokens": 1}}}),
        ),
        event(
            "content_block_start",
            &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": text}}),
        ),
        event("content_block_stop", &json!({"type": "content_block_stop", "index": 0})),
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ])
}

fn used_up(reset_secs: u64) -> Reply {
    Reply::Status(
        429,
        vec![
            ("anthropic-ratelimit-unified-status", "rejected"),
            ("anthropic-ratelimit-unified-representative-claim", "seven_day"),
            ("anthropic-ratelimit-unified-reset", reset_secs.to_string().leak()),
            ("x-should-retry", "false"),
        ],
        LIMIT.into(),
    )
}

fn waits(events: &[AssistantEvent]) -> Vec<&RequestWait> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AssistantEvent::Waiting { wait } => Some(wait),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_used_up_window_is_waited_for_and_the_same_bytes_are_sent_after_it() {
    let reset = ids::now_ms() / 1000 + 2;
    let mock = Mock::start(vec![used_up(reset), answer("on it goes")]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, 167)).await;
    assert!(ids::now_ms() >= reset * 1000, "not sent before the reset");
    assert_eq!(last(&events).0.text(), "on it goes");
    let waits = waits(&events);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].reason, WaitReason::UsageLimit);
    assert_eq!(
        (waits[0].until, waits[0].window.as_deref()),
        (Some(reset * 1000), Some("weekly"))
    );
    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].raw, seen[1].raw, "byte for byte, so the prompt cache holds");
    assert_eq!(seen[0].headers, seen[1].headers);
}

/// The network goes away while the request waits, and is still gone after the reset and the short retries: the request goes
/// on, and the answer is dated after the wait (its age tells how long the prompt cache has been idle).
#[tokio::test]
async fn an_outage_that_begins_during_the_wait_does_not_end_the_request() {
    let reset = ids::now_ms() / 1000 + 2;
    let mut replies = vec![used_up(reset)];
    replies.extend((0..=MAX_RETRIES).map(|_| Reply::Down));
    replies.push(answer("still here"));
    let mock = Mock::start(replies).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, 167)).await;
    let message = last(&events).0;
    assert_eq!(message.text(), "still here");
    assert!(
        message.timestamp >= reset * 1000,
        "dated {} for a reset at {reset}",
        message.timestamp
    );
    let reasons: Vec<WaitReason> = waits(&events).iter().map(|w| w.reason).collect();
    assert_eq!(reasons, [WaitReason::UsageLimit, WaitReason::Unavailable]);
    let seen = mock.seen();
    assert_eq!(seen.len(), MAX_RETRIES as usize + 3);
    assert!(seen.iter().all(|s| s.raw == seen[0].raw), "the same bytes every time");
}

#[tokio::test]
async fn another_providers_retry_after_is_waited_for_up_to_the_longest_wait() {
    let limited = || Reply::Status(429, vec![("retry-after", "7200")], LIMIT.into());
    let mock = Mock::start(vec![limited()]).await;
    let provider = provider_for(&model(OPENAI, &mock.url), key()).unwrap();
    let mut rx = provider.stream(request(OPENAI, &mock.url, 3), CancelToken::new());
    let Some(AssistantEvent::Waiting { wait }) = rx.recv().await else {
        panic!("two hours are within the three it may wait");
    };
    let until = wait.until.unwrap() - ids::now_ms();
    assert!((7_100_000..=7_200_000).contains(&until), "{until}");
    assert!(
        wait.next_try < wait.until.unwrap() - 6_000_000,
        "checked long before the reset"
    );
    drop(rx);

    let mock = Mock::start(vec![limited()]).await;
    let provider = provider_for(&model(OPENAI, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(OPENAI, &mock.url, 1)).await;
    let message = last(&events).0;
    assert!(
        message.extra.contains_key(WAIT_TOO_LONG_KEY),
        "the host is told not to wait for it either"
    );
    let text = message.error_message.clone().unwrap();
    assert!(text.starts_with("Not waiting: usage limit · resumes "), "{text}");
    assert!(text.contains("longest wait of 1 h") && text.contains("429"), "{text}");
    assert!(waits(&events).is_empty(), "{events:?}");
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn an_abort_ends_the_wait_at_once() {
    let mock = Mock::start(vec![used_up(ids::now_ms() / 1000 + 7200)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let cancel = CancelToken::new();
    let mut rx = provider.stream(request(ANTHROPIC, &mock.url, 167), cancel.clone());
    assert!(matches!(rx.recv().await, Some(AssistantEvent::Waiting { .. })));
    let asked = Instant::now();
    cancel.cancel();
    match rx.recv().await {
        Some(AssistantEvent::Error { reason, .. }) => assert_eq!(reason, StopReason::Aborted),
        other => panic!("expected the abort, got {other:?}"),
    }
    assert!(asked.elapsed() < Duration::from_secs(1));
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn a_403_is_told_and_sent_again() {
    let refused = Reply::Status(403, vec![], r#"{"error":{"message":"not today"}}"#.into());
    let mock = Mock::start(vec![refused, answer("let in")]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, 167)).await;
    assert_eq!(last(&events).0.text(), "let in");
    let waits = waits(&events);
    assert_eq!(
        (waits.len(), waits[0].reason, waits[0].status),
        (1, WaitReason::Refused, Some(403))
    );
    assert!(waits[0].message.contains("not today"));
    let seen = mock.seen();
    assert_eq!(seen[0].raw, seen[1].raw);
}

#[tokio::test]
async fn a_403_of_a_request_that_may_not_wait_is_final() {
    let mock = Mock::start(vec![Reply::Status(403, vec![], "no".into())]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let mut req = request(ANTHROPIC, &mock.url, 1);
    req.longest_wait = None;
    let events = collect(provider.as_ref(), req).await;
    assert_eq!(last(&events).0.error_message.as_deref(), Some("403 no"));
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn a_500_keeps_the_short_retries_and_other_client_errors_are_final() {
    let broken = || Reply::Status(500, vec![("retry-after-ms", "1")], "broken".into());
    let mock = Mock::start((0..=MAX_RETRIES).map(|_| broken()).collect()).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, 167)).await;
    assert_eq!(last(&events).0.error_message.as_deref(), Some("500 broken"));
    assert!(waits(&events).is_empty(), "a 500 does not wait: {events:?}");
    assert_eq!(mock.seen().len(), MAX_RETRIES as usize + 1);

    for status in [400, 401, 404, 413, 422] {
        let mock = Mock::start(vec![Reply::Status(status, vec![("retry-after", "3600")], "no".into())]).await;
        let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
        let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url, 167)).await;
        assert!(waits(&events).is_empty(), "{status}");
        assert_eq!(mock.seen().len(), 1, "{status} is not sent again");
    }
}

/// A login that the host refreshed during a long wait is the one the next try carries.
#[tokio::test]
async fn a_token_refreshed_during_the_wait_is_sent_after_it() {
    let mock = Mock::start(vec![used_up(ids::now_ms() / 1000 + 1), answer("ok")]).await;
    let token = BearerToken::new(Secret("sk-ant-oat-old".into()));
    let provider = provider_for(&model(ANTHROPIC, &mock.url), Auth::Bearer(token.clone())).unwrap();
    let mut rx = provider.stream(request(ANTHROPIC, &mock.url, 1), CancelToken::new());
    assert!(matches!(rx.recv().await, Some(AssistantEvent::Waiting { .. })));
    token.set(Secret("sk-ant-oat-new".into()));
    while rx.recv().await.is_some() {}
    let sent: Vec<String> = mock.seen().iter().map(|s| s.headers["authorization"].clone()).collect();
    assert_eq!(sent, ["Bearer sk-ant-oat-old", "Bearer sk-ant-oat-new"]);
}
