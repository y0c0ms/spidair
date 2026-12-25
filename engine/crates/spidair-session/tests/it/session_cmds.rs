//! `/rename`, `/fork`, `/clone` and `/session` effects on the session files, through the public API: the files are
//! read back with `Session::open` and checked as Pi writes them.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use spidair_session::{Entry, Session};
use spidair_types::{Message, UserMessage};

/// Number of user messages in the file.
fn users(session: &Session) -> usize {
    session
        .entries()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Entry::Message(m) if matches!(m.message, Message::User(_))))
        .count()
}

fn chat(session: &mut Session, texts: &[&str]) -> Vec<String> {
    texts
        .iter()
        .map(|t| session.append_message(Message::User(UserMessage::new(*t))).unwrap())
        .collect()
}

#[test]
fn name_survives_a_reopen_and_is_a_pi_session_info_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut session, &["hello"]);
    session.set_session_name("  refactor auth ").unwrap();

    let reopened = Session::open(session.path()).unwrap();
    assert_eq!(reopened.session_name().unwrap().as_deref(), Some("refactor auth"));
    let text = std::fs::read_to_string(session.path()).unwrap();
    let line = text.lines().last().unwrap();
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(value["type"], "session_info");
    assert_eq!(value["name"], "refactor auth");
    assert!(value["id"].is_string() && value["parentId"].is_string() && value["timestamp"].is_string());
}

#[test]
fn fork_writes_a_linked_file_up_to_the_chosen_message() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    let ids = chat(&mut session, &["one", "two", "three"]);
    let before_fork = std::fs::read_to_string(session.path()).unwrap();

    // Fork at "two": the branch holds "one" only, and the source file is untouched.
    let fork = session.branch_to_new_file(dir.path(), Some(&ids[0])).unwrap();
    assert_eq!(users(&fork), 1);
    assert_eq!(std::fs::read_to_string(session.path()).unwrap(), before_fork);
    let header = std::fs::read_to_string(fork.path()).unwrap();
    let first: serde_json::Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    assert_eq!(first["type"], "session");
    assert_eq!(first["parentSession"], session.path().to_str().unwrap());
    // Session files only: each open session also keeps its `.lock` sidecar in the folder.
    let sessions = dir.path().read_dir().unwrap().filter(|e| {
        e.as_ref()
            .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
    });
    assert_eq!(sessions.count(), 2, "one new session file in the same directory");
}

#[test]
fn clone_copies_the_whole_active_path_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut session, &["a", "b"]);
    session.set_session_name("work").unwrap();
    let leaf = session.leaf_id().unwrap().to_owned();

    let clone = session.branch_to_new_file(dir.path(), Some(&leaf)).unwrap();
    let reopened = Session::open(clone.path()).unwrap();
    assert_eq!(users(&reopened), 2);
    assert_eq!(reopened.session_name().unwrap().as_deref(), Some("work"));
    assert_eq!(reopened.leaf_id(), Some(leaf.as_str()));
}

#[test]
fn session_stats_count_messages_tools_and_tokens() {
    use spidair_types::{AssistantMessage, ContentBlock, StopReason, ToolCall, Usage};

    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), dir.path()).unwrap();
    chat(&mut session, &["question"]);
    let usage = Usage {
        input: 10,
        output: 5,
        cache_read: 3,
        cache_write: 2,
        total_tokens: 20,
        ..Usage::default()
    };
    let call = ToolCall {
        id: "t1".into(),
        name: "read".into(),
        arguments: serde_json::json!({}),
        thought_signature: None,
        namespace: None,
        arguments_error: None,
    };
    let answer = AssistantMessage {
        content: vec![ContentBlock::ToolCall(call)],
        provider: "anthropic".into(),
        model: "m".into(),
        usage,
        stop_reason: StopReason::ToolUse,
        ..AssistantMessage::default()
    };
    session.append_message(Message::Assistant(answer)).unwrap();
    let stats = session.stats().unwrap();
    assert_eq!(
        (stats.messages, stats.user, stats.assistant, stats.tool_calls),
        (2, 1, 1, 1)
    );
    assert_eq!(
        (stats.input, stats.output, stats.cache_read, stats.cache_write),
        (10, 5, 3, 2)
    );
    assert_eq!(stats.total_tokens, 20);
}
