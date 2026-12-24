//! The edit diff of a tool result (`details.diff`, built by Pi's `edit-diff`) as rows for the view. Pi writes `+N text`,
//! `-N text` and ` N text` lines with absolute line numbers (N is the old number on context lines), and leaves out
//! unchanged lines it does not show, with a `...` marker. The left-out lines are rebuilt as gaps from the numbers, so
//! the hidden count is exact. Pure: no theme, no terminal. `diff_view.rs` draws the rows. Port of Node's
//! `extensions/view-mode/diff.ts`.
use crate::text::slice_or_empty;

/// Unchanged rows kept on each side of a change while collapsed.
pub(super) const CONTEXT_LINES: usize = 2;

/// What a line of the diff is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiffKind {
    Context,
    Removed,
    Added,
}

/// One changed line. `no` is the old number for a removed line, the new number for an added one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffLine {
    pub(super) kind: DiffKind,
    pub(super) no: usize,
    pub(super) text: String,
}

/// One row of the side-by-side view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DiffRow {
    Context {
        old_no: usize,
        new_no: usize,
        text: String,
    },
    /// A removed line and the added line paired with it; either side may be missing.
    Change {
        left: Option<DiffLine>,
        right: Option<DiffLine>,
    },
    /// Lines Pi left out of the diff.
    Gap {
        count: usize,
    },
}

/// Changed lines on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DiffStats {
    pub(super) added: usize,
    pub(super) removed: usize,
}

/// Where a hidden run sits: above the first shown row, after a shown row, or a gap Pi itself left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hidden {
    Above,
    More,
    Unchanged,
}

/// A row to show, or a run of hidden lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DiffView {
    Row(DiffRow),
    Hidden { count: usize, at: Hidden },
}

/// One line of Pi's display diff: sign, number, text. None for a marker line (no number) or a line the JS regex would
/// not match (`.` stops at a carriage return or a line separator).
fn parse_line(raw: &str) -> Option<(char, usize, &str)> {
    let sign = raw.chars().next()?;
    if !matches!(sign, '+' | ' ' | '-') {
        return None;
    }
    let rest = slice_or_empty(raw, 1..).trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let text = slice_or_empty(rest, digits..).strip_prefix(' ')?;
    if text.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let no = slice_or_empty(rest, ..digits).parse().ok()?;
    Some((sign, no, text))
}

/// Flat lines with their gaps, before pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Flat {
    Gap(usize),
    Line {
        kind: DiffKind,
        no: usize,
        new_no: usize,
        text: String,
    },
}

/// Flat lines with their gaps. The counters follow the old and new numbering, so a skipped run of unchanged lines
/// becomes one gap with its exact count.
fn flatten(diff: &str) -> Vec<Flat> {
    let mut out = Vec::new();
    let mut old_next = 1;
    let mut new_next = 1;
    for raw in diff.split('\n') {
        let Some((sign, n, text)) = parse_line(raw) else {
            continue;
        };
        let skip = |count: usize, old_next: &mut usize, new_next: &mut usize, out: &mut Vec<Flat>| {
            if count > 0 {
                out.push(Flat::Gap(count));
                *old_next += count;
                *new_next += count;
            }
        };
        match sign {
            '-' => {
                skip(n.saturating_sub(old_next), &mut old_next, &mut new_next, &mut out);
                out.push(Flat::Line {
                    kind: DiffKind::Removed,
                    no: n,
                    new_no: new_next,
                    text: text.to_owned(),
                });
                old_next = n + 1;
            }
            '+' => {
                skip(n.saturating_sub(new_next), &mut old_next, &mut new_next, &mut out);
                out.push(Flat::Line {
                    kind: DiffKind::Added,
                    no: n,
                    new_no: n,
                    text: text.to_owned(),
                });
                new_next = n + 1;
            }
            _ => {
                skip(n.saturating_sub(old_next), &mut old_next, &mut new_next, &mut out);
                out.push(Flat::Line {
                    kind: DiffKind::Context,
                    no: n,
                    new_no: new_next,
                    text: text.to_owned(),
                });
                old_next = n + 1;
                new_next += 1;
            }
        }
    }
    out
}

/// Rows of a display diff. A removed run and the added run after it are paired line by line, so each pair is one
/// row (the side-by-side view needs that, and the unified view lists the pair's two lines in turn).
pub(super) fn parse_display_diff(diff: &str) -> Vec<DiffRow> {
    let flat = flatten(diff);
    let mut rows = Vec::new();
    let mut i = 0;
    while i < flat.len() {
        match &flat[i] {
            Flat::Gap(count) => {
                rows.push(DiffRow::Gap { count: *count });
                i += 1;
            }
            Flat::Line {
                kind: DiffKind::Context,
                no,
                new_no,
                text,
            } => {
                rows.push(DiffRow::Context {
                    old_no: *no,
                    new_no: *new_no,
                    text: text.clone(),
                });
                i += 1;
            }
            Flat::Line { .. } => {
                let mut removed = Vec::new();
                let mut added = Vec::new();
                while let Some(Flat::Line {
                    kind: DiffKind::Removed,
                    no,
                    text,
                    ..
                }) = flat.get(i)
                {
                    removed.push(DiffLine {
                        kind: DiffKind::Removed,
                        no: *no,
                        text: text.clone(),
                    });
                    i += 1;
                }
                while let Some(Flat::Line {
                    kind: DiffKind::Added,
                    no,
                    text,
                    ..
                }) = flat.get(i)
                {
                    added.push(DiffLine {
                        kind: DiffKind::Added,
                        no: *no,
                        text: text.clone(),
                    });
                    i += 1;
                }
                let count = removed.len().max(added.len());
                let mut left = removed.into_iter();
                let mut right = added.into_iter();
                for _ in 0..count {
                    rows.push(DiffRow::Change {
                        left: left.next(),
                        right: right.next(),
                    });
                }
            }
        }
    }
    rows
}

/// The counts for the header: changed lines on each side.
pub(super) fn diff_stats(rows: &[DiffRow]) -> DiffStats {
    let mut stats = DiffStats { added: 0, removed: 0 };
    for row in rows {
        if let DiffRow::Change { left, right } = row {
            stats.removed += usize::from(left.is_some());
            stats.added += usize::from(right.is_some());
        }
    }
    stats
}

/// The rows to show. Collapsed keeps [`CONTEXT_LINES`] unchanged rows on each side of a change and hides the rest in
/// runs. Not collapsed shows every row, and Pi's own gaps as "unchanged" runs.
pub(super) fn view_rows(rows: &[DiffRow], collapsed: bool) -> Vec<DiffView> {
    if !collapsed {
        return rows
            .iter()
            .map(|row| match row {
                DiffRow::Gap { count } => DiffView::Hidden {
                    count: *count,
                    at: Hidden::Unchanged,
                },
                _ => DiffView::Row(row.clone()),
            })
            .collect();
    }
    let n = rows.len();
    // Distance in rows to the nearest change, forward and back.
    let mut dist: Vec<usize> = rows
        .iter()
        .map(|row| {
            if matches!(row, DiffRow::Change { .. }) {
                0
            } else {
                usize::MAX
            }
        })
        .collect();
    for i in 1..n {
        dist[i] = dist[i].min(dist[i - 1].saturating_add(1));
    }
    for i in (0..n.saturating_sub(1)).rev() {
        dist[i] = dist[i].min(dist[i + 1].saturating_add(1));
    }

    let mut out = Vec::new();
    let mut hidden = 0;
    let mut shown = false;
    for (i, row) in rows.iter().enumerate() {
        if let DiffRow::Gap { count } = row {
            hidden += count;
            continue;
        }
        let visible = matches!(row, DiffRow::Change { .. }) || dist[i] <= CONTEXT_LINES;
        if !visible {
            hidden += 1;
            continue;
        }
        out.extend(hidden_run(hidden, shown));
        hidden = 0;
        shown = true;
        out.push(DiffView::Row(row.clone()));
    }
    out.extend(hidden_run(hidden, shown));
    out
}

/// The run of `count` hidden lines, if there are any: above the first shown row, or after one.
fn hidden_run(count: usize, shown: bool) -> Option<DiffView> {
    let at = if shown { Hidden::More } else { Hidden::Above };
    (count > 0).then_some(DiffView::Hidden { count, at })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Context lines 1 to 20 with line 10 replaced: the shape of a single change in a long file.
    fn long_change() -> String {
        (1..=20)
            .map(|i| {
                if i == 10 {
                    "-10 old\n+10 new".to_owned()
                } else {
                    format!(" {i} t{i}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn ctx(old_no: usize, new_no: usize, text: &str) -> DiffRow {
        DiffRow::Context {
            old_no,
            new_no,
            text: text.to_owned(),
        }
    }

    fn line(kind: DiffKind, no: usize, text: &str) -> DiffLine {
        DiffLine {
            kind,
            no,
            text: text.to_owned(),
        }
    }

    fn hidden(count: usize, at: Hidden) -> DiffView {
        DiffView::Hidden { count, at }
    }

    #[test]
    fn display_lines_context_removed_and_added_with_the_numbers_pi_wrote() {
        assert_eq!(
            parse_display_diff(" 1 keep\n-2 old\n+2 new\n 3 end"),
            vec![
                ctx(1, 1, "keep"),
                DiffRow::Change {
                    left: Some(line(DiffKind::Removed, 2, "old")),
                    right: Some(line(DiffKind::Added, 2, "new"))
                },
                ctx(3, 3, "end"),
            ]
        );
    }

    #[test]
    fn a_removed_run_and_the_added_run_after_it_pair_line_by_line_the_extra_lines_stand_alone() {
        let rows = parse_display_diff("-1 a\n-2 b\n+1 x");
        assert_eq!(
            rows,
            vec![
                DiffRow::Change {
                    left: Some(line(DiffKind::Removed, 1, "a")),
                    right: Some(line(DiffKind::Added, 1, "x"))
                },
                DiffRow::Change {
                    left: Some(line(DiffKind::Removed, 2, "b")),
                    right: None
                },
            ]
        );
    }

    #[test]
    fn an_addition_only_the_new_line_has_its_new_number_the_context_after_it_has_the_new_number_too() {
        let rows = parse_display_diff(" 1 a\n+2 new\n 2 b");
        assert_eq!(
            rows,
            vec![
                ctx(1, 1, "a"),
                DiffRow::Change {
                    left: None,
                    right: Some(line(DiffKind::Added, 2, "new"))
                },
                ctx(2, 3, "b"),
            ]
        );
        assert_eq!(diff_stats(&rows), DiffStats { added: 1, removed: 0 });
    }

    #[test]
    fn a_deletion_only_the_context_after_it_has_the_new_number_one_less() {
        let rows = parse_display_diff(" 1 a\n-2 gone\n 3 c");
        assert_eq!(rows[2], ctx(3, 2, "c"));
        assert_eq!(diff_stats(&rows), DiffStats { added: 0, removed: 1 });
    }

    #[test]
    fn lines_pi_leaves_out_become_one_gap_with_their_exact_count() {
        let rows = parse_display_diff(" 50 x\n-51 y\n+51 z\n 52 w");
        assert_eq!(rows[0], DiffRow::Gap { count: 49 });
        assert_eq!(rows[1], ctx(50, 50, "x"));
    }

    #[test]
    fn lines_left_out_before_an_addition_are_counted_once() {
        let rows = parse_display_diff("+5 new\n 5 next");
        assert_eq!(
            rows,
            vec![
                DiffRow::Gap { count: 4 },
                DiffRow::Change {
                    left: None,
                    right: Some(line(DiffKind::Added, 5, "new"))
                },
                ctx(5, 6, "next"),
            ]
        );
    }

    #[test]
    fn a_gap_in_the_middle_of_the_diff_is_counted_from_the_numbers() {
        let rows = parse_display_diff(" 1 a\n   ...\n 9 z");
        assert_eq!(rows, vec![ctx(1, 1, "a"), DiffRow::Gap { count: 7 }, ctx(9, 9, "z")]);
    }

    #[test]
    fn stats_count_the_changed_lines_on_each_side() {
        assert_eq!(
            diff_stats(&parse_display_diff("-1 a\n-2 b\n+1 x")),
            DiffStats { added: 1, removed: 2 }
        );
        assert_eq!(
            diff_stats(&parse_display_diff(" 1 a")),
            DiffStats { added: 0, removed: 0 }
        );
    }

    #[test]
    fn collapsed_two_unchanged_rows_on_each_side_of_a_change_the_rest_hidden_in_runs() {
        let views = view_rows(&parse_display_diff(&long_change()), true);
        let hidden_runs: Vec<DiffView> = views
            .iter()
            .filter(|v| matches!(v, DiffView::Hidden { .. }))
            .cloned()
            .collect();
        assert_eq!(hidden_runs, vec![hidden(7, Hidden::Above), hidden(8, Hidden::More)]);
        let shown: Vec<usize> = views
            .iter()
            .filter_map(|v| match v {
                DiffView::Row(DiffRow::Context { old_no, .. }) => Some(*old_no),
                _ => None,
            })
            .collect();
        assert_eq!(shown, vec![8, 9, 11, 12]);
        assert_eq!(CONTEXT_LINES, 2);
    }

    #[test]
    fn collapsed_an_unchanged_run_pi_left_out_is_hidden_with_the_other_lines() {
        let views = view_rows(&parse_display_diff(" 1 a\n 50 b\n-51 x\n+51 y\n 52 c"), true);
        let hidden_runs: Vec<DiffView> = views
            .iter()
            .filter(|v| matches!(v, DiffView::Hidden { .. }))
            .cloned()
            .collect();
        assert_eq!(hidden_runs, vec![hidden(49, Hidden::Above)]);
    }

    #[test]
    fn not_collapsed_every_row_shows_and_pi_gaps_show_as_unchanged_runs() {
        let views = view_rows(&parse_display_diff(" 50 x\n-51 y\n+51 z\n 52 w"), false);
        assert_eq!(views[0], hidden(49, Hidden::Unchanged));
        assert_eq!(views.iter().filter(|v| matches!(v, DiffView::Row(_))).count(), 3);
    }

    #[test]
    fn a_diff_with_no_change_collapses_to_one_hidden_run() {
        let rows = parse_display_diff(" 1 a\n 2 b");
        assert_eq!(view_rows(&rows, true), vec![hidden(2, Hidden::Above)]);
    }
}
