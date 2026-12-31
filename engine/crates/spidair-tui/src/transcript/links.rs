//! The text of the screen that may name paths, for the links the app draws over it: the agent's answers, and the path in the
//! header of a `read`, `edit` or `write` call. It is read off the rows the last render drew, so a path is found as it is
//! seen: wrapped, in a table, in a quote.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

use super::block::{Block, Kind};
use super::tool::Tool;
use super::view::seg_text;
use super::{Transcript, View, line_text, soft_join};
use crate::links::scan::{Ask, Flow, Look, Mark, Named, Row, scan};
use crate::text;
use crate::theme::{Theme, Token};

/// The tools whose header names a file.
const FILE_TOOLS: [&str; 3] = ["read", "edit", "write"];
/// How many rows above and below the screen are read with it: a path may begin or end there.
const AROUND: usize = 4;

/// A piece of the conversation on the screen and the places in it that may name a path.
pub(crate) struct PathText {
    /// The block it is in.
    pub(crate) block: usize,
    pub(crate) flow: Flow,
    pub(crate) named: Vec<Named>,
}

/// The rows of one block: those the screen shows, and where.
struct Shown<'a> {
    lines: &'a [Line<'static>],
    /// The first and last row on the screen, and the screen row of the first.
    first: usize,
    last: usize,
    y: u16,
    view: View,
}

impl Shown<'_> {
    fn row(&self, line: usize, cols: (u16, u16)) -> Row<'_> {
        let below = line.checked_sub(self.first).filter(|_| line <= self.last);
        Row {
            text: &self.lines[line],
            cols,
            line,
            x: self.view.at.x,
            y: below.and_then(|n| u16::try_from(n).ok()).map(|n| self.y + n),
        }
    }
}

impl Transcript {
    /// The pieces of the last frame that may name paths.
    pub(crate) fn path_text(&self) -> Vec<PathText> {
        let Some(view) = self.view else {
            return Vec::new();
        };
        let marks = Marks::of(&self.theme);
        let mut out = Vec::new();
        for (rows, y) in self.keys.chunk_by(|a, b| a.0 == b.0).scan(view.at.y, |y, rows| {
            let from = *y;
            *y = y.saturating_add(u16::try_from(rows.len()).unwrap_or(u16::MAX));
            Some((rows, from))
        }) {
            let (Some(&(at, first)), Some(&(_, last))) = (rows.first(), rows.last()) else {
                continue;
            };
            let Some(block) = self.blocks.get(at) else {
                continue;
            };
            let shown = Shown {
                lines: block.laid(),
                first,
                last,
                y,
                view,
            };
            if shown.lines.get(last).is_some() {
                pieces(block, at, &shown, &marks, &mut out);
            }
        }
        out
    }
}

/// The pieces of `block`, which is number `at`.
fn pieces(block: &Block, at: usize, shown: &Shown<'_>, marks: &Marks, out: &mut Vec<PathText>) {
    match &block.kind {
        Kind::Text(_) => {
            for flow in flows(shown, marks) {
                let named = scan(&flow);
                if !named.is_empty() {
                    out.push(PathText { block: at, flow, named });
                }
            }
        }
        Kind::Tool(tool) if tool.title.is_none() && FILE_TOOLS.contains(&tool.name.as_str()) => {
            out.extend(header(tool, shown).map(|(flow, named)| PathText {
                block: at,
                flow,
                named: vec![named],
            }));
        }
        _ => {}
    }
}

/// How the theme draws code and links.
pub(super) struct Marks {
    code: Color,
    link: Color,
}

impl Marks {
    pub(super) fn of(theme: &Theme) -> Self {
        Self {
            code: theme.color(Token::MdCode),
            link: theme.color(Token::MdLink),
        }
    }

    pub(super) fn mark(&self, style: &Style) -> Mark {
        let link = style.add_modifier.contains(Modifier::UNDERLINED);
        match style.fg {
            Some(fg) if link && fg == self.link => Mark::Label,
            Some(fg) if fg == self.code => Mark::Code,
            _ => Mark::Plain,
        }
    }
}

/// Whether a row may hold a piece of a path: most rows of an answer do not, and are not read any further.
pub(super) fn hints(line: &Line<'_>, marks: &Marks) -> bool {
    line.spans.iter().any(|span| {
        let text = span.content.as_bytes();
        let dotted = |pair: &[u8]| pair[0] == b'.' && pair[1].is_ascii_alphanumeric();
        text.iter().any(|b| matches!(b, b'/' | b'\\'))
            || text.windows(2).any(dotted)
            || matches!(marks.mark(&span.style), Mark::Code | Mark::Label)
    })
}

/// The paragraphs and table cells of a text block that may hold a path.
fn flows(shown: &Shown<'_>, marks: &Marks) -> Vec<Flow> {
    let from = shown.first.saturating_sub(AROUND);
    let to = (shown.last + AROUND).min(shown.lines.len() - 1);
    let hinted: Vec<bool> = shown.lines[from..=to].iter().map(|line| hints(line, marks)).collect();
    if !hinted.contains(&true) {
        return Vec::new();
    }
    let wrap = usize::from(shown.view.width.saturating_sub(2));
    let rows: Vec<(String, Vec<u16>, bool)> = shown.lines[from..=to]
        .iter()
        .map(|line| {
            let text = line_text(line);
            let bars = bars(&text);
            let hard = text.starts_with("   ");
            (text, bars, hard)
        })
        .collect();
    let goes_on = |a: &(String, Vec<u16>, bool), b: &(String, Vec<u16>, bool)| {
        a.1 == b.1 && (!a.1.is_empty() || soft_join(&a.0, &b.0, wrap).is_some())
    };
    let mut out = Vec::new();
    let mut line = from;
    for piece in rows.chunk_by(goes_on) {
        let lines = line..line + piece.len();
        line = lines.end;
        if hinted[lines.start - from..lines.end - from].contains(&true) {
            out.extend(piece_flows(shown, marks, piece, lines.start));
        }
    }
    out
}

/// The flows of the rows from `line` on, which are one paragraph or the cells of one row of a table: a flow per column.
fn piece_flows(shown: &Shown<'_>, marks: &Marks, rows: &[(String, Vec<u16>, bool)], line: usize) -> Vec<Flow> {
    let mut out: Vec<Flow> = Vec::new();
    for ((text, bars, hard), line) in rows.iter().zip(line..) {
        let columns: Vec<(u16, u16)> = if bars.is_empty() {
            vec![(gutter(text), shown.view.width.saturating_sub(1))]
        } else {
            // One space on each side of a cell.
            let cell = |side: &[u16]| (side[0] + 2, side[1].saturating_sub(1));
            bars.windows(2).map(cell).collect()
        };
        out.resize_with(columns.len(), Flow::default);
        for (flow, cols) in out.iter_mut().zip(columns) {
            let full = flow.ends_at(shown.view.at.x + cols.1);
            flow.push(shown.row(line, cols), full, *hard, |style| marks.mark(style));
        }
    }
    out
}

/// The columns of the bars of a table's row, two at least; none for another row.
fn bars(row: &str) -> Vec<u16> {
    let behind_the_first = row.trim().strip_prefix('│');
    if !behind_the_first.is_some_and(|rest| rest.ends_with('│')) {
        return Vec::new();
    }
    row.match_indices('│')
        .filter_map(|(at, _)| row.get(..at))
        .filter_map(|head| u16::try_from(text::width(head)).ok())
        .collect()
}

/// The columns in front of a row's text: the padding, the bars of a quote and the bullet of a list item.
fn gutter(row: &str) -> u16 {
    let text = row.trim_start_matches([' ', '│']);
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let numbered = digits > 0
        && text.get(digits..digits + 2).is_some_and(|b| b.starts_with(['.', ')']))
        && text.as_bytes().get(digits + 1) == Some(&b' ');
    let bullet = if text.starts_with("- ") || text.starts_with("* ") || text.starts_with("+ ") {
        2
    } else {
        0
    };
    let cut = if numbered { digits + 2 } else { bullet };
    let text = text.get(cut..).unwrap_or(text);
    let head = row.get(..row.len() - text.len()).unwrap_or_default();
    u16::try_from(text::width(head)).unwrap_or(0)
}

/// The path in the header of a call: the argument in full, though the header may be cut, and the cells that show it.
fn header(tool: &Tool, shown: &Shown<'_>) -> Option<(Flow, Named)> {
    let path = seg_text(&tool.args, "path").or_else(|| seg_text(&tool.args, "file_path"))?;
    // Row 0 is the blank line in front of the block.
    let row = line_text(shown.lines.get(1)?);
    let name = format!(" {}  ", tool.name);
    let from = row.find(&name)? + name.len();
    let shown_text = row.get(from..)?;
    let same = shown_text.chars().zip(path.chars()).take_while(|(a, b)| a == b).count();
    let after: String = shown_text.chars().skip(same).collect();
    // The range behind it (`:120-175`), or the mark of a cut.
    let tail = after.find(char::is_whitespace).unwrap_or(after.len());
    let end = shown_text.chars().take(same).map(char::len_utf8).sum::<usize>() + tail;
    let col = |bytes: usize| {
        row.get(..bytes)
            .map(text::width)
            .and_then(|width| u16::try_from(width).ok())
    };
    let mut flow = Flow::default();
    flow.push(shown.row(1, (col(from)?, col(from + end)?)), false, false, |_| {
        Mark::Plain
    });
    let line = tool.args.get("offset").and_then(serde_json::Value::as_u64);
    let text = line.map_or_else(|| path.clone(), |line| format!("{path}:{line}"));
    let named = Named {
        ask: Ask {
            text,
            look: Look::Exact,
        },
        span: 0..flow.len(),
    };
    (flow.len() > 0).then_some((flow, named))
}
