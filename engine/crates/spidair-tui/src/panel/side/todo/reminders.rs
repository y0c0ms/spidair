//! The operator's reminders, the upper half of the Todo tab: one list for every project and session
//! ([`spidair_todo::reminders`]), edited where it is shown.
//!
//! **The rows.** A heading with the counts, the `+ add a reminder` row, then the open reminders in the order they were
//! added and the done ones under them, struck through. A long one wraps under its own text.
//!
//! **The keys** (the pane has them): `a` (or `n`) adds, and the row stays open for the next one until `enter` on an empty
//! row or `esc`; `space` (or `x`) checks off and opens again; `enter` (or `e`) edits in place; `d` twice deletes; `↑↓`
//! and `j`/`k` move. A click on the box checks off, a click selects, a second click edits.
//!
//! **The file** is read and written on the key press itself: it is a small local file, and a change shows in the frame
//! of the key that made it. Each change goes by id to the file as it is then, so what another session or the model did
//! meanwhile is kept. While the tab is on screen the file is looked at once a second, so those changes show up.

use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_todo::{Change, Reminder, Reminders, RemindersFile};

use crate::editor::{Area, AreaStyle, KeyOutcome};
use crate::panel::files::render::short_path;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text;
use crate::theme::{Theme, Token};

/// How often the file is looked at while the tab is shown.
const POLL: Duration = Duration::from_secs(1);
/// The longest gap between the two clicks of a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// The columns before a reminder's text: the selection bar, a space, the box and a space.
const INDENT: u16 = 4;
/// The most rows the input takes; a longer text scrolls inside it.
const INPUT_ROWS: usize = 6;
/// The add row.
const ADD: &str = "+ add a reminder";
/// What an empty list says.
const EMPTY: &str = "no reminders yet · press a and type, or ask the agent to add one";

/// What the selection is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Selected {
    /// The add row.
    #[default]
    Add,
    /// A reminder, by id.
    Item(u64),
}

/// The open input row.
#[derive(Debug)]
struct Input {
    area: Area,
    /// The reminder being edited; `None` for a new one.
    target: Option<u64>,
}

/// What the built rows depend on: the width, the list's version, the armed reminder, the one being edited, the rows its
/// input takes and the theme's three colours of a text (the theme can change under a session).
type Built = (usize, u64, Option<u64>, Option<u64>, usize, [Style; 3]);

/// One row of the list: the reminder, which of its rows this is, whether it is done, and the text.
type Row = (u64, usize, bool, Line<'static>);

/// The pane. See the [module docs](self).
#[derive(Debug, Default)]
pub(super) struct Pane {
    file: Option<RemindersFile>,
    list: Reminders,
    /// Counts the changes of `list`.
    version: u64,
    /// The list's rows as they were last built: wrapping hundreds of reminders is not for every frame.
    built: Option<(Built, Vec<Row>)>,
    /// Why the file could not be read or written, until the next success.
    error: Option<String>,
    /// The file's time and size when it was last read.
    stamp: Option<(SystemTime, u64)>,
    /// When the file is next looked at.
    next_poll: Option<Instant>,
    selected: Selected,
    input: Option<Input>,
    /// The reminder `d` armed: the next `d` deletes it.
    armed: Option<u64>,
    /// The first row of the list shown (under the add row).
    scroll: usize,
    /// The next render brings the selection into view (set by moves, not by the wheel).
    follow: bool,
    /// What the last render put on each row of the list, top to bottom.
    rows: Vec<u64>,
    /// Where the last render put the add row and the list.
    add_row: Rect,
    list_area: Rect,
    last_click: Option<(u64, Instant)>,
}

fn stamp(file: &RemindersFile) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(file.path()).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Pane {
    /// Shows the list of `file` from now on.
    pub(super) fn set_file(&mut self, file: RemindersFile) {
        self.file = Some(file);
        self.input = None;
        self.armed = None;
        self.scroll = 0;
        self.reload();
        self.selected = self
            .list
            .ordered()
            .first()
            .map_or(Selected::Add, |r| Selected::Item(r.id));
    }

    /// Whether there is a list to show.
    pub(super) fn active(&self) -> bool {
        self.file.is_some()
    }

    /// Whether the input row is open.
    pub(super) fn editing(&self) -> bool {
        self.input.is_some()
    }

    /// Whether `d` is armed.
    pub(super) fn armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Reads the file again. A file that does not read keeps the list shown and says why.
    pub(super) fn reload(&mut self) {
        let Some(file) = &self.file else { return };
        self.stamp = stamp(file);
        match file.load() {
            Ok(list) => {
                self.show(list);
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.settle();
    }

    fn show(&mut self, list: Reminders) {
        if list != self.list {
            self.list = list;
            self.version += 1;
        }
    }

    /// Reads the file when it changed since it was last read. True when the pane looks different.
    pub(super) fn tick(&mut self, now: Instant, shown: bool) -> bool {
        let Some(file) = &self.file else { return false };
        if !shown || self.next_poll.is_some_and(|at| now < at) {
            return false;
        }
        self.next_poll = Some(now + POLL);
        if stamp(file) == self.stamp {
            return false;
        }
        let before = (self.version, self.error.clone());
        self.reload();
        (self.version, self.error.clone()) != before
    }

    /// When the file is next looked at.
    pub(super) fn deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        (shown && self.file.is_some()).then(|| self.next_poll.unwrap_or(now))
    }

    /// Keeps the selection, the armed delete and the edit on reminders that are still there.
    fn settle(&mut self) {
        if let Selected::Item(id) = self.selected
            && self.list.get(id).is_none()
        {
            self.selected = Selected::Add;
        }
        if self.armed.is_some_and(|id| self.list.get(id).is_none()) {
            self.armed = None;
        }
        // The reminder being edited was deleted elsewhere: what is typed stays, and `enter` adds it.
        if let Some(input) = &mut self.input
            && input.target.is_some_and(|id| self.list.get(id).is_none())
        {
            input.target = None;
        }
    }

    /// Applies `change` to the file and shows what the file then holds. False when it was refused or failed: the pane
    /// says why.
    fn change(&mut self, change: &Change) -> Option<u64> {
        let file = self.file.as_ref()?;
        match file.change(change) {
            Ok((list, id)) => {
                self.stamp = stamp(file);
                self.show(list);
                self.error = None;
                self.settle();
                Some(id)
            }
            Err(e) => {
                let why = e.to_string();
                self.reload();
                self.error = Some(why);
                None
            }
        }
    }

    /// Opens the input row for a new reminder, or for the text of reminder `target`.
    pub(super) fn open_input(&mut self, target: Option<u64>) {
        let mut area = Area::new();
        area.set_single_line(true);
        if let Some(text) = target.and_then(|id| self.list.get(id)).map(|r| r.text.clone()) {
            area.set_text(&text);
            area.set_cursor(0, text.chars().count());
        }
        self.input = Some(Input { area, target });
        self.selected = target.map_or(Selected::Add, Selected::Item);
        self.armed = None;
        self.follow = true;
    }

    /// Saves what the input row holds and closes it. An empty text changes nothing. A text that is not saved stays in
    /// the row. True when a reminder was added.
    fn submit(&mut self) -> bool {
        let Some(input) = self.input.take() else { return false };
        let text = input.area.text();
        if text.trim().is_empty() {
            return false;
        }
        let change = match input.target {
            Some(id) if self.list.get(id).is_some_and(|r| r.text == text) => return false,
            Some(id) => Change::SetText { id, text },
            None => Change::Add(text),
        };
        if self.change(&change).is_none() {
            self.input = Some(input);
            return false;
        }
        input.target.is_none()
    }

    /// `space`: checks the reminder off or opens it again. The selection stays in its place, so the next one can be
    /// checked off at once.
    fn toggle(&mut self, id: u64) {
        let Some(done) = self.list.get(id).map(|r| r.done) else {
            return;
        };
        let at = self.position(id);
        // The key and the click both check off the selected one.
        if self.change(&Change::SetDone { id, done: !done }).is_some() {
            self.select_at(at);
        }
    }

    /// `d`: the first press arms the delete, the second deletes.
    fn delete(&mut self, id: u64) {
        if self.armed != Some(id) {
            self.armed = Some(id);
            return;
        }
        let at = self.position(id);
        if self.change(&Change::Remove(id)).is_some() {
            self.armed = None;
            self.select_at(at);
        }
    }

    /// The place of reminder `id` among the shown ones.
    fn position(&self, id: u64) -> usize {
        self.list.ordered().iter().position(|r| r.id == id).unwrap_or(0)
    }

    /// Selects the reminder now at place `at`, the last one when there are fewer, the add row when there are none.
    fn select_at(&mut self, at: usize) {
        let shown = self.list.ordered();
        self.selected = shown
            .get(at.min(shown.len().saturating_sub(1)))
            .map_or(Selected::Add, |r| Selected::Item(r.id));
        self.follow = true;
    }

    /// Moves the selection one row: the add row, then the reminders.
    fn step(&mut self, down: bool) {
        let shown = self.list.ordered();
        let at = match self.selected {
            Selected::Add => 0,
            Selected::Item(id) => 1 + shown.iter().position(|r| r.id == id).unwrap_or(0),
        };
        let at = if down {
            (at + 1).min(shown.len())
        } else {
            at.saturating_sub(1)
        };
        self.selected = match at.checked_sub(1) {
            Some(i) => shown.get(i).map_or(Selected::Add, |r| Selected::Item(r.id)),
            None => Selected::Add,
        };
        self.follow = true;
    }

    /// A key while the pane has the keys.
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if self.editing() {
            self.input_key(key)
        } else {
            self.on_key(key)
        }
    }

    /// A key while the input row is open. Alt chords are the panel's.
    fn input_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        match key.code {
            KeyCode::Esc => {
                self.input = None;
                self.error = None;
            }
            KeyCode::Enter => {
                // A new one leaves the row open for the next.
                if self.submit() {
                    self.open_input(None);
                }
            }
            KeyCode::Tab | KeyCode::BackTab => {}
            _ => {
                let Some(input) = &mut self.input else { return false };
                return input.area.handle_key(key) != KeyOutcome::Ignored;
            }
        }
        true
    }

    /// Pasted text into the input row; line breaks become spaces.
    pub(super) fn paste(&mut self, pasted: &str) -> bool {
        self.input.as_mut().is_some_and(|input| input.area.handle_paste(pasted))
    }

    /// A key while no input row is open.
    fn on_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT)) {
            return false;
        }
        // An armed delete lasts one key.
        let armed = self.armed;
        if key.code != KeyCode::Char('d') && key.code != KeyCode::Delete {
            self.armed = None;
        }
        let item = match self.selected {
            Selected::Item(id) => Some(id),
            Selected::Add => None,
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.step(false),
            KeyCode::Down | KeyCode::Char('j') => self.step(true),
            KeyCode::Char('g') => {
                self.selected = Selected::Add;
                self.scroll = 0;
            }
            KeyCode::Char('G') => self.select_at(usize::MAX),
            KeyCode::Char('a' | 'n') => self.open_input(None),
            KeyCode::Enter => self.open_input(item),
            KeyCode::Char('e') if item.is_some() => self.open_input(item),
            KeyCode::Char(' ' | 'x') => {
                if let Some(id) = item {
                    self.toggle(id);
                }
            }
            KeyCode::Char('d') | KeyCode::Delete => match item {
                Some(id) => self.delete(id),
                None => return false,
            },
            KeyCode::Esc if armed.is_some() => {}
            _ => return false,
        }
        true
    }

    /// The panel lost the keys.
    pub(super) fn lost_focus(&mut self) {
        self.armed = None;
    }

    /// A mouse event over the pane.
    pub(super) fn on_mouse(&mut self, ev: MouseEvent, wheel_rows: u16, now: Instant) -> bool {
        match ev.kind {
            MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(usize::from(wheel_rows)),
            // The render keeps it inside the list.
            MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_add(usize::from(wheel_rows)),
            MouseEventKind::Down(MouseButton::Left) => return self.click(ev, now),
            _ => return false,
        }
        true
    }

    fn click(&mut self, ev: MouseEvent, now: Instant) -> bool {
        let at = Position::new(ev.column, ev.row);
        let item = self
            .list_area
            .contains(at)
            .then(|| self.rows.get(usize::from(ev.row - self.list_area.y)).copied())
            .flatten();
        let add = self.add_row.contains(at);
        // A click in the row being typed leaves it alone; a click anywhere else in the pane saves it first.
        if let Some(input) = &self.input {
            let inside = match input.target {
                Some(id) => item == Some(id),
                None => add,
            };
            if inside {
                return true;
            }
            self.submit();
            if self.input.is_some() {
                return true;
            }
        }
        self.armed = None;
        if add {
            self.open_input(None);
            return true;
        }
        let Some(id) = item else { return true };
        self.selected = Selected::Item(id);
        if ev.column < self.list_area.x.saturating_add(INDENT) {
            self.last_click = None;
            self.toggle(id);
            return true;
        }
        let double = self
            .last_click
            .is_some_and(|(last, then)| last == id && now.saturating_duration_since(then) <= DOUBLE_CLICK);
        if double {
            self.last_click = None;
            self.open_input(Some(id));
        } else {
            self.last_click = Some((id, now));
        }
        true
    }

    /// The keys the pane answers now, the most needed first in rank 1.
    pub(super) fn legend(&self) -> Vec<(u8, &'static str)> {
        if self.editing() {
            vec![(1, "enter save"), (2, "esc cancel")]
        } else if self.armed() {
            vec![(1, "d delete"), (2, "esc keep")]
        } else if self.selected == Selected::Add {
            vec![(1, "enter add"), (2, "↑↓ move"), (3, "tab agent")]
        } else {
            vec![
                (2, "a add"),
                (1, "space done"),
                (3, "e edit"),
                (4, "d delete"),
                (5, "tab agent"),
            ]
        }
    }

    /// Draws the pane into `area`; `focused`: the keys are the pane's.
    pub(super) fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, icons: IconMode, focused: bool) {
        self.rows.clear();
        self.add_row = Rect::default();
        self.list_area = Rect::default();
        if area.width <= INDENT || area.height == 0 {
            return;
        }
        self.render_heading(area, buf, theme, focused);
        let mut area = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        area = self.render_error(area, buf, theme);
        if area.height == 0 {
            return;
        }
        area = self.render_add(area, buf, theme, focused);
        self.list_area = area;
        if area.height == 0 {
            return;
        }
        if self.list.items.is_empty() {
            // A file that does not read is not an empty list: the error has said what it is.
            if self.error.is_some() {
                return;
            }
            let under = Rect {
                x: area.x + INDENT,
                width: area.width - INDENT,
                ..area
            };
            crate::panel::side::draw_empty(under, buf, theme, EMPTY);
            return;
        }
        self.render_list(area, buf, theme, icons, focused);
    }

    /// Why the file could not be read or written, above the add row; returns the area under it. The add row and one
    /// reminder stay on screen. The home folder is written `~`, so that the path to fix fits a narrow column.
    fn render_error(&self, area: Rect, buf: &mut Buffer, theme: &Theme) -> Rect {
        let (Some(error), Some(file)) = (&self.error, &self.file) else {
            return area;
        };
        let path = file.path();
        let shown = error.replace(&path.display().to_string(), &short_path(path));
        let line = Line::styled(shown, theme.fg(Token::Error));
        let room = usize::from(area.height.saturating_sub(2)).clamp(1, 5);
        let mut used = 0;
        for (y, line) in (area.y..area.bottom()).zip(text::wrap(&line, usize::from(area.width)).iter().take(room)) {
            buf.set_line(area.x, y, line, area.width);
            used += 1;
        }
        Rect {
            y: area.y + used,
            height: area.height - used,
            ..area
        }
    }

    fn render_heading(&self, area: Rect, buf: &mut Buffer, theme: &Theme, focused: bool) {
        let token = if focused { Token::Accent } else { Token::Muted };
        let name = " Reminders";
        buf.set_stringn(
            area.x,
            area.y,
            name,
            usize::from(area.width),
            theme.fg(token).add_modifier(Modifier::BOLD),
        );
        let open = self.list.open();
        let done = self.list.items.len() - open;
        let mut counts = String::new();
        if !self.list.items.is_empty() {
            counts = format!("{open} open");
            if done > 0 {
                counts = format!("{counts} · {done} done");
            }
        }
        let width = u16::try_from(text::width(&counts)).unwrap_or(u16::MAX);
        let room = area.width.saturating_sub(u16::try_from(name.len()).unwrap_or(u16::MAX));
        // Nothing to say (an empty list) writes nothing.
        if width < room {
            buf.set_string(area.right() - width, area.y, &counts, theme.fg(Token::Dim));
        }
    }

    /// The add row, or the input of a new reminder; returns the area under it.
    fn render_add(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, focused: bool) -> Rect {
        let adding = self.input.as_ref().is_some_and(|input| input.target.is_none());
        let height = if adding {
            self.input_height(area.width).min(area.height)
        } else {
            1
        };
        let row = Rect { height, ..area };
        self.add_row = row;
        let selected = adding || (focused && self.selected == Selected::Add && self.input.is_none());
        let base = mark_selected(row, buf, theme, selected);
        if adding {
            buf.set_stringn(row.x + 2, row.y, "+", 1, base.patch(theme.fg(Token::Accent)));
            self.render_input(row, buf, theme);
        } else {
            let token = if selected { Token::Text } else { Token::Dim };
            buf.set_stringn(
                row.x + 2,
                row.y,
                ADD,
                usize::from(row.width - 2),
                base.patch(theme.fg(token)),
            );
        }
        Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        }
    }

    /// The rows the input takes at `width`: its wrapped text with room for the cursor.
    fn input_height(&self, width: u16) -> u16 {
        let text = self.input.as_ref().map_or_else(String::new, |input| input.area.text());
        // The input wraps a column early, to keep the cursor on screen.
        let room = usize::from(width.saturating_sub(INDENT + 1)).max(1);
        let rows = text::wrap(&Line::raw(format!("{text}_")), room).len();
        u16::try_from(rows.clamp(1, INPUT_ROWS)).unwrap_or(1)
    }

    fn render_input(&mut self, row: Rect, buf: &mut Buffer, theme: &Theme) {
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::from_theme(theme)
        };
        let rect = Rect {
            x: row.x + INDENT,
            width: row.width - INDENT,
            ..row
        };
        if let Some(input) = &mut self.input {
            // A text that fits is shown whole; a longer one scrolls with its cursor.
            if usize::from(rect.height) < INPUT_ROWS {
                input.area.show_start();
            }
            input.area.render(rect, buf, &style);
        }
    }

    /// Builds the list's rows at `room` columns of text, unless the built ones still hold.
    fn build(&mut self, room: usize, input_rows: usize, theme: &Theme) {
        let editing = self.input.as_ref().and_then(|input| input.target);
        let colours = [Token::Text, Token::Dim, Token::Error].map(|token| theme.fg(token));
        let key = (room, self.version, self.armed, editing, input_rows, colours);
        if self.built.as_ref().is_some_and(|(built, _)| *built == key) {
            return;
        }
        let mut rows = Vec::new();
        for item in self.list.ordered() {
            let lines = if editing == Some(item.id) {
                vec![Line::default(); input_rows]
            } else {
                text_lines(item, self.armed == Some(item.id), room, theme)
            };
            let row = |(n, line)| (item.id, n, item.done, line);
            rows.extend(lines.into_iter().enumerate().map(row));
        }
        self.built = Some((key, rows));
    }

    fn render_list(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, icons: IconMode, focused: bool) {
        // The columns of a reminder's text; [`Pane::render`] draws none when there is no such column.
        let width = area.width - INDENT;
        let editing = self.input.as_ref().and_then(|input| input.target);
        let input_rows = if editing.is_some() {
            usize::from(self.input_height(area.width))
        } else {
            0
        };
        self.build(usize::from(width), input_rows, theme);
        let rows: &[Row] = self.built.as_ref().map_or(&[], |(_, rows)| rows.as_slice());
        let height = usize::from(area.height);
        if self.follow {
            self.scroll = follow(self.scroll, rows, self.selected, height);
            self.follow = false;
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        let mut input_at: Option<Rect> = None;
        for (y, (id, n, done, line)) in (area.y..area.bottom()).zip(rows.iter().skip(self.scroll)) {
            let row = Rect { y, height: 1, ..area };
            let edited = editing == Some(*id);
            let selected = edited || (focused && self.input.is_none() && self.selected == Selected::Item(*id));
            let base = mark_selected(row, buf, theme, selected);
            if *n == 0 {
                let glyph = box_of(*done, icons);
                buf.set_stringn(area.x + 2, y, glyph.0, 1, base.patch(theme.fg(glyph.1)));
            }
            if edited {
                let top = input_at.map_or(y, |r| r.y);
                input_at = Some(Rect {
                    y: top,
                    height: y + 1 - top,
                    ..area
                });
            } else {
                // The row's background is the selection's already; the text goes on it.
                buf.set_line(area.x + INDENT, y, line, width);
            }
            self.rows.push(*id);
        }
        if let Some(rect) = input_at {
            self.render_input(rect, buf, theme);
        }
    }
}

/// The first row to show so that the selected reminder is in a window of `height` rows that starts at `scroll`; the top
/// for the add row.
fn follow(scroll: usize, rows: &[Row], selected: Selected, height: usize) -> usize {
    let Selected::Item(id) = selected else { return 0 };
    let Some(first) = rows.iter().position(|row| row.0 == id) else {
        return 0;
    };
    let last = rows.iter().rposition(|row| row.0 == id).unwrap_or(first);
    // The first row of a reminder taller than the window wins over its last.
    scroll.max((last + 1).saturating_sub(height)).min(first)
}

/// The box of a reminder and its colour.
fn box_of(done: bool, icons: IconMode) -> (&'static str, Token) {
    if done {
        (glyphs(icons).box_done, Token::Success)
    } else {
        (glyphs(icons).box_open, Token::Muted)
    }
}

/// The text of `item` wrapped to `room` columns: dim and struck through once done, in the error colour while its delete
/// is armed.
fn text_lines(item: &Reminder, armed: bool, room: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut style = theme.fg(if item.done { Token::Dim } else { Token::Text });
    if item.done {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if armed {
        style = theme.fg(Token::Error);
    }
    text::wrap(&Line::from(Span::styled(item.text.clone(), style)), room)
}

/// Draws the selection of `row` (its background and the bar in the gutter) when `selected`, and returns the style the
/// row's text goes on.
fn mark_selected(row: Rect, buf: &mut Buffer, theme: &Theme, selected: bool) -> Style {
    if !selected {
        return Style::default();
    }
    let base = theme.bg(Token::SelectedBg);
    buf.set_style(row, base);
    for y in row.y..row.bottom() {
        buf.set_stringn(row.x, y, "▎", 1, base.patch(theme.fg(Token::Accent)));
    }
    base
}
