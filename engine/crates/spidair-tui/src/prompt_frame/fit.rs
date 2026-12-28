//! Width of the prompt frame's items, and the fitting that drops the least important ones.

use crate::editor::FrameItem;

/// Columns between two items: ` › `.
const ITEM_SEP_COLS: i64 = 3;

/// Code points of `text`, the unit the Node frame counts in.
pub(super) fn cells(text: &str) -> i64 {
    i64::try_from(text.chars().count()).unwrap_or(i64::MAX)
}

/// Columns of one item's text.
fn item_width(item: &FrameItem) -> i64 {
    item.segments.iter().map(|s| cells(&s.text)).sum()
}

/// Columns of a list of items with their separators.
pub(super) fn content_width(items: &[FrameItem]) -> i64 {
    let text: i64 = items.iter().map(item_width).sum();
    let seps = i64::try_from(items.len().saturating_sub(1)).unwrap_or(0);
    text + seps * ITEM_SEP_COLS
}

/// Shortens `text` to `max` code points, the last one replaced by `ellipsis`.
pub(super) fn fit_text(text: &str, max: usize, ellipsis: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_owned();
    }
    match max {
        0 => String::new(),
        1 => ellipsis.to_owned(),
        _ => {
            let mut out: String = chars[..max - 1].iter().collect();
            out.push_str(ellipsis);
            out
        }
    }
}

/// Shortens `text` to its last `max` code points, the first one replaced by `ellipsis`.
pub(super) fn fit_text_end(text: &str, max: usize, ellipsis: &str) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    match max {
        0 => String::new(),
        _ => std::iter::once(ellipsis.to_owned())
            .chain(text.chars().skip(count + 1 - max).map(String::from))
            .collect(),
    }
}

/// Drops the least important items until the content fits `budget`: the highest rank first, the later one on ties.
/// Rank 0 items are never dropped.
pub(super) fn fit_items(mut items: Vec<FrameItem>, budget: i64) -> Vec<FrameItem> {
    while content_width(&items) > budget {
        let worst = items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.rank > 0)
            .max_by_key(|(i, it)| (it.rank, *i));
        match worst {
            Some((i, _)) => {
                items.remove(i);
            }
            None => break,
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::FrameSegment;
    use crate::theme::Token;

    fn item(rank: u8, text: &str) -> FrameItem {
        FrameItem {
            id: None,
            rank,
            segments: vec![FrameSegment {
                text: text.to_owned(),
                token: Token::Text,
                bold: false,
            }],
        }
    }

    #[test]
    fn fit_text_cuts_with_the_ellipsis() {
        assert_eq!(fit_text("claude", 10, "…"), "claude");
        assert_eq!(fit_text("claude-opus", 6, "…"), "claud…");
        assert_eq!(fit_text("claude", 1, "…"), "…");
        assert_eq!(fit_text("claude", 0, "…"), "");
    }

    #[test]
    fn drops_the_highest_rank_then_the_later_on_ties() {
        let items = vec![item(0, "model"), item(2, "aaaa"), item(2, "bbbb")];
        // Content: 5 + 4 + 4 + 2 separators of 3 = 19. Budget 12 drops the later rank-2 item, then fits.
        let kept = fit_items(items, 12);
        let texts: Vec<&str> = kept.iter().map(|i| i.segments[0].text.as_str()).collect();
        assert_eq!(texts, ["model", "aaaa"]);
        // The rank decides before the place: the earlier item of the higher rank goes.
        let kept = fit_items(vec![item(0, "model"), item(3, "aaaa"), item(2, "bbbb")], 12);
        let texts: Vec<&str> = kept.iter().map(|i| i.segments[0].text.as_str()).collect();
        assert_eq!(texts, ["model", "bbbb"]);
    }

    #[test]
    fn rank_zero_survives_an_impossible_budget() {
        let kept = fit_items(vec![item(0, "model")], -10);
        assert_eq!(kept.len(), 1);
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A prompt-frame text cut to a count of code points keeps at most that many, for any text.
        #[test]
        fn fit_text_keeps_the_count(text in hostile_text(), max in 0usize..60) {
            prop_assert!(fit_text(&text, max, "…").chars().count() <= max);
        }

    }
}
