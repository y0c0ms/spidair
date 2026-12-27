//! The chat's scroll, as the operator approved it on 25 December 2026: a view that is scrolled up stays where it is
//! whatever arrives; a button at its foot says that something new is below, and a click on it or End goes there and follows
//! again; only a message the operator types jumps to the end. Each rule holds on a wide screen and on a phone's, by every
//! way to scroll.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, CompactionSummaryMessage, ContentBlock, CustomMessage, Message,
    StopReason, ToolOutput, UserMessage,
};

const NONE: KeyModifiers = KeyModifiers::NONE;
/// A desktop's window and a phone's.
const SIZES: [(u16, u16); 2] = [(120, 40), (44, 24)];
const BUTTON: &str = "new messages ↓";

/// An app over a long conversation, drawn once at its end.
struct Chat {
    app: App,
    now: Instant,
    size: (u16, u16),
}

impl Chat {
    fn new(size: (u16, u16)) -> Self {
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        for i in 0..30 {
            app.handle_agent(&user(&format!("question {i}")), now);
            app.handle_agent(&answer(&format!("answer {i} {}", "and more words ".repeat(12))), now);
        }
        let mut chat = Self { app, now, size };
        chat.rows();
        chat
    }

    /// A chat scrolled up with the wheel, over text the operator reads.
    fn reading(size: (u16, u16)) -> Self {
        let mut chat = Self::new(size);
        for _ in 0..12 {
            chat.wheel(MouseEventKind::ScrollUp);
        }
        assert!(!chat.rows().iter().any(|r| r.contains("answer 29")), "scrolled up");
        chat
    }

    fn draw_at(&mut self, (width, height): (u16, u16)) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| self.app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn rows(&mut self) -> Vec<String> {
        self.draw_at(self.size)
    }

    /// The conversation's lines on screen: the rows with a question or an answer, without the scrollbar.
    fn text(&mut self) -> Vec<String> {
        self.rows()
            .iter()
            .map(|r| r.replace(['░', '█'], " ").trim_end().to_owned())
            .filter(|r| r.contains("question ") || r.contains("answer ") || r.contains("words"))
            .collect()
    }

    /// Where the button is drawn, if it is.
    fn button(&mut self) -> Option<(u16, u16)> {
        self.rows().iter().enumerate().find_map(|(y, row)| {
            let at = row.find(BUTTON)?;
            let x = row.get(..at)?.chars().count();
            Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
        })
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: NONE,
        };
        self.app.handle_terminal(Event::Mouse(event), self.now);
    }

    fn wheel(&mut self, kind: MouseEventKind) {
        self.mouse(kind, (5, 5));
    }

    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
        self.app
            .handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), self.now)
    }

    /// Types `line` and presses Enter.
    fn enter(&mut self, line: &str) -> Option<AppCommand> {
        for c in line.chars() {
            self.key(KeyCode::Char(c), NONE);
        }
        self.key(KeyCode::Enter, NONE)
    }

    fn agent(&mut self, event: &AgentEvent) {
        self.app.handle_agent(event, self.now);
        self.now += Duration::from_secs(2);
        self.app.tick(self.now);
    }

    /// The end of the conversation is on the screen, and what comes next shows by itself.
    fn follows(&mut self) -> bool {
        self.agent(&answer("the very latest"));
        self.rows().iter().any(|r| r.contains("the very latest"))
    }
}

fn message(message: Message) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(message),
    }
}

fn user(text: &str) -> AgentEvent {
    message(Message::User(UserMessage::new(text)))
}

fn answer(text: &str) -> AgentEvent {
    message(Message::Assistant(AssistantMessage {
        content: vec![ContentBlock::text(text)],
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    }))
}

/// What can arrive while the operator reads further up: a streamed reply, a call and its output, the messages nobody
/// typed, and a compaction.
fn arrivals() -> Vec<(&'static str, Vec<AgentEvent>)> {
    let update = |e| AgentEvent::MessageUpdate {
        assistant_message_event: e,
    };
    vec![
        (
            "a streamed reply",
            vec![
                AgentEvent::AgentStart,
                update(AssistantEvent::TextStart { content_index: 0 }),
                update(AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: "a reply\n\n".repeat(20),
                }),
            ],
        ),
        (
            "a tool's output",
            vec![
                AgentEvent::ToolExecutionStart {
                    tool_call_id: "t".into(),
                    tool_name: "bash".into(),
                    args: json!({"command": "ls"}),
                },
                AgentEvent::ToolExecutionUpdate {
                    tool_call_id: "t".into(),
                    tool_name: "bash".into(),
                    partial_result: ToolOutput::text("one\ntwo"),
                },
                AgentEvent::ToolExecutionEnd {
                    tool_call_id: "t".into(),
                    tool_name: "bash".into(),
                    result: ToolOutput::text("one\ntwo\nthree"),
                    duration_ms: None,
                },
            ],
        ),
        ("a message nobody typed here", vec![user("[wake] the build is done")]),
        (
            "a job's report",
            vec![AgentEvent::JobFinished {
                job_id: "job-1".into(),
                result: ToolOutput::text("exit 0"),
                exit_code: Some(0),
                cancelled: false,
            }],
        ),
        (
            "a subagent's report",
            vec![message(Message::Custom(CustomMessage {
                custom_type: "subagent".into(),
                content: "worker done: all green".into(),
                display: true,
                ..CustomMessage::default()
            }))],
        ),
        (
            "a compaction",
            vec![
                AgentEvent::Compacted,
                message(Message::CompactionSummary(CompactionSummaryMessage {
                    summary: "what happened".into(),
                    tokens_before: 90_000,
                    ..CompactionSummaryMessage::default()
                })),
            ],
        ),
    ]
}

/// Rule 1: whatever arrives, the lines the operator reads stay on their rows.
#[test]
fn a_scrolled_up_chat_stays_where_it_is_whatever_arrives() {
    for size in SIZES {
        for (what, events) in arrivals() {
            let mut chat = Chat::reading(size);
            let before = chat.rows();
            for event in &events {
                chat.agent(event);
            }
            let after = chat.rows();
            let foot = chat
                .button()
                .unwrap_or_else(|| panic!("{what} at {size:?} shows the button"))
                .1;
            let rows = |screen: &[String]| -> Vec<String> {
                screen[..usize::from(foot)]
                    .iter()
                    .map(|r| r.replace(['░', '█'], " "))
                    .collect()
            };
            assert_eq!(rows(&after), rows(&before), "{what} at {size:?}");
        }
    }
}

/// Rule 1: the host's notices, one of which also writes a line into the chat.
#[test]
fn a_notice_does_not_move_the_chat() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        let top = chat.text()[0].clone();
        let text = "the prompt cache was rebuilt".to_owned();
        chat.app.handle_ui(UiRequest::Notice { text }, chat.now);
        assert_eq!(chat.text()[0], top);
        assert!(chat.button().is_some());
    }
}

/// Rule 1: a program that types its line into the pane (a wake, a bridge) is not the operator.
#[test]
fn a_line_a_program_types_does_not_move_the_chat() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        let before = chat.text();
        let line = "[wake] 07:30 look at the queue";
        assert_eq!(chat.enter(line), Some(AppCommand::FromProgram(line.into())));
        assert_eq!(chat.text(), before);
        chat.agent(&user(line));
        assert_eq!(chat.text()[0], before[0]);
    }
}

/// Rule 1: a resize. The top line keeps its text at another width, and the same screen comes back with the size.
#[test]
fn a_resize_keeps_the_chat_at_the_same_text() {
    let mut chat = Chat::reading((120, 40));
    let before = chat.rows();
    let first = |rows: &[String]| {
        rows.iter()
            .find_map(|r| {
                r.split_whitespace()
                    .skip_while(|w| *w != "question")
                    .nth(1)
                    .map(str::to_owned)
            })
            .expect("a question on screen")
    };
    for size in [(44, 24), (120, 20), (80, 60), (60, 12)] {
        chat.app.handle_terminal(Event::Resize(size.0, size.1), chat.now);
        let rows = chat.draw_at(size);
        let number: usize = first(&before).parse().unwrap();
        assert!(
            rows.iter()
                .any(|r| r.contains(&format!("question {number}")) || r.contains(&format!("answer {}", number - 1))),
            "question {number} or the answer above it at {size:?}: {rows:#?}"
        );
    }
    assert_eq!(chat.rows(), before);
}

/// Rule 2: the button shows only while something new is below, says so in place of the frame's hint, and a click on it goes
/// to the end and follows again.
#[test]
fn a_click_on_the_button_goes_to_the_end_and_follows_again() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        assert_eq!(chat.button(), None, "nothing new yet at {size:?}");
        chat.agent(&answer("something new"));
        let at = chat.button().expect("the button");
        assert!(
            !chat.rows().iter().any(|r| r.contains("scrolled up")),
            "one way back is named"
        );
        // In the middle of the chat, on its last row.
        let last = chat.rows().iter().position(|r| r.contains('╭')).expect("the prompt");
        assert_eq!(usize::from(at.1) + 1, last);
        chat.mouse(MouseEventKind::Down(MouseButton::Left), at);
        chat.mouse(MouseEventKind::Up(MouseButton::Left), at);
        assert!(chat.rows().iter().any(|r| r.contains("something new")), "at {size:?}");
        assert_eq!(chat.button(), None);
        assert!(chat.follows());
    }
}

/// Only a press on the button's row is the button's: one on the text, or the wheel over the button, is not.
#[test]
fn a_press_elsewhere_and_the_wheel_over_the_button_do_not_go_to_the_end() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        chat.agent(&answer("something new"));
        let at = chat.button().expect("the button");
        let before = chat.text();
        chat.mouse(MouseEventKind::Down(MouseButton::Left), (at.0, at.1 - 3));
        chat.mouse(MouseEventKind::Up(MouseButton::Left), (at.0, at.1 - 3));
        assert_eq!(chat.text(), before);
        chat.mouse(MouseEventKind::ScrollUp, at);
        assert!(chat.button().is_some(), "one line further up");
        assert_ne!(chat.text(), before);
    }
}

/// A file in front of the chat has no button, also where the chat drew it, and its presses leave the chat alone.
#[test]
fn a_file_in_front_of_the_chat_leaves_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "a line\n".repeat(80)).unwrap();
    let mut chat = Chat::reading(SIZES[0]);
    chat.agent(&answer("something new"));
    let at = chat.button().expect("the button");
    let before = chat.text();
    chat.enter(&format!("/edit {}", file.display()));
    assert_eq!(chat.button(), None);
    chat.mouse(MouseEventKind::Down(MouseButton::Left), at);
    chat.mouse(MouseEventKind::Up(MouseButton::Left), at);
    chat.key(KeyCode::Esc, NONE);
    chat.key(KeyCode::End, NONE);
    chat.key(KeyCode::Char('m'), KeyModifiers::ALT);
    assert!(chat.button().is_some());
    // The side panel may have opened beside it.
    assert!(chat.text()[0].starts_with(&before[0]));
}

/// Rule 2: End does the same, with a draft in the prompt too: it first goes to the end of the draft's line.
#[test]
fn end_goes_to_the_end_and_follows_again() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        chat.agent(&answer("something new"));
        assert_eq!(chat.key(KeyCode::End, NONE), None);
        assert_eq!(chat.button(), None);
        assert!(chat.follows());

        let mut chat = Chat::reading(size);
        chat.agent(&answer("something new"));
        for c in "draft".chars() {
            chat.key(KeyCode::Char(c), NONE);
        }
        chat.key(KeyCode::Home, NONE);
        chat.key(KeyCode::End, NONE);
        assert!(chat.button().is_some(), "the first End moved the cursor");
        chat.key(KeyCode::End, NONE);
        assert_eq!(chat.button(), None);
        assert_eq!(chat.app.editor_mut().text(), "draft");
        assert!(chat.follows());
    }
}

/// End with a modifier is not this key: Shift+End is left to the prompt.
#[test]
fn only_a_plain_end_leaves_the_place() {
    let mut chat = Chat::reading(SIZES[0]);
    chat.agent(&answer("something new"));
    chat.key(KeyCode::End, KeyModifiers::SHIFT);
    assert!(chat.button().is_some());
    chat.key(KeyCode::End, KeyModifiers::CONTROL);
    assert_eq!(chat.button(), None);
}

/// Rule 3: a message the operator types jumps to the end, also as a steer and as a follow-up.
#[test]
fn a_message_the_operator_types_goes_to_the_end() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        assert_eq!(chat.enter("go on"), Some(AppCommand::Prompt("go on".into())));
        assert!(chat.rows().iter().any(|r| r.contains("answer 29")), "at {size:?}");
        assert!(chat.follows());

        let mut chat = Chat::reading(size);
        chat.agent(&AgentEvent::AgentStart);
        for c in "later".chars() {
            chat.key(KeyCode::Char(c), NONE);
        }
        let sent = chat.key(KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(sent, Some(AppCommand::FollowUp("later".into())));
        assert!(chat.follows());
    }
}

/// Rule 3: a slash command is no message: the chat stays.
#[test]
fn a_command_leaves_the_chat_where_it_is() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        let before = chat.text();
        assert_eq!(chat.enter("/session"), Some(AppCommand::SessionInfo));
        assert_eq!(chat.text(), before);
    }
}

/// Rule 3: a sentence with a command inside it is a message he typed, not a command.
#[test]
fn a_sentence_with_a_command_in_it_goes_to_the_end() {
    for size in SIZES {
        let mut chat = Chat::reading(size);
        let sent = chat.enter("fix the tests /afk now");
        assert_eq!(sent, Some(AppCommand::AfkInline("fix the tests now".into())));
        assert!(chat.follows(), "at {size:?}");
    }
}

/// Every way to scroll up holds the place, and every way back to the end follows again.
#[test]
fn wheel_keys_and_scrollbar_behave_the_same() {
    type Step = fn(&mut Chat);
    fn bar(chat: &mut Chat, from: char, to: u16) {
        let rows = chat.rows();
        let x = u16::try_from(rows[1].chars().position(|c| c == '░' || c == '█').expect("the bar")).unwrap();
        let y = rows
            .iter()
            .rposition(|r| r.chars().nth(usize::from(x)) == Some(from))
            .expect("the thumb");
        chat.mouse(MouseEventKind::Down(MouseButton::Left), (x, u16::try_from(y).unwrap()));
        chat.mouse(MouseEventKind::Drag(MouseButton::Left), (x, to));
        chat.mouse(MouseEventKind::Up(MouseButton::Left), (x, to));
    }
    let ways: [(&str, Step, Step); 4] = [
        (
            "wheel",
            |c| (0..9).for_each(|_| c.wheel(MouseEventKind::ScrollUp)),
            |c| (0..60).for_each(|_| c.wheel(MouseEventKind::ScrollDown)),
        ),
        (
            "pages",
            |c| {
                c.key(KeyCode::PageUp, NONE);
            },
            |c| {
                for _ in 0..4 {
                    c.key(KeyCode::PageDown, NONE);
                    c.rows();
                }
            },
        ),
        (
            "lines",
            |c| {
                for _ in 0..15 {
                    c.key(KeyCode::Up, KeyModifiers::SHIFT);
                }
            },
            |c| {
                for _ in 0..60 {
                    c.key(KeyCode::Down, KeyModifiers::SHIFT);
                }
            },
        ),
        ("scrollbar", |c| bar(c, '█', 4), |c| bar(c, '█', 100)),
    ];
    for size in SIZES {
        for (way, up, down) in ways {
            let mut chat = Chat::new(size);
            up(&mut chat);
            let before = chat.text();
            chat.agent(&answer("something new"));
            assert_eq!(chat.text()[0], before[0], "{way} at {size:?}");
            assert!(chat.button().is_some(), "{way} at {size:?}");
            down(&mut chat);
            assert_eq!(chat.button(), None, "{way} at {size:?}");
            assert!(chat.follows(), "{way} at {size:?}");
        }
    }
}
