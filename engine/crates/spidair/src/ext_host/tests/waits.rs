//! What away mode knows about the agent when a run settles: the jobs that still run for it. Through the host, as in production.

use spidair_agent::AgentConfig;
use spidair_types::{
    AssistantEvent, AssistantMessage, CancelToken, Job, JobCompleter, Provider, StopReason, StreamRequest, UserMessage,
};
use tokio::sync::mpsc;

use super::*;

/// Asks for the tool `subagent` once, then answers.
struct AsksOnce(AtomicBool);

impl Provider for AsksOnce {
    fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (reason, content) = if self.0.swap(true, Ordering::SeqCst) {
            (StopReason::Stop, ContentBlock::text("waiting for it"))
        } else {
            let call = spidair_types::ToolCall::new("c1", "subagent", json!({}));
            (StopReason::ToolUse, ContentBlock::ToolCall(call))
        };
        let message = AssistantMessage {
            content: vec![content],
            ..AssistantMessage::default()
        };
        let (tx, rx) = mpsc::channel(1);
        tx.try_send(AssistantEvent::Done {
            reason,
            message: Box::new(message),
        })
        .expect("room for one event");
        rx
    }
}

/// `subagent`: a background job that runs until the test completes it.
struct Background(Mutex<Vec<JobCompleter>>);

impl Tool for Background {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "subagent".into(),
            parameters: json!({"type": "object"}),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let (job, done) = Job::new("works on it");
        lock(&self.0).push(done);
        Box::pin(std::future::ready(Ok(ToolOutcome::Pending(job))))
    }
}

/// What away sends the agent when a run of `agent` settles now.
fn nudges(host: &Arc<ExtHost>, agent: &Agent) -> usize {
    lock(&host.pending).clear();
    host.on_agent_event(agent, &AgentEvent::AgentSettled { aborted: false });
    let sent = lock(&host.pending)
        .iter()
        .filter(|item| {
            matches!(
                item,
                Queued::Effect {
                    effect: Effect::SendMessage { .. },
                    ..
                }
            )
        })
        .count();
    lock(&host.pending).clear();
    sent
}

/// Nothing gave away the running jobs at a settle: it told the agent to go on while a subagent worked for it, and after two
/// reminders it let the run stop for good.
#[tokio::test]
async fn a_run_that_settles_while_a_subagent_works_is_left_to_its_result() {
    let host = Arc::new(ExtHost::new(Arc::new(Allow), &[], Vec::new()));
    let store = TodoStore::new(spidair_todo::TodoState::default());
    store.apply(&spidair_todo::TodoParams {
        action: spidair_todo::Action::Set,
        items: Some(vec![spidair_todo::NewItem {
            text: "ship it".to_owned(),
            status: None,
        }]),
        id: None,
        text: None,
        status: None,
    });
    host.set_todo_store(store);
    host.command("afk", "");
    let tool = Arc::new(Background(Mutex::new(Vec::new())));
    let mut cfg = AgentConfig::new(
        Arc::new(AsksOnce(AtomicBool::new(false))),
        spidair_types::Model::default(),
    );
    cfg.tools = vec![Arc::clone(&tool) as Arc<dyn Tool>];
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(nudges(&host, &agent), 0, "the subagent's result wakes the agent");

    let done = lock(&tool.0).pop().expect("the job");
    done.complete(ToolOutput::text("the report"));
    while agent.jobs()[0].status == JobStatus::Running {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    agent.wait_idle().await;
    assert_eq!(nudges(&host, &agent), 1, "nothing runs any more and the item is open");
}

/// Away watches the commits of the session's folder: the host names it.
#[test]
fn the_extensions_get_the_agents_folder_and_model_with_the_session() {
    let host = ExtHost::new(Arc::new(Allow), &[], Vec::new());
    let mut cfg = AgentConfig::new(
        Arc::new(Silent),
        spidair_types::Model {
            provider: "p".into(),
            id: "m".into(),
            ..spidair_types::Model::default()
        },
    );
    cfg.cwd = "/work/here".into();
    host.set_agent_model(&Agent::new(cfg));
    host.set_session(Some(("s1", Path::new("/sessions/s1.jsonl"))));
    let all = json!({"id": "s1", "file": "/sessions/s1.jsonl", "model": "p/m", "cwd": "/work/here"});
    assert_eq!(*lock(&host.session), all);
    host.set_session(None);
    assert_eq!(
        *lock(&host.session),
        json!({"id": null, "file": null, "model": "p/m", "cwd": "/work/here"})
    );
}
