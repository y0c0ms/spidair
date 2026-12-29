//! Tests of what a scrolled-up view keeps (see [`super::place`]): its text through new output, a block that gets shorter
//! and any change of size, and the button for what came in below.

use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message, StopReason, ToolOutput, UserMessage,
};

use super::*;
use crate::component::Component;

fn user(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

fn answer(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        })),
    }
}

/// A `bash` call `id` that printed `lines` numbered lines, each wider than a narrow screen.
fn call(t: &mut Transcript, id: &str, lines: usize, now: Instant) {
    let output: Vec<String> = (0..lines)
        .map(|i| format!("{id} out{i} {}", "and what it printed next ".repeat(3)))
        .collect();
    t.push(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            args: json!({"command": "print"}),
        },
        now,
    );
    t.push(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            result: ToolOutput::text(output.join("\n")),
            duration_ms: None,
        },
        now,
    );
}

/// Numbered words, so a wrapped row names its place: `<name>0 <name>1 ...`.
fn words(name: &str, n: usize) -> String {
    (0..n).map(|i| format!("{name}{i}")).collect::<Vec<_>>().join(" ")
}

/// The rows of a frame at `width` x `height`, without the scrollbar's column, trailing blanks trimmed.
fn rows(t: &mut Transcript, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    t.render(area, &mut buf, &Theme::default());
    (0..height)
        .map(|y| {
            let row: String = (0..width - 1).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// Ten long answers with their prompts: more than any test's screen at any of its widths.
fn conversation() -> (Transcript, Instant) {
    let now = Instant::now();
    let mut t = Transcript::new();
    for i in 0..10 {
        t.push(&user(&format!("question {i}")), now);
        t.push(&answer(&words(&format!("a{i}w"), 200)), now);
    }
    (t, now)
}

/// The first word of the top row with text on it.
fn top_word(rows: &[String]) -> &str {
    rows.iter()
        .find_map(|row| row.split_whitespace().next())
        .expect("text on screen")
}

const BUTTON: &str = "new messages ↓";

fn button_row(rows: &[String]) -> Option<usize> {
    rows.iter().position(|row| row.contains(BUTTON))
}

#[test]
fn at_another_width_the_top_row_still_shows_its_text() {
    let (mut t, _) = conversation();
    rows(&mut t, 80, 20);
    // Into the middle of an answer.
    t.scroll_by(-47);
    let before = rows(&mut t, 80, 20);
    let word = top_word(&before).to_owned();
    assert!(before[0].contains(&word), "the top row is text: {before:#?}");
    for width in [60, 41, 120, 33] {
        let now = rows(&mut t, width, 20);
        assert!(now[0].contains(&word), "{word} on the top row at {width}: {now:#?}");
        assert!(!t.is_at_bottom());
    }
    assert_eq!(rows(&mut t, 80, 20), before, "back at the first width: the same screen");
}

/// A blank row between two paragraphs is nobody's text: the row under it is what the view keeps.
#[test]
fn a_blank_top_row_stays_above_the_same_paragraph() {
    let now = Instant::now();
    let mut t = Transcript::new();
    let paragraphs: Vec<String> = (0..12).map(|i| words(&format!("p{i}w"), 40)).collect();
    t.push(&answer(&paragraphs.join("\n\n")), now);
    rows(&mut t, 60, 10);
    t.scroll_by(-1);
    while !rows(&mut t, 60, 10)[0].is_empty() {
        t.scroll_by(-1);
    }
    let word = top_word(&rows(&mut t, 60, 10)).to_owned();
    assert!(word.ends_with("w0"), "a paragraph starts under the blank row: {word}");
    let narrow = rows(&mut t, 40, 10);
    assert_eq!(narrow[0], "", "{narrow:#?}");
    assert_eq!(top_word(&narrow), word, "{narrow:#?}");
}

/// The rows of a block that is cut to the width, not wrapped, are the same at every width.
#[test]
fn a_call_keeps_its_place_at_another_width() {
    let (mut t, now) = conversation();
    t.set_tools_expanded(true);
    call(&mut t, "c", 60, now);
    rows(&mut t, 80, 10);
    t.scroll_by(-20);
    // The first numbered line on screen: the top row may be the wrapped rest of the line before it.
    let number = |rows: &[String]| {
        let word = rows
            .iter()
            .flat_map(|row| row.split_whitespace())
            .find(|w| w.starts_with("out"));
        word.expect("a row of the output").to_owned()
    };
    let before = number(&rows(&mut t, 80, 10));
    assert_eq!(number(&rows(&mut t, 50, 10)), before);
}

/// A resize between a scroll and the next frame: the row scrolled to is one of the last frame's width.
#[test]
fn a_resize_right_after_a_scroll_keeps_the_text_too() {
    let (mut t, _) = conversation();
    rows(&mut t, 80, 20);
    t.scroll_by(-47);
    let before = rows(&mut t, 80, 20);
    let word = top_word(&before).to_owned();
    t.scroll_to_bottom();
    rows(&mut t, 80, 20);
    t.scroll_by(-47);
    let narrow = rows(&mut t, 45, 20);
    assert!(narrow[0].contains(&word), "{word}: {narrow:#?}");
    assert_eq!(rows(&mut t, 80, 20), before);
}

#[test]
fn a_taller_screen_shows_the_end_and_gives_the_place_back() {
    let (mut t, now) = conversation();
    rows(&mut t, 80, 12);
    t.scroll_by(-5);
    let before = rows(&mut t, 80, 12);
    let tall = rows(&mut t, 80, 30);
    assert!(tall[29].contains("a9w199"), "no empty rows under the end: {tall:#?}");
    assert_eq!(rows(&mut t, 80, 12), before);
    // Something that arrives meanwhile is on the screen there: seen, so it is no news on the small one.
    rows(&mut t, 80, 30);
    t.push(&answer("late"), now);
    assert!(rows(&mut t, 80, 30)[29].contains("late"));
    assert_eq!(rows(&mut t, 80, 12), before);
    t.push(&answer("later"), now);
    assert_eq!(button_row(&rows(&mut t, 80, 12)), Some(11));
}

/// From a place that has less than a screen below it, a scroll starts at what is on the screen.
#[test]
fn a_scroll_on_a_taller_screen_starts_at_what_it_shows() {
    let (mut t, _) = conversation();
    rows(&mut t, 80, 12);
    t.scroll_by(-5);
    let tall = rows(&mut t, 80, 30);
    t.scroll_by(-1);
    assert_eq!(rows(&mut t, 80, 30)[1..], tall[..29], "one line up");
    t.scroll_by(1);
    assert!(t.is_at_bottom());
}

#[test]
fn an_output_collapsed_under_the_view_does_not_take_it_to_the_end() {
    let (mut t, now) = conversation();
    call(&mut t, "c", 60, now);
    t.set_tools_expanded(true);
    rows(&mut t, 80, 20);
    t.scroll_by(-50);
    let before = rows(&mut t, 80, 20);
    t.set_tools_expanded(false);
    assert!(
        rows(&mut t, 80, 20).iter().any(|r| r.contains("c out59")),
        "the end is on screen"
    );
    assert!(!t.is_at_bottom());
    t.set_tools_expanded(true);
    assert_eq!(rows(&mut t, 80, 20), before);
}

/// The block on the top row got shorter than the row the view was on: the view stays at that block.
#[test]
fn a_block_collapsed_at_the_top_row_keeps_the_view_at_it() {
    let (mut t, now) = conversation();
    t.set_tools_expanded(true);
    call(&mut t, "c", 60, now);
    t.push(&answer(&words("tail", 400)), now);
    rows(&mut t, 80, 20);
    t.scroll_by(-60);
    assert!(rows(&mut t, 80, 20)[0].starts_with(" │"), "inside the call");
    t.set_tools_expanded(false);
    let collapsed = rows(&mut t, 80, 20);
    assert!(collapsed[0].starts_with(" ╰"), "its last row: {collapsed:#?}");
    t.scroll_by(-1);
    let up = rows(&mut t, 80, 20);
    assert_eq!(up[1..], collapsed[..19], "and a scroll moves one line from there");
}

#[test]
fn a_conversation_that_fits_goes_on_following_after_a_scroll_up() {
    let now = Instant::now();
    let mut t = Transcript::new();
    t.push(&answer("short"), now);
    rows(&mut t, 40, 10);
    t.scroll_by(-3);
    assert!(t.is_at_bottom(), "nothing moved");
    t.push(&answer(&words("w", 200)), now);
    assert!(rows(&mut t, 40, 10).iter().any(|r| r.contains("w199")));
}

/// A document opened before it has any text (a plan that is still written).
#[test]
fn the_top_of_an_empty_transcript_is_empty() {
    let mut t = Transcript::new();
    t.scroll_to_top();
    assert!(rows(&mut t, 40, 5).iter().all(String::is_empty));
    t.push(&answer(&words("w", 200)), Instant::now());
    assert!(rows(&mut t, 40, 5)[1].contains("w0"), "and it is read from its start");
}

#[test]
fn the_button_is_there_only_for_what_came_in_below() {
    let (mut t, now) = conversation();
    rows(&mut t, 80, 20);
    assert!(!t.has_news(), "at the end nothing is below");
    t.scroll_by(-30);
    let up = rows(&mut t, 80, 20);
    assert_eq!(button_row(&up), None, "scrolled up over what was there: {up:#?}");
    assert!(!t.has_news());
    t.push(&answer("fresh"), now);
    let news = rows(&mut t, 80, 20);
    assert_eq!(button_row(&news), Some(19), "{news:#?}");
    assert_eq!(news[..19], up[..19], "no other row changed");
    assert!(t.has_news());
    // Its row takes the press, the rows above it and the scrollbar beside it do not.
    assert!(t.news_button_at(0, 19) && t.news_button_at(78, 19));
    assert!(!t.news_button_at(40, 18) && !t.news_button_at(79, 19));
    // Scrolled down to the end by hand: seen, and following.
    t.scroll_by(1000);
    let end = rows(&mut t, 80, 20);
    assert!(end[19].contains("fresh"), "{end:#?}");
    assert!(!t.has_news() && !t.news_button_at(40, 19));
    t.scroll_by(-30);
    assert_eq!(button_row(&rows(&mut t, 80, 20)), None, "seen once is not new again");
}

/// Everything that arrives is news: a streamed text, a call's output, a note of the app.
#[test]
fn a_stream_a_result_and_a_note_are_news() {
    let delta = |e| AgentEvent::MessageUpdate {
        assistant_message_event: e,
    };
    let (mut t, now) = conversation();
    t.push(&delta(AssistantEvent::TextStart { content_index: 0 }), now);
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    rows(&mut t, 80, 20);
    assert!(!t.has_news());
    t.push(
        &delta(AssistantEvent::TextDelta {
            content_index: 0,
            delta: words("s", 30),
        }),
        now,
    );
    t.tick(now + Duration::from_secs(2));
    assert!(button_row(&rows(&mut t, 80, 20)).is_some(), "a streamed text");

    let (mut t, now) = conversation();
    let start = AgentEvent::ToolExecutionStart {
        tool_call_id: "c".into(),
        tool_name: "bash".into(),
        args: json!({"command": "print"}),
    };
    t.push(&start, now);
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    rows(&mut t, 80, 20);
    call(&mut t, "c", 5, now);
    assert!(button_row(&rows(&mut t, 80, 20)).is_some(), "a call's output");

    let (mut t, now) = conversation();
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    rows(&mut t, 80, 20);
    t.push_note("a notice", Token::Muted, now);
    assert!(button_row(&rows(&mut t, 80, 20)).is_some(), "a note");
}

/// A call further up that ends changed nothing below the view.
#[test]
fn a_change_above_the_view_is_no_news() {
    let now = Instant::now();
    let mut t = Transcript::new();
    t.push(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: "c".into(),
            tool_name: "bash".into(),
            args: json!({"command": "print"}),
        },
        now,
    );
    for i in 0..10 {
        t.push(&answer(&words(&format!("a{i}w"), 200)), now);
    }
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    let before = rows(&mut t, 80, 20);
    call(&mut t, "c", 5, now);
    assert_eq!(rows(&mut t, 80, 20), before);
}

/// Old history that is read while the user scrolls up goes in above, so it is not new.
#[test]
fn history_read_on_the_way_up_is_no_news() {
    let events: Vec<AgentEvent> = (0..3000)
        .flat_map(|i| [user(&format!("entry {i}")), answer(&format!("reply {i}"))])
        .collect();
    let mut t = Transcript::new();
    t.load_history(events, Instant::now());
    rows(&mut t, 80, 20);
    let made = t.len();
    for _ in 0..200 {
        t.scroll_by(-30);
        assert_eq!(button_row(&rows(&mut t, 80, 20)), None);
    }
    assert!(t.len() > made, "history was turned into blocks");
}

/// The view keeps its text at a new width also when history was put in front of its block since.
#[test]
fn history_in_front_does_not_move_the_place() {
    let mut events: Vec<AgentEvent> = (0..3000).map(|i| user(&format!("entry {i}"))).collect();
    events.push(answer(&words("w", 900)));
    let mut t = Transcript::new();
    t.load_history(events, Instant::now());
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    let before = rows(&mut t, 80, 20);
    let word = top_word(&before).to_owned();
    rows(&mut t, 50, 20);
    let made = t.prepended();
    t.reveal_all();
    assert!(t.prepended() > made);
    let narrow = rows(&mut t, 50, 20);
    assert!(narrow[0].contains(&word), "{word}: {narrow:#?}");
    assert!(
        !narrow[0].trim_start().starts_with(&word),
        "the narrow row starts before it"
    );
    assert_eq!(rows(&mut t, 80, 20), before);
}

/// Output that came in since the last frame is not on the screen yet: a scroll moves from what the screen shows.
#[test]
fn a_scroll_up_starts_at_what_the_screen_shows_though_more_arrived() {
    let (mut t, now) = conversation();
    let before = rows(&mut t, 80, 20);
    t.push(&answer(&words("late", 200)), now);
    t.scroll_by(-3);
    let after = rows(&mut t, 80, 20);
    assert_eq!(after[3..19], before[..16], "three lines up");
    assert_eq!(button_row(&after), Some(19));
}

/// A scroll inside the history that is blocks already turns no more of it into blocks.
#[test]
fn a_scroll_inside_what_is_laid_out_turns_no_more_history() {
    let events: Vec<AgentEvent> = (0..3000)
        .flat_map(|i| [user(&format!("entry {i}")), answer(&format!("reply {i}"))])
        .collect();
    let mut t = Transcript::new();
    t.load_history(events, Instant::now());
    rows(&mut t, 80, 20);
    let made = t.len();
    t.scroll_by(-300);
    assert_eq!(t.len(), made);
}

#[test]
fn the_button_fits_a_narrow_chat() {
    let label = |width: u16| {
        let (mut t, now) = conversation();
        rows(&mut t, width, 20);
        t.scroll_by(-30);
        rows(&mut t, width, 20);
        t.push(&answer("fresh"), now);
        rows(&mut t, width, 20)[19].clone()
    };
    assert_eq!(label(17), " new messages ↓", "one column is the scrollbar's");
    assert_eq!(label(16), "     new ↓");
    assert_eq!(label(8), " new ↓");
    assert_eq!(label(7), "  ↓", "in the middle of six columns");
}

/// One row is the chat's: a button would leave nothing to read.
#[test]
fn a_chat_of_one_row_shows_its_text_and_no_button() {
    let (mut t, now) = conversation();
    rows(&mut t, 80, 20);
    t.scroll_by(-30);
    rows(&mut t, 80, 20);
    t.push(&answer("fresh"), now);
    assert_eq!(button_row(&rows(&mut t, 80, 1)), None);
    assert_eq!(button_row(&rows(&mut t, 80, 2)), Some(1));
}

#[test]
fn a_page_under_the_button_skips_no_line() {
    let (mut t, now) = conversation();
    rows(&mut t, 80, 20);
    t.scroll_by(-60);
    rows(&mut t, 80, 20);
    t.push(&answer("fresh"), now);
    let before = rows(&mut t, 80, 20);
    t.page_down();
    let after = rows(&mut t, 80, 20);
    assert_eq!(
        after[0], before[18],
        "the last line above the button is the first of the next page"
    );
}
