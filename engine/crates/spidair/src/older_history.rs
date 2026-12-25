//! The part of a resumed session's history the screen did not load: read from the session file a piece at a time when
//! the view scrolls up to it or a search reads all of it (see [`OlderHistory`]).

use spidair_session::{Entry, OlderEntries};
use spidair_tui::source::history_events;
use spidair_tui::transcript::{OlderHistory, OlderPiece};

use crate::cmd_session::omit_output;

/// The entries of the session before the ones a resume showed. All of them are before the context's start, so their tool
/// output is left out as the resume leaves it out.
#[derive(Debug)]
pub(crate) struct SessionHistory {
    entries: OlderEntries,
}

impl SessionHistory {
    pub(crate) fn new(entries: OlderEntries) -> Self {
        Self { entries }
    }
}

impl OlderHistory for SessionHistory {
    fn end(&self) -> usize {
        self.entries.len()
    }

    fn read_before(&mut self, end: usize) -> OlderPiece {
        let end = end.min(self.entries.len());
        let (start, entries) = self.entries.read_before(end);
        let mut events = Vec::new();
        // The reader leaves out a line that is no entry (the file was replaced) and ends where the file cannot be read.
        let mut missing = end - start;
        for entry in entries {
            missing = missing.saturating_sub(1);
            if let Entry::Message(mut entry) = entry {
                omit_output(&mut entry.message);
                history_events(entry.message, &mut events);
            }
        }
        OlderPiece { start, events, missing }
    }
}
