//! The queues and an abort: a message queued while a tool call runs stays queued when the run is aborted, so the
//! aborted run never shows it as its own turn (the UI sends it as the next run). `QueueUpdate` reports the queues.

use std::sync::Arc;
use std::time::Duration;

use crate::common::{Mock, Reply, agent, call, calls, drain, text, until};
use serde_json::json;
use spidair_agent::{Agent, AgentConfig, ToolHook};
use spidair_types::{
    AgentEvent, BoxFuture, CancelToken, Message, Provider, Result, StopReason, Tool, ToolCall, ToolContext, ToolDef,
    ToolOutcome, ToolOutput, UserMessage,
};
use tokio::sync::Notify;

/// A tool whose call waits until the test lets it finish. It ignores the cancel token, as a bash call that is already
/// running does until its process ends.
struct Gated {
    gate: Arc<Notify>,
    entered: Arc<Notify>,
}

impl Tool for Gated {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "gated".into(),
            description: "Waits until the test lets it finish.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.gate.notified().await;
            Ok(ToolOutcome::Done(ToolOutput::text("through")))
        })
    }
}

#[tokio::test]
async fn an_abort_during_a_tool_call_leaves_the_queued_steer_queued() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("never asked".into()),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);
    let mut events = agent.subscribe();

    agent.start(UserMessage::new("hi"));
    // The tool is running: the operator queues a message and then presses Esc.
    entered.notified().await;
    agent.steer(UserMessage::new("queued"));
    agent.abort();
    gate.notify_one();
    agent.wait_idle().await;

    assert_eq!(mock.count(), 1, "the aborted run asked the model once only");
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::QueueUpdate { steering, .. } if steering.iter().map(String::as_str).eq(["queued"])
        )),
        "the queue is reported while the message waits"
    );
    // The run ends with its agent_end, then the settle the agent decides with it.
    assert!(
        matches!(seen.last(), Some(AgentEvent::AgentSettled { .. })),
        "the run settles last"
    );
    let Some(AgentEvent::AgentEnd { messages }) = seen.iter().rev().find(|e| matches!(e, AgentEvent::AgentEnd { .. }))
    else {
        panic!("the run has an agent_end")
    };
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, Message::User(u) if u.content.text() == "queued")),
        "the queued message did not join the aborted run: {messages:?}"
    );
    assert_eq!(
        agent.clear_queues(),
        (vec!["queued".to_owned()], Vec::new()),
        "still queued, for the next run"
    );
}

/// The queue updates among `events`: the steering and follow-up texts of each.
fn queue_updates(events: &[AgentEvent]) -> Vec<(Vec<String>, Vec<String>)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::QueueUpdate { steering, follow_up } => Some((steering.clone(), follow_up.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn clear_queues_announces_a_cleared_queue_and_nothing_when_no_queue_held_a_message() {
    let agent = agent(&Mock::new(Vec::new()));
    let mut rx = agent.subscribe();

    agent.steer(UserMessage::new("steer one"));
    drain(&mut rx);
    assert_eq!(agent.clear_queues(), (vec!["steer one".to_owned()], Vec::new()));
    assert_eq!(
        queue_updates(&drain(&mut rx)),
        vec![(Vec::<String>::new(), Vec::<String>::new())],
        "the steering queue emptied is announced"
    );

    agent.follow_up(UserMessage::new("follow one"));
    drain(&mut rx);
    assert_eq!(agent.clear_queues(), (Vec::new(), vec!["follow one".to_owned()]));
    assert_eq!(
        queue_updates(&drain(&mut rx)).len(),
        1,
        "the follow-up queue emptied is announced"
    );

    assert_eq!(agent.clear_queues(), (Vec::<String>::new(), Vec::<String>::new()));
    assert!(
        queue_updates(&drain(&mut rx)).is_empty(),
        "nothing queued, nothing announced"
    );
}

/// Whether a request carries the notice text `t`.
fn carries(req: &spidair_types::StreamRequest, t: &str) -> bool {
    req.messages
        .iter()
        .any(|m| serde_json::to_string(m).is_ok_and(|json| json.contains(t)))
}

/// A notice (the engine's cache-bust notice) rides on the next request the agent sends anyway: queued at the end of a
/// run it causes no extra request, and the next prompt's request carries it. A steer here would have made the run
/// ask the model once more (the regression the PTY cache-warning test caught: one request too many).
#[tokio::test]
async fn a_notice_never_causes_a_request_and_rides_on_the_next_one() {
    let mock = Mock::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]);
    let agent = agent(&mock);
    agent.start(UserMessage::new("hi"));
    agent.wait_idle().await;
    agent.notice(UserMessage::new("NOTICE-1"));
    // The agent stays idle: nothing asks the model for the notice alone.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(agent.is_idle());
    assert_eq!(mock.count(), 1, "the notice caused no request");
    agent.start(UserMessage::new("again"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2);
    assert!(!carries(&mock.request(0), "NOTICE-1"));
    assert!(
        carries(&mock.request(1), "NOTICE-1"),
        "the next prompt's request carries the notice"
    );
}

/// Queued while a run is active, a notice joins the run's next turn when the run takes one (a tool call), and does not
/// make a run that would end take another turn.
#[tokio::test]
async fn a_notice_during_a_run_joins_its_next_turn_only_when_there_is_one() {
    let mock = Mock::new(vec![calls(vec![call("c1", "gated", json!({}))])]);
    mock.push_fn(|_| Reply::Text("done".into()));
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);
    agent.notice(UserMessage::new("NOTICE-2"));
    agent.start(UserMessage::new("go"));
    entered.notified().await;
    agent.notice(UserMessage::new("NOTICE-DURING"));
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the tool turn and its answer, nothing more");
    assert!(
        carries(&mock.request(0), "NOTICE-2"),
        "a queued notice rides on the run's first request"
    );
    assert!(!carries(&mock.request(0), "NOTICE-DURING"));
    assert!(
        carries(&mock.request(1), "NOTICE-DURING"),
        "a notice during a tool call joins the run's next turn"
    );
    agent.notice(UserMessage::new("NOTICE-3"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(mock.count(), 2, "a notice after the run ends starts nothing");
}

/// A notice is for the session in place. "Not now" to an owed report made it one, and after `/new` the next prompt took it into
/// a conversation that knew nothing of it, while its own never got it.
#[tokio::test]
async fn a_notice_waits_for_its_own_session() {
    let mock = Mock::new(vec![Reply::Text("in b".into()), Reply::Text("in a".into())]);
    let agent = agent(&mock);
    agent.set_session_id(Some("a".into()));
    agent.notice(UserMessage::new("NOTICE-A"));
    agent.set_session_id(Some("b".into()));
    agent.replace_messages(Vec::new());
    agent.prompt(UserMessage::new("in b")).await;
    assert!(!carries(&mock.request(0), "NOTICE-A"), "session b did not ask for it");
    agent.set_session_id(Some("a".into()));
    agent.replace_messages(Vec::new());
    assert_eq!(mock.count(), 1, "back in its session it starts nothing by itself");
    agent.prompt(UserMessage::new("in a")).await;
    assert!(carries(&mock.request(1), "NOTICE-A"), "its session gets it");
}

#[tokio::test]
async fn a_withdrawn_notice_does_not_come_back_with_its_session() {
    let mock = Mock::new(vec![Reply::Text("in a".into())]);
    let agent = agent(&mock);
    agent.set_session_id(Some("a".into()));
    agent.notice(UserMessage::new("GONE"));
    agent.notice(UserMessage::new("KEPT"));
    agent.set_session_id(Some("b".into()));
    agent.withdraw(&["GONE".to_owned()]);
    agent.set_session_id(Some("a".into()));
    agent.prompt(UserMessage::new("in a")).await;
    assert!(!carries(&mock.request(0), "GONE"));
    assert!(carries(&mock.request(0), "KEPT"));
}

/// A batch hook that never returns: the run cannot stop. The hook's docs say the run's abort does not cut `after_batch`
/// short, so the turn stays busy after the tool call has been abandoned.
struct NeverReturns;

impl ToolHook for NeverReturns {
    fn before(&self, _tool: &str, _args: &serde_json::Value) -> std::result::Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }

    fn after_batch<'a>(
        &'a self,
        _calls: &'a [ToolCall],
        _outs: &'a mut [ToolOutput],
        _cancel: &'a CancelToken,
    ) -> BoxFuture<'a, ()> {
        Box::pin(std::future::pending())
    }
}

/// The agent over a `gated` tool that never finishes on its own and ignores its cancel token, with `hook` if any.
fn blocked_agent(mock: &Arc<Mock>, hook: Option<Arc<dyn ToolHook>>) -> (Agent, Arc<Notify>) {
    let entered = Arc::new(Notify::new());
    let mut cfg = AgentConfig::new(Arc::clone(mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::new(Notify::new()),
        entered: Arc::clone(&entered),
    })];
    cfg.tool_hook = hook;
    (Agent::new(cfg), entered)
}

/// Esc with a blocked tool: the turn ends within a second, the queued steer is sent as the next user message, and the
/// queue is empty once it has gone out.
#[tokio::test]
async fn esc_sends_the_queued_steer_when_the_blocked_tool_is_abandoned() {
    let mock = Mock::new(vec![calls(vec![call("c1", "gated", json!({}))]), text("answered")]);
    let (agent, entered) = blocked_agent(&mock, None);
    agent.start(UserMessage::new("go"));
    entered.notified().await;
    agent.steer(UserMessage::new("try again"));
    let sent = tokio::time::timeout(
        Duration::from_secs(1),
        agent.abort_and_send_queued(Duration::from_secs(1), UserMessage::new),
    )
    .await
    .expect("the turn ends within 1 s of Esc");
    assert!(sent, "the run ended, so the queued steer goes out");
    agent.wait_idle().await;
    let again = |m: &Message| matches!(m, Message::User(u) if u.content.text() == "try again");
    assert_eq!(mock.request(1).messages.iter().filter(|m| again(m)).count(), 1);
    let (steering, follow_up) = agent.clear_queues();
    assert!(
        steering.is_empty() && follow_up.is_empty(),
        "queue empty after the send"
    );
}

/// Esc with a run that cannot stop: nothing is sent, and the queued steer stays queued for the operator to retry.
#[tokio::test]
async fn esc_keeps_the_queued_steer_when_the_run_cannot_stop() {
    let mock = Mock::new(vec![calls(vec![call("c1", "gated", json!({}))])]);
    let (agent, entered) = blocked_agent(&mock, Some(Arc::new(NeverReturns)));
    agent.start(UserMessage::new("go"));
    entered.notified().await;
    agent.steer(UserMessage::new("try again"));
    let sent = agent
        .abort_and_send_queued(Duration::from_millis(300), UserMessage::new)
        .await;
    assert!(!sent, "the run did not end, so nothing is sent");
    let (steering, _) = agent.clear_queues();
    assert_eq!(steering, ["try again"], "the queued steer is still queued");
}

/// The operator's texts of a request, in the order the model gets them.
fn user_texts(req: &spidair_types::StreamRequest) -> Vec<String> {
    req.messages
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(u.content.text()),
            _ => None,
        })
        .collect()
}

/// A steer queued while the model writes its final answer is sent as the next prompt when the run ends with that answer:
/// nothing but the run's own end is needed for it.
#[tokio::test]
async fn a_steer_queued_during_the_final_answer_is_sent_when_the_run_ends() {
    let release = Arc::new(Notify::new());
    let mock = Mock::new(vec![
        Reply::Gate(Arc::clone(&release), Box::new(text("answer"))),
        text("second"),
    ]);
    let agent = agent(&mock);
    agent.start(UserMessage::new("hi"));
    while mock.count() < 1 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    agent.steer(UserMessage::new("late"));
    release.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the queued steer is the run's next request");
    assert_eq!(user_texts(&mock.request(1)).last().map(String::as_str), Some("late"));
    assert!(agent.clear_queues().0.is_empty(), "nothing left queued");
}

/// A steer queued during a run that fails on an error is sent as the next prompt at once: the failed run ends with
/// its error still in the conversation, and the queued steer starts the next run without another event.
#[tokio::test]
async fn a_steer_queued_during_a_failed_run_starts_the_next_run() {
    let release = Arc::new(Notify::new());
    let mock = Mock::new(vec![
        Reply::Gate(Arc::clone(&release), Box::new(Reply::Fail("overloaded".into()))),
        text("answered"),
    ]);
    let agent = agent(&mock);
    let mut events = agent.subscribe();
    agent.start(UserMessage::new("hi"));
    while mock.count() < 1 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    agent.steer(UserMessage::new("queued after the error"));
    release.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the queued steer starts the next run");
    assert_eq!(
        user_texts(&mock.request(1)).last().map(String::as_str),
        Some("queued after the error")
    );
    assert!(agent.clear_queues().0.is_empty(), "nothing left queued");
    let seen = drain(&mut events);
    assert_eq!(
        seen.iter().filter(|e| matches!(e, AgentEvent::AgentStart)).count(),
        2,
        "the error ends the first run; the queued steer starts a second"
    );
    assert!(
        agent
            .messages()
            .iter()
            .any(|m| matches!(m, Message::Assistant(a) if a.stop_reason == StopReason::Error)),
        "the error stays in the conversation"
    );
}

/// A steer sent to an idle agent (the run ended after the app last heard so) starts a run with it: it is not held in
/// the queue for the next event. Checked before the fix by sending it with `steer` instead: no request, the steer held.
#[tokio::test]
async fn a_steer_sent_to_an_idle_agent_starts_a_run() {
    let mock = Mock::new(vec![text("answer")]);
    let agent = agent(&mock);
    agent.steer_or_start(UserMessage::new("typed after the end"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1, "the message is sent at once as a prompt");
    assert_eq!(user_texts(&mock.request(0)), ["typed after the end"]);
    assert!(agent.clear_queues().0.is_empty(), "nothing held back");
}

/// Messages queued during a tool call reach the model in the order they were typed, whatever their kind: a follow-up
/// (which waits for the run's end) typed before a steer goes first, the steer does not overtake it.
#[tokio::test]
async fn queued_messages_are_delivered_in_the_order_typed() {
    let gate = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let mock = Mock::new(vec![calls(vec![call("c1", "gated", json!({}))]), text("answered")]);
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);
    agent.start(UserMessage::new("hi"));
    entered.notified().await;
    agent.follow_up(UserMessage::new("A"));
    agent.steer(UserMessage::new("B"));
    gate.notify_one();
    agent.wait_idle().await;
    let texts = user_texts(&mock.request(1));
    let at = |t: &str| texts.iter().position(|x| x == t).expect("delivered");
    assert!(at("A") < at("B"), "typed A then B, delivered {texts:?}");
}

/// Away's prompts are taken back once the operator is there again, from every queue; what else waits stays, in its order.
#[tokio::test]
async fn withdraw_takes_back_the_named_messages_only_and_counts_them() {
    let mock = Mock::new(vec![text("answer")]);
    let agent = agent(&mock);
    for t in ["away", "steer 1", "steer 2"] {
        agent.steer(UserMessage::new(t));
    }
    for t in ["away", "follow-up"] {
        agent.follow_up(UserMessage::new(t));
    }
    for t in ["notice 1", "away", "notice 2", "notice 3"] {
        agent.notice(UserMessage::new(t));
    }
    let mut events = agent.subscribe();

    assert_eq!(agent.withdraw(&["away".to_owned(), "never sent".to_owned()]), 3);

    let left = (
        vec!["steer 1".to_owned(), "steer 2".to_owned()],
        vec!["follow-up".to_owned()],
    );
    assert_eq!(
        queue_updates(&drain(&mut events)),
        std::slice::from_ref(&left),
        "the UI shows what is left"
    );
    assert_eq!(agent.clear_queues(), left);
    agent.prompt(UserMessage::new("back")).await;
    assert_eq!(
        user_texts(&mock.request(0)),
        ["back", "notice 1", "notice 2", "notice 3"]
    );
    assert_eq!(
        agent.withdraw(&["back".to_owned()]),
        0,
        "a delivered message is not touched"
    );
}

/// A system notice to an idle agent is part of the conversation (and saved) at once, without a request.
#[tokio::test]
async fn a_told_message_joins_an_idle_conversation_at_once() {
    let mock = Mock::new(Vec::new());
    let agent = agent(&mock);
    let mut events = agent.subscribe();
    agent.tell(UserMessage::new("the settings changed"));
    let told = |m: &Message| matches!(m, Message::User(u) if u.content.text() == "the settings changed");
    assert!(matches!(agent.messages().as_slice(), [m] if told(m)));
    let ends = drain(&mut events);
    let ends = ends
        .iter()
        .filter(|e| matches!(e, AgentEvent::MessageEnd { message } if told(message)));
    assert_eq!(ends.count(), 1, "the saver writes it from this event");
    assert!(agent.is_idle());
    assert_eq!(mock.count(), 0);
}

/// During a run it waits for the run's next request, where the queue commands cannot take it.
#[tokio::test]
async fn a_message_told_during_a_run_joins_the_next_request_and_is_in_no_queue() {
    let mock = Mock::new(vec![calls(vec![call("c1", "gated", json!({}))]), text("answered")]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);
    agent.start(UserMessage::new("go"));
    entered.notified().await;
    agent.tell(UserMessage::new("the settings changed"));
    assert_eq!(
        agent.messages().len(),
        2,
        "not between a call and its result: the prompt and the call"
    );
    assert_eq!(agent.clear_queues(), (Vec::new(), Vec::new()));
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2);
    assert_eq!(user_texts(&mock.request(1)), ["go", "the settings changed"]);
}

/// Esc after the agent has stopped for good (a restart is under way) sends nothing, says so, and keeps the message.
#[tokio::test]
async fn esc_after_a_shutdown_keeps_the_queued_message() {
    let mock = Mock::new(Vec::new());
    let agent = agent(&mock);
    agent.shutdown().await;
    agent.steer(UserMessage::new("typed too late"));
    let sent = agent
        .abort_and_send_queued(Duration::from_secs(5), UserMessage::new)
        .await;
    assert!(!sent, "no run starts any more");
    assert_eq!(mock.count(), 0);
    assert_eq!(agent.clear_queues().0, ["typed too late"]);
}

/// A restart that is given up (the new engine did not start): the agent answers again, with the messages it had handed over.
#[tokio::test]
async fn a_hand_over_that_is_given_up_leaves_a_working_agent() {
    let mock = Mock::new(vec![text("first"), text("second")]);
    let agent = agent(&mock);
    agent.steer(UserMessage::new("steer"));
    agent.follow_up(UserMessage::new("follow-up"));
    let (steering, follow_up) = agent.take_for_hand_over();
    assert!(agent.is_stopped(), "no message is taken during the hand-over");
    agent.keep_running(steering, follow_up);
    assert!(!agent.is_stopped());
    agent.prompt(UserMessage::new("still there?")).await;
    assert_eq!(user_texts(&mock.request(0)), ["still there?", "steer"]);
    assert_eq!(user_texts(&mock.request(1)), ["still there?", "steer", "follow-up"]);

    // An agent that has stopped for good stays stopped.
    agent.shutdown().await;
    agent.keep_running(Vec::new(), Vec::new());
    assert!(agent.is_stopped());
}

/// A message queued for an agent that a session switch keeps idle is answered when the switch is done, if a run was asked for.
#[tokio::test]
async fn a_run_asked_for_starts_now_or_when_the_agent_is_free() {
    let mock = Mock::new(vec![text("one"), text("two")]);
    let agent = agent(&mock);
    agent.follow_up(UserMessage::new("while idle"));
    agent.want_run();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1, "an idle agent starts at once");
    assert_eq!(user_texts(&mock.request(0)), ["while idle"]);

    let held = agent.take_over().await;
    agent.follow_up(UserMessage::new("during the switch"));
    agent.want_run();
    assert_eq!(mock.count(), 1);
    drop(held);
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the switch is over");
    assert_eq!(user_texts(&mock.request(1)), ["while idle", "during the switch"]);
}

/// Two runs at once would both write into the conversation: a start during a run leaves the queue to that run.
#[tokio::test]
async fn starting_the_queue_during_a_run_starts_no_second_run() {
    let release = Arc::new(Notify::new());
    let mock = Mock::new(vec![
        Reply::Gate(Arc::clone(&release), Box::new(text("first"))),
        text("second"),
    ]);
    let agent = agent(&mock);
    let mut events = agent.subscribe();
    agent.start(UserMessage::new("go"));
    agent.follow_up(UserMessage::new("next"));
    assert!(!agent.start_queued(), "a run is active");
    release.notify_one();
    agent.wait_idle().await;
    let seen = drain(&mut events);
    assert_eq!(seen.iter().filter(|e| matches!(e, AgentEvent::AgentStart)).count(), 1);
    assert_eq!(
        user_texts(&mock.request(1)),
        ["go", "next"],
        "the run took it at its end"
    );
}

/// Esc right after a request failed, before the run has ended: the operator stopped the work, so the queued message stays
/// queued and no request goes out.
#[tokio::test]
async fn esc_while_a_failed_run_ends_leaves_the_queued_message_queued() {
    let mock = Mock::new(vec![
        Reply::Fail("529 overloaded_error: Overloaded".into()),
        text("never asked"),
    ]);
    let agent = agent(&mock);
    // The run waits for this subscriber to handle the turn's end, which it has not until it asks for the next event.
    let mut events = agent.subscribe_effects();
    agent.start(UserMessage::new("go"));
    until(&mut events, |e| matches!(e, AgentEvent::TurnEnd { .. })).await;
    agent.steer(UserMessage::new("queued"));
    agent.abort();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1, "no request after Esc");
    assert_eq!(agent.clear_queues().0, ["queued"]);
}

/// Esc and Alt+Up take the typed messages back or send them now. A hidden message that waited with them (the notice of
/// loaded tools, a skill's text) is not lost on the way: the model still gets it, once.
#[tokio::test]
async fn esc_and_alt_up_keep_the_hidden_messages_of_the_queue() {
    let hidden = |text: &str| spidair_types::CustomMessage {
        custom_type: "lazy_tools".into(),
        content: spidair_types::UserContent::Text(text.into()),
        ..spidair_types::CustomMessage::default()
    };
    let mock = Mock::new(Vec::new());
    let agent = agent(&mock);
    let sent = |i: usize| format!("{:?}", mock.request(i).messages);
    let count = |text: &str, i: usize| sent(i).matches(text).count();

    agent.steer(Message::Custom(hidden("notice one")));
    agent.steer(UserMessage::new("typed one"));
    assert_eq!(agent.clear_queues(), (vec!["typed one".to_owned()], Vec::new()));
    agent.prompt(UserMessage::new("next")).await;
    assert_eq!(count("notice one", 0), 1, "{}", sent(0));
    assert_eq!(count("typed one", 0), 0);

    agent.steer(Message::Custom(hidden("notice two")));
    agent.follow_up(UserMessage::new("typed two"));
    assert!(
        agent
            .abort_and_send_queued(Duration::from_secs(5), UserMessage::new)
            .await
    );
    agent.wait_idle().await;
    assert_eq!((count("notice two", 1), count("typed two", 1)), (1, 1), "{}", sent(1));

    // Only a hidden message: no turn of its own, and the queue shows nothing.
    agent.steer(Message::Custom(hidden("notice three")));
    let mut events = agent.subscribe();
    assert!(
        agent
            .abort_and_send_queued(Duration::from_secs(5), UserMessage::new)
            .await
    );
    assert!(!drain(&mut events).is_empty(), "the empty queue is told");
    assert_eq!(mock.count(), 2);
    agent.prompt(UserMessage::new("last")).await;
    assert_eq!(count("notice three", 2), 1, "{}", sent(2));
}

/// The new engine shows what it was handed, so the old one's queue line has to go, whichever queue held the message.
#[tokio::test]
async fn a_hand_over_shows_the_queues_empty_when_either_held_a_message() {
    let texts = |messages: Vec<Message>| -> Vec<String> {
        let text = |m: &Message| match m {
            Message::User(u) => u.content.text(),
            other => panic!("not a user message: {other:?}"),
        };
        messages.iter().map(text).collect()
    };
    let emptied = [(Vec::<String>::new(), Vec::<String>::new())];

    let steered = agent(&Mock::new(Vec::new()));
    steered.steer(UserMessage::new("steer"));
    let mut events = steered.subscribe();
    let (steering, follow_up) = steered.take_for_hand_over();
    assert_eq!((texts(steering), texts(follow_up)), (vec!["steer".to_owned()], vec![]));
    assert_eq!(queue_updates(&drain(&mut events)), emptied);

    let followed = agent(&Mock::new(Vec::new()));
    followed.follow_up(UserMessage::new("follow-up"));
    let mut events = followed.subscribe();
    let (steering, follow_up) = followed.take_for_hand_over();
    assert_eq!(
        (texts(steering), texts(follow_up)),
        (vec![], vec!["follow-up".to_owned()])
    );
    assert_eq!(queue_updates(&drain(&mut events)), emptied);

    let empty = agent(&Mock::new(Vec::new()));
    let mut events = empty.subscribe();
    empty.take_for_hand_over();
    assert!(
        queue_updates(&drain(&mut events)).is_empty(),
        "nothing was queued: no change"
    );
}

/// Away mode tells the operator that the work is done once nothing is pending.
#[tokio::test(start_paused = true)]
async fn work_is_pending_during_a_run_and_while_its_job_runs() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 100}))]),
        text("started"),
        text("got it"),
    ]);
    let agent = agent(&mock);
    let mut events = agent.subscribe();
    assert!(!agent.work_pending(), "nothing was asked yet");
    agent.start(UserMessage::new("go"));
    assert!(agent.work_pending(), "a run is active");
    agent.wait_idle().await;
    assert!(agent.is_idle() && agent.work_pending(), "the job's result starts a run");
    until(&mut events, |e| matches!(e, AgentEvent::JobFinished { .. })).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3, "the result was answered");
    assert!(!agent.work_pending(), "a finished job is no work");
}

/// Waits until the model was asked `count` times.
async fn asked(mock: &Mock, count: usize) {
    let wait = tokio::time::timeout(Duration::from_secs(5), async {
        while mock.count() < count {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    assert!(wait.await.is_ok(), "the model was not asked");
}

/// What a command the user ran themselves gave.
fn ran(command: &str) -> Message {
    Message::BashExecution(spidair_types::BashExecutionMessage {
        command: command.into(),
        output: format!("out of {command}"),
        exit_code: Some(0),
        ..Default::default()
    })
}

#[tokio::test]
async fn a_command_of_the_user_starts_no_run_and_goes_with_the_next_message() {
    let mock = Mock::new(vec![text("one"), text("two")]);
    let agent = agent(&mock);
    agent.prompt(UserMessage::new("first")).await;

    agent.tell_with_next(ran("ls"));
    assert!(agent.is_idle(), "no run is started");
    assert_eq!(mock.count(), 1);
    assert!(
        matches!(agent.messages().last(), Some(Message::BashExecution(b)) if b.command == "ls"),
        "it is in the conversation at once, so it is saved"
    );

    agent.prompt(UserMessage::new("second")).await;
    assert_eq!(
        user_texts(&mock.request(1)),
        ["first", "Ran `ls`\n```\nout of ls\n```", "second"]
    );
    let (before, after) = (mock.request(0).messages, mock.request(1).messages);
    assert_eq!(
        after[..before.len()],
        before,
        "append only: the prefix sent before is unchanged"
    );
}

#[tokio::test]
async fn a_command_during_a_run_waits_for_the_message_sent_into_that_run() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        calls(vec![call("c2", "gated", json!({}))]),
        text("done"),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);

    agent.start(UserMessage::new("hi"));
    entered.notified().await;
    agent.tell_with_next(ran("ls"));
    gate.notify_one();
    entered.notified().await;
    assert_eq!(
        user_texts(&mock.request(1)),
        ["hi"],
        "the model is not told in the middle of its work"
    );

    agent.steer(UserMessage::new("look at that"));
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!(
        user_texts(&mock.request(2)),
        ["hi", "Ran `ls`\n```\nout of ls\n```", "look at that"]
    );
}

#[tokio::test]
async fn a_command_during_a_run_joins_at_its_end_and_with_a_follow_up() {
    for follow_up in [false, true] {
        let gate = Arc::new(Notify::new());
        let mock = Mock::new(vec![
            Reply::Gate(Arc::clone(&gate), Box::new(text("done"))),
            text("again"),
        ]);
        let agent = agent(&mock);
        agent.start(UserMessage::new("hi"));
        asked(&mock, 1).await;
        agent.tell_with_next(ran("ls"));
        assert_eq!(agent.messages().len(), 1, "not between the prompt and its answer");
        if follow_up {
            agent.follow_up(UserMessage::new("next"));
        }
        gate.notify_one();
        agent.wait_idle().await;
        if follow_up {
            assert_eq!(user_texts(&mock.request(1)).len(), 3, "in front of the follow-up");
        } else {
            assert_eq!(mock.count(), 1, "it makes the run take no turn of its own");
            assert!(matches!(agent.messages().last(), Some(Message::BashExecution(_))));
        }
    }
}

#[tokio::test]
async fn a_command_during_a_run_is_kept_when_the_agent_stops() {
    let mock = Mock::new(vec![Reply::Hang]);
    let agent = agent(&mock);
    agent.start(UserMessage::new("hi"));
    asked(&mock, 1).await;
    agent.tell_with_next(ran("ls"));
    agent.shutdown().await;
    assert!(matches!(agent.messages().last(), Some(Message::BashExecution(_))));
}

/// While the agent is held for a compaction or a switch nothing joins the conversation; what came meanwhile joins after, and
/// only in the session it belongs to.
#[tokio::test]
async fn a_command_that_ends_while_the_agent_is_held_stays_with_its_session() {
    let mock = Mock::new(vec![text("ok")]);
    let agent = agent(&mock);
    agent.set_session_id(Some("a".into()));
    let held = agent.take_over().await;
    agent.tell_with_next(ran("ls"));
    assert_eq!(agent.messages(), []);
    drop(held);
    assert_eq!(agent.messages().len(), 1, "the same session: it joins");

    let held = agent.take_over().await;
    agent.tell_with_next(ran("pwd"));
    agent.switch_conversation(Some("b".into()), Vec::new(), true);
    drop(held);
    assert_eq!(agent.messages(), [], "nothing of it is in another session");
    agent.switch_conversation(Some("a".into()), Vec::new(), true);
    agent.prompt(UserMessage::new("back")).await;
    assert!(
        user_texts(&mock.request(0)).iter().any(|t| t.contains("out of pwd")),
        "it waited for its own"
    );
}
