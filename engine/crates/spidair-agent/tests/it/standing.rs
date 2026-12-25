//! What an agent does with the messages and results that wait while it cannot start a run: during a restart's hand-over,
//! a compaction, a session switch, a stop.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction, JobStatus};
use spidair_types::{
    AgentEvent, BoxFuture, CancelToken, Job, JobProgress, Message, Model, Result, Tool, ToolContext, ToolDef,
    ToolOutcome, ToolOutput, UserMessage,
};
use tokio::sync::Notify;

use crate::common::{self, Mock, Reply, agent, call, calls, drain, text};

fn user(text: &str) -> UserMessage {
    UserMessage::new(text)
}

fn said(agent: &Agent, text: &str) -> usize {
    let holds = |m: &&Message| format!("{m:?}").contains(text);
    agent.messages().iter().filter(holds).count()
}

/// The hand-over of a restart fails: the agent takes messages again, and the one that waited is sent.
#[tokio::test]
async fn a_hand_over_that_is_given_up_leaves_a_working_agent() {
    let mock = Mock::new(vec![text("answered"), text("and this")]);
    let agent = agent(&mock);
    agent.follow_up(user("waits"));
    let (steering, follow_up) = agent.take_for_hand_over();
    assert_eq!((steering.len(), follow_up.len()), (0, 1));
    assert!(agent.is_stopped(), "a message sent now would be in neither engine");
    agent.keep_running(steering, follow_up);
    assert!(!agent.is_stopped());
    assert!(agent.start_queued(), "the message that waited starts a run");
    agent.wait_idle().await;
    agent.prompt(user("next")).await;
    assert_eq!((mock.count(), said(&agent, "waits"), said(&agent, "next")), (2, 1, 1));
}

/// `want_run` on an idle agent starts what is queued; a plain follow-up does not.
#[tokio::test]
async fn a_queued_message_runs_once_a_run_is_asked_for() {
    let mock = Mock::new(vec![text("answered")]);
    let agent = agent(&mock);
    agent.follow_up(user("waits"));
    assert!(agent.is_idle(), "a follow-up only queues");
    agent.want_run();
    agent.wait_idle().await;
    assert_eq!((mock.count(), said(&agent, "waits")), (1, 1));
}

/// Waits until the test lets it finish, and keeps the conversation.
struct Gated(Arc<Notify>);

impl Compaction for Gated {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.0.notified().await;
            Ok(CompactOutcome {
                messages: messages.to_vec(),
                summary: String::new(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

/// A steer that only queues waits through a compaction, unless a run is asked for meanwhile.
#[tokio::test]
async fn a_compaction_starts_only_what_a_run_was_asked_for() {
    for (asked, requests) in [(false, 0), (true, 1)] {
        let mock = Mock::new(vec![text("answered")]);
        let gate = Arc::new(Notify::new());
        let mut cfg = AgentConfig::new(mock.clone(), common::model());
        cfg.compaction = Some(Arc::new(Gated(Arc::clone(&gate))));
        let agent = Agent::new(cfg);
        let compacting = agent.clone();
        let compaction = tokio::spawn(async move { compacting.compact().await.map(|_| ()) });
        while agent.is_idle() {
            tokio::task::yield_now().await;
        }
        agent.steer(user("waits"));
        if asked {
            agent.want_run();
        }
        gate.notify_one();
        compaction.await.unwrap().unwrap();
        agent.wait_idle().await;
        assert_eq!(mock.count(), requests, "asked: {asked}");
    }
}

/// `start_queued` while a run is active starts no second one, and leaves the queue to that run.
#[tokio::test]
async fn a_second_run_is_not_started_beside_the_active_one() {
    let gate = Arc::new(Notify::new());
    let mock = Mock::new(vec![Reply::Gate(gate.clone(), Box::new(text("first"))), text("second")]);
    let agent = agent(&mock);
    agent.start(user("go"));
    agent.steer(user("and this"));
    assert!(!agent.start_queued(), "a run is active");
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!((mock.count(), said(&agent, "and this")), (2, 1));
}

/// Esc sends the queued messages as the next run. On an agent that has stopped it says that nothing was sent.
#[tokio::test]
async fn a_stopped_agent_does_not_claim_to_have_sent_the_queue() {
    let mock = Mock::new(Vec::new());
    let agent = agent(&mock);
    agent.halt(Duration::from_secs(1)).await;
    agent.follow_up(user("too late"));
    let sent = agent
        .abort_and_send_queued(Duration::from_secs(1), UserMessage::new)
        .await;
    assert!(!sent, "the agent has stopped");
    assert_eq!(mock.count(), 0);
}

/// Esc comes after a request has failed, while the run still waits for its subscribers: the queued message is not sent as if
/// the run had gone on.
#[tokio::test]
async fn an_abort_at_the_end_of_a_failed_run_leaves_the_queue_alone() {
    let mock = Mock::new(vec![Reply::Fail("400 bad request".into()), text("not asked for")]);
    let agent = agent(&mock);
    // A consumer that never pulls holds the end of the run for up to 2 s.
    let _slow = agent.subscribe_effects();
    let mut events = agent.subscribe();
    agent.start(user("go"));
    while !matches!(events.recv().await, Some(AgentEvent::TurnEnd { .. })) {}
    agent.follow_up(user("waits"));
    agent.abort();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1);
    assert_eq!(agent.clear_queues().1, ["waits"]);
}

fn job_agent(replies: Vec<Reply>, tool: Arc<dyn Tool>) -> (Arc<Mock>, Agent) {
    let mock = Mock::new(replies);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![tool];
    cfg.session_id = Some("a".into());
    (mock, Agent::new(cfg))
}

/// A clone goes on with the conversation that started the job, so a result that came in while the clone was being made is
/// read there.
#[tokio::test]
async fn a_result_that_waits_during_a_switch_follows_the_conversation_into_a_clone() {
    let start = calls(vec![call("c1", "bg", json!({"ms": 50}))]);
    let (mock, agent) = job_agent(vec![start, text("ok"), text("seen")], Arc::new(common::Bg));
    agent.prompt(user("go")).await;
    let held = agent.take_over().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Done);
    agent.set_session_id(Some("clone".into()));
    agent.replace_messages(agent.messages());
    drop(held);
    agent.wait_idle().await;
    assert_eq!((mock.count(), said(&agent, "bg done")), (3, 1));
}

/// The model cancels a job: the answer of that call is all it hears, no result follows it.
#[tokio::test]
async fn a_job_the_model_cancelled_brings_no_result() {
    let start = calls(vec![call("c1", "bg", json!({"ms": 60_000}))]);
    let (mock, agent) = job_agent(vec![start, text("ok")], Arc::new(common::Bg));
    agent.prompt(user("go")).await;
    let id = agent.jobs()[0].id.clone();
    mock.push(calls(vec![call("c2", "job", json!({"action": "cancel", "id": id}))]));
    mock.push(text("cancelled"));
    agent.prompt(user("stop it")).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled);
    tokio::time::sleep(Duration::from_millis(100)).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 4, "no turn for the cancelled job");
    assert_eq!(said(&agent, "job_result"), 0);
}

/// A job that tells its process and a line of output, then ends.
struct Tells;

impl Tool for Tells {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "tells".into(),
            parameters: json!({"type": "object"}),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async {
            let (mut job, done) = Job::new("a build");
            let (tell, progress) = tokio::sync::mpsc::unbounded_channel();
            job.progress = Some(progress);
            tokio::spawn(async move {
                let _ = tell.send(JobProgress::Pid(4242));
                let _ = tell.send(JobProgress::LastLine("half way".into()));
                tokio::time::sleep(Duration::from_millis(100)).await;
                done.complete(ToolOutput::text("built"));
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

#[tokio::test]
async fn what_a_job_reports_about_itself_reaches_the_subscribers() {
    let start = calls(vec![call("c1", "tells", json!({}))]);
    let (_mock, agent) = job_agent(vec![start, text("ok"), text("seen")], Arc::new(Tells));
    let mut events = agent.subscribe();
    agent.prompt(user("go")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let events = drain(&mut events);
    let pid = |e: &AgentEvent| matches!(e, AgentEvent::JobPid { pid: 4242, .. });
    let line = |e: &AgentEvent| matches!(e, AgentEvent::JobProgress { last_line, .. } if last_line == "half way");
    assert!(events.iter().any(pid) && events.iter().any(line), "{events:?}");
}
