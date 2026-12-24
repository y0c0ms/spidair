//! A mermaid fence while its answer streams: the transcript shows the drawing placeholder from the fence's first line and
//! never its source; the side panel shows how many lines of the fence arrived. A fence that never closes (the stream
//! was cut) shows its source once the message has ended.

use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::app::App;
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme};
use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message, StopReason};

const WIDTH: u16 = 60;
const HEIGHT: u16 = 14;
/// Bytes per streamed delta: small, so every fence line arrives in several pieces.
const CHUNK: usize = 8;
/// The transcript line of a mermaid fence that is still streamed.
const DRAWING: &str = "◆ diagram: drawing…";
const FENCE_OPEN: &str = "```mermaid";
const FENCE_CLOSE: &str = "\n```\n";
/// An answer whose mermaid fence closes.
const ANSWER: &str = "The flow:\n\n```mermaid\nflowchart TD\n  A[Start] --> B[Done]\n```\n\nAfter the diagram.";
/// The same answer when the stream is cut before the fence closes.
const CUT: &str = "The flow:\n\n```mermaid\nflowchart TD\n  A[Start] --> B[Done]\n";

/// One frame of a stream: the bytes of the text received so far, and the transcript drawn for them.
struct Frame {
    received: usize,
    screen: String,
}

/// The transcript as text: every row, trailing blanks trimmed.
fn screen(t: &mut Transcript) -> String {
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    let rows: Vec<String> = (0..HEIGHT)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    rows.join("\n").trim_end().to_owned()
}

fn text_delta(delta: &str) -> AgentEvent {
    AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::TextDelta {
            content_index: 0,
            delta: delta.into(),
        },
    }
}

/// Streams `answer` in `CHUNK`-byte deltas, one frame per delta, each drawn once the reveal has caught up (so a frame
/// shows the text received so far). Returns the frames and the time after the last one.
fn stream(t: &mut Transcript, t0: Instant, answer: &str) -> (Vec<Frame>, Instant) {
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
        },
        t0,
    );
    let mut frames = Vec::new();
    let mut now = t0;
    let mut received = 0;
    for (i, piece) in answer.as_bytes().chunks(CHUNK).enumerate() {
        now = t0 + Duration::from_secs(2 * u64::try_from(i).unwrap_or(u64::MAX));
        let piece = std::str::from_utf8(piece).unwrap_or_default();
        received += piece.len();
        t.push(&text_delta(piece), now);
        t.tick(now + Duration::from_secs(1));
        frames.push(Frame {
            received,
            screen: screen(t),
        });
    }
    (frames, now)
}

/// Ends the assistant message `answer` at `now`, with `stop` and `error` as its stop reason.
fn end_message(t: &mut Transcript, answer: &str, stop: StopReason, error: Option<&str>, now: Instant) {
    let message = AssistantMessage {
        content: vec![ContentBlock::text(answer)],
        stop_reason: stop,
        error_message: error.map(str::to_owned),
        ..AssistantMessage::default()
    };
    t.push(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message)),
        },
        now,
    );
    t.tick(now + Duration::from_secs(1));
}

#[test]
fn open_mermaid_fence_shows_the_drawing_placeholder_and_never_its_source() {
    let mut t = Transcript::new();
    let fence_open = ANSWER.find(FENCE_OPEN).unwrap_or_default() + FENCE_OPEN.len();
    let fence_closed = ANSWER.find(FENCE_CLOSE).unwrap_or_default() + FENCE_CLOSE.len();
    let (frames, end) = stream(&mut t, Instant::now(), ANSWER);
    for (i, f) in frames.iter().enumerate() {
        assert!(
            !f.screen.contains("flowchart") && !f.screen.contains("-->"),
            "frame {i} shows the fence's source:\n{}",
            f.screen
        );
        if f.received < fence_open {
            assert!(
                !f.screen.contains(DRAWING),
                "frame {i} draws before the fence opens:\n{}",
                f.screen
            );
        } else if f.received < fence_closed {
            assert!(
                f.screen.contains(DRAWING),
                "frame {i} does not show the placeholder:\n{}",
                f.screen
            );
        }
    }
    for (i, f) in frames.iter().enumerate() {
        insta::assert_snapshot!(format!("open_{i:02}"), f.screen);
    }
    end_message(&mut t, ANSWER, StopReason::Stop, None, end);
    let done = screen(&mut t);
    assert!(done.contains("◆ diagram: Start"), "{done}");
    assert!(!done.contains(DRAWING) && !done.contains("flowchart"), "{done}");
}

#[test]
fn unclosed_mermaid_fence_shows_its_source_once_the_message_has_ended() {
    let mut t = Transcript::new();
    let fence_open = CUT.find(FENCE_OPEN).unwrap_or_default() + FENCE_OPEN.len();
    let (frames, end) = stream(&mut t, Instant::now(), CUT);
    for (i, f) in frames.iter().enumerate() {
        assert!(
            !f.screen.contains("flowchart") && !f.screen.contains("-->"),
            "frame {i} shows the fence's source while it streams:\n{}",
            f.screen
        );
        if f.received >= fence_open {
            assert!(
                f.screen.contains(DRAWING),
                "frame {i} does not show the placeholder:\n{}",
                f.screen
            );
        }
    }
    for (i, f) in frames.iter().enumerate() {
        insta::assert_snapshot!(format!("cut_{i:02}"), f.screen);
    }
    end_message(&mut t, CUT, StopReason::Error, Some("stream cut"), end);
    let ended = screen(&mut t);
    assert!(
        !ended.contains(DRAWING),
        "the placeholder stays after the message ended:\n{ended}"
    );
    assert!(
        ended.contains("flowchart TD") && ended.contains("A[Start] --> B[Done]"),
        "the cut fence does not fall back to its source:\n{ended}"
    );
    insta::assert_snapshot!("cut_ended", ended);
}

/// An app with low motion, so a frame shows the streamed text without waiting for the reveal.
fn quiet_app() -> App {
    App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true))
}

/// The screen rows of `app` on a `width` x `height` terminal, trailing blanks trimmed.
fn draw(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// Whether a row has `text` in the side panel (after its divider).
fn panel_rows_have(screen: &[String], text: &str) -> bool {
    screen
        .iter()
        .any(|r| r.split_once('┃').is_some_and(|(_, panel)| panel.contains(text)))
}

#[test]
fn side_panel_shows_the_lines_of_the_fence_being_drawn_until_the_message_ends() {
    let mut app = quiet_app();
    let t0 = Instant::now();
    let at = |i: u64| t0 + Duration::from_secs(i);
    app.handle_agent(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
        },
        at(0),
    );
    let steps = [
        ("```mermaid\nflowchart TD\n", "drawing… 1 line"),
        ("  A[Start] --> B[Done]\n", "drawing… 2 lines"),
    ];
    for (i, (delta, progress)) in steps.into_iter().enumerate() {
        app.handle_agent(&text_delta(delta), at(u64::try_from(i).unwrap_or(0) + 1));
        let screen = draw(&mut app, 120, 30);
        assert!(
            panel_rows_have(&screen, progress),
            "step {i}: no '{progress}' in the side panel:\n{}",
            screen.join("\n")
        );
    }
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(CUT)],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            })),
        },
        at(9),
    );
    let screen = draw(&mut app, 120, 30);
    assert!(
        !panel_rows_have(&screen, "drawing…"),
        "the progress stays after the message ended:\n{}",
        screen.join("\n")
    );
}
