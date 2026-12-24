//! The edit pane's half of the find bar: the matches in the open file's buffer, the current one, and the cursor and
//! selection on it.
//!
//! The bar itself is [`crate::find`]'s; the app routes its query here while the pane has the keys (see
//! [`App::open_find`](crate::app::App)). The search is over the buffer as it is now, unsaved edits included, and it is
//! counted again whenever the buffer changed ([`Area::generation`](crate::editor::Area::generation)), so typing in the pane moves the matches under an
//! open bar.

use super::EditView;
use crate::find::Query;

/// The find bar's search of the pane's buffer.
pub(super) struct Searching {
    pub(super) query: Query,
    /// Every match, in buffer order: the line (0-based), and the match's byte range in that line.
    pub(super) hits: Vec<(usize, usize, usize)>,
    /// The match the counter and the selection show, as an index into `hits`.
    pub(super) current: usize,
    /// The generation of the text the hits were counted on; the buffer changed since when it moved.
    pub(super) generation: u64,
}

impl EditView {
    /// Searches the buffer for `query` (empty: ends the search): every match in the open file, the first one current,
    /// with the cursor and the selection on it. Before the bytes arrive there is nothing to search, and the bar shows
    /// no match until they have.
    pub fn find(&mut self, query: &str) {
        let Some(query) = Query::new(query) else {
            self.find = None;
            return;
        };
        let current = self.find.as_ref().map_or(0, |searching| searching.current);
        self.find = Some(Searching {
            query,
            hits: Vec::new(),
            current,
            generation: u64::MAX,
        });
        self.recount_finds();
        self.select_current();
    }

    /// Ends the search; the selection stays where it was.
    pub fn find_clear(&mut self) {
        self.find = None;
    }

    /// The next (`forward`) or previous match, wrapping, with the cursor and the selection on it.
    pub fn find_step(&mut self, forward: bool) {
        let Some(searching) = self.find.as_mut() else {
            return;
        };
        let total = searching.hits.len();
        if total == 0 {
            return;
        }
        searching.current = if forward {
            (searching.current + 1) % total
        } else {
            (searching.current + total - 1) % total
        };
        self.select_current();
    }

    /// The counter the bar shows: the current match (1-based; 0 when there is none) and how many there are. A buffer
    /// that changed since the last count is counted again first.
    pub fn find_counts(&mut self) -> (usize, usize) {
        if self.recount_finds() {
            self.select_current();
        }
        let Some(searching) = self.find.as_ref() else {
            return (0, 0);
        };
        let total = searching.hits.len();
        (if total == 0 { 0 } else { searching.current + 1 }, total)
    }

    /// Counts the query's matches again when the buffer changed since they were counted; true when it counted.
    fn recount_finds(&mut self) -> bool {
        let Self { area, find, .. } = self;
        let Some(searching) = find.as_mut() else {
            return false;
        };
        let Some(area) = area.as_ref() else {
            searching.hits.clear();
            return false;
        };
        let generation = area.generation();
        if searching.generation == generation {
            return false;
        }
        searching.generation = generation;
        searching.hits.clear();
        let text = area.text();
        for (line, row) in text.split('\n').enumerate() {
            searching
                .hits
                .extend(searching.query.hits(row).map(|hit| (line, hit.start, hit.end)));
        }
        if searching.current >= searching.hits.len() {
            searching.current = 0;
        }
        true
    }

    /// Puts the cursor, and the selection, on the current match.
    fn select_current(&mut self) {
        let Some(&(line, start, end)) = self.find.as_ref().and_then(|s| s.hits.get(s.current)) else {
            return;
        };
        if let Some(area) = &mut self.area {
            area.select_span(line, start, end);
        }
    }
}
