//! Tests of the history the view turns into blocks only when it needs it (see [`Transcript::load_history`]): the first frame
//! shows the tail, the top and a search reach the oldest entry, a prepend keeps the visible lines, and once everything is
//! revealed the rows equal the eager build's.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};

use super::history::HISTORY_STEP;
use super::*;
use crate::component::Component;

/// Turns of the fixture session: a prompt and an answer each.
const TURNS: usize = 1500;

/// A prompt block's event.
fn user(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

/// An answer block's event.
fn answer(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        })),
    }
}

/// The session's events: `entry N` prompts and `reply N` answers; the oldest prompt also carries the word `zebra`.
fn session(turns: usize) -> Vec<AgentEvent> {
    (0..turns)
        .flat_map(|i| {
            let prompt = if i == 0 {
                "entry 0: zebra".to_owned()
            } else {
                format!("entry {}", 2 * i)
            };
            [user(&prompt), answer(&format!("reply {}", 2 * i + 1))]
        })
        .collect()
}

/// The transcript as the eager build makes it: every event pushed at once.
fn eager(events: &[AgentEvent]) -> Transcript {
    let now = Instant::now();
    let mut t = Transcript::new();
    for ev in events {
        t.push(ev, now);
    }
    t
}

/// The transcript as a resume makes it: the history loaded, nothing rendered yet.
fn lazy(events: &[AgentEvent]) -> Transcript {
    let mut t = Transcript::new();
    t.load_history(events.to_vec(), Instant::now());
    t
}

/// The transcript drawn at `width` x `height`, trailing blanks trimmed.
fn screen(transcript: &mut Transcript, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    transcript.render(area, &mut buf, &Theme::default());
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rows of every block at `width`, laying them all out.
fn total_rows(transcript: &mut Transcript, width: u16) -> usize {
    (0..transcript.blocks.len())
        .map(|i| transcript.block_height(i, width))
        .sum()
}

/// A small deterministic generator for the random operations (no seed dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[test]
fn the_first_frame_shows_the_tail_and_leaves_the_older_history_unconverted() {
    let events = session(TURNS);
    let mut t = lazy(&events);
    let shown = screen(&mut t, 60, 12);
    assert!(shown.contains(&format!("reply {}", 2 * TURNS - 1)), "{shown}");
    assert!(!t.pending.is_empty(), "the older history is still events");
    assert!(t.blocks.len() < 2 * TURNS, "{} blocks converted", t.blocks.len());
}

#[test]
fn scrolling_to_the_top_shows_the_first_entry() {
    let mut t = lazy(&session(TURNS));
    screen(&mut t, 60, 12);
    t.scroll_to_top();
    assert!(screen(&mut t, 60, 12).contains("entry 0: zebra"));
}

#[test]
fn paging_up_reaches_the_first_entry() {
    let mut t = lazy(&session(TURNS));
    screen(&mut t, 60, 12);
    for _ in 0..TURNS {
        if screen(&mut t, 60, 12).contains("entry 0: zebra") {
            return;
        }
        t.page_up();
    }
    panic!("paging up never reached the first entry:\n{}", screen(&mut t, 60, 12));
}

#[test]
fn a_search_finds_a_term_only_the_oldest_entry_has() {
    let mut t = lazy(&session(TURNS));
    screen(&mut t, 60, 12);
    t.find("zebra", Instant::now());
    let shown = screen(&mut t, 60, 12);
    assert!(shown.contains("zebra"), "{shown}");
}

#[test]
fn each_prepend_keeps_the_visible_lines() {
    let mut t = lazy(&session(TURNS));
    screen(&mut t, 60, 12);
    t.scroll_by(-40);
    while !t.pending.is_empty() {
        let before = screen(&mut t, 60, 12);
        t.prepend(HISTORY_STEP);
        assert_eq!(before, screen(&mut t, 60, 12), "a prepend moved the visible lines");
    }
}

#[test]
fn random_scrolls_and_resizes_never_panic_and_end_with_the_eager_rows() {
    let events = session(300);
    // Debug builds on a slow CPU take over a minute for 25 seeds (the test's limit is 60 s): six seeds there, 25 in release.
    let seeds = if cfg!(debug_assertions) { 6 } else { 25 };
    for seed in 0..seeds {
        let mut rng = Lcg(seed);
        let mut t = lazy(&events);
        let (mut width, mut height) = (60_u16, 12_u16);
        for _ in 0..300 {
            match rng.next(6) {
                0 => t.scroll_by(i32::try_from(rng.next(600)).unwrap_or(0) - 300),
                1 => t.page_up(),
                2 => t.page_down(),
                3 => {
                    width = 20 + u16::try_from(rng.next(70)).unwrap_or(0);
                    height = 3 + u16::try_from(rng.next(37)).unwrap_or(0);
                }
                4 => t.scroll_to_top(),
                _ => t.scroll_to_bottom(),
            }
            screen(&mut t, width, height);
        }
        t.reveal_all();
        let mut reference = eager(&events);
        assert_eq!(t.blocks.len(), reference.blocks.len(), "seed {seed}");
        assert_eq!(
            total_rows(&mut t, 60),
            total_rows(&mut reference, 60),
            "seed {seed}: the rows after a full reveal differ from the eager build"
        );
    }
}
