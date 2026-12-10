//! The keyboard moves of the run tree: the selection steps through the visible rows (no wrap), a run's workers
//! collapse or expand, and the tree scrolls to keep the selected row on screen (Node's `moveSelection` and the space
//! toggle, `extensions/subagents-tree/rail.ts:391-396` and `406-410`). The app calls these only while the panel has
//! the keyboard focus.

use super::{RunPanel, State};

impl RunPanel {
    /// Selects the visible run `delta` rows from the selected one, clamped to the first and the last row. Pins the
    /// selection as a click does. True when the selection changed.
    pub(crate) fn step_selection(&mut self, delta: isize) -> bool {
        self.st.step_selection(delta)
    }
}

impl State {
    fn step_selection(&mut self, delta: isize) -> bool {
        let next = {
            let rows = self.rows();
            let Some(at) = rows
                .iter()
                .position(|r| Some(r.node.id.as_str()) == self.selected.as_deref())
            else {
                return false;
            };
            let last = rows.len().saturating_sub(1);
            rows[at.saturating_add_signed(delta).min(last)].node.id.clone()
        };
        if self.selected.as_deref() == Some(next.as_str()) {
            return false;
        }
        self.log_back = 0;
        self.selected = Some(next);
        self.pinned = true;
        self.follow = true;
        true
    }
}

/// The first row of a tree `height` rows high that shows row `at`, from the first row `scroll` shows: a row above the
/// window scrolls it up to the row, one below scrolls it down until the row is the last shown.
#[must_use]
pub(super) fn follow(scroll: usize, at: usize, height: usize) -> usize {
    if at < scroll {
        at
    } else if height > 0 && at >= scroll + height {
        at + 1 - height
    } else {
        scroll
    }
}

#[cfg(test)]
mod tests {
    use super::follow;

    #[test]
    fn a_row_out_of_the_window_scrolls_it_into_view() {
        assert_eq!(follow(5, 2, 4), 2, "above the window: the row is the first shown");
        assert_eq!(follow(0, 6, 4), 3, "below the window: the row is the last shown");
        assert_eq!(follow(2, 3, 4), 2, "inside the window: no scroll");
        assert_eq!(follow(2, 3, 0), 2, "no height: no scroll");
    }
}
