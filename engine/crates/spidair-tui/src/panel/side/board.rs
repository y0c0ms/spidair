//! The Board tab of the side panel: the cards of the repository, in rows by state, and the session's open questions in
//! Needs you. It replaces the Inbox tab (spec-mode §7.4, O3; the carry-over of the 2026-12-17 Inbox decisions is §13
//! item 13).
//!
//! The rows are the seven states of [`Row`]. Cards scroll sideways inside their row, with no limit on how many a row
//! shows. Needs you lists the open questions of the session first (the snapshot the host sends, see
//! [`BoardView::set_items`]), then the cards whose status is `needs-you`. Keys:
//!
//! - `←` `→` select in the row (and scroll it); `↑` `↓` move to the nearest card of the previous or next row.
//! - `enter` opens the card's details: its title, branch, summary, history and answers. On a question its options
//!   show: `←` `→` pick one, `enter` sends it, `e` writes an answer, `d` dismisses the question. `esc` closes the
//!   details.
//! - A click selects a card, and a click on the selected card opens it. The wheel scrolls the rows.
//! - `shift` with an arrow is P2's move or reorder; in P1 it does nothing.
//!
//! The view writes nothing: an answer or a dismissal goes to the host as a [`ViewRequest`]. Its cards are read from
//! `docs/engine/changes/` (see [`card`]) only while the tab is shown: a scan on the first draw, then every
//! [`SCAN_EVERY`]. Hidden, it has no timer and does no work (`~/works/perf-audit-20261220.md`, R2).

mod card;
mod render;

use std::any::Any;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_session::{InboxItem, Question};

pub use card::{CHANGES_DIR, Card, CardStore, Row};
use card::{repo_root, unsaved_paths};

use super::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::wheel::Wheel;

/// How often a shown Board rescans its folder.
pub const SCAN_EVERY: Duration = Duration::from_secs(5);

/// The rows' cursor: the row and the card's place in it (the Needs you row's questions come first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// The row, an index into [`Row::ALL`].
    pub row: usize,
    /// The item's place in the row.
    pub index: usize,
}

/// One item of a row: a session question (by its place in the questions) or a card (by its place in the cards).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// An open question, an index into the view's questions.
    Question(usize),
    /// A card, an index into the view's cards.
    Card(usize),
}

/// The item the details show, by its id, so a rescan keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Opened {
    /// A card, by its id.
    Card(String),
    /// A question, by its inbox id.
    Question(String),
}

/// A button or a card drawn last frame: its place on the screen and the item it selects.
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
    /// The session's open questions, in the order the snapshot gives them.
    questions: Vec<Question>,
    cursor: Cursor,
    /// The first visible card of each row (its horizontal scroll).
    scroll: [usize; Row::ALL.len()],
    /// The first visible row (the rows scroll up and down when the panel is short).
    band_top: usize,
    opened: Option<Opened>,
    /// The first visible line of the details.
    detail_top: usize,
    /// The option the open question's `←` `→` picked, by its index.
    pick: usize,
    /// The answer being written (`e`), for the open question.
    typing: Option<String>,
    /// Whether the tab opens at the full width of its panel (Alt+Shift+B).
    full: bool,
    shown: bool,
    scanned: Option<Instant>,
    request: Option<ViewRequest>,
    /// Where the last frame drew the cards, for a click.
    hits: Vec<Hit>,
}

impl Default for BoardView {
    fn default() -> Self {
        Self::new()
    }
}

impl BoardView {
    /// The Board with no folder, no cards and no questions.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cwd: None,
            root: None,
            store: CardStore::default(),
            cards: Vec::new(),
            questions: Vec::new(),
            cursor: Cursor::default(),
            scroll: [0; Row::ALL.len()],
            band_top: 0,
            opened: None,
            detail_top: 0,
            pick: 0,
            typing: None,
            full: false,
            shown: false,
            scanned: None,
            request: None,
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

    /// Takes the session's inbox snapshot: its open questions go to Needs you. Threads and progress milestones are not
    /// the Board's (see §13 item 13 of the design).
    pub fn set_items(&mut self, items: &[InboxItem]) {
        self.questions = items
            .iter()
            .filter_map(|item| match item {
                InboxItem::Question(q) if !q.done && q.answer.is_none() => Some(q.clone()),
                _ => None,
            })
            .collect();
        self.clamp_cursor();
    }

    /// The cards read at the last scan, in row order.
    #[must_use]
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// The open questions the Board shows in Needs you.
    #[must_use]
    pub fn questions(&self) -> &[Question] {
        &self.questions
    }

    /// The number of items in Needs you: open questions and needs-you cards (the badge).
    #[must_use]
    pub fn needs_you(&self) -> usize {
        self.row_items(Row::NeedsYou).len()
    }

    /// The items of `row`: for Needs you the questions first, then the cards; for the others their cards.
    #[must_use]
    pub fn row_items(&self, row: Row) -> Vec<Item> {
        let mut items = Vec::new();
        if row == Row::NeedsYou {
            items.extend((0..self.questions.len()).map(Item::Question));
        }
        items.extend(
            self.cards
                .iter()
                .enumerate()
                .filter(|(_, card)| card.row == row)
                .map(|(i, _)| Item::Card(i)),
        );
        items
    }

    /// The cursor's row and item, `None` when the row is empty.
    #[must_use]
    pub fn selected(&self) -> Option<Item> {
        self.row_items(Row::ALL[self.cursor.row])
            .get(self.cursor.index)
            .copied()
    }

    /// The cursor, for the tests and the renderer.
    #[must_use]
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Whether the details of an item are open.
    #[must_use]
    pub fn details_open(&self) -> bool {
        self.opened.is_some()
    }

    /// The cards are read again, and the tab's state follows them (a card that left a row, a question that was
    /// answered). Returns true when the cards changed.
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
        if let Some(opened) = self.opened.clone() {
            let gone = match opened {
                Opened::Card(id) => !self.cards.iter().any(|c| c.id == id),
                Opened::Question(id) => !self.questions.iter().any(|q| q.id == id),
            };
            if gone {
                self.close();
            }
        }
        changed
    }

    /// Keeps the cursor on an item that exists: the row's last item when the row shrank, row 0 when it is empty.
    fn clamp_cursor(&mut self) {
        let len = self.row_items(Row::ALL[self.cursor.row]).len();
        if len == 0 {
            self.cursor.index = 0;
        } else if self.cursor.index >= len {
            self.cursor.index = len - 1;
        }
    }

    /// The item a cursor points at.
    fn item(&self, cursor: Cursor) -> Option<Item> {
        self.row_items(Row::ALL[cursor.row]).get(cursor.index).copied()
    }

    /// Selects `cursor` and keeps it on screen: the row scrolls sideways to it.
    fn select(&mut self, cursor: Cursor) {
        self.cursor = cursor;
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

    /// Moves to the nearest item of the next (`down`) or the previous row that has one, keeping the column.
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

    /// Scrolls a row sideways by one card, without moving the cursor off the screen.
    fn scroll_row(&mut self, forward: bool) {
        let row = self.cursor.row;
        let len = self.row_items(Row::ALL[row]).len();
        if forward && self.scroll[row] + 1 < len {
            self.scroll[row] += 1;
        } else if !forward {
            self.scroll[row] = self.scroll[row].saturating_sub(1);
        }
    }

    /// Opens the details of the item at the cursor.
    fn open_selected(&mut self) {
        let opened = match self.item(self.cursor) {
            Some(Item::Question(i)) => self.questions.get(i).map(|q| Opened::Question(q.id.clone())),
            Some(Item::Card(i)) => self.cards.get(i).map(|c| Opened::Card(c.id.clone())),
            None => None,
        };
        if let Some(opened) = opened {
            self.opened = Some(opened);
            self.detail_top = 0;
            self.pick = self.default_pick();
            self.typing = None;
        }
    }

    /// The option the open question starts on: its default, else its first.
    fn default_pick(&self) -> usize {
        match self.open_question() {
            Some(q) => q
                .default
                .as_ref()
                .and_then(|d| q.options.iter().position(|o| o == d))
                .unwrap_or(0),
            None => 0,
        }
    }

    /// Closes the details and any answer being written.
    fn close(&mut self) {
        self.opened = None;
        self.typing = None;
        self.detail_top = 0;
    }

    /// The open question, when the details show one.
    #[must_use]
    pub fn open_question(&self) -> Option<&Question> {
        match &self.opened {
            Some(Opened::Question(id)) => self.questions.iter().find(|q| q.id == *id),
            _ => None,
        }
    }

    /// The open card, when the details show one.
    #[must_use]
    pub fn open_card(&self) -> Option<&Card> {
        match &self.opened {
            Some(Opened::Card(id)) => self.cards.iter().find(|c| c.id == *id),
            _ => None,
        }
    }

    /// The option `pick` names in the open question, when it has options.
    #[must_use]
    pub fn picked(&self) -> Option<&str> {
        self.open_question()?.options.get(self.pick).map(String::as_str)
    }

    /// Sends the answer `answer` to the open question and closes it: the host records it.
    fn answer_open(&mut self, answer: String) {
        if let Some(id) = self.open_question().map(|q| q.id.clone()) {
            self.request = Some(ViewRequest::AnswerQuestion { id, answer });
        }
        self.close();
    }

    /// The keys of the details of an open question.
    fn question_key(&mut self, key: KeyEvent) -> bool {
        let n = self.open_question().map_or(0, |q| q.options.len());
        match key.code {
            KeyCode::Left if n > 0 => self.pick = self.pick.saturating_sub(1),
            KeyCode::Right if n > 0 => self.pick = (self.pick + 1).min(n - 1),
            KeyCode::Enter => {
                if let Some(answer) = self.picked().map(str::to_owned) {
                    self.answer_open(answer);
                }
            }
            KeyCode::Char('e') if key.modifiers.is_empty() => self.typing = Some(String::new()),
            KeyCode::Char('d') if key.modifiers.is_empty() => {
                if let Some(id) = self.open_question().map(|q| q.id.clone()) {
                    self.request = Some(ViewRequest::DoneInbox { id });
                }
                self.close();
            }
            _ => return false,
        }
        true
    }

    /// The keys of a text being written (`e`): typed text, `enter` sends it, `esc` drops it.
    fn typing_key(&mut self, key: KeyEvent) -> bool {
        let Some(text) = self.typing.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Enter => {
                let answer = text.trim().to_owned();
                if answer.is_empty() {
                    self.typing = None;
                } else {
                    self.answer_open(answer);
                }
            }
            KeyCode::Esc => self.typing = None,
            _ => {}
        }
        true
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
        if self.typing_key(key) {
            return true;
        }
        if self.opened.is_some() {
            return match key.code {
                KeyCode::Esc => {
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
                _ if self.open_question().is_some() => {
                    self.question_key(key);
                    true
                }
                KeyCode::Enter => {
                    self.close();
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
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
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
                self.band_top = self.band_top.saturating_sub(usize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown => {
                self.band_top += usize::from(wheel.rows);
                true
            }
            MouseEventKind::ScrollLeft => {
                self.scroll_row(false);
                true
            }
            MouseEventKind::ScrollRight => {
                self.scroll_row(true);
                true
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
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
        const DETAILS: &[KeyHelp] = &[
            KeyHelp {
                key: "←→",
                action: "pick",
            },
            KeyHelp {
                key: "enter",
                action: "send",
            },
            KeyHelp {
                key: "e",
                action: "write",
            },
            KeyHelp {
                key: "d",
                action: "dismiss",
            },
            KeyHelp {
                key: "esc",
                action: "back",
            },
        ];
        if self.open_question().is_some() { DETAILS } else { LIST }
    }

    fn takes_esc(&self) -> bool {
        self.opened.is_some() || self.typing.is_some()
    }

    fn takes_text(&self) -> bool {
        self.typing.is_some()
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
