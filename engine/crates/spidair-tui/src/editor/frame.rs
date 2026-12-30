//! The editor frame: status items drawn on the editor's top and bottom border, `╭─ model | main ───╮`.
//!
//! An extension sets it with a `{top, bottom, hideFooter}` payload or removes it with `{clear: true}`
//! ([`parse_editor_frame`]). Items carry an optional `id` (reported on click), a `rank` (higher ranks are dropped
//! first when the border is too narrow, rank 0 never) and styled segments. Items are joined with the chrome's separator.

use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use super::text;
use crate::text::slice_or_empty;
use crate::theme::Token;

/// Most items per border.
pub const MAX_ITEMS: usize = 32;
/// Most segments per item.
pub const MAX_SEGMENTS: usize = 16;
/// Most characters per segment.
pub const MAX_CHARS: usize = 512;
/// Narrowest editor that draws the frame; below it the editor draws plain.
pub const MIN_WIDTH: u16 = 6;
/// Cells before the first item (`╭─ `); framed text rows are indented the same.
pub(super) const PREFIX: usize = 3;
/// Separator width used when fitting items; the ASCII separator is as wide.
const SEPARATOR: &str = " › ";
/// Cells of a border that are not items or hint: `╭─ ` before the first item, ` ` and the corner after the last.
const CHROME: usize = 5;

/// One styled piece of an item's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameSegment {
    /// The text (control characters removed).
    pub text: String,
    /// Color; unknown token names become [`Token::Text`].
    pub token: Token,
    /// Drawn bold.
    pub bold: bool,
}

/// One status item on a border.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameItem {
    /// Reported when the item is clicked.
    pub id: Option<String>,
    /// Drop order when the border is too narrow: highest first, 0 is never dropped.
    pub rank: u8,
    /// The item's text, at least one segment.
    pub segments: Vec<FrameSegment>,
}

impl FrameItem {
    fn width(&self) -> usize {
        self.segments.iter().map(|s| text::width(&s.text)).sum()
    }
}

/// The glyph set of the borders: Unicode box drawing, or plain ASCII for terminals without the symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Chrome {
    /// `╭─ … ─╮`, `│` sides, ` | ` between items: the console repertoire only.
    #[default]
    Unicode,
    /// The unicode frame with a Nerd Font chevron (`nf-md-chevron_right`) between items, for the nerd set.
    Nerd,
    /// `+- … -+`, `|` sides, ` | ` between items.
    Ascii,
}

/// The marks a [`Chrome`] draws with.
struct Marks {
    top_corner: &'static str,
    bottom_corner: &'static str,
    top_end: &'static str,
    bottom_end: &'static str,
    fill: &'static str,
    side: &'static str,
    separator: &'static str,
}

const UNICODE_MARKS: Marks = Marks {
    top_corner: "╭",
    bottom_corner: "╰",
    top_end: "╮",
    bottom_end: "╯",
    fill: "─",
    side: "│",
    separator: " | ",
};

const NERD_MARKS: Marks = Marks {
    // nf-md-chevron_right between the parts, as the prompt frame's nerd tier uses.
    separator: " \u{F0142} ",
    ..UNICODE_MARKS
};

const ASCII_MARKS: Marks = Marks {
    top_corner: "+",
    bottom_corner: "+",
    top_end: "+",
    bottom_end: "+",
    fill: "-",
    side: "|",
    separator: " | ",
};

impl Chrome {
    fn marks(self) -> &'static Marks {
        match self {
            Self::Unicode => &UNICODE_MARKS,
            Self::Nerd => &NERD_MARKS,
            Self::Ascii => &ASCII_MARKS,
        }
    }

    /// The side of each framed text row.
    pub(super) fn side(self) -> &'static str {
        self.marks().side
    }
}

/// The items on the editor's top and bottom border, and the hint at the right end of the top border.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditorFrame {
    /// Items on the top border.
    pub top: Vec<FrameItem>,
    /// Items on the bottom border.
    pub bottom: Vec<FrameItem>,
    /// The app hides its footer while this frame is shown.
    pub hide_footer: bool,
    /// Text at the right end of the top border, after the items (its own colour and style). Dropped when the
    /// border is too narrow for it.
    pub hint: Option<FrameSegment>,
    /// The glyph set of the borders.
    pub chrome: Chrome,
}

/// One of the two framed borders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// `╭─ … ╮`
    Top,
    /// `╰─ … ╯`
    Bottom,
}

impl EditorFrame {
    /// The runs of `edge` at `width`, as [`border_line`] gives them, with this frame's hint and chrome.
    pub fn border_runs(&self, edge: Edge, width: u16) -> Option<Vec<Run<'_>>> {
        self.layout(edge, width).map(|(runs, _)| runs)
    }

    /// Runs and item hits of `edge` at `width`; the hint is on the top border only.
    pub(super) fn layout(&self, edge: Edge, width: u16) -> Option<(Vec<Run<'_>>, Vec<Hit<'_>>)> {
        let hint = match edge {
            Edge::Top => self.hint.as_ref(),
            Edge::Bottom => None,
        };
        lay_out(self.items(edge), hint, width, edge, self.chrome)
    }

    /// Keeps `columns` of the top border's rule free on a border `width` cells wide: the items of the lowest rank go.
    pub(crate) fn keep_free(&mut self, width: u16, columns: u16) {
        let hint = self.hint.as_ref().map_or(0, |h| text::width(&h.text));
        let budget = usize::from(width).saturating_sub(CHROME + hint + usize::from(columns));
        self.top = fit_items(&self.top, budget).into_iter().cloned().collect();
    }

    /// The items of `edge`.
    pub fn items(&self, edge: Edge) -> &[FrameItem] {
        match edge {
            Edge::Top => &self.top,
            Edge::Bottom => &self.bottom,
        }
    }

    /// True when column `col` of the top border, `width` cells wide, shows the hint (Node: a click on the "scrolled up ·
    /// ctrl+end" hint jumps to the end of the transcript).
    pub fn hint_at(&self, width: u16, col: u16) -> bool {
        let (Some(hint), Some((runs, _))) = (self.hint.as_ref(), self.layout(Edge::Top, width)) else {
            return false;
        };
        let col = usize::from(col);
        let mut at = 0;
        for (text, seg) in runs {
            let w = text::width(&text);
            if seg.is_some_and(|s| std::ptr::eq(s, hint)) && (at..at + w).contains(&col) {
                return true;
            }
            at += w;
        }
        false
    }

    /// The item drawn at column `col` of `edge` on a border `width` cells wide (separators, spaces and rule cells
    /// hit nothing).
    pub fn item_at(&self, edge: Edge, width: u16, col: u16) -> Option<&FrameItem> {
        let (_, hits) = self.layout(edge, width)?;
        let col = usize::from(col);
        hits.into_iter()
            .find(|&(start, end, _)| (start..end).contains(&col))
            .map(|(_, _, item)| item)
    }
}

#[cfg(test)]
mod keep_free_tests {
    use super::{EditorFrame, FrameItem, FrameSegment};

    fn segment(text: &str) -> FrameSegment {
        FrameSegment {
            text: text.into(),
            token: crate::theme::Token::Text,
            bold: false,
        }
    }

    /// The narrowest frame that keeps both items with `columns` kept free and a hint `hint` wide.
    fn narrowest(columns: u16, hint: usize) -> u16 {
        let keeps = |width: &u16| {
            let item = |text, rank| FrameItem {
                id: None,
                segments: vec![segment(text)],
                rank,
            };
            let mut frame = EditorFrame {
                top: vec![item("model", 0), item("folder", 1)],
                hint: (hint > 0).then(|| segment(&"h".repeat(hint))),
                ..EditorFrame::default()
            };
            frame.keep_free(*width, columns);
            frame.top.len() == 2
        };
        (10..200).find(keeps).unwrap_or_default()
    }

    #[test]
    fn the_columns_are_free_beside_the_items_and_the_hint() {
        let least = narrowest(0, 0);
        assert!(least > 14, "both items and what is around them: {least}");
        assert_eq!(narrowest(5, 0), least + 5);
        assert_eq!(narrowest(0, 7), least + 7);
        assert_eq!(narrowest(5, 7), least + 12);
    }
}

/// What a valid payload asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameUpdate {
    /// Show this frame.
    Set(EditorFrame),
    /// Remove the frame (`{clear: true}`, or a payload with no items that does not hide the footer).
    Clear,
}

/// Parses a `setEditorFrame` payload. `None` (keep the current frame) when the payload is not an object or a
/// border is present but not an array. Bad items and segments are skipped; at most [`MAX_ITEMS`] items,
/// [`MAX_SEGMENTS`] segments and [`MAX_CHARS`] characters per segment are kept. A missing or non-number rank is 1,
/// larger ranks clamp to 255.
pub fn parse_editor_frame(payload: &Value) -> Option<FrameUpdate> {
    let obj = payload.as_object()?;
    if obj.get("clear").and_then(Value::as_bool) == Some(true) {
        return Some(FrameUpdate::Clear);
    }
    let edge = |key: &str| match obj.get(key) {
        None => Some(Vec::new()),
        Some(Value::Array(items)) => Some(items.iter().filter_map(parse_item).take(MAX_ITEMS).collect()),
        Some(_) => None,
    };
    let frame = EditorFrame {
        top: edge("top")?,
        bottom: edge("bottom")?,
        hide_footer: obj.get("hideFooter").and_then(Value::as_bool).unwrap_or(false),
        ..EditorFrame::default()
    };
    if frame == EditorFrame::default() {
        Some(FrameUpdate::Clear)
    } else {
        Some(FrameUpdate::Set(frame))
    }
}

fn parse_item(item: &Value) -> Option<FrameItem> {
    let segments: Vec<FrameSegment> = item
        .get("segments")?
        .as_array()?
        .iter()
        .filter_map(|seg| {
            Some(FrameSegment {
                text: seg
                    .get("text")?
                    .as_str()?
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_CHARS)
                    .collect(),
                token: seg
                    .get("token")
                    .and_then(Value::as_str)
                    .and_then(Token::from_name)
                    .unwrap_or(Token::Text),
                bold: seg.get("bold").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .take(MAX_SEGMENTS)
        .collect();
    let rank = item
        .get("rank")
        .and_then(Value::as_u64)
        .map_or(1, |r| u8::try_from(r).unwrap_or(u8::MAX));
    (!segments.is_empty()).then(|| FrameItem {
        id: item.get("id").and_then(Value::as_str).map(str::to_owned),
        rank,
        segments,
    })
}

/// The items that fit in `budget` cells (joined with a separator), in their order. Drops the highest rank first, the
/// later item on ties, and never rank 0 (rank-0 items over the budget are clipped when drawn).
pub fn fit_items(items: &[FrameItem], budget: usize) -> Vec<&FrameItem> {
    let sep = text::width(SEPARATOR);
    let mut kept: Vec<&FrameItem> = items.iter().collect();
    loop {
        let used = kept.iter().map(|i| i.width()).sum::<usize>() + sep * kept.len().saturating_sub(1);
        let drop = kept
            .iter()
            .enumerate()
            .filter(|(_, i)| i.rank > 0)
            .max_by_key(|&(k, i)| (i.rank, k))
            .map(|(k, _)| k);
        match drop {
            Some(k) if used > budget => {
                kept.remove(k);
            }
            _ => return kept,
        }
    }
}

/// One run of a border line: its text and the segment it shows (`None` for rule cells and separators).
pub type Run<'a> = (String, Option<&'a FrameSegment>);

/// The border line for `items` at exactly `width` cells, `None` below [`MIN_WIDTH`]. A border without items is a
/// plain rule. Uses the Unicode glyphs; see [`EditorFrame`] for the ASCII set.
pub fn border_line(items: &[FrameItem], width: u16, edge: Edge) -> Option<Vec<Run<'_>>> {
    lay_out(items, None, width, edge, Chrome::Unicode).map(|(runs, _)| runs)
}

/// An item and the columns `start..end` it covers.
type Hit<'a> = (usize, usize, &'a FrameItem);

/// Runs and item hits of one border. Without items or hint the border is a plain rule.
fn lay_out<'a>(
    items: &'a [FrameItem],
    hint: Option<&'a FrameSegment>,
    width: u16,
    edge: Edge,
    chrome: Chrome,
) -> Option<(Vec<Run<'a>>, Vec<Hit<'a>>)> {
    if width < MIN_WIDTH {
        return None;
    }
    let width = usize::from(width);
    let marks = chrome.marks();
    let (corner, end) = match edge {
        Edge::Top => (marks.top_corner, marks.top_end),
        Edge::Bottom => (marks.bottom_corner, marks.bottom_end),
    };
    let fill = marks.fill;
    // A hint wider than the border is dropped; the items then get the whole width.
    let hint = hint.filter(|h| width >= CHROME + text::width(&h.text));
    if items.is_empty() && hint.is_none() {
        return Some((
            vec![(format!("{corner}{}{end}", fill.repeat(width - 2)), None)],
            Vec::new(),
        ));
    }
    let hint_width = hint.map_or(0, |h| text::width(&h.text));
    let budget = width - CHROME - hint_width;
    let mut runs = vec![(format!("{corner}{fill} "), None)];
    let mut hits = Vec::new();
    let mut col = PREFIX;
    for (k, item) in fit_items(items, budget).into_iter().enumerate() {
        if k > 0 {
            if PREFIX + budget < col + text::width(marks.separator) + 1 {
                break; // only rank-0 items overflow; draw no separator without room for the item after it
            }
            col += push_clipped(&mut runs, marks.separator, None, PREFIX + budget - col);
        }
        let start = col;
        for seg in &item.segments {
            col += push_clipped(&mut runs, &seg.text, Some(seg), PREFIX + budget - col);
        }
        if col > start {
            hits.push((start, col, item));
        }
    }
    match hint {
        // Node's order: the rule fills up to the hint, the hint sits at the right end, then the corner.
        Some(hint) => {
            let rule = PREFIX + budget - col;
            if rule > 0 {
                runs.push((format!(" {}", fill.repeat(rule - 1)), None));
            }
            runs.push((hint.text.clone(), Some(hint)));
            runs.push((format!("{fill}{end}"), None));
        }
        None => runs.push((format!(" {}{end}", fill.repeat(width - col - 2)), None)),
    }
    Some((runs, hits))
}

/// Pushes the longest prefix of `s` that fits in `room` cells; returns its width.
fn push_clipped<'a>(runs: &mut Vec<Run<'a>>, s: &str, seg: Option<&'a FrameSegment>, room: usize) -> usize {
    let mut used = 0;
    let mut end = 0;
    for (i, g) in s.grapheme_indices(true) {
        let w = text::width(g);
        if used + w > room {
            break;
        }
        used += w;
        end = i + g.len();
    }
    if end > 0 {
        runs.push((slice_or_empty(s, ..end).to_owned(), seg));
    }
    used
}
