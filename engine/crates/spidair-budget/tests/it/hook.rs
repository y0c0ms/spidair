//! `BudgetHook` on a real Agent: prompts start runs, turns are refused over the limits, warnings are delivered once.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_budget::{BudgetHook, Limits, Notifier};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, CancelToken, Message, Model, ModelCost, Provider, StopReason, StreamRequest,
    ToolCall, Usage, UserMessage,
};
use tokio::sync::mpsc;

/// Answers each request in turn: `(input, calls)` gives the prompt tokens it reports and whether it asks for a
/// tool call (`ping`, which no agent in these tests registers, so the call comes back as an error result). Each
/// reply output is 1 token.
struct Fixed {
    steps: Mutex<VecDeque<(u64, bool)>>,
}

impl Provider for Fixed {
    fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (input, calls) = self
            .steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or((1, false));
        let (tx, rx) = mpsc::channel(16);
        let mut acc = AssistantAccumulator::new(&req.model);
        acc.apply(&AssistantEvent::Start);
        let mut message = if calls {
            let call = ToolCall::new("c", "ping", json!({}));
            acc.apply(&AssistantEvent::ToolCallStart {
                content_index: 0,
                id: call.id.clone(),
                name: call.name.clone(),
            });
            acc.apply(&AssistantEvent::ToolCallEnd {
                content_index: 0,
                tool_call: call,
            });
            acc.into_message()
        } else {
            acc.apply(&AssistantEvent::TextStart { content_index: 0 });
            acc.apply(&AssistantEvent::TextDelta {
                content_index: 0,
                delta: "ok".into(),
            });
            acc.apply(&AssistantEvent::TextEnd {
                content_index: 0,
                text_signature: None,
            });
            acc.into_message()
        };
        message.usage = Usage {
            input,
            output: 1,
            ..Usage::default()
        };
        message.stop_reason = if calls { StopReason::ToolUse } else { StopReason::Stop };
        let done = AssistantEvent::Done {
            reason: message.stop_reason,
            message: Box::new(message),
        };
        tokio::spawn(async move {
            let _ = tx.send(AssistantEvent::Start).await;
            let _ = tx.send(done).await;
        });
        rx
    }
}

fn model() -> Model {
    Model {
        id: "mock-1".into(),
        api: "mock".into(),
        provider: "mock".into(),
        max_tokens: 1000,
        ..Model::default()
    }
}

/// An agent whose text replies report `inputs` prompt tokens each, with `hook` as its lifecycle hook.
fn agent(inputs: &[u64], hook: &Arc<BudgetHook>) -> Agent {
    agent_steps(&inputs.iter().map(|&n| (n, false)).collect::<Vec<_>>(), hook)
}

/// An agent whose replies follow `steps` (see [`Fixed`]), with `hook` as its lifecycle hook.
fn agent_steps(steps: &[(u64, bool)], hook: &Arc<BudgetHook>) -> Agent {
    let provider = Fixed {
        steps: Mutex::new(steps.iter().copied().collect()),
    };
    let mut cfg = AgentConfig::new(Arc::new(provider), model());
    cfg.lifecycle_hooks = vec![hook.clone()];
    Agent::new(cfg)
}

/// A hook with a notifier that records every message.
fn hook(run: Limits, session: Limits) -> (Arc<BudgetHook>, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let notifier: Notifier = Arc::new(move |m| sink.lock().unwrap_or_else(PoisonError::into_inner).push(m));
    (Arc::new(BudgetHook::new(run, session, None, notifier)), seen)
}

fn tokens(n: u64) -> Limits {
    Limits {
        max_tokens: Some(n),
        ..Limits::NONE
    }
}

/// The error text of the last assistant message, if the run ended on one.
fn last_error(agent: &Agent) -> Option<String> {
    match agent.messages().last()? {
        Message::Assistant(a) if a.stop_reason == StopReason::Error => a.error_message.clone(),
        _ => None,
    }
}

#[tokio::test]
async fn session_limit_refuses_the_turn_of_a_later_prompt() {
    // Two prompts of one turn each reach the session's two-turn limit (turns counted by turn_end).
    let session = Limits {
        max_turns: Some(2),
        ..Limits::NONE
    };
    let (hook, _) = hook(Limits::NONE, session);
    let agent = agent(&[1, 1, 1], &hook);
    agent.prompt(UserMessage::new("one")).await;
    assert_eq!(last_error(&agent), None);
    agent.prompt(UserMessage::new("two")).await;
    assert_eq!(last_error(&agent), None);
    agent.prompt(UserMessage::new("three")).await;
    let err = last_error(&agent).unwrap_or_default();
    assert_eq!(err, "session budget exceeded: turns 2/2, the run is stopped");
    assert_eq!(hook.snapshot().session().turns(), 2, "the refused turn is not recorded");
}

#[tokio::test]
async fn warning_is_delivered_once_per_run_at_eighty_percent() {
    let (hook, seen) = hook(tokens(100), Limits::NONE);
    let agent = agent(&[89, 89], &hook);
    agent.prompt(UserMessage::new("one")).await;
    agent.prompt(UserMessage::new("two")).await;
    // Each prompt starts a fresh run, so each run warns once at 90%.
    let msgs = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(msgs, ["budget: tokens 90/100 (90%)", "budget: tokens 90/100 (90%)"]);
    assert_eq!(last_error(&agent), None, "90% does not stop the run");
}

#[tokio::test]
async fn run_scope_resets_between_prompts_and_session_accumulates() {
    // Run limit 100 tokens, session limit 120: the third prompt is refused by the session, not by its run.
    let (hook, _) = hook(tokens(100), tokens(120));
    let agent = agent(&[60, 60, 1], &hook);
    agent.prompt(UserMessage::new("one")).await;
    assert_eq!(hook.snapshot().run().tokens(), 61);
    agent.prompt(UserMessage::new("two")).await;
    assert_eq!(
        hook.snapshot().run().tokens(),
        61,
        "run meter reset at the second prompt"
    );
    assert_eq!(hook.snapshot().session().tokens(), 122, "session meter kept counting");
    agent.prompt(UserMessage::new("three")).await;
    let err = last_error(&agent).unwrap_or_default();
    assert!(err.starts_with("session budget exceeded: tokens"), "{err}");
}

#[tokio::test]
async fn run_limit_resets_for_each_prompt() {
    // 80 tokens over a 100-token run limit: no stop; the next prompt starts again from 0.
    let (hook, _) = hook(tokens(100), Limits::NONE);
    let agent = agent(&[79, 1], &hook);
    agent.prompt(UserMessage::new("one")).await;
    agent.prompt(UserMessage::new("two")).await;
    assert_eq!(last_error(&agent), None);
    assert_eq!(hook.snapshot().run().tokens(), 2);
}

#[tokio::test]
async fn remaining_reports_what_a_child_may_use() {
    let (hook, _) = hook(tokens(100), Limits::NONE);
    let agent = agent(&[40], &hook);
    agent.prompt(UserMessage::new("one")).await;
    let budget = hook.snapshot();
    assert_eq!(budget.remaining(&tokens(100)), tokens(59));
    assert_eq!(budget.remaining(&Limits::NONE), Limits::NONE);
}

#[tokio::test]
async fn a_run_limit_set_while_running_is_the_one_checked_next() {
    let (hook, _) = hook(tokens(100), Limits::NONE);
    let agent = agent(&[40], &hook);
    agent.prompt(UserMessage::new("one")).await;
    hook.set_run(tokens(200));
    // 41 tokens are spent (40 input, 1 output), so 159 are left of the new limit.
    assert_eq!(hook.remaining(), tokens(159));
}

#[tokio::test]
async fn tool_calling_responses_are_counted_per_response() {
    // Two responses that call tools and a final one: all three are metered, not only the final turn.
    let (hook, _) = hook(Limits::NONE, Limits::NONE);
    let agent = agent_steps(&[(10, true), (20, true), (30, false)], &hook);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(hook.snapshot().run().turns(), 3);
    assert_eq!(hook.snapshot().run().tokens(), 63, "(10+1) + (20+1) + (30+1)");
    assert_eq!(hook.snapshot().session().tokens(), 63);
    assert_eq!(last_error(&agent), None);
}

#[tokio::test]
async fn max_turns_stops_a_run_that_uses_tools() {
    // Two tool-calling responses reach the run's two-turn limit: the third request is refused inside the prompt.
    let run = Limits {
        max_turns: Some(2),
        ..Limits::NONE
    };
    let (hook, _) = hook(run, Limits::NONE);
    let agent = agent_steps(&[(1, true), (1, true), (1, false)], &hook);
    agent.prompt(UserMessage::new("go")).await;
    let err = last_error(&agent).unwrap_or_default();
    assert_eq!(err, "run budget exceeded: turns 2/2, the run is stopped");
    assert_eq!(hook.snapshot().run().turns(), 2, "the refused turn is not recorded");
}

#[tokio::test]
async fn warning_fires_once_per_run_across_tool_responses() {
    // 41 then 82 tokens of 100: the 80% warning is due at the second response, and only then.
    let (hook, seen) = hook(tokens(100), Limits::NONE);
    let agent = agent_steps(&[(40, true), (40, true), (1, false)], &hook);
    agent.prompt(UserMessage::new("go")).await;
    let msgs = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(msgs, ["budget: tokens 82/100 (82%)"]);
    assert_eq!(last_error(&agent), None);
}

#[tokio::test]
async fn unknown_cost_is_reported_once_per_run_under_a_cost_limit() {
    let cost_limit = Limits {
        max_cost_usd: Some(1.0),
        ..Limits::NONE
    };
    let (hook, seen) = hook(cost_limit, Limits::NONE);
    let agent = agent(&[10, 10], &hook);
    agent.prompt(UserMessage::new("one")).await;
    agent.prompt(UserMessage::new("two")).await;
    let msgs = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(msgs, ["budget: cost limit cannot be enforced: model has no price"; 2]);
    assert_eq!(last_error(&agent), None);
}

/// The session starts on an unpriced model, then switches to a priced one: the cost limit now counts that model's
/// prices (before, the hook kept the first model's unknown price and could not enforce a cost limit).
#[tokio::test]
async fn a_model_switch_to_a_priced_model_makes_the_cost_limit_apply() {
    let cost_limit = Limits {
        max_cost_usd: Some(0.05),
        ..Limits::NONE
    };
    let (hook, _seen) = hook(cost_limit, Limits::NONE);
    let provider: Arc<dyn Provider> = Arc::new(Fixed {
        steps: Mutex::new(VecDeque::from([(100, true), (1, false)])),
    });
    let mut cfg = AgentConfig::new(Arc::clone(&provider), model());
    cfg.lifecycle_hooks = vec![hook.clone()];
    let agent = Agent::new(cfg);
    let mut priced = model();
    priced.cost = ModelCost {
        input: 1000.0,
        output: 1000.0,
        ..ModelCost::default()
    };
    agent.set_selection(provider, priced);
    agent.prompt(UserMessage::new("go")).await;
    let err = last_error(&agent).unwrap_or_default();
    assert!(err.starts_with("run budget exceeded: cost"), "{err}");
}
