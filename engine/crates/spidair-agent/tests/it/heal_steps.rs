//! What each step of the self-heal changes in the conversation and says of it: the block the provider named, the blocks the
//! API refuses, the turn before the prompt, the local summary (`docs/engine/changes/2026-12-21-session-self-heal.md`).
#![expect(clippy::expect_used, reason = "tests fail on misuse")]

use std::sync::Arc;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction};
use spidair_types::{
    AssistantMessage, BashExecutionMessage, BoxFuture, CancelToken, ContentBlock, CustomMessage, LOCAL_SUMMARY,
    Message, Model, Refusal, Result, StopReason, ToolResultMessage, UserContent, UserMessage,
};

use crate::common::{self, Mock, Reply, call, calls, drain, run_error, text};

const NAMES_NOTHING: &str = "400 {\"type\":\"error\",\"error\":{\"message\":\"no\"}}";

/// A refusal ("bad") that names a block of the request.
fn names(message: usize, block: Option<usize>) -> Reply {
    let error = json!({"type": "error", "error": {"message": "bad"}});
    Reply::Refuse(format!("400 {error}"), Refusal { message, block })
}

/// An image the API takes: a GIF of one pixel.
fn image() -> ContentBlock {
    ContentBlock::image("R0lGODlhAQABAAAAACw=", "image/gif")
}

fn user(blocks: Vec<ContentBlock>) -> Message {
    UserMessage::new(blocks).into()
}

fn answer(blocks: Vec<ContentBlock>) -> Message {
    AssistantMessage {
        content: blocks,
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    }
    .into()
}

fn result(blocks: Vec<ContentBlock>) -> Message {
    ToolResultMessage {
        tool_call_id: "c1".into(),
        tool_name: "echo".into(),
        content: blocks,
        ..ToolResultMessage::default()
    }
    .into()
}

/// A `!!` command: shown to the user, never sent, so it has no place in the request's numbering.
fn unsent() -> Message {
    Message::BashExecution(BashExecutionMessage {
        command: "ls".into(),
        output: "a.txt".into(),
        exclude_from_context: Some(true),
        ..BashExecutionMessage::default()
    })
}

fn note(kind: &str) -> String {
    format!("[{kind} removed: the provider refused it: bad]")
}

/// An agent that resumes `history` and gets `replies`.
fn resumed(history: Vec<Message>, replies: Vec<Reply>) -> (Arc<Mock>, Agent) {
    let mock = Mock::new(replies);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Echo)];
    let agent = Agent::new(cfg);
    agent.replace_messages(history);
    (mock, agent)
}

/// The blocks of each message request `n` sent: a text as it is, any other block as its type. The failed responses are left
/// out, as every provider leaves them out.
fn sent(mock: &Mock, n: usize) -> Vec<Vec<String>> {
    let blocks = |message: &Message| match message {
        Message::User(m) => m.content.to_blocks(),
        Message::Assistant(m) => m.content.clone(),
        Message::ToolResult(m) => m.content.clone(),
        other => vec![ContentBlock::text(format!("{other:?}"))],
    };
    let shown = |block: &ContentBlock| match block {
        ContentBlock::Text(t) => t.text.clone(),
        ContentBlock::Image(_) => "<image>".to_owned(),
        ContentBlock::ToolCall(_) => "<call>".to_owned(),
        other => format!("{other:?}"),
    };
    let messages = spidair_types::convert_to_llm(&mock.request(n).messages);
    let failed = |m: &Message| matches!(m, Message::Assistant(a) if a.stop_reason == StopReason::Error);
    messages
        .iter()
        .filter(|m| !failed(m))
        .map(|m| blocks(m).iter().map(shown).collect())
        .collect()
}

fn notice(step: &str, what: &str) -> Vec<String> {
    vec![format!(
        "session repair (step {step}): {what}; the provider said: bad. The request is sent again."
    )]
}

const NAMED: &str = "the block the provider named is replaced by a note";
const LAST_TURN: &str = "the previous turn's content is replaced by notes";

#[tokio::test]
async fn only_the_block_the_provider_named_is_replaced() {
    let history = vec![
        unsent(),
        user(vec![ContentBlock::text("what is this?"), image()]),
        answer(vec![ContentBlock::text("a cat")]),
    ];
    let (mock, agent) = resumed(history, vec![names(0, Some(1)), text("ok")]);
    agent.prompt(UserMessage::new("and now?")).await;
    assert_eq!(
        sent(&mock, 1),
        [
            vec!["what is this?".to_owned(), note("image")],
            vec!["a cat".into()],
            vec!["and now?".into()],
            notice("1, located", NAMED),
        ]
    );
}

#[tokio::test]
async fn a_tool_output_the_provider_named_is_replaced_whole() {
    let history = vec![
        unsent(),
        user(vec![ContentBlock::text("read it")]),
        answer(vec![ContentBlock::ToolCall(call("c1", "echo", json!({})))]),
        result(vec![ContentBlock::text("a page"), image()]),
    ];
    let (mock, agent) = resumed(history, vec![names(2, None), text("ok")]);
    agent.prompt(UserMessage::new("and now?")).await;
    assert_eq!(
        sent(&mock, 1),
        [
            vec!["read it".to_owned()],
            vec!["<call>".into()],
            vec![note("tool output")],
            vec!["and now?".into()],
            notice("1, located", NAMED),
        ]
    );
}

#[tokio::test]
async fn a_note_the_provider_names_is_not_repaired_again_and_keeps_its_reason() {
    // A repair of an earlier run did not cure it: the turn before the prompt is next.
    let old = "[tool output removed: the provider refused it: an older reason]";
    for (block, what) in [(Some(0), "the note as a block"), (None, "the note as the whole output")] {
        let history = vec![
            user(vec![ContentBlock::text("read it")]),
            answer(vec![ContentBlock::ToolCall(call("c1", "echo", json!({})))]),
            result(vec![ContentBlock::text(old)]),
        ];
        let (mock, agent) = resumed(history, vec![names(2, block), text("ok")]);
        agent.prompt(UserMessage::new("and now?")).await;
        assert_eq!(
            sent(&mock, 1),
            [
                vec![note("text")],
                vec!["<call>".into()],
                vec![old.into()],
                vec!["and now?".into()],
                notice("3, last turn", LAST_TURN),
            ],
            "{what}"
        );
    }
}

#[tokio::test]
async fn a_block_of_a_prompt_that_was_answered_before_is_repaired_in_its_place() {
    let (mock, agent) = resumed(
        Vec::new(),
        vec![
            calls(vec![call("c1", "echo", json!({"text": "the work"}))]),
            names(0, Some(1)),
            text("ok"),
        ],
    );
    agent
        .prompt(UserMessage::new(vec![ContentBlock::text("look"), image()]))
        .await;
    assert_eq!(mock.count(), 3);
    let last = sent(&mock, 2);
    assert_eq!(last[0], ["look".to_owned(), note("image")]);
    assert_eq!(last[1], ["<call>"]);
    assert!(last[2][0].contains("the work"), "{last:?}");
    assert_eq!(last[3..], [notice("1, located", NAMED)]);
}

#[tokio::test]
async fn a_new_prompt_the_provider_names_is_given_back_with_the_reason() {
    let history = vec![
        user(vec![ContentBlock::text("hello")]),
        answer(vec![ContentBlock::text("hi")]),
    ];
    let (mock, agent) = resumed(history.clone(), vec![names(2, Some(1)), text("never sent")]);
    let mut events = agent.subscribe();
    agent
        .prompt(UserMessage::new(vec![ContentBlock::text("look"), image()]))
        .await;
    assert_eq!(mock.count(), 1, "the user decides what to send next");
    assert_eq!(agent.messages(), history);
    assert_eq!(
        run_error(&drain(&mut events)).as_deref(),
        Some(
            "the provider refused the new prompt (bad). It was not sent and the session is unchanged: the prompt is kept as a \
             draft; edit it and send again."
        )
    );
}

#[tokio::test]
async fn the_last_turn_step_notes_what_a_hook_added_but_not_the_repair_notices() {
    let custom = |kind: &str, text: &str| {
        Message::Custom(CustomMessage {
            custom_type: kind.into(),
            content: UserContent::Text(text.into()),
            display: true,
            ..CustomMessage::default()
        })
    };
    let earlier = "session repair (step 1, located): an earlier one";
    let history = vec![
        user(vec![ContentBlock::text("question")]),
        custom("hook_note", "what the hook found"),
        custom("session_repair", earlier),
        answer(vec![ContentBlock::text("answer")]),
    ];
    let (mock, agent) = resumed(history, vec![Reply::Fail(NAMES_NOTHING.into()), text("ok")]);
    agent.prompt(UserMessage::new("and now?")).await;
    let sent = sent(&mock, 1);
    let noted = "[text removed: the provider refused it: no]";
    assert_eq!(
        sent[..5],
        [[noted], [noted], [earlier], [noted], ["and now?"]],
        "{sent:?}"
    );
}

#[tokio::test]
async fn a_refusal_that_stays_climbs_the_four_steps_in_order_once_each() {
    let history = vec![
        user(vec![ContentBlock::text("old \u{1}question")]),
        answer(vec![ContentBlock::text("old answer")]),
        user(vec![ContentBlock::text("look"), image()]),
        answer(vec![ContentBlock::text("a cat")]),
    ];
    let mut replies: Vec<Reply> = (0..4).map(|_| names(2, Some(1))).collect();
    replies.push(text("ok"));
    let (mock, agent) = resumed(history, replies);
    agent.prompt(UserMessage::new("and now?")).await;
    assert_eq!(mock.count(), 5);

    let located = notice("1, located", NAMED);
    let sanitized = notice("2, sanitize", "1 block(s) the API refuses are replaced by notes");
    let last_turn = notice("3, last turn", LAST_TURN);
    let summarised = notice(
        "4, local summary",
        "history summarised locally; the full history is still in the session, /tree",
    );
    assert_eq!(
        sent(&mock, 1)[..4],
        [
            vec!["old \u{1}question".to_owned()],
            vec!["old answer".into()],
            vec!["look".into(), note("image")],
            vec!["a cat".into()],
        ]
    );
    assert_eq!(sent(&mock, 2)[0], ["old question"]);
    assert_eq!(
        sent(&mock, 3),
        [
            vec!["old question".to_owned()],
            vec!["old answer".into()],
            vec![note("text"), note("image")],
            vec![note("text")],
            vec!["and now?".into()],
            located.clone(),
            sanitized.clone(),
            last_turn.clone(),
        ]
    );
    let last = sent(&mock, 4);
    assert!(last[0][0].contains(LOCAL_SUMMARY), "{last:?}");
    assert_eq!(
        last[1..],
        [vec!["and now?".to_owned()], located, sanitized, last_turn, summarised]
    );
}

/// A compaction that keeps what it was given.
#[derive(Default)]
struct Given(std::sync::Mutex<Vec<Message>>);

impl Compaction for Given {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        *self.0.lock().expect("lock") = messages.to_vec();
        Box::pin(async {
            Ok(CompactOutcome {
                messages: vec![UserMessage::new("the summary").into()],
                summary: "the summary".into(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

/// The repair was never accepted, so it is not known to be right: the summary is made of what the session holds.
#[tokio::test]
async fn an_overflow_after_a_repair_compacts_the_conversation_without_the_repair() {
    let history = vec![
        user(vec![ContentBlock::text("what is this?"), image()]),
        answer(vec![ContentBlock::text("a cat")]),
    ];
    let mock = Mock::new(vec![
        names(0, Some(1)),
        Reply::Fail("prompt is too long: 213462 tokens > 200000 maximum".into()),
        text("ok"),
    ]);
    let compaction = Arc::new(Given::default());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.compaction = Some(compaction.clone());
    let agent = Agent::new(cfg);
    agent.replace_messages(history.clone());
    agent.prompt(UserMessage::new("and now?")).await;
    assert_eq!(
        sent(&mock, 1)[0],
        ["what is this?".to_owned(), note("image")],
        "the repaired request is the one that overflowed"
    );
    assert_eq!(compaction.0.lock().expect("lock")[..2], history);
    assert_eq!(sent(&mock, 2)[0], ["the summary"]);
}
