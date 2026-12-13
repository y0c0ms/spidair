//! Rendering a fence with `mermaid-text`, the width gate and the placeholder text.

use mermaid_text::detect::{DiagramKind, detect};
use unicode_width::UnicodeWidthStr;

use super::{Diagram, Kind};
use crate::text::slice_or_empty;

/// Render a Mermaid fence to text at its natural width. `None` when the kind is not one the panel draws, or the
/// source does not parse; the caller then shows the raw fence.
#[must_use]
pub fn render(source: &str) -> Option<Diagram> {
    let kind = match detect(source).ok()? {
        DiagramKind::Flowchart => Kind::Flowchart,
        DiagramKind::Sequence => Kind::Sequence,
        DiagramKind::State => Kind::State,
        DiagramKind::Class => Kind::Class,
        _ => return None,
    };
    let text = mermaid_text::render(source).ok()?;
    let lines: Vec<String> = text.lines().map(|l| l.trim_end().to_owned()).collect();
    if lines.iter().all(|l| l.trim().is_empty()) {
        return None;
    }
    let width = lines
        .iter()
        .map(|l| UnicodeWidthStr::width(l.as_str()))
        .max()
        .unwrap_or(0);
    Some(Diagram {
        kind,
        title: title(kind, source),
        width: u16::try_from(width).unwrap_or(u16::MAX),
        height: u16::try_from(lines.len()).unwrap_or(u16::MAX),
        lines,
    })
}

/// Whether the diagram fits in `max_cols` columns. A diagram that does not fit is shown as the raw fence.
#[must_use]
pub fn fits(d: &Diagram, max_cols: u16) -> bool {
    d.width <= max_cols
}

/// The transcript's line for a mermaid fence that is still streamed: the diagram is drawn when the fence closes.
pub const DRAWING_PLACEHOLDER: &str = "◆ diagram: drawing…";

/// The one-line stand-in for a diagram that is shown in the panel.
#[must_use]
pub fn placeholder(d: &Diagram) -> String {
    format!("◆ diagram: {} — in the side panel; click to reopen", d.title)
}

/// Why `source` does not render: the renderer's message, or a note that the panel does not draw the kind.
#[must_use]
pub fn error(source: &str) -> String {
    match mermaid_text::render(source) {
        Err(e) => e.to_string(),
        Ok(_) => "the side panel does not draw this kind of diagram".to_owned(),
    }
}

/// The panel's view of a fence that does not render: a box titled `diagram error` holding the reason, wrapped to
/// [`ERROR_COLS`] columns.
#[must_use]
pub fn failure(reason: &str) -> Diagram {
    let mut lines = Vec::new();
    for line in reason.lines() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            lines.push(String::new());
        }
        for chunk in chars.chunks(ERROR_COLS) {
            lines.push(chunk.iter().collect());
        }
    }
    let width = lines
        .iter()
        .map(|l| UnicodeWidthStr::width(l.as_str()))
        .max()
        .unwrap_or(0);
    Diagram {
        kind: Kind::Error,
        title: "diagram error".to_owned(),
        width: u16::try_from(width).unwrap_or(u16::MAX),
        height: u16::try_from(lines.len()).unwrap_or(u16::MAX),
        lines,
    }
}

/// Columns an error message is wrapped to in the panel.
const ERROR_COLS: usize = 60;

/// The first node label of a flowchart (`A[Label]`, `A(Label)`, `A{Label}`), else the header line.
fn title(kind: Kind, source: &str) -> String {
    let header = source
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let label = (kind == Kind::Flowchart)
        .then(|| source.lines().skip(1).find_map(first_label))
        .flatten();
    label.unwrap_or_else(|| header.to_owned())
}

/// The text inside the first bracket pair of a line that has a non-empty label.
fn first_label(line: &str) -> Option<String> {
    let start = line.find(['[', '(', '{'])?;
    let rest = slice_or_empty(line, start..);
    let close = rest.find([']', ')', '}'])?;
    let inner = slice_or_empty(rest, 1..close).trim_matches(|c: char| c == '"' || c == '[' || c == '(' || c == ' ');
    (!inner.is_empty()).then(|| inner.to_owned())
}
