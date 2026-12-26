//! The history of a resumed session, turned into blocks from the tail: the events of the older history wait as they came
//! in until the view needs them ([`Transcript::load_history`]), and a step of them is turned into blocks in front of the
//! blocks made so far ([`Transcript::prepend`]), which moves every block index the transcript keeps and the view stays on
//! its lines. A search turns all of it at once.
//!
//! What came before the last compaction is not even held as events: it stays in the session file, and the view reads it a
//! piece at a time from an [`OlderHistory`] when it scrolls up to it (or a search needs all of it). Back at the bottom the
//! pieces the screen no longer needs are dropped again ([`Transcript::release_older`]), so the memory does not grow back.

use std::collections::HashMap;
use std::mem::take;
use std::time::Instant;

use spidair_types::{AgentEvent, Message};

use super::block::{Block, Kind};
use super::{Scroll, Transcript};
use crate::theme::Token;

/// Events of older history turned into blocks per step, when the view comes near the top of the blocks made so far.
pub(super) const HISTORY_STEP: usize = 1024;

/// Screens of rows kept turned into blocks above the view, so a scroll up does not wait on the conversion of history.
const HISTORY_SCREENS: usize = 3;

/// The part of a resumed session's history that was not loaded with it: it stays where it is stored and is read a piece at
/// a time, newest first, when the view needs it. Positions are the source's own: a piece ends at one and starts at a
/// smaller one, and 0 is the start of the conversation.
pub trait OlderHistory: Send + std::fmt::Debug {
    /// The position the loaded history starts at (0: nothing is older).
    fn end(&self) -> usize;

    /// The piece that ends at position `end`. No tool result of a piece answers a call of another piece. The same `end`
    /// gives the same piece again.
    fn read_before(&mut self, end: usize) -> OlderPiece;
}

/// A piece of the history an [`OlderHistory`] stores.
#[derive(Debug, Default)]
pub struct OlderPiece {
    /// The position it starts at.
    pub start: usize,
    /// Its events, oldest first.
    pub events: Vec<AgentEvent>,
    /// The positions of it that could not be read (the file was cut, replaced or removed): the view says so in their place.
    pub missing: usize,
}

/// History turned into blocks, not yet in front of the others.
struct Piece {
    blocks: Vec<Block>,
    /// The block of each tool call id, counted from the piece's first.
    tools: HashMap<String, usize>,
    /// The blocks that still move (a call the history has no result of).
    live: Vec<usize>,
}

/// The older history of a transcript and the pieces of it that are blocks now.
#[derive(Debug)]
pub(super) struct Older {
    source: Box<dyn OlderHistory>,
    /// Where the history turned into blocks starts.
    at: usize,
    /// The pieces turned into blocks, the oldest last: where each ended, and how many blocks it made. Their blocks are the
    /// first ones of the transcript.
    pieces: Vec<(usize, usize)>,
}

impl Transcript {
    /// Applies the events of a resumed session's history, read at `now`.
    ///
    /// Before the first block, the events are kept as they are and only the rows the view needs become blocks (see
    /// [`Transcript::reveal_above`]): the first frame of a long session shows its tail without converting the rest. After
    /// a block exists, they are applied as new output, so their order is the order they came in.
    pub fn load_history(&mut self, events: Vec<AgentEvent>, now: Instant) {
        // A search open over the empty transcript counts what is pushed: the history then goes through the blocks too.
        if self.blocks.is_empty() && self.find.is_none() {
            self.now = now;
            self.pending.extend(events);
        } else {
            for ev in &events {
                self.push(ev, now);
            }
        }
    }

    /// Gives the transcript the history before what it was loaded with. It goes in front of every block.
    pub fn set_older(&mut self, source: Box<dyn OlderHistory>) {
        self.older = Some(Older {
            at: source.end(),
            source,
            pieces: Vec::new(),
        });
        // A search open already counts what it searches: the history is part of that.
        if self.find.is_some() {
            self.reveal_all();
        }
    }

    /// Whether history is left in the store, which a search has to read first (see [`Transcript::set_older`]).
    pub fn has_stored_history(&self) -> bool {
        self.older.as_ref().is_some_and(|older| older.at > 0)
    }

    /// Whether history is left that is not turned into blocks.
    pub(super) fn has_history(&self) -> bool {
        !self.pending.is_empty() || self.has_stored_history()
    }

    /// Turns the next older piece of history into blocks: of the events waiting, else read from the source.
    fn reveal_step(&mut self) {
        if !self.pending.is_empty() {
            self.prepend(HISTORY_STEP);
        } else if let Some(piece) = self.read_piece() {
            self.join_front(vec![piece]);
        }
    }

    /// Reads the next piece of the stored history into blocks of its own (see [`Transcript::join_front`]). What cannot be
    /// read is one notice in its place: the pieces nothing could be read of are taken together with the next one.
    fn read_piece(&mut self) -> Option<Piece> {
        let older = self.older.as_mut().filter(|older| older.at > 0)?;
        let end = older.at;
        let mut missing = 0;
        let events = loop {
            let from = older.at;
            let piece = older.source.read_before(from);
            // A source that does not move back would be read forever.
            older.at = piece.start.min(from - 1);
            missing += piece.missing;
            if older.at == 0 || piece.missing < from - older.at {
                break piece.events;
            }
        };
        let mut piece = self.blocks_of(&events);
        if missing > 0 {
            let kind = Kind::Notice(vec![unreadable(missing)], Token::Warning);
            piece.blocks.push(Block::new(kind));
        }
        if let Some(older) = self.older.as_mut() {
            older.pieces.push((end, piece.blocks.len()));
        }
        Some(piece)
    }

    /// Turns history into blocks until `rows` rows lie above the top row at `width` and `height` (or no history is left).
    pub(super) fn reveal_above(&mut self, width: u16, height: u16, rows: usize) {
        while self.has_history() {
            let top = self.top_row(width, height);
            if self.rows_above_upto(width, top, rows) >= rows {
                return;
            }
            self.reveal_step();
        }
    }

    /// Turns history into blocks until `rows` rows are laid out from the last block up (or no history is left).
    pub(super) fn reveal_below_top(&mut self, width: u16, rows: usize) {
        while self.has_history() {
            if self.rows_from_end(width, rows) >= rows {
                return;
            }
            self.reveal_step();
        }
    }

    /// Before a frame of `width` x `height`: at the bottom the stored history the screen does not need is dropped, and
    /// history is turned into blocks up to [`HISTORY_SCREENS`] screens above the view.
    pub(super) fn fit_history(&mut self, width: u16, height: u16) {
        let rows = usize::from(height) * HISTORY_SCREENS;
        // Laid out at the width the last frame drew at, so the history's layout is not made twice.
        let width = width - u16::from(self.bar && width > 1);
        self.release_older(width, height, rows);
        self.reveal_above(width, height, rows);
    }

    /// Drops the blocks of the oldest pieces read from the source, as long as `rows` rows stay above the screen without
    /// them. Only while the view follows the bottom and no search is open: what is scrolled to or searched stays.
    fn release_older(&mut self, width: u16, height: u16, rows: usize) {
        let read = self.older.as_ref().is_some_and(|older| !older.pieces.is_empty());
        if !read || self.scroll != Scroll::Tail || self.find.is_some() {
            return;
        }
        // The oldest block the rows above the screen need.
        let (mut needed, mut above) = self.tail_top(width, height);
        while above < rows {
            if needed == 0 {
                return;
            }
            needed -= 1;
            above += self.block_height(needed, width);
        }
        let Some(older) = self.older.as_mut() else {
            return;
        };
        let mut unneeded = 0;
        while let Some(&(end, blocks)) = older.pieces.last() {
            if unneeded + blocks > needed {
                break;
            }
            unneeded += blocks;
            older.at = end;
            older.pieces.pop();
        }
        if unneeded > 0 {
            self.drop_front(unneeded);
        }
    }

    /// Drops the first `k` blocks (the oldest history) and moves every block index the transcript keeps with them.
    fn drop_front(&mut self, k: usize) {
        self.blocks.drain(..k);
        self.blocks.shrink_to_fit();
        self.tools.retain(|_, i| *i >= k);
        for i in self.tools.values_mut() {
            *i -= k;
        }
        self.tools.shrink_to_fit();
        for i in &mut self.message {
            *i = i.and_then(|i| i.checked_sub(k));
        }
        self.wait = take(&mut self.wait).and_then(|(i, wait)| Some((i.checked_sub(k)?, wait)));
        self.live = take(&mut self.live)
            .into_iter()
            .filter_map(|i| i.checked_sub(k))
            .collect();
        // The last frame's rows are of blocks that moved: the next render lays the view out again.
        self.view = None;
        self.keys.clear();
        self.prepended -= k;
    }

    /// The rows of the blocks from the last one up, counted until `cap`.
    fn rows_from_end(&mut self, width: u16, cap: usize) -> usize {
        let mut have = 0;
        for i in (0..self.blocks.len()).rev() {
            if have >= cap {
                break;
            }
            have += self.block_height(i, width);
        }
        have
    }

    /// Turns all history into blocks: what needs the whole conversion (a search, the first line).
    pub(super) fn reveal_all(&mut self) {
        if !self.pending.is_empty() {
            self.prepend(self.pending.len());
        }
        // Joined in front once, so the blocks made before do not move once per piece.
        let pieces: Vec<Piece> = std::iter::from_fn(|| self.read_piece()).collect();
        if !pieces.is_empty() {
            self.join_front(pieces);
        }
    }

    /// Turns the newest `step` events of the history into blocks, before the existing ones. The cut moves back to a user
    /// message, so no tool call is split from its result. Every block index the transcript keeps moves with them, and the
    /// view stays on the same lines.
    pub(super) fn prepend(&mut self, step: usize) {
        let mut cut = self.pending.len().saturating_sub(step);
        while cut > 0 && !is_user_message(&self.pending[cut]) {
            cut -= 1;
        }
        let older = self.pending.split_off(cut);
        let piece = self.blocks_of(&older);
        self.join_front(vec![piece]);
        if self.pending.is_empty() {
            self.pending = Vec::new();
        }
    }

    /// Turns `events` into blocks apart from the ones there are.
    fn blocks_of(&mut self, events: &[AgentEvent]) -> Piece {
        let now = self.now;
        let blocks = take(&mut self.blocks);
        let tools = take(&mut self.tools);
        let message = take(&mut self.message);
        let live = take(&mut self.live);
        // Stored history holds no wait; the one that goes on now keeps its block.
        let wait = self.wait.take();
        // It goes in above, so it is no news.
        let news = self.news;
        for ev in events {
            self.push(ev, now);
        }
        self.news = news;
        let piece = Piece {
            blocks: take(&mut self.blocks),
            tools: take(&mut self.tools),
            live: take(&mut self.live),
        };
        self.blocks = blocks;
        self.tools = tools;
        self.message = message;
        self.live = live;
        self.wait = wait;
        piece
    }

    /// Puts the blocks of `pieces`, the newest first, in front of the blocks there are.
    fn join_front(&mut self, pieces: Vec<Piece>) {
        let k: usize = pieces.iter().map(|piece| piece.blocks.len()).sum();
        let mut blocks = Vec::with_capacity(k + self.blocks.len());
        let mut tools = HashMap::with_capacity(self.tools.len() + pieces.iter().map(|p| p.tools.len()).sum::<usize>());
        let mut live = Vec::new();
        for piece in pieces.into_iter().rev() {
            let at = blocks.len();
            // A call made again later keeps the newer block, the one results would still go to.
            tools.extend(piece.tools.into_iter().map(|(id, i)| (id, i + at)));
            live.extend(piece.live.into_iter().map(|i| i + at));
            blocks.extend(piece.blocks);
        }
        blocks.append(&mut self.blocks);
        tools.extend(take(&mut self.tools).into_iter().map(|(id, i)| (id, i + k)));
        live.extend(take(&mut self.live).into_iter().map(|i| i + k));
        self.blocks = blocks;
        self.tools = tools;
        self.live = live;
        for i in &mut self.message {
            *i = i.map(|i| i + k);
        }
        if let Some((block, _)) = &mut self.wait {
            *block += k;
        }
        self.scroll = match self.scroll {
            Scroll::At { block, line } => Scroll::At { block: block + k, line },
            Scroll::Tail => Scroll::Tail,
        };
        if let Some(place) = &mut self.place {
            place.block += k;
        }
        if let Some(view) = &mut self.view {
            view.top.0 += k;
        }
        for key in &mut self.keys {
            key.0 += k;
        }
        self.prepended += k;
    }
}

/// The line that stands for `missing` entries of the stored history that could not be read.
fn unreadable(missing: usize) -> String {
    let what = if missing == 1 {
        "1 older entry"
    } else {
        &format!("{missing} older entries")
    };
    format!("{what} could not be read from the session file and cannot be shown here.")
}

/// Whether `ev` is the end of a user message (the start of a turn: no tool result of an older turn follows it).
fn is_user_message(ev: &AgentEvent) -> bool {
    matches!(ev, AgentEvent::MessageEnd { message } if matches!(message.as_ref(), Message::User(_)))
}
