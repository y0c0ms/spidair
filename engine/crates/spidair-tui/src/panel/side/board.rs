//! The Board tab of the side panel: the cards of the repository, in rows by state. It replaces the Inbox tab (spec-mode
//! §7.4, O3; the carry-over of the 2026-12-17 Inbox decisions is §13 item 13). The session's open questions are not the
//! Board's: they are the Todo tab's Needs you (see [`super::todo`]). Needs you here lists the cards whose status is
//! `needs-you`.
//!
//! The rows are the seven states of [`Row`]. Cards scroll sideways inside their row, with no limit on how many a row
//! shows. Keys:
//!
//! - `←` `→` select in the row (and scroll it); `↑` `↓` move to the nearest card of the previous or next row.
//! - `enter` opens the card's details: its title, branch, summary, history and answers. `esc` closes them.
//! - A click selects a card, and a click on the selected card opens it. The wheel scrolls the rows up and down; a
//!   horizontal wheel, or Shift with the wheel, scrolls the row under the pointer sideways.
//! - When a row has more cards than fit, a scrollbar under the rows shows where the active row is; a click on it jumps.
//! - `shift` with an arrow is P2's move or reorder; in P1 it does nothing.
//!
//! The view writes nothing. Its cards are read from `docs/engine/changes/` (see [`card`]) only while the tab is shown: a
//! scan on the first draw, then every [`SCAN_EVERY`]. Hidden, it has no timer and does no work
//! (`~/works/perf-audit-20261220.md`, R2).

mod card;
mod render;

use std::any::Any;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

pub use card::{CHANGES_DIR, Card, CardStore, Row};
use card::{repo_root, unsaved_paths};

use super::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon};
use crate::panel::wheel::Wheel;

/// How often a shown Board rescans its folder.
pub const SCAN_EVERY: Duration = Duration::from_secs(5);

/// The rows' cursor: the row and the card's place in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// The row, an index into [`Row::ALL`].
    pub row: usize,
    /// The card's place in the row.
    pub index: usize,
}

/// A button or a card drawn last frame: its place on the screen and the card it selects.
#[derive(Debug, Clone, Copy)]
struct Hit {
    area: Rect,
    cursor: Cursor,
}

/// The Board tab. See the [module docs](self).
pub struct BoardView {
    /// The session's folder; the repository is found from it on the first scan.
    cwd: Option<PathBuf>,
    /// The folder and the repository top level found for it (`None` outside a repository).
    root: Option<(PathBuf, Option<PathBuf>)>,
    store: CardStore,
    cards: Vec<Card>,
    cursor: Cursor,
    /// The first visible card of each row (its horizontal scroll).
    scroll: [usize; Row::ALL.len()],
    /// The first visible row (the rows scroll up and down when the panel is short).
    band_top: usize,
    /// The id of the card whose details are open.
    opened: Option<String>,
    /// The first visible line of the details.
    detail_top: usize,
    /// Whether the tab opens at the full width of its panel (Alt+Shift+B).
    full: bool,
    shown: bool,
    scanned: Option<Instant>,
    /// Where the last frame drew the cards, for a click.
    hits: Vec<Hit>,
    /// The next frame scrolls to the cursor. Set by every move of the cursor and by a new panel size; the wheel and the
    /// scrollbar clear it, so what they scrolled stays.
    follow: bool,
    /// The cards per row and the bands of the last frame: a change of either follows the cursor again.
    shape: (usize, usize),
    /// Where the last frame drew each row's band, for the wheel over a row.
    bands: Vec<(Rect, usize)>,
    /// The row the scrollbar shows: the last one selected or scrolled.
    active_row: usize,
    /// The scrollbar of the last frame: its track, its row and the row's largest scroll.
    bar: Option<(Rect, usize, usize)>,
}

impl Default for BoardView {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardView {
    /// The Board with no folder and no cards.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cwd: None,
            root: None,
            store: CardStore::default(),
            cards: Vec::new(),
            cursor: Cursor::default(),
            scroll: [0; Row::ALL.len()],
            band_top: 0,
            opened: None,
            detail_top: 0,
            follow: true,
            shape: (0, 0),
            bands: Vec::new(),
            active_row: 0,
            bar: None,
            full: false,
            shown: false,
            scanned: None,
            hits: Vec::new(),
        }
    }

    /// Points the Board at the session's folder. Nothing is read until the tab is shown.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.cwd.as_deref() == Some(cwd.as_path()) {
            return;
        }
        self.cwd = Some(cwd);
        self.root = None;
        self.store = CardStore::default();
        self.cards.clear();
        self.scanned = None;
        self.opened = None;
        self.clamp_cursor();
    }

    /// Opens the tab at the full width of its panel (Alt+Shift+B), or back at the user's width.
    pub fn set_full(&mut self, full: bool) {
        self.full = full;
    }

    /// Whether the tab opens at the full width.
    #[must_use]
    pub fn full(&self) -> bool {
        self.full
    }

    /// The cards read at the last scan, in row order.
    #[must_use]
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// The number of items in Needs you: the cards whose status is `needs-you` (the badge).
    #[must_use]
    pub fn needs_you(&self) -> usize {
        self.row_items(Row::NeedsYou).len()
    }

    /// The cards of `row`, as indices into [`Self::cards`].
    #[must_use]
    pub fn row_items(&self, row: Row) -> Vec<usize> {
        self.cards
            .iter()
            .enumerate()
            .filter(|(_, card)| card.row == row)
            .map(|(i, _)| i)
            .collect()
    }

    /// The index of the card at the cursor, `None` when the row is empty.
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.item(self.cursor)
    }

    /// The cursor, for the tests and the renderer.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Whether the details of a card are open.
    #[must_use]
    pub fn details_open(&self) -> bool {
        self.opened.is_some()
    }

    /// The cards are read again, and the tab's state follows them (a card that left a row, a card whose details are
    /// open that is gone). Returns true when the cards changed.
    fn scan(&mut self, now: Instant) -> bool {
        let Some(cwd) = self.cwd.clone() else {
            return false;
        };
        let known = match &self.root {
            Some((for_cwd, root)) if *for_cwd == cwd => Some(root.clone()),
            _ => None,
        };
        let root = if let Some(root) = known {
            root
        } else {
            let root = repo_root(&cwd);
            self.root = Some((cwd, root.clone()));
            root
        };
        let cards = match root {
            Some(root) => {
                let unsaved = unsaved_paths(&root);
                self.store.refresh(&root.join(CHANGES_DIR), &unsaved)
            }
            None => Vec::new(),
        };
        self.scanned = Some(now);
        let changed = cards != self.cards;
        self.cards = cards;
        self.clamp_cursor();
        if let Some(id) = self.opened.clone()
            && !self.cards.iter().any(|c| c.id == id)
        {
            self.close();
        }
        changed
    }

    /// Keeps the cursor on a card that exists: the row's last card when the row shrank, row 0 when it is empty.
    fn clamp_cursor(&mut self) {
        let len = self.row_items(Row::ALL[self.cursor.row]).len();
        if len == 0 {
            self.cursor.index = 0;
        } else if self.cursor.index >= len {
            self.cursor.index = len - 1;
        }
    }

    /// The index of the card a cursor points at.
    fn item(&self, cursor: Cursor) -> Option<usize> {
        self.row_items(Row::ALL[cursor.row]).get(cursor.index).copied()
    }

    /// Selects `cursor` and keeps it on screen: the row scrolls sideways to it.
    fn select(&mut self, cursor: Cursor) {
        self.cursor = cursor;
        self.follow = true;
        self.active_row = cursor.row;
        let row = cursor.row;
        if cursor.index < self.scroll[row] {
            self.scroll[row] = cursor.index;
        }
    }

    /// Moves the cursor along its row: `forward` or back. Stays put at the row's end.
    fn step(&mut self, forward: bool) {
        let len = self.row_items(Row::ALL[self.cursor.row]).len();
        if forward && self.cursor.index + 1 < len {
            self.cursor.index += 1;
        } else if !forward && self.cursor.index > 0 {
            self.cursor.index -= 1;
        }
        self.select(self.cursor);
    }

    /// Moves to the nearest card of the next (`down`) or the previous row that has one, keeping the column.
    fn move_row(&mut self, down: bool) {
        let mut row = self.cursor.row;
        loop {
            if down && row + 1 < Row::ALL.len() {
                row += 1;
            } else if !down && row > 0 {
                row -= 1;
            } else {
                return;
            }
            let len = self.row_items(Row::ALL[row]).len();
            if len > 0 {
                self.select(Cursor {
                    row,
                    index: self.cursor.index.min(len - 1),
                });
                return;
            }
        }
    }

    /// Scrolls a row sideways by one card. The cursor stays where it is, even when its card leaves the screen.
    fn scroll_row(&mut self, row: usize, forward: bool) {
        self.follow = false;
        self.active_row = row;
        let len = self.row_items(Row::ALL[row]).len();
        if forward && self.scroll[row] + self.shape.0.max(1) < len {
            self.scroll[row] += 1;
        } else if !forward {
            self.scroll[row] = self.scroll[row].saturating_sub(1);
        }
    }

    /// Opens the details of the card at the cursor.
    fn open_selected(&mut self) {
        let opened = self
            .item(self.cursor)
            .and_then(|i| self.cards.get(i))
            .map(|c| c.id.clone());
        if let Some(id) = opened {
            self.opened = Some(id);
            self.detail_top = 0;
        }
    }

    /// Closes the details.
    fn close(&mut self) {
        self.opened = None;
        self.detail_top = 0;
    }

    /// The open card, when the details show one.
    #[must_use]
    pub fn open_card(&self) -> Option<&Card> {
        let id = self.opened.as_ref()?;
        self.cards.iter().find(|c| c.id == *id)
    }

    /// The badge's count, shown while non-zero.
    fn badge_count(&self) -> u32 {
        u32::try_from(self.needs_you()).unwrap_or(u32::MAX)
    }

    /// Renders the Board's body into `area` (see [`render`]).
    fn draw(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        render::draw(self, area, buf, cx);
    }
}

impl SideView for BoardView {
    fn id(&self) -> &'static str {
        "board"
    }

    fn title(&self) -> &'static str {
        "Board"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Board
    }

    fn meta(&self) -> String {
        match self.needs_you() {
            0 => String::new(),
            n => format!("{n} need you"),
        }
    }

    fn badge(&self) -> Badge {
        match self.badge_count() {
            0 => Badge::None,
            n => Badge::Count(n),
        }
    }

    fn wanted_width(&self, total: u16) -> Option<u16> {
        self.full.then_some(total)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.draw(area, buf, cx);
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.opened.is_some() {
            return match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    self.close();
                    true
                }
                KeyCode::Up => {
                    self.detail_top = self.detail_top.saturating_sub(1);
                    true
                }
                KeyCode::Down => {
                    self.detail_top += 1;
                    true
                }
                // A card's details have no keys but these: the rest is not typed into the prompt.
                _ => true,
            };
        }
        if key.modifiers.contains(KeyModifiers::SHIFT) {
            // The moves and the reorder are P2's: a shifted arrow is the Board's, and does nothing yet.
            return matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down);
        }
        match key.code {
            KeyCode::Left => self.step(false),
            KeyCode::Right => self.step(true),
            KeyCode::Up => self.move_row(false),
            KeyCode::Down => self.move_row(true),
            KeyCode::Enter => self.open_selected(),
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        let at = Position {
            x: ev.column,
            y: ev.row,
        };
        // The row under the pointer, else the cursor's: the wheel moves what it points at.
        let row = self
            .bands
            .iter()
            .find(|(band, _)| band.contains(at))
            .map_or(self.cursor.row, |(_, row)| *row);
        let shift = ev.modifiers.contains(KeyModifiers::SHIFT);
        match ev.kind {
            MouseEventKind::ScrollUp if shift => {
                self.scroll_row(row, false);
                true
            }
            MouseEventKind::ScrollDown if shift => {
                self.scroll_row(row, true);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((track, bar_row, max)) = self.bar.filter(|(track, ..)| track.contains(at)) {
                    // A click on the scrollbar puts that part of the row on screen.
                    let span = usize::from(track.width.saturating_sub(1)).max(1);
                    self.follow = false;
                    self.scroll[bar_row] = (usize::from(at.x - track.x) * max + span / 2) / span;
                    return true;
                }
                let Some(hit) = self.hits.iter().find(|h| h.area.contains(at)).copied() else {
                    return false;
                };
                if self.cursor == hit.cursor && self.opened.is_none() {
                    self.open_selected();
                } else {
                    self.select(hit.cursor);
                }
                true
            }
            MouseEventKind::ScrollUp => {
                self.follow = false;
                self.band_top = self.band_top.saturating_sub(usize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown => {
                self.follow = false;
                self.band_top += usize::from(wheel.rows);
                true
            }
            MouseEventKind::ScrollLeft => {
                self.scroll_row(row, false);
                true
            }
            MouseEventKind::ScrollRight => {
                self.scroll_row(row, true);
                true
            }
            _ => false,
        }
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        const LIST: &[KeyHelp] = &[
            KeyHelp {
                key: "←→",
                action: "select",
            },
            KeyHelp {
                key: "↑↓",
                action: "row",
            },
            KeyHelp {
                key: "enter",
                action: "open",
            },
        ];
        LIST
    }

    fn takes_esc(&self) -> bool {
        self.opened.is_some()
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        let was_shown = std::mem::replace(&mut self.shown, shown);
        if !shown {
            return false;
        }
        let due = !was_shown || self.scanned.is_none_or(|at| now.duration_since(at) >= SCAN_EVERY);
        due && self.scan(now)
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        if !shown {
            return None;
        }
        Some(self.scanned.map_or(now, |at| at + SCAN_EVERY))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[path = "board_tests.rs"]
mod tests;
