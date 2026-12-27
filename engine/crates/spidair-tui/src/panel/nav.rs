//! The scroll of the run tree: it keeps the selected row on screen (Node's `extensions/subagents-tree/rail.ts:391-396`).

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
