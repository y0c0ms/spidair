//! Prompting, queueing and aborting a run: `prompt`, `steer`, `follow_up` and `abort`.
//!
//! Pi's rules (`core/agent-session.js`, `prompt()` at line 1704 and `_preparePrompt()`): a prompt to an idle agent
//! starts a run and the reply is `started`; a prompt to a busy agent needs `streamingBehavior`, and then it is
//! queued (`queued`), otherwise it fails with Pi's message. `steer` and `follow_up` always queue (`queued`).
//!
//! Pi's rule for queued messages: a `steer` or `follow_up` sent to an idle agent is held, not run. It waits in the
//! agent's queue until the next prompt starts a run: steering joins that run's first messages, a follow-up is
//! delivered when the run's first assistant turn ends and the model would stop. The reply is still `queued`.

use serde_json::json;
use spidair_types::{ContentBlock, ImageContent, Message, UserMessage};

use super::Context;
use crate::protocol::StreamingBehavior;

/// Pi's error for a prompt to a busy agent without `streamingBehavior` (`agent-session.js`, `_preparePrompt`).
const ALREADY_PROCESSING: &str =
    "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.";

/// A user message: the text, then the attached images (Pi's content order).
pub(crate) fn user_message(text: String, images: Option<Vec<ImageContent>>) -> UserMessage {
    let images = images.unwrap_or_default();
    if images.is_empty() {
        return UserMessage::new(text);
    }
    let mut blocks = vec![ContentBlock::text(text)];
    blocks.extend(
        images
            .into_iter()
            .map(|image| match spidair_image::fit_base64(&image.data, &image.mime_type) {
                Some((data, mime)) => ContentBlock::image(data, mime),
                None => ContentBlock::text("[Image omitted: it is over the size limit and could not be scaled.]"),
            }),
    );
    UserMessage::new(blocks)
}

/// `prompt`: starts a run on an idle agent, or queues the message when `streamingBehavior` is given. The host prepares
/// an accepted prompt (see `Host::prepare_prompt`); a refused one is not prepared, so it uses up nothing.
pub(crate) fn prompt(
    cx: &Context,
    id: Option<&str>,
    text: &str,
    images: Option<Vec<ImageContent>>,
    behavior: Option<StreamingBehavior>,
) {
    let idle = cx.agent.is_idle();
    if !idle && behavior.is_none() {
        cx.fail(id, "prompt", ALREADY_PROCESSING);
        return;
    }
    // Asked before anything is used up for it: a refused prompt leaves the brief and the skill for the next one.
    if idle && let Err(reason) = cx.agent.check_prompt(text) {
        cx.fail(id, "prompt", &format!("prompt refused by a hook: {reason}"));
        return;
    }
    let prepared = cx.host.prepare_prompt(text, &cx.agent.messages());
    let message = Message::User(user_message(prepared.text, images));
    if let Some(steer) = prepared.steer {
        cx.agent.steer(steer);
    }
    if idle {
        // The reply goes out before the run starts, so it precedes the run's first event. A compaction (or a job's result) may
        // have taken the agent since the check above: the prompt is queued then.
        cx.agent.start_checked(message, |started| {
            let disposition = if started { "started" } else { "queued" };
            cx.ok(id, "prompt", Some(json!({"disposition": disposition})));
        });
        return cx.run_queued_prompt();
    }
    if let Some(StreamingBehavior::FollowUp) = behavior {
        cx.agent.follow_up(message);
    } else {
        cx.agent.steer(message);
    }
    cx.ok(id, "prompt", Some(json!({"disposition": "queued"})));
    cx.run_queued_prompt();
}

impl Context {
    /// A prompt asks for a run, unlike a `steer` or a `follow_up` that may wait for one. What it was queued behind may have
    /// been a compaction, which does not take the queue as a run does, or a run that ended meanwhile.
    fn run_queued_prompt(&self) {
        if self.compacting.is_running() {
            self.compacting.prompted();
        }
        if self.agent.is_idle() {
            self.agent.start_queued();
        }
    }
}

/// `steer`: queues a steering message (delivered after the current tool batch; held while the agent is idle).
pub(crate) fn steer(cx: &Context, id: Option<&str>, message: Message) {
    cx.agent.steer(message);
    cx.ok(id, "steer", Some(json!({"disposition": "queued"})));
}

/// `follow_up`: queues a follow-up message (delivered when the agent would stop; held while the agent is idle).
pub(crate) fn follow_up(cx: &Context, id: Option<&str>, message: Message) {
    cx.agent.follow_up(message);
    cx.ok(id, "follow_up", Some(json!({"disposition": "queued"})));
}

/// `abort`: cancels the run and answers once the agent is idle, as Pi does. The run's `agent_end` and
/// `agent_settled` are written by the pump; they may follow this reply by a moment.
pub(crate) async fn abort(cx: &Context, id: Option<&str>) {
    cx.agent.abort();
    cx.agent.wait_idle().await;
    cx.ok(id, "abort", None);
}
