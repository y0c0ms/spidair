//! The `/resume` panel's preview of the highlighted session: a header (folder, model, created and updated times, message
//! count) over the last messages, newest at the bottom, a tool call on one line. The host reads the tail of the session
//! file (a sesync row: its converted copy) and answers with a [`PreviewBody`]; this module only lays the answer out.

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::resume::{Look, cut};

/// One line of the preview's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEntry {
    /// A user message's text.
    User(String),
    /// An assistant message's text.
    Assistant(String),
    /// A tool call the assistant made: the tool's name, and what it was called with (cut to one line).
    Tool {
        /// The tool's name.
        name: String,
        /// The argument that says what the call does (its command, its path), or empty.
        summary: String,
    },
}

/// What the host read of a session's tail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewBody {
    /// The model of the newest answer (empty when the tail does not say).
    pub model: String,
    /// When the session started, `YYYY-MM-DD HH:MM` (empty when unknown).
    pub created: String,
    /// When the file last changed, `YYYY-MM-DD HH:MM` (empty when unknown).
    pub updated: String,
    /// The message count, when the host counted the whole session (sesync's converted copy); `None` leaves the row's own.
    pub messages: Option<u64>,
    /// The last messages, oldest first.
    pub lines: Vec<PreviewEntry>,
}

/// A preview the panel holds for a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewState {
    /// Requested; the host has not answered yet.
    Loading,
    /// Read.
    Ready(PreviewBody),
    /// The host could not read it, and says why.
    Failed(String),
}

/// The preview's header: the row's own facts, with the read's model and times once they are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// The folder the session ran in (`(no folder)` when unknown).
    pub folder: String,
    /// The model (empty when unknown).
    pub model: String,
    /// When the session started (empty until read).
    pub created: String,
    /// When the file last changed (empty until read).
    pub updated: String,
    /// The message count (`None` when it is not known).
    pub messages: Option<u64>,
}

/// The preview's lines in a pane `width` columns wide and `height` rows tall: the header, then the newest messages that
/// fit under it. `state` is `None` while the panel has not asked for the row (nothing is drawn under the header).
pub(super) fn lines(
    state: Option<&PreviewState>,
    header: &Header,
    width: usize,
    height: usize,
    look: &Look,
) -> Vec<Line<'static>> {
    let mut out = header_lines(header, width, look);
    let body_rows = height.saturating_sub(out.len());
    match state {
        None => {}
        Some(PreviewState::Loading) => out.push(note("loading…", width, look.muted)),
        Some(PreviewState::Failed(why)) => out.push(note(why, width, look.error)),
        Some(PreviewState::Ready(body)) if body.lines.is_empty() => {
            out.push(note("(no messages)", width, look.muted));
        }
        Some(PreviewState::Ready(body)) => {
            let start = body.lines.len().saturating_sub(body_rows);
            out.extend(body.lines[start..].iter().map(|entry| entry_line(entry, width, look)));
        }
    }
    out.truncate(height);
    out
}

/// The folder, then the model and the message count, the start and the last change, and a blank line.
fn header_lines(header: &Header, width: usize, look: &Look) -> Vec<Line<'static>> {
    let mut facts = Vec::new();
    if !header.model.is_empty() {
        facts.push(header.model.clone());
    }
    facts.push(
        header
            .messages
            .map_or_else(|| "? messages".to_owned(), |n| format!("{n} messages")),
    );
    vec![
        note(&header.folder, width, look.accent),
        note(&facts.join(" · "), width, look.dim),
        note(&format!("created {}", header.created), width, look.muted),
        note(&format!("updated {}", header.updated), width, look.muted),
        Line::default(),
    ]
}

/// One message line: `you › ` or `ai › ` before the text, a tool call as `▸ name: summary`.
fn entry_line(entry: &PreviewEntry, width: usize, look: &Look) -> Line<'static> {
    let (marker, text, style) = match entry {
        PreviewEntry::User(text) => ("you › ", text.clone(), look.text),
        PreviewEntry::Assistant(text) => ("ai  › ", text.clone(), look.text),
        PreviewEntry::Tool { name, summary } => ("▸ ", format!("{name}: {summary}"), look.muted),
    };
    let room = width.saturating_sub(marker.width());
    Line::from(vec![
        Span::styled(marker.to_owned(), look.dim),
        Span::styled(cut(&text, room), style),
    ])
}

/// One line of text cut to `width` columns.
fn note(text: &str, width: usize, style: ratatui::style::Style) -> Line<'static> {
    Line::from(Span::styled(cut(text, width), style))
}
