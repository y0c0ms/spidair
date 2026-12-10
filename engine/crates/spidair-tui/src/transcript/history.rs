//! The history of a resumed session, turned into blocks from the tail: the events of the older history wait as they came
//! in until the view needs them ([`Transcript::load_history`]), and a step of them is turned into blocks in front of the
//! blocks made so far ([`Transcript::prepend`]), which moves every block index the transcript keeps and the view stays on
//! its lines. A search turns all of it at once.

use std::mem::take;
use std::time::Instant;

use spidair_types::{AgentEvent, Message};

use super::{Scroll, Transcript};

/// Events of older history turned into blocks per step, when the view comes near the top of the blocks made so far.
pub(super) const HISTORY_STEP: usize = 1024;

/// Screens of rows kept turned into blocks above the view, so a scroll up does not wait on the conversion of history.
pub(super) const HISTORY_SCREENS: usize = 3;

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

    /// Turns history into blocks until `rows` rows lie above the top row at `width` and `height` (or no history is left).
    pub(super) fn reveal_above(&mut self, width: u16, height: u16, rows: usize) {
        while !self.pending.is_empty() {
            let top = self.top_row(width, height);
            if self.rows_above_upto(width, top, rows) >= rows {
                return;
            }
            self.prepend(HISTORY_STEP);
        }
    }

    /// Turns history into blocks until `rows` rows are laid out from the last block up (or no history is left).
    pub(super) fn reveal_below_top(&mut self, width: u16, rows: usize) {
        while !self.pending.is_empty() {
            if self.rows_from_end(width, rows) >= rows {
                return;
            }
            self.prepend(HISTORY_STEP);
        }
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
        let now = self.now;
        let blocks = take(&mut self.blocks);
        let tools = take(&mut self.tools);
        let message = take(&mut self.message);
        let live = take(&mut self.live);
        for ev in &older {
            self.push(ev, now);
        }
        let k = self.blocks.len();
        self.blocks.extend(blocks);
        self.tools.extend(tools.into_iter().map(|(id, i)| (id, i + k)));
        self.message = message.into_iter().map(|i| i.map(|i| i + k)).collect();
        self.live.extend(live.into_iter().map(|i| i + k));
        self.scroll = match self.scroll {
            Scroll::At { block, line } => Scroll::At { block: block + k, line },
            Scroll::Tail => Scroll::Tail,
        };
        if let Some(view) = &mut self.view {
            view.top.0 += k;
        }
        for key in &mut self.keys {
            key.0 += k;
        }
        self.prepended += k;
    }
}

/// Whether `ev` is the end of a user message (the start of a turn: no tool result of an older turn follows it).
fn is_user_message(ev: &AgentEvent) -> bool {
    matches!(ev, AgentEvent::MessageEnd { message } if matches!(message.as_ref(), Message::User(_)))
}
