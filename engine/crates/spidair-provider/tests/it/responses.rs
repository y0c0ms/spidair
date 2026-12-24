//! The `OpenAI` Responses stream as the consumer sees it: which events arrive, in which order, for text, reasoning, tool
//! arguments and usage.

use crate::common;

use common::{Mock, Reply, collect, data, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, provider_for};
use spidair_types::{AssistantEvent, ContentBlock, Secret, StopReason, StreamRequest, UserMessage};

const RESPONSES: &str = "openai-responses";
const TURN_SSE: &str = include_str!("../fixtures/responses/turn.sse");

/// Every event of a response whose body is `chunks`.
async fn events_of(chunks: Vec<String>) -> Vec<AssistantEvent> {
    let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
    let model = model(RESPONSES, &mock.url);
    let Ok(provider) = provider_for(&model, Auth::ApiKey(Secret("sk-test".into()))) else {
        panic!("the api is served");
    };
    let mut req = StreamRequest::new(model);
    req.messages = vec![UserMessage::new("hi").into()];
    collect(provider.as_ref(), req).await
}

/// The deltas in the order they arrived: the block's kind, its content index and the text.
fn deltas(events: &[AssistantEvent]) -> Vec<(&'static str, usize, &str)> {
    events
        .iter()
        .filter_map(|e| match e {
            AssistantEvent::ThinkingDelta { content_index, delta } => Some(("thinking", *content_index, &**delta)),
            AssistantEvent::TextDelta { content_index, delta } => Some(("text", *content_index, &**delta)),
            AssistantEvent::ToolCallDelta { content_index, delta } => Some(("args", *content_index, &**delta)),
            _ => None,
        })
        .collect()
}

fn created() -> String {
    data(&json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}))
}

fn added(index: u64, item: &Value) -> String {
    data(&json!({"type": "response.output_item.added", "output_index": index, "item": item}))
}

fn item_done(index: u64, item: &Value) -> String {
    data(&json!({"type": "response.output_item.done", "output_index": index, "item": item}))
}

fn delta(kind: &str, index: u64, text: &str) -> String {
    data(&json!({"type": format!("response.{kind}.delta"), "output_index": index, "delta": text}))
}

fn arguments_done(index: u64, arguments: &str) -> String {
    data(&json!({"type": "response.function_call_arguments.done", "output_index": index, "arguments": arguments}))
}

fn completed() -> String {
    data(&json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed"}}))
}

fn read_call(id: &str, arguments: &str) -> Value {
    json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": format!("call_{id}"), "name": "read", "arguments": arguments})
}

#[tokio::test]
async fn each_delta_reaches_the_consumer_once_as_it_was_sent() {
    let events = events_of(vec![TURN_SSE.to_owned()]).await;
    assert_eq!(
        deltas(&events),
        [
            ("thinking", 0, "Plan "),
            ("thinking", 0, "the call."),
            ("text", 1, "Let me "),
            ("text", 1, "check."),
            ("args", 2, "{\"command\":"),
            ("args", 2, "\"echo hi\"}"),
        ],
        "nothing is held back until the item ends, and nothing is sent again when it does"
    );
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "Let me check.");
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
}

#[tokio::test]
async fn a_refusal_is_streamed_as_text() {
    let item = json!({"type": "message", "id": "msg_1", "content": [{"type": "refusal", "refusal": "I can't help."}]});
    let events = events_of(vec![
        created(),
        added(0, &json!({"type": "message", "id": "msg_1", "content": []})),
        delta("refusal", 0, "I can't "),
        delta("refusal", 0, "help."),
        item_done(0, &item),
        completed(),
    ])
    .await;
    assert_eq!(deltas(&events), [("text", 0, "I can't "), ("text", 0, "help.")]);
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "I can't help.");
    assert_eq!(msg.stop_reason, StopReason::Stop, "a text answer ends the turn");
}

#[tokio::test]
async fn a_message_that_comes_only_as_a_finished_item_keeps_its_text_and_its_refusal() {
    let item = json!({"type": "message", "id": "msg_1", "content": [
        {"type": "output_text", "text": "Half of it. "},
        {"type": "refusal", "refusal": "Not the rest."},
    ]});
    let events = events_of(vec![created(), item_done(0, &item), completed()]).await;
    assert_eq!(deltas(&events), [("text", 0, "Half of it. Not the rest.")]);
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "Half of it. Not the rest.");
    assert_eq!(msg.stop_reason, StopReason::Stop);
}

#[tokio::test]
async fn reasoning_that_comes_only_as_a_finished_item_is_its_summary_or_else_its_content() {
    let part = |text: &str| json!({"type": "summary_text", "text": text});
    let content = json!([{"type": "reasoning_text", "text": "The raw thoughts."}]);
    for (item, want) in [
        (
            json!({"type": "reasoning", "id": "rs_1", "summary": [part("First."), part("Second.")], "content": content}),
            "First.\n\nSecond.",
        ),
        (
            json!({"type": "reasoning", "id": "rs_1", "summary": [], "content": content}),
            "The raw thoughts.",
        ),
    ] {
        let events = events_of(vec![created(), item_done(0, &item), completed()]).await;
        assert_eq!(deltas(&events), [("thinking", 0, want)]);
        let ContentBlock::Thinking(t) = &last(&events).0.content[0] else {
            panic!("a thinking block: {events:?}");
        };
        assert_eq!(t.thinking, want);
    }
}

#[tokio::test]
async fn the_rest_of_the_arguments_goes_out_when_they_are_done_not_when_the_item_ends() {
    // Two parallel calls: the first one's arguments are complete before the second starts, its item ends after it.
    let events = events_of(vec![
        created(),
        added(0, &read_call("a", "")),
        delta("function_call_arguments", 0, "{\"path\":"),
        arguments_done(0, "{\"path\":\"a.txt\"}"),
        added(1, &read_call("b", "")),
        delta("function_call_arguments", 1, "{\"path\":\"b.txt\"}"),
        arguments_done(1, "{\"path\":\"b.txt\"}"),
        item_done(0, &read_call("a", "{\"path\":\"a.txt\"}")),
        item_done(1, &read_call("b", "{\"path\":\"b.txt\"}")),
        completed(),
    ])
    .await;
    assert_eq!(
        deltas(&events),
        [
            ("args", 0, "{\"path\":"),
            ("args", 0, "\"a.txt\"}"),
            ("args", 1, "{\"path\":\"b.txt\"}"),
        ]
    );
    let calls: Vec<(&str, &Value)> = last(&events)
        .0
        .tool_calls()
        .map(|c| (c.id.as_str(), &c.arguments))
        .collect();
    assert_eq!(
        calls,
        [
            ("call_a|fc_a", &json!({"path": "a.txt"})),
            ("call_b|fc_b", &json!({"path": "b.txt"})),
        ]
    );
}

#[tokio::test]
async fn the_arguments_are_kept_whichever_event_brings_them() {
    let whole = "{\"path\":\"a.txt\"}";
    for (what, chunks) in [
        (
            "only the finished item",
            vec![added(0, &read_call("a", "")), item_done(0, &read_call("a", whole))],
        ),
        (
            "only the finished item, which was never announced",
            vec![item_done(0, &read_call("a", whole))],
        ),
        (
            "the end of the arguments, and an item that leaves them out",
            vec![
                added(0, &read_call("a", "")),
                delta("function_call_arguments", 0, "{\"path\""),
                arguments_done(0, whole),
                item_done(0, &read_call("a", "")),
            ],
        ),
    ] {
        let announced = chunks.len() > 1;
        let mut body = vec![created()];
        body.extend(chunks);
        body.push(completed());
        let events = events_of(body).await;
        if announced {
            let sent: String = deltas(&events).iter().map(|(_, _, text)| *text).collect();
            assert_eq!(sent, whole, "{what}: the deltas make the whole arguments");
        }
        let (msg, _) = last(&events);
        assert_eq!(msg.stop_reason, StopReason::ToolUse, "{what}");
        let call = msg.tool_calls().next().expect("the call");
        assert_eq!(call.arguments, json!({"path": "a.txt"}), "{what}");
        assert_eq!(call.arguments_error, None, "{what}");
    }
}

#[tokio::test]
async fn a_call_in_a_response_cut_at_the_output_limit_still_ends_as_cut() {
    let whole = "{\"path\":\"a.txt\"}";
    let events = events_of(vec![
        created(),
        item_done(0, &read_call("a", whole)),
        data(&json!({"type": "response.incomplete", "response": {
            "id": "resp_1", "status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"},
        }})),
    ])
    .await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Length);
    assert_eq!(msg.tool_calls().count(), 1);
}

#[tokio::test]
async fn an_answer_that_breaks_off_keeps_its_response_id_and_its_text() {
    let events = events_of(vec![
        created(),
        added(0, &json!({"type": "message", "id": "msg_1", "content": []})),
        delta("output_text", 0, "Hal"),
    ])
    .await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert_eq!(msg.text(), "Hal");
    assert_eq!(msg.response_id.as_deref(), Some("resp_1"));
}

#[tokio::test]
async fn a_done_marker_after_the_last_event_is_not_an_error() {
    // Proxies in front of the API close the stream as the chat completions do.
    let events = events_of(vec![TURN_SSE.to_owned(), "data: [DONE]\n\n".to_owned()]).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.error_message, None);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
}

#[tokio::test]
async fn tokens_written_to_the_cache_are_counted_apart_from_the_input() {
    let events = events_of(vec![data(&json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed",
        "usage": {
            "input_tokens": 1200,
            "input_tokens_details": {"cached_tokens": 700, "cache_write_tokens": 300},
            "output_tokens": 80,
            "total_tokens": 1280,
        },
    }}))])
    .await;
    let usage = &last(&events).0.usage;
    assert_eq!((usage.input, usage.cache_read, usage.cache_write), (200, 700, 300));
    assert_eq!((usage.output, usage.total_tokens), (80, 1280));
}
