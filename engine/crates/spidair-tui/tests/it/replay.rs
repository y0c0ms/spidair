//! Replaying a recorded Pi session yields the events of a live run.

use spidair_tui::source::replay_session;
use spidair_types::{AgentEvent, AssistantEvent, Message};

const SESSION: &str = include_str!("../fixtures/pi-session.jsonl");

#[expect(clippy::unwrap_used, reason = "test helper: every event serialises with a type")]
fn kind(e: &AgentEvent) -> String {
    let v = match e {
        AgentEvent::MessageUpdate {
            assistant_message_event: a,
        } => serde_json::to_value(a),
        e => serde_json::to_value(e),
    };
    v.unwrap()["type"].as_str().unwrap().to_owned()
}

#[test]
fn recorded_session_replays_as_a_live_run() {
    let events = replay_session(SESSION).unwrap();
    let kinds: Vec<String> = events.iter().map(kind).collect();
    let outline: Vec<&str> = kinds
        .iter()
        .map(String::as_str)
        .filter(|k| !k.ends_with("_delta"))
        .collect();
    assert_eq!(
        outline,
        [
            "agent_start",
            "message_start", // user
            "message_end",
            "turn_start",
            "message_start", // assistant, empty
            "start",
            "thinking_start",
            "thinking_end",
            "toolcall_start",
            "toolcall_end",
            "done",
            "message_end",
            "tool_execution_start",
            "tool_execution_end",
            "message_start", // tool result
            "message_end",
            "turn_end",
            "turn_start",
            "message_start",
            "start",
            "thinking_start",
            "thinking_end",
            "text_start",
            "text_end",
            "done",
            "message_end",
            "turn_end",
            "agent_end",
        ]
    );

    // The streamed text equals the final text, in several deltas.
    let deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta { delta, .. },
            } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert!(deltas.len() > 5);
    let Some(AgentEvent::AgentEnd { messages }) = events.last() else {
        panic!("last event is agent_end")
    };
    let roles: Vec<&str> = messages.iter().map(Message::role).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    let Message::Assistant(last) = &messages[3] else {
        panic!()
    };
    assert_eq!(deltas.concat(), last.text());

    // The tool execution carries the call's arguments and the result.
    let start = events.iter().find_map(|e| match e {
        AgentEvent::ToolExecutionStart { tool_name, args, .. } => Some((tool_name.as_str(), args)),
        _ => None,
    });
    let (name, args) = start.unwrap();
    assert_eq!(name, "bash");
    assert_eq!(args["command"], "printf 'hi' > hello.txt && cat hello.txt");
}

#[test]
fn empty_session_has_no_events() {
    assert_eq!(replay_session("").unwrap(), []);
}

/// The same screen from the history events and from the live-run ones: the deltas a recording replays cost thousands
/// of events per message and change nothing that is drawn (a resumed session shows the same conversation).
#[test]
fn history_events_draw_the_same_transcript_as_a_replayed_run() {
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_tui::Theme;
    use spidair_tui::app::App;
    use spidair_tui::source::history_events;

    /// The first screen of an app that was given `events`, one way or the other, once its animations have run out
    /// (a live recording reveals its text over a few frames; history is drawn settled at once).
    fn screen(apply: impl FnOnce(&mut App)) -> String {
        let mut app = App::new(Theme::default());
        apply(&mut app);
        let start = Instant::now();
        for step in 1..=50 {
            app.tick(start + std::time::Duration::from_millis(100 * step));
        }
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap_or_else(|e| panic!("{e}"));
        term.draw(|f| app.draw(f)).unwrap_or_else(|e| panic!("{e}"));
        let buf = term.backend().buffer();
        (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    let live = screen(|app| {
        for ev in replay_session(SESSION).unwrap_or_else(|e| panic!("{e}")) {
            app.handle_agent(&ev, Instant::now());
        }
    });
    let history = screen(|app| {
        let mut events = Vec::new();
        for line in SESSION.lines().filter(|l| l.contains("\"type\":\"message\"")) {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}"));
            let message: Message = serde_json::from_value(entry["message"].clone()).unwrap_or_else(|e| panic!("{e}"));
            history_events(message, &mut events);
        }
        app.load_history(events, Instant::now());
    });
    assert_eq!(history, live, "the same conversation either way");
    assert!(live.contains("hello.txt"), "the tool card is drawn: {live}");
}
