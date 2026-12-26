//! The per-batch hook point (`ToolHook::after_batch`, forwarded by `HookChain`) and the per-request thinking override
//! (`LifecycleHook::request_thinking`).
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on misuse")]

use std::sync::{Arc, Mutex};

use crate::common::{self, Echo, Mock, call, calls, drain, result_text, text};
use serde_json::json;
use spidair_agent::{Agent, AgentConfig, HookChain, LifecycleHook, ToolHook};
use spidair_types::{
    AgentEvent, BoxFuture, CancelToken, ContentBlock, Message, ThinkingLevel, ToolCall, ToolOutput, UserMessage,
};

type Log = Arc<Mutex<Vec<String>>>;

/// Appends a text block to every batch result and records what it saw: the batch's call ids and output texts.
struct Batch {
    name: &'static str,
    log: Log,
}

impl ToolHook for Batch {
    fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }

    fn after_batch<'a>(
        &'a self,
        calls: &'a [ToolCall],
        outs: &'a mut [ToolOutput],
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let ids: Vec<&str> = calls.iter().map(|c| c.id.as_str()).collect();
            let texts: Vec<String> = outs
                .iter()
                .map(|o| o.content.iter().filter_map(|b| b.as_text()).collect::<String>())
                .collect();
            self.log.lock().unwrap().push(format!(
                "{} batch {ids:?} {texts:?} cancelled={}",
                self.name,
                cancel.is_cancelled()
            ));
            for out in outs.iter_mut() {
                out.content.push(ContentBlock::text(self.name));
            }
        })
    }

    fn after_call(&self, id: &str, _tool: &str, output: &ToolOutput) {
        let last = output.content.last().and_then(|b| b.as_text()).unwrap_or("").to_owned();
        self.log
            .lock()
            .unwrap()
            .push(format!("{} after_call {id} last={last}", self.name));
    }
}

fn user(t: &str) -> UserMessage {
    UserMessage::new(t)
}

#[tokio::test]
async fn after_batch_sees_the_whole_batch_before_after_call_and_can_rewrite_it() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "echo", json!({"x": 1})), call("c2", "nope", json!({}))]),
        text("done"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Echo)];
    cfg.tool_hook = Some(Arc::new(Batch {
        name: "verify",
        log: Arc::clone(&log),
    }) as Arc<dyn ToolHook>);
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let seen = log.lock().unwrap().clone();
    // The refused call (unknown tool) is in the batch too; the batch hook runs once, before any after_call.
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen[0].starts_with("verify batch [\"c1\", \"c2\"]"), "{}", seen[0]);
    assert!(seen[0].contains("cancelled=false"), "{}", seen[0]);
    assert_eq!(seen[1], "verify after_call c1 last=verify");
    assert_eq!(seen[2], "verify after_call c2 last=verify");
    // The rewritten results are what the model gets.
    assert!(result_text(&common::result_of(&agent, "c1")).ends_with("verify"));
    assert!(result_text(&common::result_of(&agent, "c2")).ends_with("verify"));
    // The UI saw each call end before the batch hook (its result is the original one, as emitted).
    let events = drain(&mut rx);
    let ended = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::ToolExecutionEnd {
                tool_call_id, result, ..
            } if tool_call_id == "c1" => Some(spidair_types::blocks_text(&result.content)),
            _ => None,
        })
        .expect("c1 ended");
    assert_eq!(ended, r#"{"x":1}"#, "the echo's own output, without the hook's text");
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn hook_chain_runs_after_batch_of_each_member_in_order() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let chain = HookChain::new(vec![
        Arc::new(Batch {
            name: "first",
            log: Arc::clone(&log),
        }) as Arc<dyn ToolHook>,
        Arc::new(Batch {
            name: "second",
            log: Arc::clone(&log),
        }) as Arc<dyn ToolHook>,
    ]);
    let mut outs = vec![ToolOutput::text("a"), ToolOutput::text("b")];
    let calls = vec![call("c1", "echo", json!({})), call("c2", "echo", json!({}))];
    let cancel = CancelToken::new();
    chain.after_batch(&calls, &mut outs, &cancel).await;
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].starts_with("first batch"), "{seen:?}");
    // The second member sees the first one's rewrite.
    assert!(
        seen[1].starts_with("second batch [\"c1\", \"c2\"] [\"afirst\", \"bfirst\"]"),
        "{seen:?}"
    );
    assert_eq!(outs[0].content.len(), 3);
}

/// Maps the chosen level down to `Low` (a stand-in for the effort ladder): the session's request effort.
struct Lower;

impl LifecycleHook for Lower {
    fn request_thinking(&self, base: ThinkingLevel) -> ThinkingLevel {
        if base == ThinkingLevel::Off {
            base
        } else {
            ThinkingLevel::Low
        }
    }
}

#[tokio::test]
async fn request_thinking_sets_the_request_effort_and_the_configured_level_stays() {
    let mock = Mock::new(vec![]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.thinking = ThinkingLevel::High;
    cfg.lifecycle_hooks = vec![Arc::new(Lower) as Arc<dyn LifecycleHook>];
    let agent = Agent::new(cfg);
    agent.prompt(user("x")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::Low);
    // The effort is fixed for the session by the hook; the configured level is the user's and stays as it was chosen.
    assert_eq!(agent.config().thinking, ThinkingLevel::High);
    let Message::Assistant(reply) = agent.messages().last().unwrap().clone() else {
        panic!("last message is not the assistant's");
    };
    assert_eq!(reply.thinking_level.as_deref(), Some("low"));
}

#[tokio::test]
async fn a_request_with_thinking_off_is_left_alone() {
    let mock = Mock::new(vec![]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.lifecycle_hooks = vec![Arc::new(Lower) as Arc<dyn LifecycleHook>];
    let agent = Agent::new(cfg);
    agent.prompt(user("x")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::Off);
}
