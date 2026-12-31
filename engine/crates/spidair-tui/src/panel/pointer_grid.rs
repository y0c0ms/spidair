//! Where in its cell the mouse is, on a system whose terminals report only the cell (Windows).
//!
//! The system tells the pointer's pixel on the screen, but nobody tells where the terminal's cells are there. Each time the pointer
//! rests, its cell and its pixel together say a little more about that: the cell must contain the pixel. After a few rests the place
//! is known to a pixel or two. Until then the answer is no worse than the middle of the cell.

/// The sizes a cell can have, in pixels.
const LEAST: i32 = 4;
const SIZES: usize = 61;

/// The columns, or the rows, on the screen: for each size a cell may have, where the first one can start.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Axis {
    starts: [Option<(i32, i32)>; SIZES],
}

impl Default for Axis {
    fn default() -> Self {
        Self {
            starts: [Some((i32::MIN, i32::MAX)); SIZES],
        }
    }
}

impl Axis {
    /// The pointer rests at pixel `at`, in cell `cell`.
    fn learn(&mut self, cell: u16, at: i32) {
        let before = self.clone();
        for (size, start) in (LEAST..).zip(&mut self.starts) {
            // The cell starts at or before the pixel and ends after it.
            let last = at - i32::from(cell) * size;
            *start = start
                .map(|(from, to)| (from.max(last - size + 1), to.min(last)))
                .filter(|(from, to)| from <= to);
        }
        if self.starts.iter().all(Option::is_none) && before != Self::default() {
            // The window has moved, or its font changed.
            *self = Self::default();
            self.learn(cell, at);
        }
    }

    /// Where pixel `at` is, in cells, for a cell the terminal says is `told` pixels large; within `cell`.
    fn place(&self, cell: u16, at: i32, told: u16) -> f32 {
        let known = (LEAST..)
            .zip(&self.starts)
            .filter_map(|(size, start)| Some((size, (*start)?)));
        let nearest = known.min_by_key(|(size, _)| size.abs_diff(told.into()));
        let first = f32::from(cell);
        let Some((size, (from, to))) = nearest.filter(|(_, (from, _))| *from > i32::MIN) else {
            return first + 0.5;
        };
        #[expect(clippy::cast_precision_loss, reason = "pixels of a screen")]
        let (offset, size) = ((at - from + at - to) as f32 / 2.0, size as f32);
        (offset / size).clamp(first, first + 0.99)
    }
}

/// See the [module docs](self).
#[derive(Debug, Default)]
pub(crate) struct PointerGrid {
    columns: Axis,
    rows: Axis,
    /// The last reported cell and the pointer's pixel then.
    last: Option<((u16, u16), (i32, i32))>,
}

impl PointerGrid {
    /// The mouse was reported in `cell` while the pointer is at `at`: its place in cells, for cells the terminal says are `told`
    /// pixels large.
    pub(crate) fn moved(&mut self, cell: (u16, u16), at: (i32, i32), told: (u16, u16)) -> (f32, f32) {
        self.rested(at);
        self.last = Some((cell, at));
        (
            self.columns.place(cell.0, at.0, told.0),
            self.rows.place(cell.1, at.1, told.1),
        )
    }

    /// The pointer is at `at` now. When it is where it was at the last report, that report is about this pixel: a report can be
    /// late, and a pointer that moves is elsewhere already.
    pub(crate) fn rested(&mut self, at: (i32, i32)) {
        if let Some((cell, _)) = self.last.take_if(|(_, then)| *then == at) {
            self.columns.learn(cell.0, at.0);
            self.rows.learn(cell.1, at.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal's text: its corner on the screen and its cell.
    struct Text {
        corner: (i32, i32),
        cell: (i32, i32),
    }

    impl Text {
        fn cell(&self, at: (i32, i32)) -> (u16, u16) {
            let along = |at: i32, start: i32, size: i32| u16::try_from((at - start) / size).unwrap();
            (
                along(at.0, self.corner.0, self.cell.0),
                along(at.1, self.corner.1, self.cell.1),
            )
        }

        /// How far the answer is from the pixel, in pixels, after the pointer rested at `rests`.
        fn error(&self, grid: &mut PointerGrid, told: (u16, u16), rests: &[(i32, i32)], at: (i32, i32)) -> (f32, f32) {
            for rest in rests {
                grid.moved(self.cell(*rest), *rest, told);
                grid.rested(*rest);
            }
            let (column, row) = grid.moved(self.cell(at), at, told);
            #[expect(clippy::cast_precision_loss, reason = "a few hundred pixels")]
            let off = |cells: f32, size: i32, at: i32, start: i32| (cells * size as f32 - (at - start) as f32).abs();
            (
                off(column, self.cell.0, at.0, self.corner.0),
                off(row, self.cell.1, at.1, self.corner.1),
            )
        }
    }

    const RESTS: [(i32, i32); 8] = [
        (803, 311),
        (1160, 702),
        (951, 455),
        (1307, 268),
        (888, 639),
        (1042, 533),
        (1219, 390),
        (1111, 811),
    ];

    #[test]
    fn a_few_rests_tell_the_pixel() {
        let text = Text {
            corner: (688, 92),
            cell: (10, 22),
        };
        let mut grid = PointerGrid::default();
        let first = text.error(&mut grid, (10, 22), &[], (900, 500));
        assert!(first.0 <= 5.0 && first.1 <= 11.0, "the middle of the cell: {first:?}");
        let then = text.error(&mut grid, (10, 22), &RESTS, (900, 500));
        assert!(then.0 <= 2.0 && then.1 <= 3.0, "{then:?}");
    }

    #[test]
    fn a_terminal_that_tells_another_size_than_it_draws_is_found_out() {
        let text = Text {
            corner: (128, 139),
            cell: (9, 19),
        };
        let mut grid = PointerGrid::default();
        let off = text.error(&mut grid, (10, 20), &RESTS, (900, 500));
        assert!(off.0 <= 3.0 && off.1 <= 4.0, "{off:?}");
    }

    #[test]
    fn a_window_that_moved_is_learnt_anew() {
        let mut grid = PointerGrid::default();
        let text = |left| Text {
            corner: (left, 92),
            cell: (10, 22),
        };
        text(688).error(&mut grid, (10, 22), &RESTS, (900, 500));
        let off = text(395).error(&mut grid, (10, 22), &RESTS, (900, 500));
        assert!(off.0 <= 5.0, "{off:?}");
        let off = text(395).error(&mut grid, (10, 22), &RESTS, (900, 500));
        assert!(off.0 <= 2.0, "{off:?}");
    }

    /// A cell of ten pixels that holds pixel 100 starts at 91 to 100.
    #[test]
    fn one_rest_bounds_where_the_cells_start() {
        let mut axis = Axis::default();
        axis.learn(0, 100);
        let ten = usize::try_from(10 - LEAST).unwrap();
        assert_eq!(axis.starts[ten], Some((91, 100)));
        // No size of cell can hold both: the window moved, and only the new rest counts.
        axis.learn(0, 5000);
        assert_eq!(axis.starts[ten], Some((4991, 5000)));
    }

    #[test]
    fn a_pointer_that_moves_on_teaches_nothing() {
        let mut grid = PointerGrid::default();
        // The report is from another place than the pointer's.
        grid.moved((3, 3), (900, 500), (10, 22));
        grid.rested((1200, 700));
        assert_eq!(grid.columns, Axis::default());
        assert_eq!(grid.moved((50, 7), (1200, 700), (10, 22)), (50.5, 7.5));
    }

    #[test]
    fn the_answer_stays_in_the_reported_cell() {
        let mut grid = PointerGrid::default();
        for rest in RESTS {
            grid.moved((40, 20), rest, (10, 22));
            grid.rested(rest);
            let (column, row) = grid.moved((40, 20), rest, (10, 22));
            assert!((40.0..41.0).contains(&column) && (20.0..21.0).contains(&row));
        }
    }
}
