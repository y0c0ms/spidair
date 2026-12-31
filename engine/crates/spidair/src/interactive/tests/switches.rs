//! What a session switch does with what waits for the session left behind: its queued messages, and what the opened session is
//! owed.

use super::*;
use crate::cmd_session::Branch;

/// A run over a session of one exchange, with a steer and a follow-up queued.
fn with_queued(dir: &Path) -> (Controls, UnboundedReceiver<UiRequest>, UnboundedSender<AppCommand>) {
    let mut here = Session::create(dir, dir).unwrap();
    chat(&mut here, &["before", "ok"]);
    let (controls, ui, tx, _commands) = session_controls(dir, Some(here));
    controls.agent.steer(UserMessage::new("steer of a"));
    controls.agent.follow_up(UserMessage::new("then this"));
    (controls, ui, tx)
}

/// Checks that the queue is empty and its messages are in the editor, below `head`.
fn assert_in_the_editor(controls: &Controls, ui: &mut UnboundedReceiver<UiRequest>, head: &str) {
    assert_eq!(controls.agent.clear_queues(), (Vec::new(), Vec::new()));
    let sent = drain(ui);
    let wanted = format!("{head}steer of a\n\nthen this");
    let editors: Vec<_> = sent
        .iter()
        .filter_map(|r| match r {
            UiRequest::PrefillEditor(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(editors, [wanted.as_str()]);
    assert!(notices(&sent).contains(&("2 queued messages moved to the editor".to_owned(), Level::Info)));
}

/// Text meant for one conversation was sent in the next one: `/new` left it in the queue, and the first prompt took it along.
#[tokio::test]
async fn a_new_session_puts_the_queued_messages_of_the_old_one_in_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx) = with_queued(dir.path());
    assert!(apply(&controls, AppCommand::NewSession).await);
    assert_in_the_editor(&controls, &mut ui, "");
}

#[tokio::test]
async fn a_resume_puts_the_queued_messages_of_the_old_session_in_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx) = with_queued(dir.path());
    let mut other = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut other, &["elsewhere", "ok"]);
    let path = other.path().to_owned();
    drop(other);
    controls.switch_to(&path).await;
    assert_in_the_editor(&controls, &mut ui, "");
}

/// A session that cannot be opened leaves the run and its queue alone.
#[tokio::test]
async fn a_resume_that_fails_leaves_the_queue_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx) = with_queued(dir.path());
    controls.switch_to(&dir.path().join("gone.jsonl")).await;
    assert!(notices(&drain(&mut ui))[0].0.starts_with("Session not opened"));
    let queued = (vec!["steer of a".to_owned()], vec!["then this".to_owned()]);
    assert_eq!(controls.agent.clear_queues(), queued);
}

#[tokio::test]
async fn a_fork_puts_the_queued_messages_below_the_chosen_one() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx) = with_queued(dir.path());
    let branch = Branch {
        session: Session::create(dir.path(), dir.path()).unwrap(),
        editor: Some("chosen".into()),
        notice: "Forked.".into(),
    };
    controls.take_branch(branch).await;
    assert_in_the_editor(&controls, &mut ui, "chosen\n\n");
}

#[tokio::test]
async fn a_copy_of_a_lost_session_puts_the_queued_messages_in_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx) = with_queued(dir.path());
    controls.agent.replace_messages(vec![UserMessage::new("before").into()]);
    controls.save_copy().await;
    assert_in_the_editor(&controls, &mut ui, "");
}

/// `/resume` of a session that is owed a report started a run at once, and its request re-wrote the whole cached prompt: the
/// question of a start was not asked.
#[tokio::test]
async fn a_resume_asks_before_an_owed_report_rewrites_the_prompt() {
    let model = Model {
        provider: "anthropic".into(),
        id: "claude-haiku-5-5".into(),
        api: "anthropic-messages".into(),
        compat: Some(json!({"supportsMidConvoEffort": true})),
        ..Model::default()
    };
    for (choice, sent) in [(Some(0), 1), (None, 0)] {
        let dir = tempfile::tempdir().unwrap();
        let mut owed = Session::create(dir.path(), dir.path()).unwrap();
        owed.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        owed.append_message(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text("ok")],
            provider: model.provider.clone(),
            model: model.id.clone(),
            timestamp: 10,
            usage: spidair_types::Usage {
                cache_read: 50_000,
                ..spidair_types::Usage::default()
            },
            request_settings: Some("mid-convo-effort-1/0000000000000000".into()),
            ..AssistantMessage::default()
        }))
        .unwrap();
        let (path, id) = (owed.path().to_owned(), owed.id().to_owned());
        drop(owed);
        let here = Session::create(dir.path(), dir.path()).unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(here));
        let (started, mut requests) = unbounded_channel();
        let gate = Arc::new(Semaphore::new(10));
        let agent = Agent::new(AgentConfig::new(Arc::new(Gated { gate, started }), model.clone()));
        controls.agent = agent.clone();
        let report = spidair_types::ToolOutput::text("the report");
        agent.deliver_to(Some(id), spidair_agent::recovered_result("run-1", "subagent", &report));

        let resuming = tokio::spawn(async move { controls.switch_to(&path).await });
        let (title, reply) = question(&mut ui).await;
        assert!(
            title.contains("reads the conversation again, about 50,000 tokens"),
            "{title}"
        );
        assert!(requests.try_recv().is_err(), "nothing is sent before the answer");
        reply.send(choice).unwrap();
        resuming.await.unwrap();
        agent.wait_idle().await;
        let count = std::iter::from_fn(|| requests.try_recv().ok()).count();
        assert_eq!(count, sent, "{choice:?}");
        // Put off, it is in the next request of this session.
        agent.prompt(UserMessage::new("go on")).await;
        assert!(agent.messages().iter().any(|m| format!("{m:?}").contains("the report")));
    }
}

/// The app sends a steer while it still thinks a run is active, as after a restart that waited for the end of a turn. Only a
/// prompt was answered; a steer and a follow-up were dropped without a word.
#[tokio::test]
async fn text_typed_while_the_engine_stops_goes_back_to_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
    let _taken = controls.agent.take_for_hand_over();
    for command in [
        AppCommand::Prompt("words".into()),
        AppCommand::Steer("words".into()),
        AppCommand::FollowUp("words".into()),
    ] {
        assert!(apply(&controls, command).await);
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::Dequeued(texts) if texts == &["words"])),
            "{sent:?}"
        );
        assert!(notices(&sent)[0].0.starts_with("not sent, the engine is stopping"));
    }
}

/// `/new` left the provider on the prompt-cache lifetime the session before had chosen, while every cost question counted with
/// the setting.
#[tokio::test]
async fn a_new_session_has_the_cache_lifetime_of_the_setting() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]);
    let config = Arc::new(Config::load(AgentDir::new(dir.path()), env.clone()).unwrap());
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (mut controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
    let usage = usage_host::service(dir.path()).unwrap();
    controls.host = Arc::new(RpcHost::new(config, usage, &env, dir.path()));
    let configured = controls.long_retention();
    let other = if configured { "short" } else { "long" };
    let key = SaveKey::Session {
        key: SessionKey::CacheRetention,
    };
    controls.save_setting(&key, &json!(other)).await;
    assert_eq!(controls.long_retention(), !configured);
    assert!(apply(&controls, AppCommand::NewSession).await);
    assert!(
        !controls.host.set_long_retention(configured),
        "the provider is built with the setting already"
    );
}

/// The lists the Todo tab got, in order.
fn tab_lists(ui: &mut UnboundedReceiver<UiRequest>) -> Vec<spidair_todo::TodoState> {
    drain(ui)
        .into_iter()
        .filter_map(|request| match request {
            UiRequest::SetTodo(state) => Some(*state),
            _ => None,
        })
        .collect()
}

/// A session whose newest `todo` result has one item, and that list.
fn with_a_list(dir: &Path) -> (Session, spidair_todo::TodoState) {
    let list: spidair_todo::TodoState =
        serde_json::from_value(json!({"items": [{"id": 1, "text": "old", "status": "pending"}], "nextId": 2})).unwrap();
    let mut session = Session::create(dir, dir).unwrap();
    chat(&mut session, &["plan it", "ok"]);
    let result = spidair_types::ToolResultMessage {
        tool_call_id: "c1".into(),
        tool_name: spidair_todo::TOOL_NAME.into(),
        details: Some(json!({"state": list, "action": "set"})),
        ..spidair_types::ToolResultMessage::default()
    };
    session.append_message(Message::ToolResult(result)).unwrap();
    (session, list)
}

/// The tab follows the tool's results, and a new session has none: it kept the list of the session before.
#[tokio::test]
async fn a_new_session_empties_the_todo_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (session, list) = with_a_list(dir.path());
    let path = session.path().to_owned();
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
    assert!(apply(&controls, AppCommand::NewSession).await);
    assert_eq!(tab_lists(&mut ui).last(), Some(&spidair_todo::TodoState::default()));
    controls.switch_to(&path).await;
    assert_eq!(tab_lists(&mut ui).last(), Some(&list));
}

/// The Todo tab's questions are the session's. The one of the session before stayed in it, and its answer went into this one.
#[tokio::test]
async fn the_questions_of_the_session_before_leave_the_todo_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _) = with_a_list(dir.path());
    session.record_question("delete the old branch?".into()).unwrap();
    let path = session.path().to_owned();
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
    let questions = |ui: &mut UnboundedReceiver<UiRequest>| {
        let lists = drain(ui).into_iter().filter_map(|request| match request {
            UiRequest::SetInbox(items) => Some(items.len()),
            _ => None,
        });
        lists.last()
    };
    assert!(apply(&controls, AppCommand::NewSession).await);
    assert_eq!(questions(&mut ui), Some(0));
    controls.switch_to(&path).await;
    assert_eq!(questions(&mut ui), Some(1));
}

/// `/todo clear`, then a resume: the newest result still has the list that was cleared after it.
#[tokio::test]
async fn a_list_cleared_after_its_last_result_does_not_come_back_to_the_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _) = with_a_list(dir.path());
    session
        .append_custom(spidair::todo::CLEAR_ENTRY, Some(json!({})))
        .unwrap();
    let messages = session.build_context().unwrap().messages;
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
    controls.agent.replace_messages(messages);
    let (mut relay, _usage) = test_relay(&controls, unbounded_channel().0, dir.path());
    relay.push_todo();
    assert_eq!(tab_lists(&mut ui), [spidair_todo::TodoState::default()]);
}

/// The next answer to a rename: the session's file and whether it was named.
async fn next_renamed(ui: &mut UnboundedReceiver<UiRequest>) -> (PathBuf, Result<(), String>) {
    loop {
        if let Some(UiRequest::ResumeRenamed { path, result, .. }) = ui.recv().await {
            return (path, result);
        }
    }
}

/// Ctrl+R in `/resume`: the open session is named through its own handle, any other one through its file. Either way the panel is
/// told.
#[tokio::test]
async fn a_rename_in_the_panel_names_the_open_session_and_any_other() {
    let dir = tempfile::tempdir().unwrap();
    let mut other = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut other, &["elsewhere", "ok"]);
    let mut open = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut open, &["here", "ok"]);
    let of = |s: &Session| (s.id().to_owned(), s.path().to_owned());
    let (other_row, open_row) = (of(&other), of(&open));
    drop(other);
    let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(open));
    for ((id, path), name) in [(open_row.clone(), "this one"), (other_row.clone(), "that one")] {
        let command = AppCommand::RenameSession {
            id,
            path: path.clone(),
            name: name.to_owned(),
        };
        assert!(apply(&controls, command).await);
        let told = tokio::time::timeout(std::time::Duration::from_secs(10), next_renamed(&mut ui)).await;
        assert_eq!(told.expect("the panel is told"), (path, Ok(())));
    }
    let named = |shared: &Session| shared.session_name().unwrap();
    assert_eq!(
        named(&lock(controls.session.as_ref().unwrap())).as_deref(),
        Some("this one")
    );
    assert_eq!(
        named(&Session::open(&other_row.1).unwrap()).as_deref(),
        Some("that one")
    );
}

/// A tool that starts a background job and hands its completer to the test.
struct JobStart {
    completer: Mutex<Option<UnboundedSender<spidair_types::JobCompleter>>>,
}

impl Tool for JobStart {
    fn definition(&self) -> spidair_types::ToolDef {
        spidair_types::ToolDef {
            name: "start_job".into(),
            description: "Starts a background job.".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(
        &self,
        _id: String,
        _args: Value,
        _ctx: spidair_types::ToolContext,
    ) -> BoxFuture<'_, Result<spidair_types::ToolOutcome>> {
        Box::pin(async move {
            let (job, done) = spidair_types::Job::new("a job");
            if let Some(sender) = self.completer.lock().unwrap().take() {
                let _ = sender.send(done);
            }
            Ok(spidair_types::ToolOutcome::Pending(job))
        })
    }
}

/// Asks for `start_job` in the first request and answers "ok" in the second.
struct AsksForJob {
    asked: AtomicBool,
}

impl Provider for AsksForJob {
    fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let first = !self.asked.swap(true, Ordering::SeqCst);
        let (reason, message) = if first {
            (
                StopReason::ToolUse,
                AssistantMessage {
                    content: vec![ContentBlock::ToolCall(spidair_types::ToolCall::new(
                        "c1",
                        "start_job",
                        json!({}),
                    ))],
                    stop_reason: StopReason::ToolUse,
                    ..AssistantMessage::default()
                },
            )
        } else {
            (
                StopReason::Stop,
                AssistantMessage {
                    content: vec![ContentBlock::text("ok")],
                    stop_reason: StopReason::Stop,
                    ..AssistantMessage::default()
                },
            )
        };
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            tx.send(AssistantEvent::Done {
                reason,
                message: Box::new(message),
            })
            .await
            .ok();
        });
        rx
    }
}

/// A conversation without a session file has nothing to `/resume`: after `/new` and the end of its job, the notice says
/// no model gets it instead of offering `/resume`. No field is set by hand: the switch through the interactive layer
/// marks the conversation unsaved.
#[tokio::test]
async fn a_job_of_an_unsaved_conversation_does_not_offer_resume_after_new() {
    let dir = tempfile::tempdir().unwrap();
    let (job_tx, mut job_rx) = unbounded_channel();
    let told = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = AgentConfig::new(
        Arc::new(AsksForJob {
            asked: AtomicBool::new(false),
        }),
        Model::default(),
    );
    cfg.tools = vec![Arc::new(JobStart {
        completer: Mutex::new(Some(job_tx)),
    })];
    let sink = Arc::clone(&told);
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    let (controls, _ui, _tx, _commands) = session_controls_with(agent.clone(), dir.path(), None);

    assert!(apply(&controls, AppCommand::Prompt("go".into())).await);
    let completer = tokio::time::timeout(std::time::Duration::from_secs(10), job_rx.recv())
        .await
        .expect("the job started")
        .expect("the job's completer");
    agent.wait_idle().await;
    assert!(apply(&controls, AppCommand::NewSession).await);
    assert!(controls.session.is_none(), "the run keeps no session file");
    completer.complete(spidair_types::ToolOutput::text("done"));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while told.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the job's notice");
    let told = told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("no model gets it") && !told[0].contains("/resume"),
        "{told:?}"
    );
}
