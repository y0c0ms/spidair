//! In-app mouse selection, per pane. A drag belongs to the pane its press starts in: the chat (the transcript), the
//! side panel beside it, or the prompt (the editor at the bottom). The chat selection is anchored to layout rows
//! (block, line) and columns, so a wheel scroll during a drag keeps its text; its copy takes the rows as the view
//! wraps them, and joins the rows of one wrapped paragraph back together (see [`crate::transcript::soft_join`]). The
//! run panel selection is anchored to screen rows and columns of the panel: its text is read from the frame the panel
//! drew last, so a scroll of the panel moves the text under a selection (a known limit, see DECISIONS.md). The prompt
//! selection is anchored to buffer points (line, char column, see [`crate::editor::Editor::pos_at`]): a scroll or a
//! resize keeps its text, and its copy reads the buffer.
//!
//! The highlight is painted over the frame after the panes are drawn (the prompt's after the editor, the input being
//! painted last). On release the text goes out as OSC 52 (always, queued for the terminal with the next frame) and
//! through `wl-copy` when `WAYLAND_DISPLAY` is set.

use std::time::Instant;

use crossterm::event::MouseEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthChar;

use super::App;
use crate::clipboard;
use crate::panel::tabs;
use crate::widgets::Level;

/// Box-drawing characters of the rules and frames a table or a divider is drawn with.
const FRAME_CHARS: &str = "─┌┐└┘├┤┬┴┼═┃";

/// Which pane a selection lies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pane {
    /// The transcript: the points are (block, line, column).
    Chat,
    /// The side panel: the points are (screen row, 0, column), relative to the panel's area.
    Panel,
    /// The prompt: the points are (line, char column, 0) in the editor's buffer.
    Prompt,
}

/// A point of a selection: (block or panel row, line in the block or 0, column relative to the pane's left edge).
/// The prompt's points are the other way round, (buffer line, char column, 0), so that their order is the buffer's.
type Point = (usize, usize, usize);

/// A selection from the press (`anchor`) to the last drag position (`focus`), both cells included.
#[derive(Debug, Clone, Copy)]
pub(super) struct Selection {
    pane: Pane,
    anchor: Point,
    focus: Point,
    /// A chat selection of the Agent's transcript (the one that history is turned into blocks in front of): its block
    /// indices move with the blocks history adds (see [`App::sync_selection`]).
    agent_chat: bool,
    /// The transcript's [`prepended`](crate::transcript::Transcript::prepended) count when the indices were last right.
    seen: usize,
}

impl Selection {
    /// The two ends, first then last.
    fn ordered(&self) -> (Point, Point) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// The clipboard of the copies: the OSC 52 bytes the next frame writes to the terminal, and whether a copy also goes
/// to `wl-copy` (set under Wayland by [`App::run`](super::App)).
#[derive(Debug, Default)]
pub(super) struct Clipboard {
    /// Queued terminal bytes, see [`App::take_terminal_bytes`].
    pending: Vec<u8>,
    wayland: bool,
}

/// The side panel as it was drawn last: its area (the divider column, the header row and the body) and the symbol of
/// every cell of it, to copy from and to find its divider (the panel's left border column).
#[derive(Debug, Default)]
pub(super) struct PanelText {
    pub(super) area: Rect,
    rows: Vec<Vec<String>>,
}

impl PanelText {
    /// Reads the cells of `area` from `buf` (an empty area clears the copy: no panel is shown).
    pub(super) fn capture(&mut self, buf: &Buffer, area: Rect) {
        self.area = area;
        self.rows = (area.y..area.bottom()).map(|y| symbols(buf, area, y)).collect();
    }

    /// The symbol at relative `(column, row)`, `""` outside.
    fn symbol(&self, column: usize, row: usize) -> &str {
        self.rows
            .get(row)
            .and_then(|r| r.get(column))
            .map_or("", String::as_str)
    }
}

/// The symbols of row `y` across `area`. A wide character covers the cells after it: they add nothing to the text.
fn symbols(buf: &Buffer, area: Rect, y: u16) -> Vec<String> {
    let mut covered = 0;
    let symbol = |x| {
        if covered > 0 {
            covered -= 1;
            return String::new();
        }
        let symbol = buf[(x, y)].symbol();
        covered = crate::text::width(symbol).saturating_sub(1);
        symbol.to_owned()
    };
    (area.x..area.right()).map(symbol).collect()
}

impl App {
    /// The pane divider: the panel's left columns, which the panel draws its border on. A press there starts no
    /// selection; the resize of the panel (the divider's drag) takes it.
    pub(super) fn is_pane_divider(&self, column: u16) -> bool {
        let area = self.panel_text.area;
        area.width > 0 && column >= area.x && column < area.x.saturating_add(crate::panel::side::DIVIDER_COLS)
    }

    /// A left press at `m` (not a diagram placeholder, a dialog, the frame's hint or an overlay): starts a selection in
    /// the pane under it. Replaces any selection.
    pub(super) fn select_press(&mut self, m: MouseEvent) {
        self.press_link(m);
        self.selection = None;
        if !self.dialogs.is_empty() || self.is_pane_divider(m.column) {
            return;
        }
        let pos = Position::new(m.column, m.row);
        // With a file on show the transcript is not on screen, though its area is the pane's: nothing there is selected.
        let at = if self.transcript_area.contains(pos) && !self.edit.is_open() {
            let row = m.row - self.transcript_area.y;
            self.shown_transcript()
                .row_key(row)
                .map(|(block, line)| (Pane::Chat, (block, line, 0)))
        } else if self.panel_text.area.contains(pos) {
            let row = usize::from(m.row - self.panel_text.area.y);
            Some((Pane::Panel, (row, 0, 0)))
        } else {
            self.prompt_press(pos).map(|point| (Pane::Prompt, point))
        };
        let Some((pane, point)) = at else {
            return;
        };
        let point = self.column_of(pane, m.column, point);
        let agent_chat = pane == Pane::Chat && matches!(self.tabs.current(), tabs::Current::Agent);
        self.selection = Some(Selection {
            pane,
            anchor: point,
            focus: point,
            agent_chat,
            seen: self.transcript.prepended(),
        });
    }

    /// Moves the agent's chat selection by the blocks history added in front of the transcript since it was last right
    /// (or dropped from there): its rows are the same rows after the blocks move, so the text it covers and the copy of it
    /// do not change. A selection of history that was dropped goes with it.
    pub(super) fn sync_selection(&mut self) {
        let prepended = self.transcript.prepended();
        let Some(sel) = self.selection.as_mut() else {
            return;
        };
        if sel.agent_chat && sel.seen != prepended {
            // Where a block that was at `block` is now; `None` when it was dropped.
            let moved = |block: usize| (block + prepended).checked_sub(sel.seen);
            let (Some(anchor), Some(focus)) = (moved(sel.anchor.0), moved(sel.focus.0)) else {
                self.selection = None;
                return;
            };
            sel.anchor.0 = anchor;
            sel.focus.0 = focus;
        }
        sel.seen = prepended;
    }

    /// A drag: the focus follows the pointer, clamped to the pane the selection started in.
    pub(super) fn select_drag(&mut self, m: MouseEvent) {
        self.drag_off_link();
        let Some(sel) = self.selection else {
            return;
        };
        let focus = match sel.pane {
            Pane::Prompt => {
                let Some(point) = self.prompt_point(m) else {
                    return;
                };
                point
            }
            Pane::Chat => {
                let area = self.transcript_area;
                let row = m.row.clamp(area.y, area.bottom().saturating_sub(1));
                let Some((block, line)) = self.shown_transcript().row_key(row - area.y) else {
                    return;
                };
                (block, line, 0)
            }
            Pane::Panel => {
                let area = self.panel_text.area;
                let row = m.row.clamp(area.y, area.bottom().saturating_sub(1));
                (usize::from(row - area.y), 0, 0)
            }
        };
        let focus = self.column_of(sel.pane, m.column, focus);
        self.selection = Some(Selection { focus, ..sel });
    }

    /// The prompt point under `m`, clamped to the prompt's text cells: a drag past its edge keeps the nearest one.
    fn prompt_point(&mut self, m: MouseEvent) -> Option<Point> {
        let area = self.input_area;
        let text = self.editor.text_area(area)?;
        let column = m.column.clamp(text.x, text.right().saturating_sub(1));
        let row = m.row.clamp(text.y, text.bottom().saturating_sub(1));
        let (line, col) = self.editor.pos_at(area, Position::new(column, row))?;
        Some((line, col, 0))
    }

    /// The prompt point under the press `pos` (the prompt's cells only: the frame's items and hint, the borders and
    /// the space below the last row hold no text).
    fn prompt_press(&mut self, pos: Position) -> Option<Point> {
        let area = self.input_area;
        if !area.contains(pos) || self.editor.frame_hint_at(area, pos) {
            return None;
        }
        let (line, col) = self.editor.pos_at(area, pos)?;
        Some((line, col, 0))
    }

    /// True while the selection in progress is a press in the run panel that has not moved: a click, which the side
    /// panel's view takes on the release.
    pub(super) fn panel_click(&self) -> bool {
        self.selection
            .is_some_and(|sel| sel.pane == Pane::Panel && sel.anchor == sel.focus)
    }

    /// A release: a drag that covered text is copied and its highlight stays until the next press. A click selects
    /// nothing (in the side panel the view takes the click, see `panel_click`): true for one.
    pub(super) fn select_release(&mut self, now: Instant) -> bool {
        let Some(sel) = self.selection else {
            return false;
        };
        if sel.anchor == sel.focus {
            self.selection = None;
            return true;
        }
        let text = self.selected_text(&sel);
        if !text.is_empty() {
            self.copy(&text, now);
        }
        false
    }

    /// Clamps the column of `column` to the pane and makes it relative to the pane's left edge. The prompt's points
    /// are buffer points, mapped by the editor already.
    fn column_of(&self, pane: Pane, column: u16, (block, line, _): Point) -> Point {
        let area = match pane {
            Pane::Chat => self.transcript_area,
            Pane::Panel => self.panel_text.area,
            Pane::Prompt => return (block, line, 0),
        };
        let col = column.clamp(area.x, area.right().saturating_sub(1)) - area.x;
        (block, line, usize::from(col))
    }

    /// The text of `sel`: chat rows with their wrapping undone, the panel's rows (not its divider), or the prompt's
    /// buffer text between its points (a wrapped row adds no `\n`, a line end does).
    fn selected_text(&mut self, sel: &Selection) -> String {
        let (s, e) = sel.ordered();
        match sel.pane {
            Pane::Chat => self.chat_text(s, e),
            Pane::Panel => self.panel_text_of(s.0, e.0, (s, e)),
            Pane::Prompt => self.editor.text_between((s.0, s.1), (e.0, e.1)),
        }
    }

    /// The chat rows from `s` to `e`: a row joins the one above when it is the same paragraph wrapped.
    fn chat_text(&mut self, s: Point, e: Point) -> String {
        let mut out = String::new();
        for (i, row) in self
            .shown_transcript_mut()
            .rows_text((s.0, s.1), (e.0, e.1))
            .iter()
            .enumerate()
        {
            let (lo, hi) = span((row.key.0, row.key.1), s, e);
            let text = clean(&slice_cols(&row.text, lo, hi));
            match row.join {
                Some(sep) if i > 0 && !out.is_empty() && !text.is_empty() => {
                    out.push_str(sep);
                    out.push_str(text.trim_start());
                }
                _ if i > 0 => {
                    out.push('\n');
                    out.push_str(&text);
                }
                _ => out.push_str(&text),
            }
        }
        out.trim_matches('\n').to_owned()
    }

    /// The panel rows `first..=last`, each cut to the span `(s, e)` covers in it, one per line; the divider is skipped.
    fn panel_text_of(&self, first: usize, last: usize, (s, e): (Point, Point)) -> String {
        let lines: Vec<String> = (first..=last)
            .filter(|&row| self.panel_text.symbol(0, row) != "├")
            .map(|row| {
                let (lo, hi) = span((row, 0), s, e);
                let lo = lo.max(usize::from(crate::panel::side::DIVIDER_COLS));
                let hi = hi.min(usize::from(self.panel_text.area.width.saturating_sub(1)));
                let cells: String = (lo..=hi).map(|c| self.panel_text.symbol(c, row)).collect();
                cells.trim_end().to_owned()
            })
            .collect();
        lines.join("\n").trim_end().to_owned()
    }

    /// Puts `text` on the clipboard: OSC 52 (queued for the terminal), and `wl-copy` under Wayland.
    fn copy(&mut self, text: &str, now: Instant) {
        let Some(sequence) = clipboard::osc52_sequence(text) else {
            self.widgets
                .notify("Selection too large for the clipboard", Level::Error, now);
            return;
        };
        self.clipboard.pending.extend_from_slice(sequence.as_bytes());
        if self.clipboard.wayland {
            clipboard::run_command("wl-copy", &["-t", "text/plain"], text);
        }
        self.widgets.notify("Copied selection", Level::Info, now);
    }

    /// Paints the selection's highlight over the frame: the chat rows and the panel's rows, not the divider. The
    /// prompt is the input, painted after this: [`App::paint_prompt_selection`] draws its highlight.
    pub(super) fn paint_selection(&self, buf: &mut Buffer) {
        let Some(sel) = self.selection else {
            return;
        };
        let (s, e) = sel.ordered();
        let area = match sel.pane {
            Pane::Chat => self.transcript_area,
            Pane::Panel => self.panel_text.area,
            Pane::Prompt => return,
        };
        let style = Style::new().add_modifier(Modifier::REVERSED);
        for row in 0..area.height {
            let key = match sel.pane {
                Pane::Chat => self.shown_transcript().row_key(row),
                Pane::Panel if self.panel_text.symbol(0, usize::from(row)) == "├" => None,
                Pane::Panel => Some((usize::from(row), 0)),
                Pane::Prompt => None,
            };
            let Some(key) = key.filter(|&k| k >= (s.0, s.1) && k <= (e.0, e.1)) else {
                continue;
            };
            let (mut lo, hi) = span(key, s, e);
            // The panel's divider columns are not text: the highlight starts after them.
            if sel.pane == Pane::Panel {
                lo = lo.max(usize::from(crate::panel::side::DIVIDER_COLS));
            }
            let hi = hi.min(usize::from(area.width).saturating_sub(1));
            for col in lo..=hi {
                let x = area.x + u16::try_from(col).unwrap_or(u16::MAX);
                buf.set_style(Rect::new(x, area.y + row, 1, 1), style);
            }
        }
    }

    /// Paints a prompt selection over the rows the editor drew (called after the input, which is painted last): the
    /// text cells of the selection only, never the frame's borders, its items or the spinner's cursor cell.
    pub(super) fn paint_prompt_selection(&self, buf: &mut Buffer) {
        // With a dialog in front the input area is the dialog's: the editor is not on screen to highlight.
        if !self.dialogs.is_empty() {
            return;
        }
        let Some(sel) = self.selection.filter(|sel| sel.pane == Pane::Prompt) else {
            return;
        };
        let (s, e) = sel.ordered();
        let style = Style::new().add_modifier(Modifier::REVERSED);
        for cell in self.editor.selection_cells(self.input_area, (s.0, s.1), (e.0, e.1)) {
            buf.set_style(cell, style);
        }
    }

    /// Takes the terminal sequences queued since the last call (the clipboard's OSC 52): the terminal writes them
    /// after the frame.
    pub fn take_terminal_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.clipboard.pending)
    }

    /// Queues a sequence for the terminal; it goes out after the next frame.
    pub(super) fn queue_terminal_bytes(&mut self, bytes: &[u8]) {
        self.clipboard.pending.extend_from_slice(bytes);
    }

    /// Sets whether a copy also goes to `wl-copy` (the host's `WAYLAND_DISPLAY`).
    pub(super) fn set_wayland_copy(&mut self) {
        self.clipboard.wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    }
}

/// The columns of the row `key` that the selection `s..=e` covers in it, first and last (inclusive); never column 0,
/// the padding or border column.
fn span(key: (usize, usize), s: Point, e: Point) -> (usize, usize) {
    let lo = if key == (s.0, s.1) { s.2 } else { 0 };
    let hi = if key == (e.0, e.1) { e.2 } else { usize::MAX };
    (lo.max(1), hi)
}

/// The part of `text` whose cells lie in columns `lo..=hi`.
fn slice_cols(text: &str, lo: usize, hi: usize) -> String {
    let mut col = 0;
    let mut out = String::new();
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if col >= lo && col <= hi {
            out.push(c);
        }
        col += w;
    }
    out
}

/// A row of the chat or the panel as copied: no gutters, no borders. Frame rows (rules, table frames) copy as nothing;
/// a quote's `│ ` gutter is dropped; the cells of a table are joined by spaces.
fn clean(row: &str) -> String {
    let row = row.trim_end();
    if row.chars().all(|c| c == ' ' || c == '│' || FRAME_CHARS.contains(c)) {
        return String::new();
    }
    match row.matches('│').count() {
        0 => row.to_owned(),
        1 => match row.trim_start().strip_prefix("│ ") {
            Some(rest) => rest.trim_end().to_owned(),
            None => row.replace('│', " ").split_whitespace().collect::<Vec<_>>().join(" "),
        },
        _ => row.replace('│', " ").split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};

    use super::*;
    use crate::Theme;
    use crate::app::UiRequest;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A resumed session: `entry N` prompts and `reply N` answers, oldest first.
    fn history(turns: usize) -> Vec<AgentEvent> {
        (0..turns)
            .flat_map(|i| {
                let prompt = AgentEvent::MessageEnd {
                    message: Box::new(Message::User(UserMessage::new(format!("entry {}", 2 * i)))),
                };
                let answer = AgentEvent::MessageEnd {
                    message: Box::new(Message::Assistant(AssistantMessage {
                        content: vec![ContentBlock::text(format!("reply {}", 2 * i + 1))],
                        stop_reason: StopReason::Stop,
                        ..AssistantMessage::default()
                    })),
                };
                [prompt, answer]
            })
            .collect()
    }

    fn draw(app: &mut App) {
        let mut term = Terminal::new(TestBackend::new(60, 14)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
    }

    /// The text a copy of the selection takes, as the release copies it.
    fn copied(app: &mut App) -> String {
        let sel = app.selection.expect("a selection");
        app.selected_text(&sel)
    }

    /// A drag over the chat's first rows, then scrolling up until history turns into blocks in front of the selection:
    /// the copy still takes the same text (the selection's block indices follow the blocks).
    #[test]
    fn a_selection_keeps_its_text_when_history_is_prepended() {
        let mut app = App::new(Theme::default());
        app.load_history(history(1500), Instant::now());
        draw(&mut app);
        app.select_press(mouse(MouseEventKind::Down(MouseButton::Left), 0, 2));
        app.select_drag(mouse(MouseEventKind::Drag(MouseButton::Left), 40, 9));
        let before = copied(&mut app);
        assert!(before.contains("reply"), "the selection covers text: {before:?}");
        // The first draw already turned the tail into blocks in front of the selection's: count from here.
        let shown = app.transcript.prepended();
        for _ in 0..10_000 {
            if app.transcript.prepended() > shown {
                break;
            }
            app.transcript.scroll_by(-5);
            draw(&mut app);
        }
        assert!(
            app.transcript.prepended() > shown,
            "scrolling up never prepended history"
        );
        draw(&mut app);
        assert_eq!(copied(&mut app), before, "the copy after the prepend takes other text");
    }

    /// Stored history in pieces of 100 turns, for the drop at the bottom.
    #[derive(Debug)]
    struct Stored(Vec<AgentEvent>);

    impl crate::transcript::OlderHistory for Stored {
        fn end(&self) -> usize {
            self.0.len()
        }

        fn read_before(&mut self, end: usize) -> crate::transcript::OlderPiece {
            let start = end.saturating_sub(200);
            crate::transcript::OlderPiece {
                start,
                events: self.0[start..end].to_vec(),
                missing: 0,
            }
        }
    }

    /// History read from the store is dropped again at the bottom: a selection in the rows that stay keeps its text, and
    /// one in the rows that are dropped goes with them.
    #[test]
    fn a_selection_follows_the_drop_of_stored_history() {
        let mut app = App::new(Theme::default());
        let mut older = history(1500);
        let tail = older.split_off(2 * 1400);
        app.load_history(tail, Instant::now());
        app.handle_ui(UiRequest::OlderHistory(Box::new(Stored(older))), Instant::now());
        draw(&mut app);
        app.transcript.scroll_by(-700);
        draw(&mut app);
        let loaded = app.transcript.len();
        assert!(app.transcript.prepended() > 0);
        // In the dropped rows.
        app.transcript.scroll_to_top();
        draw(&mut app);
        app.select_press(mouse(MouseEventKind::Down(MouseButton::Left), 0, 2));
        app.select_drag(mouse(MouseEventKind::Drag(MouseButton::Left), 40, 9));
        assert!(app.selection.is_some());
        app.transcript.scroll_to_bottom();
        draw(&mut app);
        assert!(app.transcript.len() < loaded, "the stored history was dropped");
        assert!(app.selection.is_none(), "its selection went with it");
        // In the rows that stay: selected while history above is loaded, then dropped.
        app.transcript.scroll_to_top();
        app.transcript.scroll_to_bottom();
        app.select_press(mouse(MouseEventKind::Down(MouseButton::Left), 0, 2));
        app.select_drag(mouse(MouseEventKind::Drag(MouseButton::Left), 40, 9));
        // Copied before the frame that drops the history, so the two copies are from either side of the drop.
        let before = copied(&mut app);
        assert!(before.contains("reply"), "{before:?}");
        let held = app.transcript.len();
        draw(&mut app);
        assert!(app.transcript.len() < held, "the stored history was dropped");
        assert_eq!(copied(&mut app), before, "the copy after the drop takes other text");
    }
}
