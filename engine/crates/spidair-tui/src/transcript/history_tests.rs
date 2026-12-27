//! Tests of the history the view turns into blocks only when it needs it (see [`Transcript::load_history`]): the first frame
//! shows the tail, the top and a search reach the oldest entry, a prepend keeps the visible lines, and once everything is
//! revealed the rows equal the eager build's. The same for the history that stays where it is stored ([`OlderHistory`]),
//! which is dropped again at the bottom.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_types::{
    AgentEvent, AssistantMessage, ContentBlock, Message, RequestWait, StopReason, UserMessage, WaitReason,
};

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
        assert_eq!(texts(&t), texts(&reference), "seed {seed}");
        assert_eq!(
            total_rows(&mut t, 60),
            total_rows(&mut reference, 60),
            "seed {seed}: the rows after a full reveal differ from the eager build"
        );
    }
}

/// Turns a piece of the stored history holds.
const PIECE: usize = 100;

/// The first `turns` turns of [`session`], stored in pieces of [`PIECE`] turns; `reads` counts the pieces read. The events
/// of `lost` cannot be read.
#[derive(Debug)]
struct Stored {
    events: Vec<AgentEvent>,
    reads: Arc<AtomicUsize>,
    lost: Range<usize>,
}

impl OlderHistory for Stored {
    fn end(&self) -> usize {
        self.events.len()
    }

    fn read_before(&mut self, end: usize) -> OlderPiece {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let start = end.saturating_sub(2 * PIECE);
        let read: Vec<usize> = (start..end).filter(|i| !self.lost.contains(i)).collect();
        OlderPiece {
            start,
            missing: end - start - read.len(),
            events: read.into_iter().map(|i| self.events[i].clone()).collect(),
        }
    }
}

/// A transcript loaded as a resume after a compaction loads it: the last `shown` turns of the session, and the rest
/// stored. Returns it with the count of pieces read.
fn resumed(turns: usize, shown: usize) -> (Transcript, Arc<AtomicUsize>) {
    resumed_without(turns, shown, 0..0)
}

/// [`resumed`], with the stored events `lost` unreadable.
fn resumed_without(turns: usize, shown: usize, lost: Range<usize>) -> (Transcript, Arc<AtomicUsize>) {
    let mut events = session(turns);
    let tail = events.split_off(2 * (turns - shown));
    let reads = Arc::new(AtomicUsize::new(0));
    let mut t = Transcript::new();
    t.load_history(tail, Instant::now());
    t.set_older(Box::new(Stored {
        events,
        reads: Arc::clone(&reads),
        lost,
    }));
    (t, reads)
}

#[test]
fn the_first_frame_of_a_resume_reads_nothing_stored() {
    let (mut t, reads) = resumed(TURNS, 100);
    let shown = screen(&mut t, 60, 12);
    assert!(shown.contains(&format!("reply {}", 2 * TURNS - 1)), "{shown}");
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert!(!t.is_empty());
}

#[test]
fn paging_up_reads_the_stored_history_to_the_first_entry_and_the_bottom_drops_it() {
    let (mut t, reads) = resumed(TURNS, 20);
    screen(&mut t, 60, 12);
    let mut pages = 0;
    while !screen(&mut t, 60, 12).contains("entry 0: zebra") {
        t.page_up();
        pages += 1;
        assert!(
            pages < TURNS * 2,
            "paging up never reached the first entry:\n{}",
            screen(&mut t, 60, 12)
        );
    }
    let all = t.blocks.len();
    assert_eq!(all, 2 * TURNS, "every turn is on the way up, once");
    t.scroll_to_bottom();
    let shown = screen(&mut t, 60, 12);
    assert!(shown.contains(&format!("reply {}", 2 * TURNS - 1)), "{shown}");
    assert!(
        t.blocks.len() <= 2 * (20 + PIECE),
        "{} of {all} blocks kept",
        t.blocks.len()
    );
    // What was dropped is read again when it is scrolled to.
    let read = reads.load(Ordering::SeqCst);
    t.scroll_to_top();
    assert!(screen(&mut t, 60, 12).contains("entry 0: zebra"));
    assert!(reads.load(Ordering::SeqCst) > read);
}

#[test]
fn a_frame_at_the_bottom_does_not_read_the_same_piece_again_and_again() {
    let (mut t, reads) = resumed(TURNS, 2);
    screen(&mut t, 60, 12);
    let read = reads.load(Ordering::SeqCst);
    assert_eq!(read, 1, "a short tail is filled up from the store");
    for _ in 0..5 {
        screen(&mut t, 60, 12);
    }
    assert_eq!(reads.load(Ordering::SeqCst), read);
}

#[test]
fn a_search_reads_all_stored_history_and_closing_it_drops_it_again() {
    let (mut t, _) = resumed(TURNS, 100);
    screen(&mut t, 60, 12);
    t.find("zebra", Instant::now());
    assert_eq!(t.find_counts(), (1, 1));
    let shown = screen(&mut t, 60, 12);
    assert!(shown.contains("zebra"), "{shown}");
    t.find_clear();
    assert!(screen(&mut t, 60, 12).contains("zebra"), "the view stays on the match");
    assert_eq!(t.blocks.len(), 2 * TURNS, "scrolled up: nothing is dropped");
    t.scroll_to_bottom();
    screen(&mut t, 60, 12);
    assert!(t.blocks.len() < 2 * TURNS, "{} blocks kept", t.blocks.len());
}

#[test]
fn random_scrolls_and_resizes_with_stored_history_end_with_the_eager_rows() {
    let events = session(300);
    let seeds = if cfg!(debug_assertions) { 6 } else { 25 };
    for seed in 0..seeds {
        let mut rng = Lcg(seed);
        let (mut t, _) = resumed(300, 1 + usize::try_from(rng.next(120)).unwrap_or(0));
        let (mut width, mut height) = (60_u16, 12_u16);
        for _ in 0..300 {
            match rng.next(7) {
                0 => t.scroll_by(i32::try_from(rng.next(600)).unwrap_or(0) - 300),
                1 => t.page_up(),
                2 => t.page_down(),
                3 => {
                    width = 20 + u16::try_from(rng.next(70)).unwrap_or(0);
                    height = 3 + u16::try_from(rng.next(37)).unwrap_or(0);
                }
                4 if rng.next(8) == 0 => t.scroll_to_top(),
                5 => t.push(&answer(&format!("live {seed}")), Instant::now()),
                _ => t.scroll_to_bottom(),
            }
            screen(&mut t, width, height);
        }
        // At the bottom the older pieces are dropped, so the reveal below joins several of them at once.
        t.scroll_to_bottom();
        screen(&mut t, width, height);
        t.reveal_all();
        let live = t.blocks.len() - 2 * 300;
        let mut reference = eager(&events);
        for _ in 0..live {
            reference.push(&answer(&format!("live {seed}")), Instant::now());
        }
        assert_eq!(texts(&t), texts(&reference), "seed {seed}");
        assert_eq!(
            total_rows(&mut t, 60),
            total_rows(&mut reference, 60),
            "seed {seed}: the rows after a full reveal differ from the eager build"
        );
    }
}

/// The text of every block, oldest first.
fn texts(t: &Transcript) -> Vec<String> {
    let text = |block: &Block| {
        let mut text = String::new();
        block.search_text(&mut text, IconMode::Unicode);
        text
    };
    t.blocks.iter().map(text).collect()
}

/// The notice of a waiting request stays its own block when stored history is joined in front of it and dropped again: the
/// end of the wait changes that notice and nothing else.
#[test]
fn the_end_of_a_wait_changes_only_its_notice_after_stored_history_came_and_went() {
    let wait = RequestWait {
        reason: WaitReason::UsageLimit,
        attempt: 1,
        since: 0,
        next_try: 1,
        until: Some(1),
        window: Some("5-hour".into()),
        status: Some(429),
        message: "used up".into(),
    };
    let end = AgentEvent::RequestWaitEnd {
        resumed: true,
        waited_ms: 60_000,
    };
    // The wait ends at the bottom again (`true`), or while the view is still at the top.
    for back in [true, false] {
        let (mut t, _) = resumed(TURNS, 20);
        screen(&mut t, 60, 12);
        t.push(&AgentEvent::RequestWait { wait: wait.clone() }, Instant::now());
        t.push(&user("typed while it waits"), Instant::now());
        t.scroll_to_top();
        assert!(screen(&mut t, 60, 12).contains("entry 0: zebra"));
        if back {
            t.scroll_to_bottom();
            screen(&mut t, 60, 12);
            assert!(t.blocks.len() < 2 * TURNS, "the stored history was dropped");
        }
        let before = texts(&t);
        // A check before the reset that is refused too changes the same notice.
        let again = RequestWait {
            attempt: 2,
            message: "still used up".into(),
            ..wait.clone()
        };
        t.push(&AgentEvent::RequestWait { wait: again }, Instant::now());
        assert_eq!(t.blocks.len(), before.len(), "no second notice");
        t.push(&end, Instant::now());
        let after = texts(&t);
        assert_eq!(after.len(), before.len());
        let changed: Vec<usize> = (0..after.len()).filter(|&i| before[i] != after[i]).collect();
        assert_eq!(changed, [before.len() - 2], "back at the bottom: {back}");
        assert!(before[changed[0]].contains("5-hour usage limit reached"), "{before:?}");
    }
}

/// Stored history that cannot be read is one line where it was, however many pieces it spans, and what is older than it
/// is still read.
#[test]
fn older_history_that_cannot_be_read_is_told_in_one_line_in_its_place() {
    let notices = |t: &Transcript| -> Vec<(usize, String)> {
        let all = texts(t).into_iter().enumerate();
        all.filter(|(_, text)| text.contains("could not be read")).collect()
    };
    // Three pieces of 200 events and a half are lost, in the middle.
    let (mut t, _) = resumed_without(TURNS, 100, 1100..1800);
    screen(&mut t, 60, 12);
    assert!(notices(&t).is_empty(), "nothing is said before it is needed");
    t.scroll_to_top();
    assert!(screen(&mut t, 60, 12).contains("entry 0: zebra"));
    assert_eq!(t.blocks.len(), 2 * TURNS - 700 + 1);
    let told = notices(&t);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, 1100, "in the place of what is missing");
    assert_eq!(
        told[0].1,
        "700 older entries could not be read from the session file and cannot be shown here."
    );
    // The whole store is gone.
    let (mut t, _) = resumed_without(300, 100, 0..400);
    t.scroll_to_top();
    let shown = screen(&mut t, 100, 12);
    assert!(shown.contains("400 older entries could not be read"), "{shown}");
    assert_eq!(notices(&t).len(), 1);
    // Back at the bottom it goes with the history, and comes again.
    t.scroll_to_bottom();
    screen(&mut t, 100, 12);
    assert_eq!(notices(&t).len(), 0);
    t.scroll_to_top();
    screen(&mut t, 100, 12);
    assert_eq!(notices(&t).len(), 1);
}
