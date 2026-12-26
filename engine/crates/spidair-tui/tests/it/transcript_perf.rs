//! Render cost with a long history: `cargo nextest run -p spidair-tui --release --run-ignored only transcript_perf`.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme};
use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message, StopReason, ToolOutput};

const MD: &str = "Some **markdown** with `code`, a [link](https://example.com) and a list:\n\n- one\n- two\n\n\
                  ```rust\nfn main() {}\n```";

#[test]
#[ignore = "timing; run in release"]
fn five_thousand_blocks_render_fast() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    let now = Instant::now();
    for i in 0..2500 {
        let message = Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(format!("{i}: {MD}"))],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        });
        t.push(
            &AgentEvent::MessageEnd {
                message: Box::new(message),
            },
            now,
        );
        let id = format!("call-{i}");
        t.push(
            &AgentEvent::ToolExecutionStart {
                tool_call_id: id.clone(),
                tool_name: "bash".into(),
                args: json!({"command": "ls -la"}),
            },
            now,
        );
        t.push(
            &AgentEvent::ToolExecutionEnd {
                tool_call_id: id,
                tool_name: "bash".into(),
                result: ToolOutput::text("a\nb\nc\nd\ne\nf\ng\nh\ni\nj"),
                duration_ms: None,
            },
            now,
        );
    }
    assert_eq!(t.len(), 5000);
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);

    let start = Instant::now();
    t.render(area, &mut buf, &theme);
    let first = start.elapsed();

    for e in [
        AssistantEvent::TextStart { content_index: 0 },
        AssistantEvent::TextDelta {
            content_index: 0,
            delta: "streaming".into(),
        },
    ] {
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: e,
            },
            now,
        );
    }
    let start = Instant::now();
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextDelta {
                content_index: 0,
                delta: " more **text**".into(),
            },
        },
        now,
    );
    t.tick(now + Duration::from_millis(30));
    t.render(area, &mut buf, &theme);
    let delta = start.elapsed();
    println!("5000 blocks, 120x40: first render {first:?}, delta + render {delta:?}");
    assert!(delta < Duration::from_millis(20), "delta + render took {delta:?}");
}

#[test]
#[ignore = "timing; run in release"]
fn long_streamed_reply_frame_cost() {
    let theme = Theme::default();
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    let section = "## Section\n\nThe **parser** reads `input.json`, checks every field and writes the result; errors \
                   go to the log with their line number.\n\n- first item\n- second item with `code`\n\n\
                   ```rust\nfn step(x: u32) -> u32 {\n    x * 2\n}\n```\n\n";
    let delta = |d: String| AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::TextDelta {
            content_index: 0,
            delta: d,
        },
    };
    for chars in [1_000, 10_000, 40_000] {
        let mut t = Transcript::new();
        let mut now = Instant::now();
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
            },
            now,
        );
        t.push(&delta(section.repeat(chars / section.len() + 1)), now);
        now += Duration::from_mins(10);
        t.tick(now);
        t.render(area, &mut buf, &theme);
        let frames = 60;
        let start = Instant::now();
        for _ in 0..frames {
            t.push(&delta("more words ".into()), now);
            now += Duration::from_millis(17);
            t.tick(now);
            t.render(area, &mut buf, &theme);
        }
        println!(
            "streamed reply of {chars} chars: {:?} per frame",
            start.elapsed() / frames
        );
    }
}

#[test]
#[ignore = "timing; run in release"]
fn open_code_block_frame_cost() {
    let theme = Theme::default();
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    // One fenced block that stays open while it streams: the case where every frame used to re-highlight it all.
    let code = "fn step(x: u32) -> u32 {\n    let y = x * 2; // double it\n    y + 1\n}\n";
    let delta = |d: String| AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::TextDelta {
            content_index: 0,
            delta: d,
        },
    };
    for chars in [1_000, 10_000, 40_000] {
        let mut t = Transcript::new();
        let mut now = Instant::now();
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
            },
            now,
        );
        t.push(&delta(format!("```rust\n{}", code.repeat(chars / code.len() + 1))), now);
        now += Duration::from_mins(10);
        t.tick(now);
        t.render(area, &mut buf, &theme);
        let frames = 60;
        let start = Instant::now();
        for _ in 0..frames {
            t.push(&delta("x ".into()), now);
            now += Duration::from_millis(17);
            t.tick(now);
            t.render(area, &mut buf, &theme);
        }
        println!(
            "open code block of {chars} chars: {:?} per frame",
            start.elapsed() / frames
        );
    }
}

#[test]
#[ignore = "timing; run in release"]
fn open_mermaid_block_frame_cost() {
    let theme = Theme::default();
    let area = Rect::new(0, 0, 120, 40);
    let mut buf = Buffer::empty(area);
    // A mermaid fence that stays open while it streams: its body is not laid out, only the drawing line is.
    let body = "  A[Step one] --> B[Step two]\n";
    let delta = |d: String| AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::TextDelta {
            content_index: 0,
            delta: d,
        },
    };
    for chars in [1_000, 10_000, 40_000] {
        let mut t = Transcript::new();
        let mut now = Instant::now();
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
            },
            now,
        );
        t.push(
            &delta(format!(
                "```mermaid\nflowchart TD\n{}",
                body.repeat(chars / body.len() + 1)
            )),
            now,
        );
        now += Duration::from_mins(10);
        t.tick(now);
        t.render(area, &mut buf, &theme);
        let frames = 60;
        let start = Instant::now();
        for _ in 0..frames {
            t.push(&delta("x ".into()), now);
            now += Duration::from_millis(17);
            t.tick(now);
            t.render(area, &mut buf, &theme);
        }
        println!(
            "open mermaid block of {chars} chars: {:?} per frame",
            start.elapsed() / frames
        );
    }
}

/// A view scrolled up over a long conversation, with news below it, stays inside the budget of a whole frame
/// (`perf.app_p99_us_120x50.hidden` in tools/budgets.toml).
#[test]
#[ignore = "timing; run in release"]
fn a_scrolled_up_frame_with_news_below_is_inside_the_budget() {
    let theme = Theme::default();
    let area = Rect::new(0, 0, 120, 50);
    let mut buf = Buffer::empty(area);
    let now = Instant::now();
    let answer = |text: String| AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        })),
    };
    let mut t = Transcript::new();
    for i in 0..5000 {
        t.push(&answer(format!("{i}: {MD}")), now);
    }
    let mut p99 = |t: &mut Transcript| {
        let mut frames: Vec<Duration> = (0..1000)
            .map(|i| {
                if i % 10 == 0 {
                    t.push(&answer(format!("late {i}")), now);
                }
                let start = Instant::now();
                t.render(area, &mut buf, &theme);
                start.elapsed()
            })
            .collect();
        frames.sort();
        frames[989]
    };
    let tail = p99(&mut t);
    t.scroll_by(-3000);
    let up = p99(&mut t);
    assert!(t.has_news());
    println!("p99 of a frame at 120x50: at the end {tail:?}, scrolled up with news below {up:?}");
    assert!(up < Duration::from_micros(300), "{up:?}");
}
