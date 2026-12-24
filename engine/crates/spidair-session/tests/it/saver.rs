//! The session saver and the session's name: events and requests are written in order, a new session gets a fresh
//! UUID v7 and its own file, and `session_info` entries are Pi's (`appendSessionInfo`, `getSessionName`).
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use spidair_agent::{Agent, AgentConfig};
use spidair_session::{Entry, Saver, Session};
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, CancelToken, CustomMessage, Extra, Message, Model, Provider,
    StreamRequest, ThinkingLevel, UserContent, UserMessage,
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
            content: vec![spidair_types::ContentBlock::text(text)],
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

#[tokio::test]
async fn saved_is_answered_once_the_events_queued_before_it_are_written() {
    let dir = tempfile::tempdir().unwrap();
    let session = Session::create(dir.path(), dir.path()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let saver = Saver::start(rx, Some(Arc::new(Mutex::new(session))));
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
    saver.finish().await.unwrap();

    assert_eq!(
        kinds(&files(dir.path()).remove(0)),
        ["message"],
        "no drop is written past the context"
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
