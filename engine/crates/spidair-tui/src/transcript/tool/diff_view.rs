//! The edit result as a diff view, in chat style C. Side by side from [`SIDE_BY_SIDE_COLS`] columns, unified below.
//! Changed lines carry a faint tint and a coloured bar; the changed words of a paired line carry a brighter tint. A
//! line that does not fit is cut with a visible `…`, never silently. The layout is pure: it returns [`Seg`]s, and
//! [`spans`] paints them with the theme. Port of Node's `extensions/view-mode/diff-view.ts` (the header and the
//! clean mode are the tool header's and the caller's, see `tool.rs`).

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::diff::{DiffKind, DiffLine, DiffRow, DiffView, Hidden, parse_display_diff, view_rows};
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text;
use crate::theme::{Theme, Token};

/// Cells from which the two sides sit next to each other.
pub(super) const SIDE_BY_SIDE_COLS: usize = 110;
/// Between the two sides: one space, the rule, one space.
const SEP: &str = " │ ";
const SEP_W: usize = 3;
const TAB: &str = "   ";
/// The hint after a collapse.
pub(super) const EXPAND_HINT: &str = "ctrl+o to expand";

/// A piece of a row with its colours: the tone colours the text, the bg its background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Seg {
    pub(super) text: String,
    pub(super) tone: Option<Token>,
    pub(super) bg: Option<Token>,
    pub(super) bold: bool,
}

impl Seg {
    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: None,
            bg: None,
            bold: false,
        }
    }

    fn of(text: impl Into<String>, tone: Option<Token>, bg: Option<Token>) -> Self {
        Self {
            text: text.into(),
            tone,
            bg,
            bold: false,
        }
    }
}

/// Layout options: the cells available for the body, collapsed or not, and the hint after a collapse.
pub(super) struct Layout<'a> {
    pub(super) width: usize,
    /// Work mode without ctrl+o: unchanged lines are hidden, two on each side of a change.
    pub(super) collapsed: bool,
    pub(super) expand_hint: &'a str,
    /// The bar at the edge of a changed line.
    pub(super) bar: &'a str,
}

/// A side of a row as the cell draws it: the kind decides the bar and the tint, the pieces are the text.
struct Side {
    kind: DiffKind,
    no: usize,
    pieces: Vec<Seg>,
}

/// The three pieces of a changed line: the common start, the changed middle, the common end.
pub(super) type Triple = [String; 3];

/// Tabs are drawn as spaces, the same as Pi's own diff view.
fn prep(text: &str) -> String {
    text.replace('\t', TAB)
}

/// The changed span of a paired line: common prefix and common suffix, the middle is what changed. Works on code
/// points.
pub(super) fn word_spans(old: &str, new: &str) -> (Triple, Triple) {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix && suffix < b.len() - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    let split = |c: &[char]| -> Triple {
        [
            c[..prefix].iter().collect(),
            c[prefix..c.len() - suffix].iter().collect(),
            c[c.len() - suffix..].iter().collect(),
        ]
    };
    (split(&a), split(&b))
}

/// The pieces of a changed line. A paired line marks its changed span with the word tint; an unpaired line is one piece.
fn pieces_of(text: &str, span: Option<&Triple>, tint: Token) -> Vec<Seg> {
    let Some(span) = span else {
        return vec![Seg::of(text, None, Some(tint))];
    };
    [
        (span[0].as_str(), Some(tint)),
        (span[1].as_str(), Some(Token::SearchMatchBg)),
        (span[2].as_str(), Some(tint)),
    ]
    .into_iter()
    .filter(|(text, _)| !text.is_empty())
    .map(|(text, bg)| Seg::of(text, None, bg))
    .collect()
}

/// Cuts `parts` to `width` cells. A cut line ends with a visible `…`, in the tint of the last piece shown. Returns the
/// pieces and the cells they use.
pub(super) fn fit(parts: &[Seg], width: usize) -> (Vec<Seg>, usize) {
    if width == 0 {
        return (Vec::new(), 0);
    }
    let total: usize = parts.iter().map(|p| text::width(&p.text)).sum();
    if total <= width {
        return (parts.to_vec(), total);
    }
    let budget = width - 1;
    let mut out = Vec::new();
    let mut used = 0;
    for part in parts {
        let mut piece = String::new();
        let mut stop = false;
        for ch in part.text.chars() {
            let cw = text::width(&ch.to_string());
            if used + cw > budget {
                stop = true;
                break;
            }
            piece.push(ch);
            used += cw;
        }
        if !piece.is_empty() {
            out.push(Seg {
                text: piece,
                ..part.clone()
            });
        }
        if stop {
            break;
        }
    }
    let bg = out.last().and_then(|s| s.bg);
    out.push(Seg::of("…", Some(Token::Muted), bg));
    (out, used + 1)
}

/// One side, exactly `width` cells: the bar, the number, a space, the text, and the line's tint to the edge.
fn cell(side: Option<&Side>, num_w: usize, width: usize, bar: &str) -> Vec<Seg> {
    if width == 0 {
        return Vec::new();
    }
    let Some(side) = side else {
        return vec![Seg::new(" ".repeat(width))];
    };
    let (tint, bar) = match side.kind {
        DiffKind::Removed => (
            Some(Token::ToolErrorBg),
            Seg::of(bar, Some(Token::ToolDiffRemoved), None),
        ),
        DiffKind::Added => (
            Some(Token::ToolSuccessBg),
            Seg::of(bar, Some(Token::ToolDiffAdded), None),
        ),
        DiffKind::Context => (None, Seg::new(" ")),
    };
    let head_w = num_w + 2;
    let head = vec![
        bar,
        Seg::of(format!("{:>num_w$}", side.no), Some(Token::Muted), tint),
        Seg::of(" ", None, tint),
    ];
    if width < head_w {
        return fit(&head, width).0;
    }
    let text_w = width - head_w;
    let (fitted, used) = fit(&side.pieces, text_w);
    let rest = text_w - used;
    let mut out = head;
    out.extend(fitted);
    if rest > 0 {
        out.push(Seg::of(" ".repeat(rest), None, tint));
    }
    out
}

/// Both sides of a row, [`SEP`] between them, exactly `width` cells.
fn side_row(left: Option<&Side>, right: Option<&Side>, num_w: usize, width: usize, bar: &str) -> Vec<Seg> {
    let left_w = width.saturating_sub(SEP_W) / 2;
    let right_w = width.saturating_sub(SEP_W + left_w);
    let mut out = cell(left, num_w, left_w, bar);
    out.push(Seg::of(SEP, Some(Token::Dim), None));
    out.extend(cell(right, num_w, right_w, bar));
    out
}

/// A run of hidden lines, as text.
fn hidden_segs(count: usize, at: Hidden, expand_hint: &str) -> Vec<Seg> {
    let noun = if count == 1 { "line" } else { "lines" };
    match at {
        Hidden::Above => vec![Seg::of(format!("... {count} {noun} above"), Some(Token::Muted), None)],
        Hidden::More => vec![
            Seg::of(format!("... {count} more {noun}, "), Some(Token::Muted), None),
            Seg::of(expand_hint, Some(Token::Muted), None),
        ],
        Hidden::Unchanged => vec![Seg::of(
            format!("... {count} unchanged {noun} not in the tool's diff"),
            Some(Token::Muted),
            None,
        )],
    }
}

/// Digits of the largest line number in the rows: the width of the number column.
fn digits_of(rows: &[DiffRow]) -> usize {
    let mut max = 1;
    for row in rows {
        match row {
            DiffRow::Context { old_no, new_no, .. } => max = max.max(*old_no).max(*new_no),
            DiffRow::Change { left, right } => {
                for line in [left, right].into_iter().flatten() {
                    max = max.max(line.no);
                }
            }
            DiffRow::Gap { .. } => {}
        }
    }
    max.to_string().len()
}

/// The body rows of a diff, each exactly `width` cells (hidden-line rows are plain text).
pub(super) fn layout_rows(rows: &[DiffRow], opts: &Layout<'_>) -> Vec<Vec<Seg>> {
    let num_w = digits_of(rows);
    let side = opts.width >= SIDE_BY_SIDE_COLS;
    let width = opts.width;
    let mut out = Vec::new();
    for view in view_rows(rows, opts.collapsed) {
        match view {
            DiffView::Hidden { count, at } => out.push(hidden_segs(count, at, opts.expand_hint)),
            DiffView::Row(DiffRow::Gap { .. }) => {}
            DiffView::Row(DiffRow::Context { old_no, new_no, text }) => {
                let text = prep(&text);
                let old = Side {
                    kind: DiffKind::Context,
                    no: old_no,
                    pieces: vec![Seg::new(text.clone())],
                };
                let new = Side {
                    kind: DiffKind::Context,
                    no: new_no,
                    pieces: vec![Seg::new(text)],
                };
                if side {
                    out.push(side_row(Some(&old), Some(&new), num_w, width, opts.bar));
                } else {
                    out.push(cell(Some(&old), num_w, width, opts.bar));
                }
            }
            DiffView::Row(DiffRow::Change { left, right }) => {
                let pair = match (&left, &right) {
                    (Some(l), Some(r)) => Some(word_spans(&prep(&l.text), &prep(&r.text))),
                    _ => None,
                };
                let left = left.as_ref().map(|l| removed_side(l, pair.as_ref().map(|p| &p.0)));
                let right = right.as_ref().map(|r| added_side(r, pair.as_ref().map(|p| &p.1)));
                if side {
                    out.push(side_row(left.as_ref(), right.as_ref(), num_w, width, opts.bar));
                } else {
                    out.extend(
                        left.iter()
                            .chain(right.iter())
                            .map(|one| cell(Some(one), num_w, width, opts.bar)),
                    );
                }
            }
        }
    }
    out
}

fn removed_side(line: &DiffLine, span: Option<&Triple>) -> Side {
    Side {
        kind: DiffKind::Removed,
        no: line.no,
        pieces: pieces_of(&prep(&line.text), span, Token::ToolErrorBg),
    }
}

fn added_side(line: &DiffLine, span: Option<&Triple>) -> Side {
    Side {
        kind: DiffKind::Added,
        no: line.no,
        pieces: pieces_of(&prep(&line.text), span, Token::ToolSuccessBg),
    }
}

/// Paints segments with the theme: the tone colours the text, the bg its background.
pub(super) fn spans(row: &[Seg], theme: &Theme) -> Vec<Span<'static>> {
    row.iter()
        .map(|seg| {
            let mut style = Style::new();
            if let Some(tone) = seg.tone {
                style = style.patch(theme.fg(tone));
            }
            if let Some(bg) = seg.bg {
                style = style.patch(theme.bg(bg));
            }
            if seg.bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            Span::styled(seg.text.clone(), style)
        })
        .collect()
}

/// The body lines of an edit's diff at `width`: side by side from [`SIDE_BY_SIDE_COLS`], collapsed to the changes and
/// their context unless `expanded`.
pub(super) fn lines(diff: &str, width: usize, expanded: bool, icons: IconMode, theme: &Theme) -> Vec<Line<'static>> {
    let rows = parse_display_diff(diff);
    let opts = Layout {
        width,
        collapsed: !expanded,
        expand_hint: EXPAND_HINT,
        bar: glyphs(icons).edge_bar,
    };
    layout_rows(&rows, &opts)
        .iter()
        .map(|row| Line::from(spans(row, theme)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::diff::CONTEXT_LINES;
    use super::*;

    const EXPAND: &str = "ctrl+o to expand";

    /// Context 1, one changed line (2), context 3. Starting at line 1 keeps the sample free of a leading hidden run.
    const SAMPLE: &str = " 1 keep\n-2 old text here\n+2 new text here\n 3 end";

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

    fn plain(row: &[Seg]) -> String {
        row.iter().map(|seg| seg.text.as_str()).collect()
    }

    fn layout(diff: &str, width: usize, collapsed: bool) -> Vec<Vec<Seg>> {
        layout_rows(
            &parse_display_diff(diff),
            &Layout {
                width,
                collapsed,
                expand_hint: EXPAND,
                bar: "▌",
            },
        )
    }

    fn seg(text: &str, tone: Option<Token>, bg: Option<Token>) -> Seg {
        Seg::of(text, tone, bg)
    }

    fn triple(a: &str, b: &str, c: &str) -> Triple {
        [a.to_owned(), b.to_owned(), c.to_owned()]
    }

    #[test]
    fn w160_side_by_side_every_row_exactly_160_cells_the_rule_between_the_sides() {
        let rows = layout(SAMPLE, 160, false);
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(text::width(&plain(row)), 160, "{}", plain(row));
        }
        let change = plain(&rows[1]);
        assert!(change.contains(" │ "), "{change}");
        assert!(
            change.find("old text here").unwrap() < change.find("new text here").unwrap(),
            "{change}"
        );
        assert!(change.contains('2'), "{change}");
    }

    #[test]
    fn the_removed_side_is_tinted_red_the_added_side_green_the_changed_words_get_the_word_tint() {
        let change = &layout(SAMPLE, 160, false)[1];
        assert!(change.contains(&seg("old", None, Some(Token::SearchMatchBg))));
        assert!(change.contains(&seg("new", None, Some(Token::SearchMatchBg))));
        assert!(change.contains(&seg(" text here", None, Some(Token::ToolErrorBg))));
        assert!(change.contains(&seg(" text here", None, Some(Token::ToolSuccessBg))));
    }

    #[test]
    fn the_bars_mark_the_changed_lines_red_on_the_left_and_green_on_the_right() {
        let change = &layout(SAMPLE, 160, false)[1];
        let sep = change.iter().position(|s| s.text == SEP).expect("the rule");
        let bar_at = |tone| change.iter().position(|s| s.text == "▌" && s.tone == Some(tone));
        let removed = bar_at(Token::ToolDiffRemoved).expect("a red bar");
        let added = bar_at(Token::ToolDiffAdded).expect("a green bar");
        assert!(removed < sep && sep < added, "{removed} {sep} {added}");
    }

    #[test]
    fn the_unicode_tier_marks_the_changed_lines_with_a_heavy_bar() {
        let rows = lines(SAMPLE, 160, true, IconMode::Unicode, &Theme::default());
        let change = rows[1].to_string();
        assert!(change.contains('┃'), "{change}");
        assert!(!change.contains('▌'), "{change}");
    }

    #[test]
    fn unchanged_rows_carry_no_tint_and_no_bar() {
        let rows = layout(SAMPLE, 160, false);
        for row in [&rows[0], &rows[2]] {
            assert!(row.iter().all(|s| s.bg.is_none()
                && s.tone != Some(Token::ToolDiffRemoved)
                && s.tone != Some(Token::ToolDiffAdded)));
            assert!(row.iter().all(|s| s.text != "▌"), "{}", plain(row));
        }
    }

    #[test]
    fn a_multi_line_change_pairs_the_removed_and_added_lines_in_turn() {
        let rows = layout(" 1 a\n-2 b\n-3 c\n+2 x\n+3 y\n 4 d", 160, false);
        assert_eq!(rows.len(), 4);
        assert!(plain(&rows[1]).contains('b') && plain(&rows[1]).contains('x'));
        assert!(plain(&rows[2]).contains('c') && plain(&rows[2]).contains('y'));
        for row in &rows {
            assert_eq!(text::width(&plain(row)), 160);
        }
    }

    #[test]
    fn an_addition_only_the_left_side_is_blank_the_right_side_is_green() {
        let change = &layout(" 1 a\n+2 new\n 2 b", 160, false)[1];
        assert!(
            change
                .iter()
                .any(|s| s.text == "▌" && s.tone == Some(Token::ToolDiffAdded))
        );
        assert!(!change.iter().any(|s| s.tone == Some(Token::ToolDiffRemoved)));
        assert_eq!(text::width(&plain(change)), 160);
        let row = plain(change);
        let left = row.split(SEP).next().expect("a left side");
        assert_eq!(left.trim(), "", "{row}");
    }

    #[test]
    fn a_deletion_only_the_right_side_is_blank_the_left_side_is_red() {
        let change = &layout(" 1 a\n-2 gone\n 3 c", 160, false)[1];
        assert!(
            change
                .iter()
                .any(|s| s.text == "▌" && s.tone == Some(Token::ToolDiffRemoved))
        );
        assert!(!change.iter().any(|s| s.tone == Some(Token::ToolDiffAdded)));
        assert_eq!(text::width(&plain(change)), 160);
        let row = plain(change);
        let right = row.split(SEP).nth(1).expect("a right side");
        assert_eq!(right.trim(), "", "{row}");
    }

    #[test]
    fn a_very_long_line_is_cut_with_a_visible_ellipsis_and_every_row_keeps_its_width() {
        let long = "x".repeat(300);
        let rows = layout(&format!(" 1 a\n-2 {long}\n+2 y"), 160, false);
        for row in &rows {
            assert_eq!(text::width(&plain(row)), 160);
        }
        let change = &rows[1];
        assert!(
            change.iter().any(|s| s.text == "…" && s.tone == Some(Token::Muted)),
            "{}",
            plain(change)
        );
    }

    #[test]
    fn tabs_are_drawn_as_spaces_never_as_a_tab_character() {
        let rows = layout("-1 \tfoo\n+1 \tbar", 160, false);
        assert!(!plain(&rows[0]).contains('\t'));
        assert!(plain(&rows[0]).contains("   foo"), "{}", plain(&rows[0]));
    }

    #[test]
    fn wide_characters_keep_every_row_exactly_the_width_and_a_cut_never_splits_one() {
        let wide = "漢字".repeat(60);
        for width in [80, 120] {
            for row in layout(&format!("-1 {wide}\n+1 {wide}x"), width, false) {
                assert_eq!(text::width(&plain(&row)), width, "{width}: {}", plain(&row));
            }
        }
        let (cut, used) = fit(&[Seg::new("漢字")], 3);
        assert_eq!(plain(&cut), "漢…");
        assert_eq!(used, 3);
    }

    #[test]
    fn w80_unified_one_column_the_removed_line_then_the_added_line() {
        let rows = layout(SAMPLE, 80, false);
        assert_eq!(rows.len(), 4);
        assert!(!plain(&rows[1]).contains('│'));
        assert!(plain(&rows[1]).contains("old text here"));
        assert!(plain(&rows[2]).contains("new text here"));
        for row in &rows {
            assert_eq!(text::width(&plain(row)), 80);
        }
        const { assert!(SIDE_BY_SIDE_COLS > 80) };
    }

    #[test]
    fn w110_is_the_first_width_drawn_side_by_side() {
        assert!(plain(&layout(SAMPLE, 110, false)[1]).contains('│'));
        assert!(!plain(&layout(SAMPLE, 109, false)[1]).contains('│'));
    }

    #[test]
    fn word_spans_the_common_prefix_and_suffix_stay_plain_the_middle_is_the_change() {
        assert_eq!(
            word_spans("a b c", "a x c"),
            (triple("a ", "b", " c"), triple("a ", "x", " c"))
        );
        assert_eq!(
            word_spans("same", "same"),
            (triple("same", "", ""), triple("same", "", ""))
        );
    }

    #[test]
    fn fit_cuts_with_a_visible_ellipsis_that_takes_one_cell_and_leaves_a_fitting_text_alone() {
        let (cut, used) = fit(&[Seg::new("abcdef")], 4);
        assert_eq!(plain(&cut), "abc…");
        assert_eq!(used, 4);
        let (whole, used) = fit(&[Seg::new("ab")], 5);
        assert_eq!(plain(&whole), "ab");
        assert_eq!(used, 2);
    }

    #[test]
    fn collapse_in_work_seven_lines_above_the_first_change_eight_more_after_the_last_one_with_the_expand_hint() {
        let rows = layout(&long_change(), 160, true);
        assert_eq!(plain(&rows[0]), "... 7 lines above");
        assert_eq!(plain(rows.last().unwrap()), "... 8 more lines, ctrl+o to expand");
        assert_eq!(rows.len(), 7);
    }

    #[test]
    fn full_not_collapsed_every_row_shows_and_nothing_is_hidden() {
        let rows = layout(&long_change(), 160, false);
        assert_eq!(rows.len(), 20);
        assert!(!rows.iter().any(|row| plain(row).starts_with("...")));
    }

    #[test]
    fn the_context_of_a_collapse_is_the_shared_constant() {
        assert_eq!(CONTEXT_LINES, 2);
        // The change, the context on each side of it, and one hidden run above and below.
        assert_eq!(layout(&long_change(), 160, true).len(), 2 * CONTEXT_LINES + 3);
    }
}
