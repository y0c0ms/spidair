//! The Board tab of the side panel: the cards of the repository, in rows by state. It replaces the Inbox tab (spec-mode
//! §7.4, O3; the carry-over of the 2026-12-17 Inbox decisions is §13 item 13). The session's open questions are not the
//! Board's: they are the Todo tab's Needs you (see [`super::todo`]). Needs you here lists the cards whose status is
//! `needs-you`.
//!
//! The rows are the seven states of [`Row`]. Cards scroll sideways inside their row, with no limit on how many a row
//! shows. Keys:
//!
//! - `←` `→` select in the row (and scroll it); `↑` `↓` move to the nearest card of the previous or next row.
//! - `shift+↑` `shift+↓` move the selected card to the row above or below (its `status:` line and a History line, in one
//!   write); `shift+←` `shift+→` reorder it in its row (its `rank:` lines).
//! - `enter` opens the card's details: its title, branch, summary, history and answers. `esc` closes them.
//! - A click selects a card, and a click on the selected card opens it. A drag of a card to another row moves it there:
//!   the card moves on the release, a release outside every row moves nothing, and a key, a new press or a loss of focus
//!   ends a drag whose release was lost (F30).
//! - The wheel scrolls the rows up and down. A horizontal wheel, Shift with the wheel, or the wheel over the scrollbar
//!   scrolls a row sideways. Not every terminal sends the first two: Konsole drops a horizontal wheel and reports
//!   Shift+wheel as the plain wheel, so the scrollbar is the way that works everywhere.
//! - When a row has more cards than fit, a scrollbar under the rows shows where the active row is: its thumb is dragged
//!   (press, move, release), and a press on the track puts the thumb there and drags from it.
//! - The bottom line says what a drag will do, or what the last move did.
//!
//! The view writes only a move and a reorder (see [`mod@write`]). Its cards are read from `docs/engine/changes/` (see
//! [`card`]) only while the tab is shown: a scan on the first draw, then every [`SCAN_EVERY`], on a thread of its own
//! ([`mod@scan`]). Hidden, it has no timer
//! and does no work (`~/works/perf-audit-20261220.md`, R2).

mod card;
mod render;
mod scan;
mod write;

use std::any::Any;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

pub use card::{CHANGES_DIR, Card, CardStore, Row};
use scan::Scanning;
use write::{WriteError, move_card, rank_card, ranks_for};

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

/// The scrollbar drawn last frame.
#[derive(Debug, Clone, Copy)]
struct Bar {
    /// The whole line the bar is on, its row's name included: the wheel here scrolls that row.
    line: Rect,
    /// The track, where the thumb is pressed and dragged.
    track: Rect,
    /// The row it scrolls.
    row: usize,
    /// The row's largest scroll.
    max: usize,
    /// The thumb's first cell in the track and its length.
    thumb: (u16, u16),
}

/// What the last move or reorder did.
#[derive(Debug, Clone)]
struct Notice {
    text: String,
    /// The card was not written.
    refused: bool,
}

/// What a held left button is dragging.
#[derive(Debug, Clone)]
enum Drag {
    /// The scrollbar's thumb.
    Thumb(ThumbDrag),
    /// A card.
    Card(CardDrag),
}

/// The scrollbar's thumb, held.
#[derive(Debug, Clone, Copy)]
struct ThumbDrag {
    /// The pointer's cell within the thumb.
    grip: u16,
    /// The thumb's first cell: where the pointer put it, not the card the row snapped to.
    at: u16,
}

/// A card, pressed: it is dragged once the pointer leaves it.
#[derive(Debug, Clone)]
struct CardDrag {
    /// The card's id.
    id: String,
    /// Its row when pressed.
    from: usize,
    /// Where it was drawn when pressed.
    card: Rect,
    /// The pointer now.
    pointer: Position,
    /// The pointer has left the card: the release drops it.
    moved: bool,
    /// The card was selected before the press: a release without a move opens it.
    open: bool,
}

/// The Board tab. See the [module docs](self).
pub struct BoardView {
    /// The session's folder; the repository is found from it on the first scan.
    cwd: Option<PathBuf>,
    /// The folder and the repository top level found for it (`None` outside a repository). `None` until the folder's cards were
    /// read once: an empty Board says until then that it is reading.
    root: Option<(PathBuf, Option<PathBuf>)>,
    store: CardStore,
    /// The scan under way, on a thread of its own; it has the `store` meanwhile.
    scanning: Option<Scanning>,
    /// The card files git reported as changed at the last scan.
    unsaved: HashSet<PathBuf>,
    cards: Vec<Card>,
    cursor: Cursor,
    /// The id of the card at the cursor: a scan that puts another card before it moves the cursor along.
    selected_id: Option<String>,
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
    /// The scrollbar of the last frame.
    bar: Option<Bar>,
    /// What the held button is dragging.
    drag: Option<Drag>,
    /// What the last move did, on the bottom line until the next key, press or wheel.
    notice: Option<Notice>,
    /// Which Done cards are old, and whether they show.
    old: OldCards,
}

/// Done cards older than [`DONE_DAYS`] are hidden until `a`; their files stay where they are.
#[derive(Debug)]
struct OldCards {
    shown: bool,
    /// The last day (`YYYY-MM-DD`) a Done card can have and be old, as of the last scan.
    cutoff: String,
}

/// Days a Done card stays in its row after it last changed.
const DONE_DAYS: i64 = 7;

/// The day before the first one a Done card dated then still shows, `DONE_DAYS` before now (UTC).
fn cutoff_day() -> String {
    let day = (time::OffsetDateTime::now_utc() - time::Duration::days(DONE_DAYS + 1)).date();
    format!("{:04}-{:02}-{:02}", day.year(), u8::from(day.month()), day.day())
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
            scanning: None,
            unsaved: HashSet::new(),
            cards: Vec::new(),
            cursor: Cursor::default(),
            selected_id: None,
            scroll: [0; Row::ALL.len()],
            band_top: 0,
            opened: None,
            detail_top: 0,
            follow: true,
            shape: (0, 0),
            bands: Vec::new(),
            active_row: 0,
            bar: None,
            drag: None,
            notice: None,
            old: OldCards {
                shown: false,
                cutoff: cutoff_day(),
            },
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
        // A scan of the folder before is not this one's.
        self.scanning = None;
        self.cards.clear();
        self.drag = None;
        self.notice = None;
        self.scanned = None;
        self.opened = None;
        self.keep_selection();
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

    /// Waits for the scan under way; whether the cards changed.
    #[cfg(test)]
    pub(crate) fn settle(&mut self) -> bool {
        let mut changed = false;
        while self.scanning.is_some() {
            changed |= self.take_scan();
            std::thread::sleep(Duration::from_millis(1));
        }
        changed
    }

    /// The number of items in Needs you: the cards whose status is `needs-you` (the badge).
    #[must_use]
    pub fn needs_you(&self) -> usize {
        self.row_items(Row::NeedsYou).len()
    }

    /// The cards of `row` that show, as indices into [`Self::cards`].
    #[must_use]
    pub fn row_items(&self, row: Row) -> Vec<usize> {
        self.cards
            .iter()
            .enumerate()
            .filter(|(_, card)| card.row == row && (self.old.shown || !self.is_old(card)))
            .map(|(i, _)| i)
            .collect()
    }

    /// Whether `card` is done and last changed more than [`DONE_DAYS`] ago. A card with no date is never old.
    fn is_old(&self, card: &Card) -> bool {
        card.row == Row::Done && card.dated.as_ref().is_some_and(|day| *day <= self.old.cutoff)
    }

    /// How many Done cards are old, and whether they show.
    #[must_use]
    pub fn older(&self) -> (usize, bool) {
        let old = self.cards.iter().filter(|card| self.is_old(card)).count();
        (old, self.old.shown)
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

    /// What the last move said, when it said something.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|n| n.text.as_str())
    }

    /// The row a held card would move to, as an index into [`Row::ALL`]: the row under the pointer, when that is not the
    /// card's own (a card only pressed has the pointer on itself).
    fn drop_row(&self) -> Option<usize> {
        match &self.drag {
            Some(Drag::Card(card)) => self.row_at(card.pointer).filter(|row| *row != card.from),
            _ => None,
        }
    }

    /// The row whose band holds `at`.
    fn row_at(&self, at: Position) -> Option<usize> {
        self.bands
            .iter()
            .find(|(band, _)| band.contains(at))
            .map(|(_, row)| *row)
    }

    /// The card with `id`.
    fn card(&self, id: &str) -> Option<&Card> {
        self.cards.iter().find(|c| c.id == id)
    }

    /// Where card `id` is in the rows.
    fn position_of(&self, id: &str) -> Option<Cursor> {
        let row = self.card(id)?.row.index();
        let index = self
            .row_items(Row::ALL[row])
            .into_iter()
            .position(|i| self.cards[i].id == id)?;
        Some(Cursor { row, index })
    }

    /// After a write to card `id`: the cards are read again, the card stays selected where it went, and the notice says
    /// what happened.
    fn finish_write(&mut self, id: &str, result: Result<(), WriteError>, done: String) {
        let title = self.card(id).map_or_else(|| id.to_owned(), |c| c.title.clone());
        let refused = result.is_err();
        let text = match result {
            Ok(()) => done,
            Err(WriteError::Changed) => format!("Not written, the file changed on disk: {title}"),
            Err(WriteError::Io(e)) => format!("Not written ({e}): {title}"),
        };
        self.notice = Some(Notice { text, refused });
        // A write of the same length within the clock's tick would keep the file's stamp: read every card again.
        self.store = CardStore::default();
        self.reread(id);
        if let Some(at) = self.position_of(id) {
            self.select(at);
        }
    }

    /// Moves card `id` to the row `to` (an index into [`Row::ALL`]), in one write with its History line.
    fn move_to(&mut self, id: &str, to: usize) {
        let (Some(card), Some(&target)) = (self.card(id), Row::ALL.get(to)) else {
            return;
        };
        if target == card.row {
            return;
        }
        let done = format!("Moved to {}: {}", target.label(), card.title);
        let result = move_card(&card.path, card.digest, card.row, target);
        self.finish_write(id, result, done);
    }

    /// Moves the selected card one place forward or back in its row, by rewriting the row's `rank:` lines.
    fn reorder(&mut self, forward: bool) {
        let row = Row::ALL[self.cursor.row];
        let mut order = self.row_items(row);
        let at = self.cursor.index;
        let to = if forward { at + 1 } else { at.wrapping_sub(1) };
        if at >= order.len() || to >= order.len() {
            return;
        }
        order.swap(at, to);
        let card = &self.cards[order[to]];
        let (id, done) = (card.id.clone(), format!("Reordered in {}: {}", row.label(), card.title));
        let ranks: Vec<Option<u32>> = order.iter().map(|i| self.cards[*i].rank).collect();
        let result = ranks_for(&ranks, at.max(to)).into_iter().try_for_each(|(k, rank)| {
            let card = &self.cards[order[k]];
            rank_card(&card.path, card.digest, rank)
        });
        self.finish_write(&id, result, done);
    }

    /// The left button went down at `at`: on the scrollbar it takes the thumb, on a card it selects it and may drag it.
    fn press(&mut self, at: Position) -> bool {
        self.drag = None;
        self.notice = None;
        if let Some(bar) = self.bar.filter(|bar| bar.track.contains(at)) {
            let (start, len) = bar.thumb;
            let x = at.x - bar.track.x;
            // On the thumb it keeps the cell pressed; on the track the thumb's middle comes to the pointer.
            let grip = if x >= start && x < start + len {
                x - start
            } else {
                len / 2
            };
            self.drag = Some(Drag::Thumb(ThumbDrag { grip, at: start }));
            self.drag_to(at);
            return true;
        }
        let Some(hit) = self.hits.iter().find(|h| h.area.contains(at)).copied() else {
            return false;
        };
        let open = self.cursor == hit.cursor && self.opened.is_none();
        self.select(hit.cursor);
        if let Some(card) = self.item(hit.cursor).map(|i| &self.cards[i]) {
            self.drag = Some(Drag::Card(CardDrag {
                id: card.id.clone(),
                from: hit.cursor.row,
                card: hit.area,
                pointer: at,
                moved: false,
                open,
            }));
        }
        true
    }

    /// The held button moved to `at`: the thumb follows it and its row scrolls, or the card goes with it.
    fn drag_to(&mut self, at: Position) -> bool {
        match (&mut self.drag, self.bar) {
            (Some(Drag::Thumb(thumb)), Some(bar)) => {
                let span = usize::from(bar.track.width.saturating_sub(bar.thumb.1));
                let start = usize::from(at.x.saturating_sub(bar.track.x).saturating_sub(thumb.grip)).min(span);
                thumb.at = u16::try_from(start).unwrap_or(0);
                self.follow = false;
                self.scroll[bar.row] = (start * bar.max + span / 2).checked_div(span).unwrap_or(0);
                true
            }
            (Some(Drag::Card(card)), _) => {
                card.pointer = at;
                card.moved |= !card.card.contains(at);
                true
            }
            _ => false,
        }
    }

    /// The button went up at `at`: a dragged card moves to the row there; a click on the selected card opens it.
    fn release(&mut self, at: Position) -> bool {
        match self.drag.take() {
            Some(Drag::Card(card)) if card.moved || !card.card.contains(at) => {
                if let Some(to) = self.row_at(at) {
                    self.move_to(&card.id, to);
                }
                true
            }
            Some(Drag::Card(card)) => {
                if card.open {
                    self.open_selected();
                }
                true
            }
            Some(Drag::Thumb(_)) => true,
            None => false,
        }
    }

    /// The index of the card a cursor points at.
    fn item(&self, cursor: Cursor) -> Option<usize> {
        self.row_items(Row::ALL[cursor.row]).get(cursor.index).copied()
    }

    /// Selects `cursor` and keeps it on screen: the row scrolls sideways to it.
    fn select(&mut self, cursor: Cursor) {
        self.cursor = cursor;
        self.remember_selection();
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

    /// A wheel at `at`: the rows go up and down; a horizontal wheel, Shift with the wheel or the wheel over the scrollbar
    /// scrolls a row sideways (the scrollbar's, or the one under the pointer, else the cursor's).
    fn wheel(&mut self, ev: MouseEvent, at: Position, wheel: Wheel) {
        let forward = matches!(ev.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollRight);
        // An open card covers the rows: the wheel is its text's. Scrolling what is under it moved the rows out of sight.
        if self.opened.is_some() {
            let lines = usize::from(wheel.lines);
            match ev.kind {
                MouseEventKind::ScrollDown => self.detail_top += lines,
                MouseEventKind::ScrollUp => self.detail_top = self.detail_top.saturating_sub(lines),
                _ => {}
            }
            return;
        }
        let on_bar = self.bar.filter(|bar| bar.line.contains(at));
        let sideways = on_bar.is_some()
            || ev.modifiers.contains(KeyModifiers::SHIFT)
            || matches!(ev.kind, MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight);
        if sideways {
            let row = on_bar
                .map(|bar| bar.row)
                .or_else(|| self.row_at(at))
                .unwrap_or(self.cursor.row);
            self.scroll_row(row, forward);
            return;
        }
        self.follow = false;
        // Rows that scroll under a held card carry it: the release then drops it where the pointer is.
        if let Some(Drag::Card(card)) = &mut self.drag {
            card.moved = true;
        }
        let rows = usize::from(wheel.rows);
        self.band_top = if forward {
            self.band_top + rows
        } else {
            self.band_top.saturating_sub(rows)
        };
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
        // A key ends a drag that has no release (F30), and the notice of the last move.
        let dragging = matches!(self.drag.take(), Some(Drag::Card(card)) if card.moved);
        self.notice = None;
        if dragging && key.code == KeyCode::Esc {
            return true;
        }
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
            let id = self.selected().map(|i| self.cards[i].id.clone());
            match (key.code, id) {
                (KeyCode::Up, Some(id)) => self.move_to(&id, self.cursor.row.wrapping_sub(1)),
                (KeyCode::Down, Some(id)) => self.move_to(&id, self.cursor.row + 1),
                (KeyCode::Left, _) => self.reorder(false),
                (KeyCode::Right, _) => self.reorder(true),
                (KeyCode::Up | KeyCode::Down, None) => {}
                _ => return false,
            }
            return true;
        }
        match key.code {
            KeyCode::Left => self.step(false),
            KeyCode::Right => self.step(true),
            KeyCode::Up => self.move_row(false),
            KeyCode::Down => self.move_row(true),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Char('a') if key.modifiers.is_empty() && self.older().0 > 0 => {
                self.old.shown = !self.old.shown;
                self.follow = true;
                self.keep_selection();
            }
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
            MouseEventKind::Down(MouseButton::Left) => self.press(at),
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(at),
            MouseEventKind::Up(MouseButton::Left) => self.release(at),
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {
                self.notice = None;
                self.wheel(ev, at, wheel);
                true
            }
            _ => false,
        }
    }

    fn grabs_press(&self, ev: MouseEvent, _area: Rect) -> bool {
        let at = Position {
            x: ev.column,
            y: ev.row,
        };
        matches!(ev.kind, MouseEventKind::Down(MouseButton::Left))
            && (self.bar.is_some_and(|bar| bar.track.contains(at)) || self.hits.iter().any(|h| h.area.contains(at)))
    }

    fn lost_focus(&mut self) {
        self.drag = None;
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
            KeyHelp {
                key: "shift+↑↓",
                action: "move",
            },
            KeyHelp {
                key: "shift+←→",
                action: "reorder",
            },
            KeyHelp {
                key: "a",
                action: "older done",
            },
        ];
        LIST
    }

    fn takes_esc(&self) -> bool {
        self.opened.is_some() || matches!(&self.drag, Some(Drag::Card(card)) if card.moved)
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        let was_shown = std::mem::replace(&mut self.shown, shown);
        if !shown {
            return false;
        }
        let changed = self.take_scan();
        let due = !was_shown || self.scanned.is_none_or(|at| now.duration_since(at) >= SCAN_EVERY);
        if due && self.scanning.is_none() {
            self.scan(now);
        }
        changed
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        if !shown {
            return None;
        }
        if self.scanning.is_some() {
            return Some(now + scan::POLL);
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
