//! Transcript view: snapshots of realistic runs at 80 columns, every event kind, toggles, scrolling and resize.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use serde_json::json;
use spidair_tui::source::{demo_script, replay_session};
use spidair_tui::transcript::Transcript;
use spidair_tui::{Component, Theme, Token};
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, BashExecutionMessage, BranchSummaryMessage, CompactionSummaryMessage,
    ContentBlock, CustomMessage, Message, StopReason, ToolCall, ToolOutput, UserContent, UserMessage,
};

const SESSION: &str = include_str!("../fixtures/pi-session.jsonl");

/// Renders `t` into a `width` x `height` buffer.
fn draw(t: &mut Transcript, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    buf
}

/// The buffer as text, trailing blanks trimmed.
fn text(buf: &Buffer) -> String {
    let area = buf.area;
    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n").trim_end().to_owned()
}

fn screen(t: &mut Transcript, width: u16, height: u16) -> String {
    text(&draw(t, width, height))
}

/// The screen's text without the scrollbar's column (that bar has its own tests in `scrollbar.rs`): the rows these
/// tests read, when they are about where the conversation is and not about the bar beside it.
fn body(t: &mut Transcript, width: u16, height: u16) -> String {
    let buf = draw(t, width, height);
    let area = buf.area;
    let rows: Vec<String> = (0..area.height)
        .map(|y| {
            let bar = area.width > 0 && matches!(buf[(area.width - 1, y)].symbol(), "░" | "█");
            let columns = if bar { area.width - 1 } else { area.width };
            (0..columns).map(|x| buf[(x, y)].symbol()).collect()
        })
        .collect();
    rows.join("\n").trim_end().to_owned()
}

/// The demo run pushed at its scripted times; returns the time after the last event.
fn demo_until(t: &mut Transcript, t0: Instant, keep: impl Fn(usize) -> bool) -> Instant {
    let mut now = t0;
    for (n, (pause, ev)) in demo_script().into_iter().enumerate() {
        if !keep(n) {
            break;
        }
        now += pause;
        t.push(&ev, now);
    }
    now
}

fn finished_demo() -> Transcript {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    let end = demo_until(&mut t, t0, |_| true);
    t.tick(end + Duration::from_secs(5));
    t
}

fn ev_user(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

fn assistant_end(content: Vec<ContentBlock>, stop_reason: StopReason, error: Option<&str>) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content,
            stop_reason,
            error_message: error.map(str::to_owned),
            ..AssistantMessage::default()
        })),
    }
}

fn bash(id: &str, command: &str) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        tool_call_id: id.into(),
        tool_name: "bash".into(),
        args: json!({ "command": command }),
    }
}

fn tool_end(id: &str, name: &str, result: ToolOutput) -> AgentEvent {
    AgentEvent::ToolExecutionEnd {
        tool_call_id: id.into(),
        tool_name: name.into(),
        result,
        duration_ms: None,
    }
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
}

#[test]
fn demo_final() {
    let mut t = finished_demo();
    insta::assert_snapshot!(screen(&mut t, 80, 80));
}

#[test]
fn demo_mid_stream() {
    let script = demo_script();
    let summary_start = script
        .iter()
        .rposition(|(_, e)| matches!(e, AgentEvent::TurnStart))
        .unwrap();
    let mut t = Transcript::new();
    let t0 = Instant::now();
    let now = demo_until(&mut t, t0, |n| n < summary_start + 30);
    assert!(t.next_deadline(now).is_some(), "text is still being revealed");
    t.tick(now + Duration::from_millis(40));
    insta::assert_snapshot!(screen(&mut t, 80, 24));
    assert!(t.tick(now + Duration::from_secs(5)), "the reveal moved on");
    assert_eq!(t.next_deadline(now), None, "idle once caught up");
}

#[test]
fn streaming_reveals_gradually_and_wakes_at_frame_rate() {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    let delta = |d: &str| AgentEvent::MessageUpdate {
        assistant_message_event: AssistantEvent::TextDelta {
            content_index: 0,
            delta: d.into(),
        },
    };
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
        },
        t0,
    );
    t.push(&delta(&"word ".repeat(40)), t0);
    assert_eq!(
        screen(&mut t, 80, 5),
        "",
        "nothing shown at the instant the delta arrives"
    );
    let deadline = t.next_deadline(t0).unwrap();
    assert!(deadline > t0 && deadline <= t0 + Duration::from_millis(17));
    assert_eq!(
        t.next_deadline(t0 + Duration::from_millis(20)),
        Some(t0 + spidair_anim::FRAME_CAP * 2),
        "frames stay on the 60 fps grid after a late wake-up"
    );
    assert!(t.tick(t0 + Duration::from_millis(50)));
    let partial = screen(&mut t, 80, 5);
    assert!(partial.contains("word") && partial.len() < 150, "{partial}");
    assert!(!t.tick(t0 + Duration::from_millis(50)), "same instant, nothing new");
    t.tick(t0 + Duration::from_secs(1));
    assert_eq!(screen(&mut t, 80, 5).matches("word").count(), 40);
}

#[test]
fn tools_collapsed_and_expanded() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&bash("c1", "seq 20"), now);
    t.push(&tool_end("c1", "bash", ToolOutput::text(numbered(20))), now);
    let collapsed = screen(&mut t, 80, 40);
    t.set_tools_expanded(true);
    let expanded = screen(&mut t, 80, 40);
    insta::assert_snapshot!("tools_collapsed", collapsed);
    insta::assert_snapshot!("tools_expanded", expanded);
    assert!(collapsed.contains("┄ 16 lines hidden · ctrl+o to expand ┄"));
    assert!(expanded.contains("│ line 1 ") && expanded.contains("│ line 20 ") && !expanded.contains("hidden"));
}

/// A job the operator stopped did not fail: its line says what happened to it.
#[test]
fn a_cancelled_job_is_not_called_failed() {
    let mut t = Transcript::new();
    t.push(
        &AgentEvent::JobFinished {
            job_id: "job-7".into(),
            result: ToolOutput::error("job cancelled"),
            exit_code: None,
            cancelled: true,
        },
        Instant::now(),
    );
    let shown = screen(&mut t, 80, 10);
    assert!(
        shown.contains("job job-7 cancelled") && !shown.contains("failed"),
        "{shown}"
    );
}

#[test]
fn thinking_hidden_and_shown() {
    let mut t = Transcript::new();
    t.set_show_thinking(true);
    let now = Instant::now();
    let thinking = ContentBlock::Thinking(spidair_types::ThinkingContent {
        thinking: "Let me think about **this** carefully.".into(),
        ..Default::default()
    });
    t.push(
        &assistant_end(vec![thinking, ContentBlock::text("Answer.")], StopReason::Stop, None),
        now,
    );
    let shown = screen(&mut t, 80, 10);
    t.set_show_thinking(false);
    let hidden = screen(&mut t, 80, 10);
    insta::assert_snapshot!("thinking_shown", shown);
    insta::assert_snapshot!("thinking_hidden", hidden);
    let buf = draw(&mut t, 80, 10);
    let theme = Theme::default();
    assert_eq!(buf[(3, 1)].fg, theme.color(Token::ThinkingText));
}

/// A hidden thinking run that goes on wakes at the wave's steps, and its line shows the wave at each one.
#[test]
fn hidden_running_thinking_moves_on_the_wave_steps() {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    t.set_show_thinking(false);
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ThinkingStart { content_index: 0 },
        },
        t0,
    );
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ThinkingDelta {
                content_index: 0,
                delta: "Checking the queue.".into(),
            },
        },
        t0,
    );
    assert_eq!(
        t.next_deadline(t0 + Duration::from_millis(10)),
        Some(t0 + Duration::from_millis(300)),
        "the next step, not a 60 fps frame"
    );
    for (ms, cells) in [
        (0, "thinking•··"),
        (300, "thinking·•·"),
        (600, "thinking··•"),
        (900, "thinking···"),
    ] {
        let now = t0 + Duration::from_millis(ms);
        t.tick(now);
        assert!(screen(&mut t, 80, 3).contains(cells), "at {ms} ms");
        assert_eq!(
            t.next_deadline(now),
            Some(now + Duration::from_millis(300)),
            "at {ms} ms"
        );
    }
}

/// The text of every row of `buf` without the spaces: what the reader sees, minus the layout.
fn letters(buf: &Buffer) -> String {
    let area = buf.area;
    (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol())
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// A thinking text with words and an unbroken token longer than any width the tests use.
const LONG_THINKING: &str = "Let me weigh the parser options, then pick one: a token that does not break \
    https://example.com/a/very/long/path/that/keeps/going/without/any/space/at/all/until/the/end.";

/// Every row of `buf` is within `width` columns, and the text shows whole: nothing cut at the edge.
fn assert_wrapped(buf: &Buffer, text: &str, width: u16) {
    let area = buf.area;
    for y in 0..area.height {
        let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
        assert!(
            row.chars().count() <= usize::from(width),
            "row {y} is wider than {width}"
        );
    }
    let want: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(letters(buf), want, "the thinking text is cut at {width} columns");
}

#[test]
fn shown_thinking_wraps_to_the_width() {
    let theme = Theme::default();
    for width in [30u16, 60] {
        let mut t = Transcript::new();
        t.set_show_thinking(true);
        let thinking = ContentBlock::Thinking(spidair_types::ThinkingContent {
            thinking: LONG_THINKING.into(),
            ..Default::default()
        });
        t.push(
            &assistant_end(vec![thinking, ContentBlock::text("Answer.")], StopReason::Stop, None),
            Instant::now(),
        );
        let buf = draw(&mut t, width, 40);
        let text_rows: Vec<u16> = (0..40)
            .filter(|&y| buf[(1, y)].modifier.contains(Modifier::ITALIC))
            .collect();
        assert!(
            text_rows.len() > 1,
            "{width} columns: thinking wraps onto {text_rows:?}"
        );
        assert_eq!(buf[(1, text_rows[0])].fg, theme.color(Token::ThinkingText));
        let shown = letters(&buf);
        assert!(shown.starts_with("Letmeweigh"), "{width} columns: {shown}");
        assert_wrapped(&draw(&mut t, width, 40), &format!("{LONG_THINKING}Answer."), width);
    }
}

#[test]
fn streamed_thinking_wraps_to_the_width_while_it_arrives() {
    let mut t = Transcript::new();
    t.set_show_thinking(true);
    let t0 = Instant::now();
    let mut now = t0;
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ThinkingStart { content_index: 0 },
        },
        now,
    );
    let (mut received, mut rows_while_behind) = (0, 0);
    for chunk in LONG_THINKING.as_bytes().chunks(11) {
        now += Duration::from_millis(30);
        let delta = std::str::from_utf8(chunk).unwrap().to_owned();
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::ThinkingDelta {
                    content_index: 0,
                    delta,
                },
            },
            now,
        );
        received += chunk.iter().filter(|b| !b.is_ascii_whitespace()).count();
        // A frame whose reveal is still behind what arrived: its rows are the wrapped ones too.
        let buf = draw(&mut t, 30, 40);
        if letters(&buf).chars().count() < received {
            let rows = (0..40)
                .filter(|&y| buf[(1, y)].modifier.contains(Modifier::ITALIC))
                .count();
            rows_while_behind = rows_while_behind.max(rows);
        }
    }
    assert!(
        rows_while_behind > 1,
        "thinking wraps while it streams: {rows_while_behind}"
    );
    t.tick(now + Duration::from_secs(5));
    assert_wrapped(&draw(&mut t, 30, 40), LONG_THINKING, 30);
}

#[test]
fn hidden_thinking_label_wraps_to_the_width() {
    let mut t = Transcript::new();
    let thinking = ContentBlock::Thinking(spidair_types::ThinkingContent {
        thinking: LONG_THINKING.into(),
        ..Default::default()
    });
    t.push(&assistant_end(vec![thinking], StopReason::Stop, None), Instant::now());
    t.set_show_thinking(false);
    t.set_thinking_label(Some(LONG_THINKING.to_owned()));
    let buf = draw(&mut t, 30, 40);
    assert_wrapped(&buf, LONG_THINKING, 30);
    let theme = Theme::default();
    assert_eq!(buf[(1, 1)].fg, theme.color(Token::ThinkingText));
    assert!(buf[(1, 1)].modifier.contains(Modifier::ITALIC));
    // The built-in thinking line stays one short line.
    t.set_thinking_label(None);
    let line = screen(&mut t, 30, 4).lines().nth(1).unwrap_or_default().to_owned();
    assert!(
        line.starts_with(" · thought · Let me") && line.ends_with("· ctrl+t"),
        "{line:?}"
    );
}

#[test]
fn replayed_session() {
    let mut t = Transcript::new();
    let now = Instant::now();
    for ev in replay_session(SESSION).unwrap() {
        t.push(&ev, now);
    }
    t.tick(now + Duration::from_secs(10));
    insta::assert_snapshot!(screen(&mut t, 80, 60));
}

/// The thinking blocks of a session where the model thought before every answer (the Opus 5.5 round).
const OPUS_THINKING: &str = include_str!("../fixtures/opus-thinking.jsonl");

#[test]
fn recorded_thinking_is_collapsed_to_its_line_until_ctrl_t() {
    let mut t = Transcript::new();
    let now = Instant::now();
    for ev in replay_session(OPUS_THINKING).unwrap() {
        t.push(&ev, now);
    }
    t.tick(now + Duration::from_secs(10));
    let collapsed = screen(&mut t, 100, 300);
    let lines: Vec<&str> = collapsed.lines().filter(|l| l.contains("thought")).collect();
    assert_eq!(lines.len(), 23, "one line per thinking block:\n{collapsed}");
    assert!(lines.iter().all(|l| l.ends_with("· ctrl+t")), "{collapsed}");
    // Cut at a word boundary: a line that does not fit ends with `…` after a whole word.
    assert!(collapsed.contains("real work… · ctrl+t"), "{collapsed}");
    t.set_show_thinking(true);
    let expanded = screen(&mut t, 100, 300);
    assert!(
        expanded.contains("I can't press keys in the TUI"),
        "ctrl+t shows the text:\n{expanded}"
    );
    assert!(!expanded.contains("· ctrl+t"), "expanded: no collapsed line");
}

#[test]
fn resize_80_to_40() {
    let mut t = finished_demo();
    let wide = screen(&mut t, 80, 30);
    let narrow = screen(&mut t, 40, 30);
    insta::assert_snapshot!(narrow);
    assert!(narrow.lines().all(|l| l.chars().count() <= 40));
    assert_eq!(screen(&mut t, 80, 30), wide, "back to 80 columns renders as before");
}

/// A user message with an image, then tool calls (streamed edit, bash with partial output, failed read, running
/// grep) and a background job.
fn tool_events() -> Vec<AgentEvent> {
    let user = UserMessage {
        content: UserContent::Blocks(vec![
            ContentBlock::text("Look at this"),
            ContentBlock::image("A".repeat(46_000), "image/png"),
        ]),
        ..UserMessage::new("")
    };
    vec![
        AgentEvent::AgentStart,
        AgentEvent::MessageStart {
            message: Box::new(Message::User(user.clone())),
        },
        AgentEvent::MessageEnd {
            message: Box::new(Message::User(user)),
        },
        AgentEvent::TurnStart,
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::Start,
        },
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ToolCallStart {
                content_index: 0,
                id: "e1".into(),
                name: "edit".into(),
            },
        },
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ToolCallDelta {
                content_index: 0,
                delta: "{\"path\":".into(),
            },
        },
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ToolCallEnd {
                content_index: 0,
                tool_call: ToolCall::new("e1", "edit", json!({"path": "src/lib.rs"})),
            },
        },
        tool_end(
            "e1",
            "edit",
            ToolOutput::text("ok").with_details(json!({"diff": " 1 fn a() {\n-2     old();\n+2     new();\n 3 }"})),
        ),
        bash("b1", "make"),
        AgentEvent::ToolExecutionUpdate {
            tool_call_id: "b1".into(),
            tool_name: "bash".into(),
            partial_result: ToolOutput::text("\u{1b}[32mcompiling\u{1b}[0m"),
        },
        AgentEvent::ToolExecutionStart {
            tool_call_id: "r1".into(),
            tool_name: "read".into(),
            args: json!({"path": "a.txt", "offset": 10, "limit": 5}),
        },
        tool_end("r1", "read", ToolOutput::error("ENOENT: a.txt")),
        AgentEvent::ToolExecutionStart {
            tool_call_id: "g1".into(),
            tool_name: "grep".into(),
            args: json!({"pattern": "todo"}),
        },
        AgentEvent::JobStarted {
            job_id: "job-7".into(),
            tool_call_id: "b1".into(),
            summary: "make".into(),
            log: None,
        },
        AgentEvent::JobFinished {
            job_id: "job-7".into(),
            result: ToolOutput::error("make: *** [all] Error 2"),
            exit_code: Some(2),
            cancelled: false,
        },
    ]
}

#[test]
fn an_error_is_shown_whole_at_every_width() {
    let error = r#"Server requested 571s retry delay (max: 60s). 429 {"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit. Please try again later."},"request_id":"req_01234567890123456789"}"#;
    let squeezed = |s: &str| s.split_whitespace().collect::<String>();
    for width in [30u16, 80, 200] {
        let mut t = Transcript::new();
        let text = format!("{error}\nsecond line");
        t.push(&assistant_end(vec![], StopReason::Error, Some(&text)), Instant::now());
        let out = body(&mut t, width, 40);
        assert!(squeezed(&out).contains(&squeezed(&text)), "width {width}:\n{out}");
    }
}

/// Errors, aborts and the coding-agent message roles.
fn message_events() -> Vec<AgentEvent> {
    vec![
        assistant_end(vec![], StopReason::Error, Some("overloaded")),
        assistant_end(vec![], StopReason::Aborted, None),
        AgentEvent::MessageEnd {
            message: Box::new(Message::BashExecution(BashExecutionMessage {
                command: "ls".into(),
                output: "a\nb".into(),
                exit_code: Some(1),
                ..Default::default()
            })),
        },
        AgentEvent::MessageEnd {
            message: Box::new(Message::Custom(CustomMessage {
                custom_type: "note".into(),
                content: "from an extension\nsecond line".into(),
                display: true,
                ..Default::default()
            })),
        },
        AgentEvent::MessageEnd {
            message: Box::new(Message::Custom(CustomMessage {
                custom_type: "hidden".into(),
                ..Default::default()
            })),
        },
        AgentEvent::MessageEnd {
            message: Box::new(Message::BranchSummary(BranchSummaryMessage {
                summary: "Tried another approach".into(),
                ..Default::default()
            })),
        },
        AgentEvent::MessageEnd {
            message: Box::new(Message::CompactionSummary(CompactionSummaryMessage {
                summary: "...".into(),
                tokens_before: 12_345,
                ..Default::default()
            })),
        },
        AgentEvent::TurnEnd {
            message: Box::new(Message::User(UserMessage::new("x"))),
            tool_results: vec![],
        },
        AgentEvent::AgentEnd { messages: vec![] },
    ]
}

#[test]
fn every_event_kind() {
    let mut t = Transcript::new();
    let now = Instant::now();
    let events = [tool_events(), message_events()].concat();
    for ev in &events {
        t.push(ev, now);
    }
    let out = screen(&mut t, 80, 80);
    insta::assert_snapshot!(out);
    for want in [
        "[image: image/png, 34 KB]",
        "edit  src/lib.rs",
        "┃2     new();",
        "$ make",
        "compiling",
        "read  a.txt:10-14",
        "grep  \"todo\"",
        "job job-7 started: make",
        "job job-7 failed",
        "Error: overloaded",
        "Operation aborted",
        "$ ls",
        "[note] from an extension…",
        "[branch summary] Tried another approach",
        "[compaction: 12345 tokens summarized]",
    ] {
        assert!(out.contains(want), "missing {want:?} in\n{out}");
    }
    assert!(!out.contains("hidden"));
    assert_eq!(
        t.len(),
        13,
        "one block per entry: user, 4 tools, 2 job blocks, 2 errors, bash, 3 labels"
    );
}

/// The border colour of every box corner (`╭`) in `buf`, top to bottom.
fn corner_colors(buf: &Buffer) -> Vec<Color> {
    let area = buf.area;
    (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .filter(|&(x, y)| buf[(x, y)].symbol() == "╭")
        .map(|(x, y)| buf[(x, y)].fg)
        .collect()
}

#[test]
fn tool_boxes_follow_the_tool_state() {
    let theme = Theme::default();
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&ev_user("hi"), now);
    let buf = draw(&mut t, 20, 20);
    assert_eq!(
        buf[(19, 1)].bg,
        theme.color(Token::UserMessageBg),
        "user bg spans the width"
    );
    t.push(&bash("ok", "true"), now);
    assert_eq!(
        corner_colors(&draw(&mut t, 20, 20)),
        [theme.color(Token::Accent)],
        "running: accent border"
    );
    t.push(&tool_end("ok", "bash", ToolOutput::text("")), now);
    assert_eq!(corner_colors(&draw(&mut t, 20, 20)), [theme.color(Token::Success)]);
    t.push(&bash("bad", "false"), now);
    t.push(&tool_end("bad", "bash", ToolOutput::error("exit 1")), now);
    let buf = draw(&mut t, 20, 20);
    assert_eq!(
        corner_colors(&buf),
        [theme.color(Token::Success), theme.color(Token::Error)],
        "{}",
        text(&buf)
    );
}

#[test]
fn final_message_completes_or_replaces_the_stream() {
    let mut t = Transcript::new();
    let now = Instant::now();
    for e in [
        AssistantEvent::TextStart { content_index: 0 },
        AssistantEvent::TextDelta {
            content_index: 0,
            delta: "Hello".into(),
        },
    ] {
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: e,
            },
            now,
        );
    }
    t.push(
        &assistant_end(vec![ContentBlock::text("Hello world")], StopReason::Stop, None),
        now,
    );
    t.tick(now + Duration::from_secs(1));
    assert_eq!(screen(&mut t, 40, 3), "\n Hello world");
    // A tool result without an execution (an old session) still shows the call.
    t.push(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::ToolResult(spidair_types::ToolResultMessage {
                tool_call_id: "x".into(),
                tool_name: "ls".into(),
                content: vec![ContentBlock::text("file")],
                ..Default::default()
            })),
        },
        now,
    );
    assert!(screen(&mut t, 40, 20).contains("file"));
}

/// A transcript of `n` short user messages (4 rows each: separator, padding, text, padding).
fn users(n: usize) -> Transcript {
    let mut t = Transcript::new();
    let now = Instant::now();
    for i in 0..n {
        t.push(&ev_user(&format!("message {i}")), now);
    }
    t
}

#[test]
fn follows_the_tail_at_the_bottom() {
    let mut t = users(10);
    assert!(t.is_at_bottom());
    assert!(body(&mut t, 30, 8).ends_with("message 9"));
    t.push(&ev_user("message 10"), Instant::now());
    assert!(body(&mut t, 30, 8).ends_with("message 10"));
    assert_eq!(t.height(30), 44);
}

#[test]
fn stays_when_scrolled_up() {
    let mut t = users(10);
    screen(&mut t, 30, 8);
    t.scroll_by(-8);
    assert!(!t.is_at_bottom());
    let before = body(&mut t, 30, 8);
    assert!(before.contains("message 7"), "{before}");
    t.push(&ev_user("message 10"), Instant::now());
    // The last row is the button for the new message; no other row changed.
    let after = body(&mut t, 30, 8);
    let rows = |s: &str| s.lines().take(7).map(|l| l.trim_end().to_owned()).collect::<Vec<_>>();
    assert_eq!(rows(&after), rows(&before), "new output does not move the view");
    assert!(after.ends_with("new messages ↓"), "{after}");
    t.scroll_by(-1000);
    assert!(screen(&mut t, 30, 8).contains("message 0"));
    t.scroll_by(1000);
    assert!(t.is_at_bottom());
    assert!(body(&mut t, 30, 8).ends_with("message 10"));
}

#[test]
fn pages_and_jump_to_bottom() {
    let mut t = users(10);
    t.page_up();
    assert!(t.is_at_bottom(), "no-op before the first render");
    screen(&mut t, 30, 8);
    t.page_up();
    t.page_up();
    let up = screen(&mut t, 30, 8);
    assert!(up.contains("message 4") && !up.contains("message 9"), "{up}");
    t.page_down();
    assert!(!t.is_at_bottom());
    t.page_down();
    assert!(t.is_at_bottom(), "a page from the end is the bottom");
    t.scroll_by(-3);
    t.scroll_to_bottom();
    assert!(t.is_at_bottom());
    t.scroll_by(5);
    assert!(t.is_at_bottom(), "scrolling down at the bottom stays there");
}

#[test]
fn scrolled_view_survives_resize_and_shrinking_content() {
    let mut t = users(3);
    screen(&mut t, 30, 4);
    t.scroll_by(-2);
    assert!(!t.is_at_bottom());
    let before = screen(&mut t, 30, 4);
    // Taller than the content below the anchor: all of it shows, and the place is kept for when it is needed again.
    let all = screen(&mut t, 30, 40);
    assert!(all.contains("message 0") && all.contains("message 2"));
    assert!(!t.is_at_bottom());
    assert_eq!(screen(&mut t, 30, 4), before);
    assert_eq!(screen(&mut t, 0, 5), "");
    let empty = &mut Transcript::default();
    assert!(empty.is_empty());
    assert_eq!(screen(empty, 30, 5), "");
    assert_eq!(empty.height(30), 0);
    // Scrolled into an expanded result that then collapses to fewer rows than the anchor: back to the tail.
    let mut long = users(1);
    long.push(&bash("c1", "seq 20"), Instant::now());
    long.push(&tool_end("c1", "bash", ToolOutput::text(numbered(20))), Instant::now());
    long.set_tools_expanded(true);
    screen(&mut long, 80, 8);
    long.scroll_by(-3);
    let before = screen(&mut long, 80, 8);
    assert!(!long.is_at_bottom());
    long.set_tools_expanded(false);
    let shrunk = screen(&mut long, 80, 8);
    assert!(
        shrunk.contains("line 20"),
        "the last screen, not an empty one: {shrunk}"
    );
    // The place is kept: with room below it again, the view is back there.
    long.set_tools_expanded(true);
    assert_eq!(screen(&mut long, 80, 8), before);
}

const BRIEF_PROMPT: &str = "open another diagram pls";

fn brief_block() -> String {
    "<workspace>\nThe workspace is C:\\proj. Files:\n--- src/main.rs\n--- README.md\n.fingerprint/x-1/\n\nNot included: target, build\n</workspace>"
        .to_owned()
}

fn user_with_brief() -> AgentEvent {
    ev_user(&format!("{BRIEF_PROMPT}\n\n{}", brief_block()))
}

fn assert_brief_hidden(s: &str) {
    assert!(s.contains(BRIEF_PROMPT), "{s}");
    assert!(s.contains("workspace brief: 2 files, 0.1 KB"), "{s}");
    for gone in ["<workspace>", "Not included", ".fingerprint"] {
        assert!(!s.contains(gone), "{gone} shown:\n{s}");
    }
}

#[test]
fn brief_is_a_chip_live() {
    let mut t = Transcript::new();
    t.push(&user_with_brief(), Instant::now());
    assert_brief_hidden(&screen(&mut t, 80, 12));
}

/// Issue #107: the image's label came after the text, so the brief was not at the end and was shown whole.
#[test]
fn brief_is_a_chip_when_the_message_has_an_image() {
    let image = || {
        ContentBlock::Image(spidair_types::ImageContent {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
        })
    };
    let text = || ContentBlock::text(format!("{BRIEF_PROMPT}\n\n{}", brief_block()));
    for content in [
        vec![text(), image()],
        vec![image(), text()],
        vec![text(), image(), image()],
    ] {
        let images = content.len() - 1;
        let mut t = Transcript::new();
        let message = UserMessage {
            content: content.into(),
            ..UserMessage::new("")
        };
        t.push(
            &AgentEvent::MessageEnd {
                message: Box::new(Message::User(message)),
            },
            Instant::now(),
        );
        let s = screen(&mut t, 80, 16);
        assert_brief_hidden(&s);
        assert_eq!(s.matches("[image: image/png").count(), images, "{s}");
    }
}

#[test]
fn brief_is_a_chip_on_replay() {
    // `UiRequest::ReplaceTranscript` pushes the session's events into a fresh transcript.
    let mut t = Transcript::new();
    let now = Instant::now();
    for ev in [user_with_brief(), ev_user("second prompt")] {
        t.push(&ev, now);
    }
    let s = screen(&mut t, 80, 14);
    assert_brief_hidden(&s);
    assert!(s.contains("second prompt"), "{s}");
}

#[test]
fn brief_lines_show_when_expanded() {
    let mut t = Transcript::new();
    t.push(&user_with_brief(), Instant::now());
    let _ = screen(&mut t, 80, 20);
    t.set_tools_expanded(true);
    let s = screen(&mut t, 80, 20);
    assert!(s.contains("workspace brief:"), "{s}");
    assert!(s.contains("--- src/main.rs") && s.contains("Not included"), "{s}");
    t.set_tools_expanded(false);
    assert!(!screen(&mut t, 80, 20).contains("Not included"));
}

#[test]
fn no_brief_renders_as_before() {
    let mut t = Transcript::new();
    t.push(&ev_user(BRIEF_PROMPT), Instant::now());
    let s = screen(&mut t, 80, 8);
    assert!(s.contains(BRIEF_PROMPT) && !s.contains("workspace brief"), "{s}");
}

#[test]
fn workspace_tag_mid_sentence_is_not_cut() {
    let mut t = Transcript::new();
    t.push(
        &ev_user("what does <workspace>\nthis mean\n</workspace>"),
        Instant::now(),
    );
    let s = screen(&mut t, 80, 8);
    assert!(!s.contains("workspace brief"), "{s}");
    for kept in ["what does <workspace>", "this mean", "</workspace>"] {
        assert!(s.contains(kept), "{kept} is cut:\n{s}");
    }
}

/// A finished bash call of `command` that answered `output`, drawn at 80 columns.
fn bash_shown(command: &str, output: ToolOutput) -> String {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            args: serde_json::json!({ "command": command }),
        },
        now,
    );
    t.push(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            result: output,
            duration_ms: Some(70),
        },
        now,
    );
    screen(&mut t, 80, 12)
}

/// A refused call is not a failed one, and a check piped into `tail` that failed says so although it exited 0.
#[test]
fn a_refusal_says_not_run_and_a_piped_failure_is_named() {
    let shown = bash_shown(
        "git reset --hard",
        ToolOutput::error("Blocked by the command guard (git.reset-hard): destroys uncommitted changes."),
    );
    assert!(shown.contains("not run") && shown.contains("! Blocked by"), "{shown}");
    assert!(!shown.contains('✗') && !shown.contains("failed"), "{shown}");

    let shown = bash_shown("pytest | tail -3", ToolOutput::text("1 failed, 4 passed in 0.1s"));
    assert!(shown.contains("failed: green is only the pipe's exit code"), "{shown}");
    let shown = bash_shown("pytest | tail -3", ToolOutput::text("5 passed in 0.1s"));
    assert!(!shown.contains("pipe"), "{shown}");
}

/// A server may number the calls of each answer alike: the new call is its own block, with its own result.
#[test]
fn a_call_id_used_again_is_a_new_call() {
    let mut t = Transcript::new();
    let now = Instant::now();
    for (command, output) in [("echo one", "first result"), ("echo two", "second result")] {
        t.push(&bash("a", command), now);
        t.push(&tool_end("a", "bash", ToolOutput::text(output)), now);
    }
    let shown = body(&mut t, 80, 30);
    for part in ["echo one", "first result", "echo two", "second result"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}

/// The first piece of a call may carry no id: the end of the call names the block that is there, and the screen is the
/// one of a call that had its id from the start.
#[test]
fn a_call_that_starts_without_an_id_stays_one_block() {
    let now = Instant::now();
    let shown = |started_as: fn(&str) -> String| {
        let mut t = Transcript::new();
        let update = |assistant_message_event| AgentEvent::MessageUpdate {
            assistant_message_event,
        };
        for (id, command) in [("x", "echo one"), ("y", "echo two")] {
            t.push(
                &update(AssistantEvent::ToolCallStart {
                    content_index: 0,
                    id: started_as(id),
                    name: "bash".into(),
                }),
                now,
            );
            t.push(
                &update(AssistantEvent::ToolCallEnd {
                    content_index: 0,
                    tool_call: ToolCall::new(id, "bash", json!({ "command": command })),
                }),
                now,
            );
            t.push(&assistant_end(Vec::new(), StopReason::ToolUse, None), now);
            t.push(&bash(id, command), now);
            t.push(&tool_end(id, "bash", ToolOutput::text(format!("ran {command}"))), now);
        }
        body(&mut t, 80, 30)
    };
    let with_ids = shown(str::to_owned);
    assert!(
        with_ids.contains("ran echo one") && with_ids.contains("ran echo two"),
        "{with_ids}"
    );
    assert_eq!(shown(|_| String::new()), with_ids);
}

/// A call shows as soon as it starts to stream; a resumed conversation, which has no stream, gives a repeated id a block
/// of its own too.
#[test]
fn a_call_is_drawn_from_its_start_and_from_a_saved_message() {
    let now = Instant::now();
    let mut t = Transcript::new();
    t.push(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::ToolCallStart {
                content_index: 0,
                id: "s".into(),
                name: "bash".into(),
            },
        },
        now,
    );
    assert!(body(&mut t, 80, 30).contains("bash"), "the call is on screen");

    let mut t = Transcript::new();
    for (command, output) in [("echo one", "first result"), ("echo two", "second result")] {
        let call = ContentBlock::ToolCall(ToolCall::new("a", "bash", json!({ "command": command })));
        t.push(&assistant_end(vec![call], StopReason::ToolUse, None), now);
        t.push(&tool_end("a", "bash", ToolOutput::text(output)), now);
    }
    let shown = body(&mut t, 80, 30);
    for part in ["echo one", "first result", "echo two", "second result"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}

/// The letters and digits of a screen, borders and breaks taken out: what is there to read.
fn read(shown: &str) -> String {
    shown.chars().filter(char::is_ascii_alphanumeric).collect()
}

/// ctrl+o shows a long command and a long line of output whole, wrapped inside the box.
#[test]
fn an_expanded_bash_call_shows_a_long_command_and_long_lines_whole() {
    let mut t = Transcript::new();
    let now = Instant::now();
    let command = format!("echo {}endofcommand", "x".repeat(200));
    t.push(&bash("c1", &command), now);
    let output = ToolOutput::text(format!("{}endofline", "y".repeat(300)));
    t.push(&tool_end("c1", "bash", output), now);
    t.set_tools_expanded(true);
    let shown = screen(&mut t, 80, 40);
    let all = read(&shown);
    assert!(all.contains(&format!("{}endofcommand", "x".repeat(200))), "{shown}");
    assert!(all.contains(&format!("{}endofline", "y".repeat(300))), "{shown}");
}

/// A match below the rows an expanded result shows is on screen when find steps to it.
#[test]
fn find_shows_a_match_past_the_cap_of_an_expanded_result() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&bash("c1", "seq 500"), now);
    let output = numbered(500).replace("line 400", "needle 400");
    t.push(&tool_end("c1", "bash", ToolOutput::text(output)), now);
    draw(&mut t, 80, 20);
    t.find("needle", now);
    let shown = screen(&mut t, 80, 20);
    assert!(shown.contains("needle 400"), "{shown}");
}

/// A running call moves its spinner 8 times a second, and asks for no more frames than that.
#[test]
fn a_running_tool_wakes_at_the_spinner_steps() {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    t.push(&bash("c1", "sleep 9"), t0);
    assert_eq!(
        t.next_deadline(t0 + Duration::from_millis(10)),
        Some(t0 + Duration::from_millis(120))
    );
    assert_eq!(
        t.next_deadline(t0 + Duration::from_millis(250)),
        Some(t0 + Duration::from_millis(360))
    );
}

/// The receipt of a spawn names its runs: the row keeps them, for `status` and `reply`.
#[test]
fn a_spawn_that_went_to_the_background_shows_the_run_ids() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: "c1".into(),
            tool_name: "subagent".into(),
            args: json!({"tasks": [{"agent": "a", "task": "one"}, {"agent": "b", "task": "two"}]}),
        },
        now,
    );
    let receipt = ToolOutput::text(
        "Started r-1, r-2 (a, b). The result arrives as a message.\n[background job job-1: the result arrives as a message]",
    )
    .with_details(json!({"jobId": "job-1"}));
    t.push(&tool_end("c1", "subagent", receipt), now);
    let shown = screen(&mut t, 80, 20);
    assert!(shown.contains("Started in background (r-1, r-2)"), "{shown}");
}

/// At the narrowest width of a box without a margin, a row as wide as the box is one row.
#[test]
fn a_row_as_wide_as_the_narrowest_box_is_not_wrapped() {
    let mut t = Transcript::new();
    let now = Instant::now();
    t.push(&bash("c1", "x"), now);
    t.push(&tool_end("c1", "bash", ToolOutput::text("abcdefghijklmnopqrst")), now);
    t.set_tools_expanded(true);
    let shown = screen(&mut t, 24, 20);
    assert!(shown.contains("│ abcdefghijklmnopqrst │"), "{shown}");
}

/// A command the border holds whole is not said again in the box; one column more and it is.
#[test]
fn a_command_that_fits_the_border_is_not_repeated() {
    for (length, times) in [(63, 1), (64, 1 + 1)] {
        let mut t = Transcript::new();
        let now = Instant::now();
        let command = "x".repeat(length);
        t.push(&bash("c1", &command), now);
        t.push(&tool_end("c1", "bash", ToolOutput::text("done")), now);
        t.set_tools_expanded(true);
        let shown = screen(&mut t, 80, 20);
        let rows = shown.lines().filter(|row| row.contains("xxxxxxxxxx")).count();
        assert_eq!(rows, times, "{length}: {shown}");
    }
}

/// A call that ended is drawn at once, not at the next step of a spinner it no longer has.
#[test]
fn a_call_that_ended_is_drawn_at_the_next_frame() {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    t.push(&bash("c1", "true"), t0);
    t.push(&tool_end("c1", "bash", ToolOutput::text("ok")), t0);
    let due = t.next_deadline(t0 + Duration::from_millis(10));
    assert!(
        due.is_none_or(|due| due <= t0 + Duration::from_millis(40)),
        "{:?}",
        due.map(|d| d - t0)
    );
}

/// Thinking that is shown is revealed like a reply: at the frame rate, not at the steps of the folded line.
#[test]
fn shown_thinking_is_revealed_at_the_frame_rate() {
    let mut t = Transcript::new();
    let t0 = Instant::now();
    t.set_show_thinking(true);
    for event in [
        AssistantEvent::ThinkingStart { content_index: 0 },
        AssistantEvent::ThinkingDelta {
            content_index: 0,
            delta: "Checking the queue, one entry after the other.".into(),
        },
    ] {
        t.push(
            &AgentEvent::MessageUpdate {
                assistant_message_event: event,
            },
            t0,
        );
    }
    let due = t.next_deadline(t0 + Duration::from_millis(10)).expect("a frame is due");
    assert!(due <= t0 + Duration::from_millis(40), "{:?}", due - t0);
}

/// What a run's transcript and a replaced one take over from this one.
#[test]
fn low_motion_is_off_until_it_is_set() {
    let mut t = Transcript::new();
    assert!(!t.low_motion());
    t.set_low_motion(true);
    assert!(t.low_motion() && t.fresh_like().low_motion());
}
