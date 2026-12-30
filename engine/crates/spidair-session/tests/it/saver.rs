//! The session saver and the session's name: events and requests are written in order, a new session gets a fresh
//! UUID v7 and its own file, and `session_info` entries are Pi's (`appendSessionInfo`, `getSessionName`).
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use spidair_agent::{Agent, AgentConfig};
use spidair_session::{
    Entry, EventSource, NewCompaction, SaveNotice, SaveWatch, Saver, Session, save_event, save_history,
};
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, BashExecutionMessage, BoxFuture, BranchSummaryMessage, CancelToken,
    CompactionSummaryMessage, ContentBlock, CustomMessage, Extra, Message, Model, Provider, RepairSpec, StreamRequest,
    ThinkingLevel, UserContent, UserMessage,
};
use tokio::sync::mpsc;

/// A provider whose answer stream ends at once: the run ends with an error message, which the saver writes like any
/// other message.
struct Closed;

impl Provider for Closed {
    fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        mpsc::channel(1).1
    }
}

fn user(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

fn assistant(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            ..AssistantMessage::default()
        })),
    }
}

/// The session files in `dir`, sorted by name.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    out.sort();
    out
}

/// Kinds of the entries of the session file at `path`, in file order.
fn kinds(path: &Path) -> Vec<String> {
    Session::open(path)
        .unwrap()
        .path_entries()
        .unwrap()
        .iter()
        .map(|e| e.kind().to_owned())
        .collect()
}

#[tokio::test]
async fn a_model_switch_is_written_after_the_messages_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
    let handle = saver.handle();
    tx.send(user("hi")).unwrap();
    tx.send(assistant("hello")).unwrap();
    // Sent after the events, so the two messages are written before the switch, whatever the task's timing.
    handle
        .model_change("anthropic", "plain", Some(ThinkingLevel::Off))
        .await
        .unwrap();
    tx.send(user("after")).unwrap();
    saver.finish().await.unwrap();

    let path = files(dir.path()).remove(0);
    // The test sends no run boundaries: a user message after the assistant's reply is busy, so the inbox opens its
    // thread (see `inbox`), and that entry comes last.
    assert_eq!(
        kinds(&path),
        [
            "message",
            "message",
            "model_change",
            "thinking_level_change",
            "message",
            "inbox"
        ]
    );
    let entries = Session::open(&path).unwrap().path_entries().unwrap();
    let Entry::ModelChange(change) = &entries[2] else {
        panic!("model_change expected: {:?}", entries[2]);
    };
    assert_eq!(change.provider, "anthropic");
    assert_eq!(change.model_id, "plain");
    assert_eq!(
        change.parent_id.as_deref(),
        Some(entries[1].id()),
        "child of the leaf it was made on"
    );
    assert_eq!(
        entries[4].parent_id(),
        Some(entries[3].id()),
        "the next message follows the switch"
    );
}

#[tokio::test]
async fn a_new_session_takes_the_later_events_and_has_a_uuid_v7_id() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
    let handle = saver.handle();
    tx.send(user("first")).unwrap();
    let identity = handle.new_session().await.unwrap();
    tx.send(user("second")).unwrap();
    saver.finish().await.unwrap();

    // The version nibble and the variant bits of a UUID v7 (Pi's `uuidv7`).
    let id = identity.id.as_bytes();
    assert_eq!(id.len(), 36);
    assert_eq!(id[14], b'7', "{}", identity.id);
    assert!(matches!(id[19], b'8' | b'9' | b'a' | b'b'), "{}", identity.id);
    let file = identity.file.expect("a persisted session has a file");
    assert_eq!(
        file.parent(),
        Some(dir.path()),
        "the new session lives in the same directory"
    );
    assert!(file.to_string_lossy().ends_with(&format!("_{}.jsonl", identity.id)));

    let all = files(dir.path());
    assert_eq!(all.len(), 2, "the old session and the new one");
    let old = all.iter().find(|p| **p != file).unwrap();
    assert_eq!(kinds(old), ["message"], "the old session keeps only its own message");
    assert_eq!(kinds(&file), ["message"], "the new session has only the later one");
    assert_eq!(Session::open(&file).unwrap().id(), identity.id);
}

#[tokio::test]
async fn an_unpersisted_saver_gives_new_sessions_an_id_and_no_file() {
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, None);
    let handle = saver.handle();
    tx.send(user("dropped")).unwrap();
    let identity = handle.new_session().await.unwrap();
    assert_eq!(identity.file, None);
    assert_eq!(identity.id.as_bytes()[14], b'7');
    assert_eq!(handle.session_name("  Notes\r\nToday  ").await.unwrap(), "Notes Today");
    handle.model_change("p", "m", None).await.unwrap();
    saver.finish().await.unwrap();
}

#[tokio::test]
async fn a_request_is_applied_after_the_events_the_agent_queued_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let agent = Agent::new(AgentConfig::new(Arc::new(Closed), Model::default()));
    let events = agent.subscribe();
    agent.start(UserMessage::new("hi"));
    // The run emits its first events while no saver takes them: they wait in the agent's subscription.
    tokio::task::yield_now().await;
    let saver = Saver::start(events, Some(Arc::new(Mutex::new(session))));
    saver.handle().session_name("late name").await.unwrap();
    saver.finish().await.unwrap();

    let written = kinds(&files(dir.path()).remove(0));
    let info = written.iter().position(|k| k == "session_info").unwrap();
    assert!(
        written[..info].iter().any(|k| k == "message"),
        "the run's messages are written before the name: {written:?}"
    );
}

/// Events that are queued but never come out of the waiting read.
struct QueuedOnly(mpsc::UnboundedReceiver<AgentEvent>);

impl EventSource for QueuedOnly {
    fn next_event(&mut self) -> BoxFuture<'_, Option<AgentEvent>> {
        Box::pin(std::future::pending())
    }

    fn queued_event(&mut self) -> Option<AgentEvent> {
        self.0.try_recv().ok()
    }
}

#[tokio::test]
async fn saved_is_answered_once_the_events_queued_before_it_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    // Only the request can write these events: the saver is never handed one by waiting for it.
    let saver = Saver::start(QueuedOnly(rx), Some(Arc::new(Mutex::new(session))));
    tx.send(user("hi")).unwrap();
    tx.send(assistant("hello")).unwrap();
    saver.handle().saved().await.unwrap();

    // The first turn's file holds both messages when the request is answered: a reader that waits for the answer finds
    // them.
    let written = kinds(&files(dir.path()).remove(0));
    assert_eq!(&written[..2], ["message", "message"]);
    saver.finish().await.unwrap();
}

/// A refused new prompt and its response are dropped: the context of the session and of a resumed one leave them out. The
/// file keeps the entries, and the next prompt is written after them as the leaf.
#[tokio::test]
async fn a_dropped_refused_prompt_is_out_of_the_context_and_out_of_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let shared = Arc::new(Mutex::new(session));
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(shared.clone()));
    tx.send(user("earlier")).unwrap();
    tx.send(assistant("earlier answer")).unwrap();
    tx.send(user("refused prompt")).unwrap();
    tx.send(assistant("refused answer")).unwrap();
    tx.send(AgentEvent::SessionDrop { first: 2 }).unwrap();
    tx.send(user("edited prompt")).unwrap();
    saver.finish().await.unwrap();

    let path = files(dir.path()).remove(0);
    let texts = |messages: &[Message]| -> Vec<String> {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::User(u) => Some(u.content.text()),
                _ => None,
            })
            .collect()
    };
    let live = shared.lock().unwrap().build_context().unwrap();
    assert_eq!(texts(&live.messages), ["earlier", "edited prompt"], "the live context");
    let resumed = Session::open(&path).unwrap().build_context().unwrap();
    assert_eq!(
        texts(&resumed.messages),
        ["earlier", "edited prompt"],
        "a resumed context"
    );
    assert_eq!(
        kinds(&path).iter().filter(|k| *k == "message").count(),
        5,
        "the file keeps the refused entries"
    );
}

#[tokio::test]
async fn a_drop_of_entries_that_are_not_whole_is_refused_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
    tx.send(user("only")).unwrap();
    tx.send(AgentEvent::SessionDrop { first: 4 }).unwrap();
    tx.send(assistant("answer")).unwrap();
    // The context now starts with the summary, which is not a whole message entry.
    tx.send(AgentEvent::SessionCompaction {
        first_kept: 0,
        summary: "summary".into(),
    })
    .unwrap();
    tx.send(AgentEvent::SessionDrop { first: 0 }).unwrap();
    saver.finish().await.unwrap();

    assert_eq!(
        kinds(&files(dir.path()).remove(0)),
        ["message", "message", "compaction"],
        "no drop is written past the context, nor from the summary on"
    );
}

#[tokio::test]
async fn a_custom_message_is_written_as_a_custom_message_entry() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
    tx.send(user("hi")).unwrap();
    tx.send(AgentEvent::MessageEnd {
        message: Box::new(Message::Custom(CustomMessage {
            custom_type: "job_result".into(),
            content: UserContent::Text("done".into()),
            display: true,
            details: None,
            timestamp: 1,
            extra: Extra::new(),
        })),
    })
    .unwrap();
    saver.finish().await.unwrap();
    assert_eq!(kinds(&files(dir.path()).remove(0)), ["message", "custom_message"]);
}

#[tokio::test]
async fn a_thinking_level_request_is_written_as_a_thinking_level_change() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
    tx.send(user("hi")).unwrap();
    saver.handle().thinking_level(ThinkingLevel::High).await.unwrap();
    saver.finish().await.unwrap();
    assert_eq!(
        kinds(&files(dir.path()).remove(0)),
        ["message", "thinking_level_change"]
    );
}

#[tokio::test]
async fn requests_after_the_saver_stopped_fail() {
    let (_tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, None);
    let handle = saver.handle();
    saver.finish().await.unwrap();
    let err = handle.session_name("late").await.unwrap_err();
    assert!(err.to_string().contains("stopped"), "{err}");
}

#[test]
fn session_info_is_written_in_pi_order_and_read_back_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
    assert_eq!(session.session_name().unwrap(), None, "no name yet");
    session.append_session_info("  first\r\n\r\nname  ").unwrap();
    assert_eq!(session.session_name().unwrap().as_deref(), Some("first name"));
    session.append_session_info("second").unwrap();
    assert_eq!(
        session.session_name().unwrap().as_deref(),
        Some("second"),
        "the latest one wins"
    );
    session.append_session_info("   ").unwrap();
    assert_eq!(session.session_name().unwrap(), None, "an empty name clears the name");
    session.append_session_info("kept").unwrap();

    let path = files(dir.path()).remove(0);
    let text = std::fs::read_to_string(&path).unwrap();
    let line = text.lines().find(|l| l.contains("\"session_info\"")).unwrap();
    assert!(
        line.starts_with(r#"{"type":"session_info","id":"#),
        "type first, as Pi writes it: {line}"
    );
    let at: Vec<usize> = ["\"type\"", "\"id\"", "\"parentId\"", "\"timestamp\"", "\"name\""]
        .iter()
        .map(|k| line.find(k).unwrap())
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "keys in Pi's order: {line}");

    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.session_name().unwrap().as_deref(), Some("kept"));
}

/// A session with the messages "one", "answer one", "two", "answer two", saved from their events.
fn saved_chat(dir: &Path) -> Session {
    let mut session = Session::create(dir, dir).unwrap();
    for event in [
        user("one"),
        assistant("answer one"),
        user("two"),
        assistant("answer two"),
    ] {
        save_event(&mut session, &event).unwrap();
    }
    session
}

/// The text of each message a resume of `session` gives the agent, a summary's too.
fn resumed_texts(session: &Session) -> Vec<String> {
    let messages = Session::open(session.path()).unwrap().build_context().unwrap().messages;
    messages
        .iter()
        .map(|m| match m {
            Message::User(u) => u.content.text(),
            Message::Assistant(a) => a.text(),
            Message::CompactionSummary(s) => format!("summary: {}", s.summary),
            other => panic!("not a message of these tests: {other:?}"),
        })
        .collect()
}

fn repair_of(index: usize, note: &str) -> RepairSpec {
    RepairSpec {
        index,
        block: Some(0),
        replacement: ContentBlock::text(note),
        reason: "400 refused".into(),
    }
}

/// The API refuses a block of the history for good: a resume that still holds it fails on its first request.
#[test]
fn a_repair_is_in_the_conversation_a_resume_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = saved_chat(dir.path());
    let repairs = vec![repair_of(1, "note one"), repair_of(3, "note two")];
    save_event(&mut session, &AgentEvent::SessionRepairs { repairs }).unwrap();
    assert_eq!(resumed_texts(&session), ["one", "note one", "two", "note two"]);
    let Some(Entry::Repair(last)) = session.path_entries().unwrap().pop() else {
        panic!("the repair is the last entry");
    };
    assert_eq!(last.reason, "400 refused", "the file says why");
}

/// A repair whose message is in no entry of its own must not land on another one; the others are still kept.
#[test]
fn repairs_without_an_entry_are_left_out_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = saved_chat(dir.path());
    let kept = session.path_entries().unwrap()[2].id().to_owned();
    session
        .append_compaction(NewCompaction {
            summary: "earlier".into(),
            first_kept_entry_id: Some(kept),
            ..NewCompaction::default()
        })
        .unwrap();
    // The conversation is now the summary, "two" and "answer two".
    let repairs = vec![
        repair_of(0, "on the summary"),
        repair_of(2, "note"),
        repair_of(9, "past the end"),
    ];
    let error = save_event(&mut session, &AgentEvent::SessionRepairs { repairs }).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("2 repair(s) had no session entry to hold them"),
        "{error}"
    );
    assert_eq!(resumed_texts(&session), ["summary: earlier", "two", "note"]);
}

/// The agent replaced the start of a conversation the API refuses with a summary: a resume goes on from the same place.
#[test]
fn a_local_summary_replaces_what_is_before_its_first_kept_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = saved_chat(dir.path());
    let summary_from = |first_kept| AgentEvent::SessionCompaction {
        first_kept,
        summary: "what came before".into(),
    };
    let before = session.len();
    let error = save_event(&mut session, &summary_from(9)).unwrap_err();
    assert!(error.to_string().contains("message 9"), "{error}");
    assert_eq!(
        session.len(),
        before,
        "nothing is written for a message that is not there"
    );

    save_event(&mut session, &summary_from(2)).unwrap();
    assert_eq!(
        resumed_texts(&session),
        ["summary: what came before", "two", "answer two"]
    );
}

/// A copy has the entry kinds the session would have written itself. Pi knows them by kind, and the `#N` numbers in a summary
/// count message entries only.
#[test]
fn a_copied_history_has_an_entry_of_the_right_kind_for_each_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut copy = Session::create(dir.path(), dir.path()).unwrap();
    let history = [
        Message::CompactionSummary(CompactionSummaryMessage {
            summary: "earlier".into(),
            timestamp: 1_797_760_801_000,
            ..CompactionSummaryMessage::default()
        }),
        Message::User(UserMessage::new("go on")),
        Message::Custom(CustomMessage {
            custom_type: "note".into(),
            content: "a notice".into(),
            display: true,
            details: None,
            timestamp: 1_797_760_802_000,
            extra: Extra::new(),
        }),
        Message::BranchSummary(BranchSummaryMessage {
            summary: "the other branch".into(),
            from_id: Some("a1".into()),
            timestamp: 1_797_760_803_000,
            extra: Extra::new(),
        }),
        Message::User(UserMessage::new("and on")),
    ];
    save_history(&mut copy, &history).unwrap();
    assert_eq!(
        kinds(copy.path()),
        ["compaction", "message", "custom_message", "branch_summary", "message"]
    );
    let reopened = Session::open(copy.path()).unwrap();
    assert_eq!(reopened.path_refs_from(0), [None, Some(0), None, None, Some(1)]);
}

/// A read-only session never takes the message, so nothing is held for later, and the user is told once.
#[test]
fn a_read_only_session_is_said_once_and_holds_no_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = saved_chat(dir.path()).path().to_path_buf();
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("[\"not an entry\"]\n");
    std::fs::write(&path, &text).unwrap();
    let mut session = Session::open(&path).unwrap();
    let mut watch = SaveWatch::default();
    let said = watch.save(&mut session, &user("three"));
    assert!(
        matches!(&said, Some(SaveNotice::ReadOnly(why)) if why.contains("read-only")),
        "{said:?}"
    );
    assert_eq!(session.unsaved(), 0);
    assert_eq!(watch.save(&mut session, &user("four")), None, "said already");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

/// Something of one event could not be saved, on a session that works: said once for the same reason, and again for another.
#[test]
fn a_failure_is_said_again_only_when_its_reason_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = saved_chat(dir.path());
    let mut watch = SaveWatch::default();
    let mut lose = |indices: &[usize]| {
        let repairs = indices.iter().map(|&i| repair_of(i, "note")).collect();
        watch.save(&mut session, &AgentEvent::SessionRepairs { repairs })
    };
    let first = lose(&[7]);
    assert!(
        matches!(&first, Some(SaveNotice::Failed(why)) if why.contains("1 repair(s)")),
        "{first:?}"
    );
    assert_eq!(lose(&[8]), None, "the same reason");
    let other = lose(&[7, 8]);
    assert!(
        matches!(&other, Some(SaveNotice::Failed(why)) if why.contains("2 repair(s)")),
        "{other:?}"
    );
}

/// The totals of a session are counted from every message on its branch, the ones a compaction left behind included.
#[tokio::test]
async fn history_is_every_message_of_the_branch_and_none_without_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let shared = Arc::new(Mutex::new(session));
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::clone(&shared)));
    let handle = saver.handle();
    tx.send(user("one")).unwrap();
    tx.send(assistant("two")).unwrap();
    handle.model_change("anthropic", "plain", None).await.unwrap();
    let history = handle.history().await.unwrap().unwrap();
    assert_eq!(history.len(), 2, "messages only: {history:?}");
    assert!(matches!(&history[0], Message::User(_)) && matches!(&history[1], Message::Assistant(_)));
    saver.finish().await.unwrap();

    let (_tx, rx) = mpsc::unbounded_channel::<AgentEvent>();
    let saver = Saver::start(rx, None);
    assert!(saver.handle().history().await.unwrap().is_none());
    saver.finish().await.unwrap();
}

/// A `!command` of the user is in the session file as it ran, so a resumed session has the conversation the model had: the
/// ones it was told of, and the `!!` ones it was not.
#[test]
fn a_command_of_the_user_is_saved_and_is_back_after_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    let ran = |command: &str, hidden: Option<bool>| {
        Message::BashExecution(BashExecutionMessage {
            command: command.into(),
            output: "out".into(),
            exit_code: Some(1),
            timestamp: 7,
            exclude_from_context: hidden,
            ..BashExecutionMessage::default()
        })
    };
    let messages = [ran("ls", None), ran("env", Some(true))];
    save_event(&mut session, &user("hi")).unwrap();
    save_event(&mut session, &assistant("hello")).unwrap();
    for message in &messages {
        let event = AgentEvent::MessageEnd {
            message: Box::new(message.clone()),
        };
        save_event(&mut session, &event).unwrap();
    }
    let resumed = Session::open(session.path()).unwrap().build_context().unwrap().messages;
    assert_eq!(resumed[resumed.len() - 2..], messages);
}
