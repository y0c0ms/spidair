//! The find bar over the transcript: the matches of the bar's query in the blocks' texts, the current one, the jump
//! to it and the highlights of a frame.
//!
//! The bar itself is [`crate::find`]'s and the app routes its keys (see [`App::open_find`](crate::app::App)); this
//! module is what the transcript does for it. A search reads each block's text ([`Block::search_text`](crate::transcript::block::Block::search_text) — the whole
//! output of a call, collapsed or not) and never lays a block out to count, so a long history costs one walk of its
//! text; only the block holding the current match is laid out, to find the row to scroll to. A frame highlights the
//! rows of the blocks with a match by searching those rows again, so it reads the screen and not the history.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

use super::block::Ctx;
use super::{FIND_RECHECK, Scroll, Transcript, line_text};
use crate::find::Query;
use crate::text;
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// What the find bar found in this transcript (see [`Transcript::find`]).
pub(super) struct Finds {
    pub(super) query: Query,
    /// Every match in block order: the block, and which occurrence inside that block's text it is (0-based).
    pub(super) hits: Vec<(usize, usize)>,
    /// The match the counter and the jump show, as an index into `hits`.
    pub(super) current: usize,
    /// The layout row the current match is on, once laid out: the block, the row, and the occurrence on that row.
    pub(super) at: Option<(usize, usize, usize)>,
    /// Whether each block has a match, indexed like `blocks`: a frame highlights the rows of the marked blocks only.
    pub(super) marked: Vec<bool>,
    /// The block whose collapsed output is drawn in full while its match is current.
    pub(super) widened: Option<usize>,
    /// New blocks or streamed text since the matches were counted.
    pub(super) stale: bool,
    /// When the matches are counted again (at most once per [`FIND_RECHECK`]).
    pub(super) due: Instant,
}

impl Transcript {
    /// Searches the transcript for `query` (empty: ends the search): the matches of every block's text, the match that
    /// was current still current where the new count has one, and the view scrolled to it. Blocks are counted as text,
    /// so the output of a collapsed call counts too, and no block is laid out but the one holding the current match; the
    /// latter is drawn with its output in full while it is current (see [`Transcript::find_step`]).
    pub fn find(&mut self, query: &str, now: Instant) {
        self.now = now;
        let Some(query) = Query::new(query) else {
            self.find_clear();
            return;
        };
        // A search counts every block, so the history it has not turned into blocks yet is turned now.
        self.reveal_all();
        let current = self.find.as_ref().map_or(0, |finds| finds.current);
        self.find = Some(Finds {
            query,
            hits: Vec::new(),
            current,
            at: None,
            marked: Vec::new(),
            widened: None,
            stale: true,
            due: now,
        });
        self.recount(now);
        self.show_current();
    }

    /// Ends the search: the highlights and the widened block go, the view stays where it is.
    pub fn find_clear(&mut self) {
        self.find = None;
    }

    /// The next (`forward`) or previous match, wrapping, and the view scrolled to it.
    pub fn find_step(&mut self, forward: bool) {
        let Some(finds) = self.find.as_mut() else {
            return;
        };
        let total = finds.hits.len();
        if total == 0 {
            return;
        }
        finds.current = if forward {
            (finds.current + 1) % total
        } else {
            (finds.current + total - 1) % total
        };
        self.show_current();
    }

    /// The counter the bar shows: the current match (1-based; 0 when there is none) and how many matches there are.
    /// New output is counted first when the recheck is due.
    pub fn find_counts(&mut self) -> (usize, usize) {
        self.find_recheck();
        let Some(finds) = self.find.as_ref() else {
            return (0, 0);
        };
        let total = finds.hits.len();
        (if total == 0 { 0 } else { finds.current + 1 }, total)
    }

    /// New content arrived: the matches are counted again at the next recheck.
    pub(super) fn find_stale(&mut self) {
        if let Some(finds) = self.find.as_mut() {
            finds.stale = true;
        }
    }

    /// Counts again when new content arrived and [`FIND_RECHECK`] has passed since the last count.
    pub(super) fn find_recheck(&mut self) {
        if !self
            .find
            .as_ref()
            .is_some_and(|finds| finds.stale && self.now >= finds.due)
        {
            return;
        }
        let now = self.now;
        self.recount(now);
        self.locate_current();
    }

    /// When the finds count again after new content (`None` while they are current).
    pub(super) fn find_deadline(&self) -> Option<Instant> {
        self.find.as_ref().filter(|finds| finds.stale).map(|finds| finds.due)
    }

    /// Counts the query's matches again, block by block, over the blocks' texts: the whole output of a call whether it
    /// is drawn collapsed or not. Nothing is laid out here, so a long history costs one walk of its text.
    pub(super) fn recount(&mut self, now: Instant) {
        let Self {
            find,
            blocks,
            thinking_style,
            ..
        } = self;
        let Some(finds) = find.as_mut() else {
            return;
        };
        finds.hits.clear();
        finds.marked.clear();
        let mut text = String::new();
        for (i, block) in blocks.iter().enumerate() {
            text.clear();
            block.search_text(&mut text, thinking_style.icons);
            let count = finds.query.count(&text);
            finds.hits.extend((0..count).map(|nth| (i, nth)));
            finds.marked.push(count > 0);
        }
        finds.stale = false;
        finds.due = now + FIND_RECHECK;
        if finds.current >= finds.hits.len() {
            finds.current = 0;
        }
    }

    /// The block whose collapsed output the current match widens.
    pub(super) fn widened(&self, block: usize) -> bool {
        self.find.as_ref().is_some_and(|finds| finds.widened == Some(block))
    }

    /// Finds the row the current match is on in its block's layout (widening that block), and records it in
    /// [`Finds::at`]. Nothing is scrolled: this also runs when new output only added matches below the current one.
    pub(super) fn locate_current(&mut self) {
        let found = self.find.as_ref().and_then(|finds| {
            let &(block, nth) = finds.hits.get(finds.current)?;
            Some((block, nth, finds.query.clone()))
        });
        let Some((block, nth, query)) = found else {
            if let Some(finds) = self.find.as_mut() {
                finds.at = None;
                finds.widened = None;
            }
            return;
        };
        if let Some(finds) = self.find.as_mut() {
            finds.widened = Some(block);
            finds.at = None;
        }
        // No frame yet, so no width to place the match at: the first render places it (see [`Transcript::render`]).
        if self.view.is_none() {
            return;
        }
        // A match the row does not draw (a cut argument, a word the wrap split) still jumps to its block.
        let at = self.match_row(block, nth, &query);
        if let Some(finds) = self.find.as_mut() {
            finds.at = Some(at.map_or((block, 0, 0), |(line, occurrence)| (block, line, occurrence)));
        }
    }

    /// The row of the `nth` occurrence of `query` in the layout of `block`, and the occurrence's index in that row:
    /// the row to scroll to, and the match to draw stronger.
    fn match_row(&mut self, block: usize, nth: usize, query: &Query) -> Option<(usize, usize)> {
        let view = self.view?;
        let ctx = Ctx {
            theme: &self.theme,
            width: view.width,
            diagram_cap: self.diagram_cap,
            now: self.now,
            show_thinking: self.show_thinking,
            thinking_label: self.thinking_label.as_deref(),
            thinking_style: self.thinking_style,
            tools_expanded: self.tools_expanded || self.find.is_some(),
            cap: super::view::expanded_cap(self.find.is_some()),
            stop_armed: self.stop_armed,
        };
        let mut seen = 0;
        for (line, text) in self.blocks[block].lines(&ctx).iter().map(line_text).enumerate() {
            let count = query.count(&text);
            if seen + count > nth {
                return Some((line, nth - seen));
            }
            seen += count;
        }
        None
    }

    /// [`Transcript::locate_current`], then the view scrolled so the match is on screen (mid-row where it can be).
    fn show_current(&mut self) {
        self.locate_current();
        let (Some((block, line, _)), Some(view)) = (self.find.as_ref().and_then(|finds| finds.at), self.view) else {
            return;
        };
        self.scroll = Scroll::At {
            block,
            line: line.saturating_sub(usize::from(view.height / 2)),
        };
    }
}
/// Colours every occurrence of `query` in the drawn row `line` with the theme's match colours, and the `lit`th one —
/// the current match — bolder. A match the wrap split over two rows is not found in either; the whole block's text is
/// what the counter counted.
pub(super) fn paint_hits(
    buf: &mut Buffer,
    row: Rect,
    line: &Line<'_>,
    query: &Query,
    lit: Option<usize>,
    theme: &Theme,
) {
    let text = line_text(line);
    let base = Style::new()
        .bg(theme.color(Token::SearchMatchBg))
        .fg(theme.color(Token::SearchMatchText));
    let strong = base.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    for (n, hit) in query.hits(&text).enumerate() {
        let (Ok(x), Ok(width)) = (
            u16::try_from(text::width(slice_or_empty(&text, ..hit.start))),
            u16::try_from(text::width(slice_or_empty(&text, hit.start..hit.end))),
        ) else {
            continue;
        };
        if x >= row.width || width == 0 {
            continue;
        }
        let style = if lit == Some(n) { strong } else { base };
        buf.set_style(Rect::new(row.x + x, row.y, width.min(row.width - x), 1), style);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;
    use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};

    use super::*;
    use crate::component::Component;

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

    /// The counter counts every match in every block, and the steps wrap both ways.
    #[test]
    fn the_counter_counts_every_block_and_the_steps_wrap() {
        let mut transcript = Transcript::new();
        let now = Instant::now();
        for text in ["one alpha", "beta and alpha", "alpha three"] {
            transcript.push(&user(text), now);
        }
        transcript.find("alpha", now);
        assert_eq!(transcript.find_counts(), (1, 3));
        transcript.find_step(true);
        assert_eq!(transcript.find_counts(), (2, 3));
        transcript.find_step(true);
        transcript.find_step(true);
        assert_eq!(transcript.find_counts(), (1, 3), "the next match wraps");
        transcript.find_step(false);
        assert_eq!(transcript.find_counts(), (3, 3), "the previous one wraps back");
        // Smart case: the uppercase query finds nothing here, and an empty query ends the search.
        transcript.find("Alpha", now);
        assert_eq!(transcript.find_counts(), (0, 0));
        transcript.find("", now);
        assert_eq!(transcript.find_counts(), (0, 0));
    }

    /// Blocks that arrive while the bar is open count at the next recheck, not on the frame that adds them.
    #[test]
    fn new_blocks_are_counted_at_the_next_recheck() {
        let mut transcript = Transcript::new();
        let start = Instant::now();
        transcript.push(&user("the needle"), start);
        transcript.find("needle", start);
        assert_eq!(transcript.find_counts(), (1, 1));
        transcript.push(&answer("one more needle"), start + Duration::from_millis(5));
        assert_eq!(transcript.find_counts(), (1, 1), "not before the recheck");
        transcript.tick(start + FIND_RECHECK + Duration::from_millis(1));
        assert_eq!(transcript.find_counts(), (1, 2));
    }

    /// The view scrolls to the match of a long history, which is laid out only as far as the jump needs.
    #[test]
    fn the_view_scrolls_to_the_match() {
        let mut transcript = Transcript::new();
        let now = Instant::now();
        for n in 0..60 {
            transcript.push(&user(&format!("line {n} of the history")), now);
        }
        transcript.push(&user("the needle block"), now);
        for n in 0..5 {
            transcript.push(&user(&format!("after {n}")), now);
        }
        let tail = screen(&mut transcript, 60, 10);
        assert!(tail.contains("after 4"), "the tail before the search:\n{tail}");
        transcript.find("needle", now);
        let shown = screen(&mut transcript, 60, 10);
        assert!(shown.contains("needle block"), "scrolled to the match:\n{shown}");
        transcript.find_clear();
        let cleared = screen(&mut transcript, 60, 10);
        assert!(cleared.contains("needle block"), "the view stays:\n{cleared}");
    }

    /// Every match of the open bar is highlighted, and the current one is underlined as well.
    #[test]
    fn the_current_match_is_drawn_stronger() {
        let mut transcript = Transcript::new();
        let now = Instant::now();
        transcript.push(&user("one needle"), now);
        transcript.push(&answer("two needle"), now);
        let (width, height) = (40u16, 12u16);
        let _ = screen(&mut transcript, width, height);
        transcript.find("needle", now);
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        transcript.render(area, &mut buf, &Theme::default());
        let underlined: Vec<(u16, u16)> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| buf[(x, y)].modifier.contains(Modifier::UNDERLINED))
            .collect();
        let highlighted: Vec<(u16, u16)> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| buf[(x, y)].bg == Theme::default().color(Token::SearchMatchBg))
            .collect();
        assert_eq!(highlighted.len(), 12, "seven letters twice: {highlighted:?}");
        assert_eq!(underlined.len(), 6, "the first match only: {underlined:?}");
        for &(_, y) in &underlined {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            assert!(row.contains("one needle"), "the current match is underlined: {row:?}");
        }
    }

    /// The brief's measurement: the first highlight of a 240k-token session (about 1 MB of history). Reported with
    /// `--nocapture`; the bound is the point — a search that laid every block out to find the block to scroll to would
    /// not pass it.
    #[test]
    fn the_first_highlight_of_a_large_session_is_quick() {
        let mut transcript = Transcript::new();
        let now = Instant::now();
        let line = "the quick brown fox jumps over the lazy dog, again and again, with words to fill a row";
        for n in 0..4000 {
            transcript.push(&user(&format!("block {n}: {line} {line}")), now);
        }
        transcript.push(&user("the needle is at the end of the session"), now);
        let _ = screen(&mut transcript, 120, 40);
        let start = Instant::now();
        transcript.find("needle", now);
        let shown = screen(&mut transcript, 120, 40);
        let took = start.elapsed();
        println!(
            "first highlight over {} blocks ({} bytes): {took:?}",
            transcript.len(),
            4000 * format!("block: {line} {line}").len()
        );
        assert!(shown.contains("needle"), "the match is on screen:\n{shown}");
        assert!(took < Duration::from_secs(2), "first highlight took {took:?}");
    }
}
