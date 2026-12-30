//! Opening a big session: what the first frame needs, and what it may cost.
//!
//! Resuming the operator's main session (64 MB, months of history, 6,854 bash calls) took 53 s to a usable screen and
//! 1.2 GB of memory: every entry was parsed into one `Vec`, every message was replayed as thousands of streamed
//! deltas, and every replayed `bash` call re-read the working directory and ran `git status` as if it had just ended.
//! This test builds a session of that shape and holds the path to budgets, so a way back to any of that fails here.
//!
//! The budget is generous on purpose (the load is a second here in debug, and CI machines are slower): it catches a
//! change of order, not a few percent.
#![expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_todo::{TOOL_NAME, TodoState};
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::source::history_events;
use spidair_types::{
    AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, TextContent, ToolCall, ToolResultMessage,
    UserMessage,
};

/// Messages in the fixture: about a quarter of the operator's session, and enough for its shape.
const MESSAGES: usize = 3_000;
/// How long reading the session, restoring its state and drawing the first frame may take.
const TIME_BUDGET: Duration = Duration::from_secs(15);
/// How much memory the same work may add to this process.
const MEMORY_BUDGET_MB: u64 = 150;
/// The text the abandoned branch carries; it must not reach the screen.
const ABANDONED: &str = "abandoned branch text nobody reads";
/// The last user prompt of the fixture: the first frame shows the newest messages, so it is the one on screen.
const NEWEST: &str = "newest prompt of the resumed session";

/// A session of [`MESSAGES`] messages: a compaction, a tool call and its result, an assistant answer with usage, and
/// one abandoned branch child of its first message that no reader of the active path may touch.
fn synthetic_session(dir: &std::path::Path) -> Session {
    let mut session = Session::create(dir, dir).expect("a session");
    session
        .append_model_change("anthropic", "claude-haiku-5-5")
        .expect("model");
    let first = session
        .append_message(Message::User(UserMessage::new("the first prompt")))
        .expect("first");
    let mut parent = first.clone();
    for i in 0..MESSAGES {
        let answer = AssistantMessage {
            content: vec![
                ContentBlock::Text(TextContent {
                    text: format!(
                        "## answer {i}\n\n{}",
                        "Body text of the answer, long enough to be a real message. ".repeat(6)
                    ),
                    ..TextContent::default()
                }),
                ContentBlock::ToolCall(ToolCall::new(
                    format!("call-{i}"),
                    "bash",
                    serde_json::json!({"command": format!("sed -n {i},{}p src/main.rs", i + 40)}),
                )),
            ],
            provider: "anthropic".into(),
            model: "claude-haiku-5-5".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        session.append_message(Message::Assistant(answer)).expect("an answer");
        // A tool result the size of a bash listing.
        let output = (0..40).fold(String::new(), |mut out, line| {
            let _ = writeln!(
                out,
                "src/file_{line}.rs:{}: some line of the working directory",
                line * 7
            );
            out
        });
        parent = session
            .append_message(Message::ToolResult(ToolResultMessage {
                tool_call_id: format!("call-{i}"),
                tool_name: "bash".into(),
                content: vec![ContentBlock::Text(TextContent {
                    text: output,
                    ..TextContent::default()
                })],
                timestamp: 1_700_000_000_000 + i as u64,
                ..ToolResultMessage::default()
            }))
            .expect("a result");
        // Every twentieth call is the todo tool: its last result is the list a resume restores.
        if i % 20 == 0 {
            session
                .append_message(Message::ToolResult(ToolResultMessage {
                    tool_call_id: format!("call-{i}-todo"),
                    tool_name: TOOL_NAME.into(),
                    content: Vec::new(),
                    details: Some(serde_json::json!({
                        "action": "set",
                        "state": {"items": [{"id": i + 1, "text": format!("item {i}"), "status": "pending"}],
                                  "nextId": i + 2}
                    })),
                    timestamp: 1_700_000_000_000 + i as u64,
                    ..ToolResultMessage::default()
                }))
                .expect("a todo result");
        }
    }
    // An abandoned branch from the first message: in the file, never on the active path.
    session.branch(&first).expect("branch");
    session
        .append_message(Message::User(UserMessage::new(ABANDONED)))
        .expect("abandoned");
    // ... and the conversation goes on from where it was, so the file's last line (the leaf, as Pi reads it) is the
    // newest prompt of the branch a resume shows.
    session.branch(&parent).expect("back to the leaf");
    session
        .append_message(Message::User(UserMessage::new(NEWEST)))
        .expect("the newest prompt");
    session
}

/// The memory this process has reached, in MB (`None` where the platform does not say).
fn peak_mb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse::<u64>().ok().map(|kb| kb / 1024)
}

/// The first screen of an app given a session's history, as a resumed run draws it.
fn first_frame(session: &Session) -> String {
    let state = spidair::todo::branch_state(session.path_reader());
    let context = session.build_context().expect("the model context");
    let mut events = Vec::new();
    for message in context.messages {
        history_events(message, &mut events);
    }
    let mut app = App::new(Theme::default());
    app.load_history(events, Instant::now());
    let _ = state;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36)).expect("a terminal");
    term.draw(|frame| app.draw(frame)).expect("a frame");
    let buffer = term.backend().buffer();
    (0..36)
        .map(|y| (0..120).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_big_session_reaches_its_first_frame_within_the_budgets() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let session = synthetic_session(dir.path());
    let path = session.path().to_path_buf();
    drop(session);
    let bytes = std::fs::metadata(&path).expect("the file").len();
    assert!(bytes > 1_000_000, "a session worth measuring: {bytes} bytes");

    // The mark of the most memory held starts from what is held now, not from what building the fixture took.
    std::fs::write("/proc/self/clear_refs", "5").ok();
    let before = peak_mb();
    // Opening the file is part of the start: it reads the index and catches up with the tail.
    let start = Instant::now();
    let reopened = Session::open(&path).expect("the session opens");
    let screen = first_frame(&reopened);
    let elapsed = start.elapsed();
    let after = peak_mb();

    println!(
        "resume of {bytes} bytes of session: first frame in {elapsed:?}, {:?} MB more resident",
        after.zip(before).map(|(a, b)| a.saturating_sub(b))
    );
    assert!(
        screen.contains(NEWEST),
        "the newest prompt is on the first frame:\n{screen}"
    );
    assert!(
        !screen.contains(ABANDONED),
        "an abandoned branch is not on it:\n{screen}"
    );
    assert!(
        elapsed < TIME_BUDGET,
        "the first frame took {elapsed:?} (budget {TIME_BUDGET:?})"
    );
    if let (Some(before), Some(after)) = (before, after) {
        let added = after.saturating_sub(before);
        assert!(
            added < MEMORY_BUDGET_MB,
            "the first frame added {added} MB of resident memory (budget {MEMORY_BUDGET_MB} MB)"
        );
    }

    // The app itself, on the host's own replay path, in a terminal (unix only: a pty).
    #[cfg(unix)]
    {
        let harness = crate::interactive_pty::Harness::new(Vec::new());
        let file = synthetic_session(&harness.cwd).path().display().to_string();
        let term = harness.spawn(&["--session", &file]);
        term.wait_within(NEWEST, TIME_BUDGET);
    }
}

/// The history a resume draws is the branch's own messages, once each, in order: no streamed delta, and nothing of
/// an abandoned branch (a 64 MB session used to replay as 975,910 events, most of them one text chunk each).
#[test]
fn the_history_of_a_session_is_one_event_per_message_of_its_branch() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let session = synthetic_session(dir.path());
    let path = session.path().to_path_buf();
    drop(session);
    let reopened = Session::open(&path).expect("the session opens");
    let mut events: Vec<AgentEvent> = Vec::new();
    let mut messages = 0;
    for entry in reopened.path_reader() {
        if let spidair_session::Entry::Message(entry) = entry {
            history_events(entry.message, &mut events);
            messages += 1;
        }
    }
    let ends = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::MessageEnd { .. }))
        .count();
    let deltas = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::MessageUpdate { .. }))
        .count();
    assert_eq!(ends, messages, "one message_end per message of the branch");
    assert_eq!(deltas, 0, "history is drawn settled: no streamed delta");
    // The fixture's branch has the first prompt, per round an answer, a result (and every twentieth a todo result),
    // then the newest prompt: the abandoned message is not read.
    assert_eq!(
        messages,
        1 + MESSAGES * 2 + MESSAGES.div_ceil(20) + 1,
        "the branch's own entries"
    );
    let abandoned = events.iter().any(|e| match e {
        AgentEvent::MessageEnd { message } => match message.as_ref() {
            Message::User(user) => user.content.text().contains(ABANDONED),
            _ => false,
        },
        _ => false,
    });
    assert!(!abandoned, "the abandoned branch is not among them");
}

/// A resume restores the todo list from the branch's last `todo` result, as it always did.
#[test]
fn the_todo_list_of_a_big_session_is_restored_from_its_last_result() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let session = synthetic_session(dir.path());
    let path = session.path().to_path_buf();
    drop(session);
    let reopened = Session::open(&path).expect("the session opens");
    let state = spidair::todo::branch_state(reopened.path_reader());
    assert_eq!(state.items.len(), 1, "{state:?}");
    let last = (MESSAGES - 1) / 20 * 20;
    assert_eq!(
        state.items[0].text,
        format!("item {last}"),
        "the last todo result decides"
    );
    assert_eq!(
        spidair::todo::branch_state(Vec::<spidair_session::Entry>::new()),
        TodoState::default()
    );
}
