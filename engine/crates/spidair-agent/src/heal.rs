//! Self-heal: a request the provider refuses for its content (a 400) is repaired and sent once more, so a session never stays
//! unusable because of what its history holds (the guarantee is in `docs/engine/design/critical-suite.md`, section 10). The
//! steps, in this order, each tried once per prompt, and each only when the retry before it was refused again with a content
//! error:
//!
//! 1. **located**: the block the provider named (its `Refusal`) is replaced by a note;
//! 2. **sanitize**: the sanitize pass (`sanitize`) over the conversation: control characters out of text, empty text and
//!    invalid media replaced by notes, thinking as text, oversized or orphan tool output replaced by a note;
//! 3. **last turn**: the turn before the new prompt (its user message and what followed it) becomes notes;
//! 4. **local summary**: everything before the new prompt is replaced by a summary made without a model call; the full
//!    history stays in the session file, and the new prompt is kept.
//!
//! Steps 1 to 3 never touch the new prompt (the last user message of the conversation). A refusal that is about the new
//! prompt itself is not repaired: the prompt and its response are dropped from the conversation and the session
//! (`AgentEvent::SessionDrop`), the response ends with the refusal, and the prompt is kept as a draft (`REFUSED_PROMPT_KEY`). The repairs and the summary are recorded in the session (`AgentEvent::SessionRepairs`,
//! `SessionCompaction`) only once the provider has accepted a request that holds them: a refusal the repairs did not cure was
//! not about what they changed, and they are taken back ([`settle`]), so the conversation is never lost to an error that is
//! about the account, a header or a setting. A run (one prompt) makes at most [`MAX_RETRIES`] retries, one per
//! step, so step 4 is always reachable. When the last step is refused too, the response ends with an error that names the
//! options, and the session stays open.

use std::collections::BTreeMap;

use serde_json::Value;
use spidair_provider::is_context_overflow;
use spidair_types::{
    AgentEvent, AssistantMessage, CancelToken, CompactionSummaryMessage, ContentBlock, CustomMessage, Extra,
    LOCAL_SUMMARY, Message, REFUSED_PROMPT_KEY, Refusal, RepairSpec, StopReason, ThinkingLevel, UserContent, block_of,
    ids, is_content_refusal, is_note, note, replace_block,
};

use crate::agent::{Agent, State};
use crate::lazy;
use crate::sanitize;
use crate::usage_limit::is_usage_limit;

/// The retries one run (one prompt) may make for refused requests: one per step.
pub(crate) const MAX_RETRIES: u32 = 4;

/// The custom type of the notice a repair leaves in the conversation (shown to the user, and sent with the retry).
const NOTICE_TYPE: &str = "session_repair";

/// How much of the provider's own message the notice and the error carry.
const REASON_CHARS: usize = 160;

/// The steps of the ladder, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Located,
    Sanitize,
    LastTurn,
    LocalSummary,
}

const LADDER: [Step; 4] = [Step::Located, Step::Sanitize, Step::LastTurn, Step::LocalSummary];

impl Step {
    fn number(self) -> u8 {
        match self {
            Step::Located => 1,
            Step::Sanitize => 2,
            Step::LastTurn => 3,
            Step::LocalSummary => 4,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Step::Located => "located",
            Step::Sanitize => "sanitize",
            Step::LastTurn => "last turn",
            Step::LocalSummary => "local summary",
        }
    }
}

/// What a run has tried for its refused requests.
#[derive(Debug, Default)]
pub(crate) struct Healing {
    retries: u32,
    tried: Vec<Step>,
    /// The repairs of this run that no accepted request has confirmed yet.
    unconfirmed: Unconfirmed,
}

/// Repairs the conversation holds and the session does not know of yet.
#[derive(Debug, Default)]
struct Unconfirmed {
    /// What the session is told once they are confirmed, in order.
    events: Vec<AgentEvent>,
    /// The messages the repairs changed, as they were, by their index in the conversation now.
    originals: BTreeMap<usize, Message>,
    /// What the local summary replaced.
    replaced: Option<Replaced>,
}

/// The conversation as the local summary found it.
#[derive(Debug)]
struct Replaced {
    /// The messages before the first kept one.
    before: Vec<Message>,
    /// Where the usage counted from.
    usage_from: usize,
    /// The session's fixed request effort: replacing the messages lets the next request fix it anew.
    request_thinking: Option<ThinkingLevel>,
    /// The messages repaired before the summary, by their index in the conversation before it.
    originals: BTreeMap<usize, Message>,
}

/// What a refused response leads to.
pub(crate) enum Next {
    /// The conversation was repaired: the request is sent again, after this notice.
    Retry(Message),
    /// Nothing could be repaired: the response ends with its error.
    Stop(AssistantMessage),
}

/// What one step changes.
enum Plan {
    Repairs(Vec<RepairSpec>),
    Summary { first_kept: usize, summary: String },
}

/// What a refusal leads to, decided on the conversation.
enum Verdict {
    /// The refusal is about the new prompt: nothing is changed.
    NewPrompt,
    /// The step to take, with its plan.
    Step(Step, Plan),
    /// No step applies: the response ends with its error.
    Nothing,
}

/// Phrases of a 400 that no change of the conversation cures: the account, a header, a parameter of the request.
const NOT_CONTENT: [&str; 12] = [
    "credit balance",
    "billing",
    "api key",
    "api_key",
    "missingsessionid",
    // A header of the request. Not the word alone: a damaged file is refused for its "invalid image header".
    "` header",
    "missing header",
    "invalid header",
    "request header",
    "extra inputs are not permitted",
    "unsupported parameter",
    "unknown parameter",
];

/// Whether the refusal is about something else than the conversation. One that names a message is about it, whatever its
/// words.
fn is_about_the_request(message: &AssistantMessage) -> bool {
    let text = message
        .error_message
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Anthropic writes `messages.3`, OpenAI-style servers `messages[3]` or `input[3]`.
    let names_a_message = ["messages.", "messages[", "input["].iter().any(|at| text.contains(at));
    message.refusal().is_none() && !names_a_message && NOT_CONTENT.iter().any(|phrase| text.contains(phrase))
}

/// Ends the doubt about the repairs of a run: `accepted` says that the provider answered a request that holds them. Then
/// the session records them; otherwise they are taken back.
pub(crate) fn settle(agent: &Agent, healing: &mut Healing, accepted: bool) {
    let unconfirmed = std::mem::take(&mut healing.unconfirmed);
    if unconfirmed.events.is_empty() {
        return;
    }
    agent.with(|st| {
        if accepted {
            let summarised = unconfirmed.replaced.is_some();
            unconfirmed.events.iter().for_each(|event| st.emit(event));
            if summarised {
                lazy::on_compaction(&st.cfg);
            }
            return;
        }
        // The repairs made after the summary are by index in the summarised conversation: those go back first.
        restore(&mut st.messages, unconfirmed.originals);
        if let Some(mut was) = unconfirmed.replaced {
            // The summary took the place of these; what the run added since follows them.
            was.before.extend(st.messages.drain(..).skip(1));
            st.messages = was.before;
            st.usage_from = was.usage_from;
            st.request_thinking = was.request_thinking;
            restore(&mut st.messages, was.originals);
        }
    });
}

fn restore(messages: &mut [Message], originals: BTreeMap<usize, Message>) {
    for (index, original) in originals {
        if let Some(message) = messages.get_mut(index) {
            *message = original;
        }
    }
}

/// Decides what a failed response leads to, for the run `healing` describes.
pub(crate) fn after_refusal(
    agent: &Agent,
    message: AssistantMessage,
    healing: &mut Healing,
    cancel: &CancelToken,
) -> Next {
    let window = agent.with(|st| st.cfg.model.context_window);
    // An overflow and a limit are 400s too: compaction and the usage wait answer those, never a repair.
    let repairs = is_content_refusal(&message)
        && !cancel.is_cancelled()
        && !is_context_overflow(&message, window)
        && !is_usage_limit(&message, window)
        && !is_about_the_request(&message);
    if !repairs {
        // The caller settles what this response means for repairs made before it.
        return Next::Stop(message);
    }
    let reason = refused_reason(&message);
    let verdict = agent.with(|st| verdict(st, &message, &reason, &healing.tried));
    match verdict {
        Verdict::NewPrompt => {
            settle(agent, healing, false);
            agent.with(drop_refused_prompt);
            let mut message = message;
            message.error_message = Some(refused_prompt(&reason));
            message.extra.insert(REFUSED_PROMPT_KEY.to_owned(), Value::Bool(true));
            Next::Stop(message)
        }
        Verdict::Step(step, plan) if healing.retries < MAX_RETRIES => {
            healing.retries += 1;
            healing.tried.push(step);
            Next::Retry(apply(agent, step, plan, &reason, &mut healing.unconfirmed))
        }
        Verdict::Step(..) | Verdict::Nothing => {
            let mut message = message;
            message.error_message = Some(options(&reason));
            Next::Stop(message)
        }
    }
}

/// Leaves the refused new prompt and its response out of the conversation: the prompt is sent again from the editor, so
/// the conversation holds it once. The host drops the same messages from the session (`AgentEvent::SessionDrop`).
fn drop_refused_prompt(st: &mut State) {
    let Some(first) = new_prompt(&st.messages) else {
        return;
    };
    // Job results and notices that joined the prompt's turn are not the prompt: they wait for the next one. A job's result
    // counts as delivered since the turn took it, so nothing else would bring it again.
    let with_it = st.messages.split_off(first);
    st.usage_from = st.usage_from.min(first);
    st.emit(&AgentEvent::SessionDrop { first });
    for message in with_it {
        if matches!(&message, Message::Custom(c) if c.custom_type != NOTICE_TYPE) {
            st.add_rider(message);
        }
    }
}

/// The conversation's decision for a refusal: about the new prompt, the first step not tried yet that has something to
/// change, or nothing.
fn verdict(st: &State, message: &AssistantMessage, reason: &str, tried: &[Step]) -> Verdict {
    if about_new_prompt(st, message) {
        return Verdict::NewPrompt;
    }
    LADDER
        .into_iter()
        .filter(|step| !tried.contains(step))
        .find_map(|step| plan_of(st, message, reason, step).map(|plan| Verdict::Step(step, plan)))
        .unwrap_or(Verdict::Nothing)
}

/// The plan of `step`, when it has something to change.
fn plan_of(st: &State, message: &AssistantMessage, reason: &str, step: Step) -> Option<Plan> {
    match step {
        Step::Located => located(st, message, reason).map(|r| Plan::Repairs(vec![r])),
        Step::Sanitize => non_empty(sanitize::repairs(&st.messages, new_prompt(&st.messages))),
        Step::LastTurn => non_empty(last_turn(&st.messages, reason)),
        Step::LocalSummary => local_summary(&st.messages),
    }
}

fn non_empty(repairs: Vec<RepairSpec>) -> Option<Plan> {
    (!repairs.is_empty()).then_some(Plan::Repairs(repairs))
}

/// The index of the new prompt: the last user message of the conversation.
fn new_prompt(messages: &[Message]) -> Option<usize> {
    messages.iter().rposition(|m| matches!(m, Message::User(_)))
}

/// Whether the provider has answered since the new prompt: it accepted the prompt then, and the work after it is not to be
/// lost with it.
fn prompt_was_accepted(messages: &[Message]) -> bool {
    let after = messages.iter().rev().take_while(|m| !matches!(m, Message::User(_)));
    let answered = |m: &Message| matches!(m, Message::Assistant(a) if a.stop_reason != StopReason::Error);
    after.into_iter().any(answered)
}

/// Whether the refusal is about the new prompt itself, on the first request that holds it: the block it names is in the new
/// prompt, or the new prompt holds something the sanitize pass would change and nothing before it does.
fn about_new_prompt(st: &State, message: &AssistantMessage) -> bool {
    let Some(prompt) = new_prompt(&st.messages) else {
        return false;
    };
    if prompt_was_accepted(&st.messages) {
        return false;
    }
    let named = st.cfg.context_hook.is_none()
        && message
            .refusal()
            .and_then(|r| located_index(st, &r))
            .is_some_and(|index| index == prompt);
    let suspect = |messages: &[Message]| !sanitize::repairs(messages, None).is_empty();
    named || (suspect(&st.messages[prompt..=prompt]) && !suspect(&st.messages[..prompt]))
}

/// The conversation index of the message a refusal names. The request's messages are the conversation's only when no context
/// hook changes them.
fn located_index(st: &State, refusal: &Refusal) -> Option<usize> {
    st.messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.to_llm().is_some())
        .nth(refusal.message)
        .map(|(index, _)| index)
}

/// Step 1: the block the refusal names, when it can be located and is not a repair note already. A block of the new prompt
/// only when the provider had accepted the prompt before.
fn located(st: &State, message: &AssistantMessage, reason: &str) -> Option<RepairSpec> {
    if st.cfg.context_hook.is_some() {
        return None;
    }
    let refusal = message.refusal()?;
    let index = located_index(st, &refusal)?;
    if Some(index) == new_prompt(&st.messages) && !prompt_was_accepted(&st.messages) {
        return None;
    }
    let target = &st.messages[index];
    let (block, replacement) = match (refusal.block, block_of(target, refusal.block)) {
        (Some(_), Some(block)) if is_note(block) => return None,
        (Some(block_index), Some(block)) => (Some(block_index), block_note(block, reason)),
        (None, _) => match target {
            Message::ToolResult(result) if !result.content.iter().all(is_note) => (None, note("tool output", reason)),
            _ => return None,
        },
        _ => return None,
    };
    Some(RepairSpec {
        index,
        block,
        replacement,
        reason: reason.to_owned(),
    })
}

/// The note that takes the place of a block the provider refused.
fn block_note(block: &ContentBlock, reason: &str) -> ContentBlock {
    match block {
        ContentBlock::Image(_) => note("image", reason),
        ContentBlock::Text(_) => note("text", reason),
        ContentBlock::Thinking(_) => note("thinking", reason),
        ContentBlock::ToolCall(_) => note("tool call", reason),
        ContentBlock::Other(_) => note("block", reason),
    }
}

/// Step 3: the turn before the new prompt becomes notes: from its user message (the last one before the new prompt) up to the
/// new prompt, its text, images, thinking and tool output. A tool call stays (its id pairs with its result, a note too). The
/// session's own repair notices stay.
fn last_turn(messages: &[Message], reason: &str) -> Vec<RepairSpec> {
    let Some(prompt) = new_prompt(messages) else {
        return Vec::new();
    };
    let start = messages[..prompt]
        .iter()
        .rposition(|m| matches!(m, Message::User(_)))
        .unwrap_or(0);
    let mut out = Vec::new();
    for (index, message) in messages.iter().enumerate().take(prompt).skip(start) {
        match message {
            Message::User(m) => out.extend(noted_blocks(index, &m.content.to_blocks(), reason, false)),
            Message::Custom(m) if m.custom_type != NOTICE_TYPE => {
                out.extend(noted_blocks(index, &m.content.to_blocks(), reason, false));
            }
            Message::Assistant(m) => out.extend(noted_blocks(index, &m.content, reason, true)),
            Message::ToolResult(r) if !r.content.iter().all(is_note) => {
                out.push(spec(index, None, note("tool output", reason), reason));
            }
            _ => {}
        }
    }
    out
}

/// The notes of `blocks` that are not notes already (a tool call is kept when `keep_calls`).
fn noted_blocks(index: usize, blocks: &[ContentBlock], reason: &str, keep_calls: bool) -> Vec<RepairSpec> {
    blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !(is_note(b) || keep_calls && matches!(b, ContentBlock::ToolCall(_))))
        .map(|(block, b)| spec(index, Some(block), block_note(b, reason), reason))
        .collect()
}

fn spec(index: usize, block: Option<usize>, replacement: ContentBlock, reason: &str) -> RepairSpec {
    RepairSpec {
        index,
        block,
        replacement,
        reason: reason.to_owned(),
    }
}

/// Step 4: the summary keeps the new prompt (the first kept message) and replaces everything before it. `None` when nothing is
/// before it.
fn local_summary(messages: &[Message]) -> Option<Plan> {
    let first_kept = new_prompt(messages)?;
    (first_kept > 0).then(|| Plan::Summary {
        first_kept,
        summary: LOCAL_SUMMARY.to_owned(),
    })
}

/// Applies `plan` to the conversation and notes it in `unconfirmed`; returns the notice that joins the retry.
fn apply(agent: &Agent, step: Step, plan: Plan, reason: &str, unconfirmed: &mut Unconfirmed) -> Message {
    let what = match &plan {
        Plan::Repairs(repairs) if step == Step::Sanitize => {
            format!("{} block(s) the API refuses are replaced by notes", repairs.len())
        }
        Plan::Repairs(_) if step == Step::Located => "the block the provider named is replaced by a note".to_owned(),
        Plan::Repairs(_) => "the previous turn's content is replaced by notes".to_owned(),
        Plan::Summary { .. } => {
            "history summarised locally; the full history is still in the session, /tree".to_owned()
        }
    };
    match plan {
        Plan::Repairs(repairs) => agent.with(|st| {
            for repair in &repairs {
                if let Some(message) = st.messages.get_mut(repair.index) {
                    unconfirmed
                        .originals
                        .entry(repair.index)
                        .or_insert_with(|| message.clone());
                    replace_block(message, repair.block, repair.replacement.clone());
                }
            }
            unconfirmed.events.push(AgentEvent::SessionRepairs { repairs });
        }),
        Plan::Summary { first_kept, summary } => {
            let kept = agent.with(|st| {
                unconfirmed.events.push(AgentEvent::SessionCompaction {
                    first_kept,
                    summary: summary.clone(),
                });
                unconfirmed.replaced = Some(Replaced {
                    before: st.messages[..first_kept].to_vec(),
                    usage_from: st.usage_from,
                    request_thinking: st.request_thinking,
                    originals: std::mem::take(&mut unconfirmed.originals),
                });
                st.messages[first_kept..].to_vec()
            });
            let mut messages = vec![Message::CompactionSummary(CompactionSummaryMessage {
                summary,
                ..CompactionSummaryMessage::default()
            })];
            messages.extend(kept);
            agent.replace_compacted(messages);
        }
    }
    Message::Custom(CustomMessage {
        custom_type: NOTICE_TYPE.to_owned(),
        content: UserContent::Text(format!(
            "session repair (step {}, {}): {what}; the provider said: {reason}. The request is sent again.",
            step.number(),
            step.name()
        )),
        display: true,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    })
}

/// The provider's own message for the refusal, shortened (the API's `error.message` when its body is JSON).
fn refused_reason(message: &AssistantMessage) -> String {
    let text = message.error_message.as_deref().unwrap_or_default();
    let body = text.strip_prefix("400 ").unwrap_or(text);
    let api = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.to_owned());
    api.chars().take(REASON_CHARS).collect()
}

/// The error of a refusal about the new prompt: nothing was changed, and the prompt stays in the editor as a draft.
fn refused_prompt(reason: &str) -> String {
    format!(
        "the provider refused the new prompt ({reason}). It was not sent and the session is unchanged: the prompt is kept \
         as a draft; edit it and send again."
    )
}

/// The error of a refusal that could not be repaired: what happened and the ways on. The session stays open.
fn options(reason: &str) -> String {
    format!(
        "the provider refused the request ({reason}), and no repair of the history helped, so nothing was changed. \
         /compact summarises the history; /tree branches from an earlier entry. The session stays open."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AgentConfig;
    use spidair_types::{AssistantEvent, Model, Provider, StreamRequest, ToolCall, ToolResultMessage, UserMessage};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    /// The provider of an agent that sends no request.
    struct NoRequests;

    impl Provider for NoRequests {
        fn stream(&self, _: StreamRequest, _: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            mpsc::channel(1).1
        }
    }

    /// An Esc can land between a refused response and its repair: the conversation is then left as it is.
    #[test]
    fn a_cancelled_run_repairs_no_content_refusal() {
        let refused = AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some(r#"400 {"type":"error","error":{"message":"Could not process the request"}}"#.into()),
            ..AssistantMessage::default()
        };
        let agent = Agent::new(AgentConfig::new(Arc::new(NoRequests), Model::default()));
        let history: Vec<Message> = vec![
            UserMessage::new("first question").into(),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("first answer")],
                ..AssistantMessage::default()
            }),
            UserMessage::new("second question").into(),
            Message::Assistant(refused.clone()),
        ];
        agent.replace_messages(history.clone());
        let cancel = CancelToken::new();
        cancel.cancel();
        let next = after_refusal(&agent, refused.clone(), &mut Healing::default(), &cancel);
        assert!(matches!(next, Next::Stop(_)));
        assert_eq!(agent.messages(), history);
        // The same refusal without the Esc is repaired.
        let next = after_refusal(&agent, refused, &mut Healing::default(), &CancelToken::new());
        assert!(matches!(next, Next::Retry(_)));
    }

    #[test]
    fn the_reason_is_the_api_message_and_is_shortened() {
        let failed = AssistantMessage {
            error_message: Some(format!(
                "400 {{\"type\":\"error\",\"error\":{{\"message\":\"messages.3.content.0: {}\"}}}}",
                "x".repeat(400)
            )),
            ..AssistantMessage::default()
        };
        let reason = refused_reason(&failed);
        assert!(reason.starts_with("messages.3.content.0: "), "{reason}");
        assert_eq!(reason.chars().count(), REASON_CHARS);
    }

    #[test]
    fn a_reason_that_is_not_json_is_the_body_text() {
        let failed = AssistantMessage {
            error_message: Some("400 plain refusal".into()),
            ..AssistantMessage::default()
        };
        assert_eq!(refused_reason(&failed), "plain refusal");
    }

    #[test]
    fn the_last_turn_is_the_turn_before_the_new_prompt_and_its_tool_calls_stay() {
        let older = Message::User(UserMessage::new("older question"));
        let previous = [
            Message::User(UserMessage::new(vec![
                ContentBlock::text("the paste"),
                ContentBlock::image("AA", "image/png"),
            ])),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::ToolCall(ToolCall::new(
                    "t",
                    "read",
                    serde_json::json!({}),
                ))],
                ..AssistantMessage::default()
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "t".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::text("output")],
                ..ToolResultMessage::default()
            }),
        ];
        let new = Message::User(UserMessage::new("the new prompt"));
        let mut messages = vec![older];
        messages.extend(previous);
        messages.push(new);
        let plan = last_turn(&messages, "refused");
        assert!(
            plan.iter().all(|r| r.index >= 1 && r.index < 4),
            "the older turn and the new prompt are kept: {plan:?}"
        );
        assert!(plan.iter().any(|r| r.index == 1 && r.block == Some(0)));
        assert!(plan.iter().any(|r| r.index == 1 && r.block == Some(1)));
        assert!(
            plan.iter().any(|r| r.index == 3 && r.block.is_none()),
            "the tool output is a note"
        );
        assert!(plan.iter().all(|r| r.index != 2), "the tool call is kept");
    }

    #[test]
    fn the_local_summary_keeps_the_new_prompt_and_needs_something_before_it() {
        let only = [Message::User(UserMessage::new("hi"))];
        assert!(local_summary(&only).is_none());
        let two = [
            Message::User(UserMessage::new("old")),
            Message::User(UserMessage::new("new")),
        ];
        assert!(matches!(local_summary(&two), Some(Plan::Summary { first_kept: 1, .. })));
    }

    #[test]
    fn the_new_prompt_is_the_last_user_message() {
        let messages = [
            Message::User(UserMessage::new("a")),
            Message::Assistant(AssistantMessage::default()),
            Message::User(UserMessage::new("b")),
            Message::Assistant(AssistantMessage::default()),
        ];
        assert_eq!(new_prompt(&messages), Some(2));
        assert_eq!(new_prompt(&[]), None);
    }
}
