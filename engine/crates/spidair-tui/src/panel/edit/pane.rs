//! The edit pane's keys, mouse and drawing: the title row, the rule, the body and the foot, what a key does in Nav
//! and in Edit, and where a click lands. The state it draws lives in [`super::EditView`]; see the
//! [module docs of the pane](super) for the focus levels, the threading rule and the save rule.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::chrome::fit_left;
use super::jobs::Write;
use super::marks::{self, Kind};
use super::proposal;
use super::{
    CHIP_DIFF, CHIP_FILE, EMPTY_FILE, EditView, Focus, GAP, Instant, Level, MIN_PATH, Mode, NO_CHANGES, NOT_CHANGED,
    Stage, UNSAVED,
};
use crate::editor::{AreaStyle, KeyOutcome};
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

impl EditView {
    /// Runs `key`; true when the pane used it. `esc` in Nav is the app's, so that one is not consumed.
    pub fn on_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if !self.open || self.path.is_none() {
            return false;
        }
        if self.focus == Focus::Nav && matches!(self.mode, Mode::Compare | Mode::Patch) {
            return self.tab_key(key);
        }
        if let Some(used) = self.review_key(key, now) {
            return used;
        }
        match self.focus {
            Focus::Edit => self.edit_key(key, now),
            Focus::Nav => self.nav_key(key),
        }
    }

    /// A key in Edit: the buffer's, but for save, the mode switch and `esc`.
    fn edit_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.stop_editing();
                true
            }
            KeyCode::Char('s') if ctrl => self.save(now),
            KeyCode::Char('t') if ctrl => {
                self.set_mode(self.mode.other());
                true
            }
            KeyCode::Char('z') if ctrl => {
                if let Some(area) = &mut self.area {
                    area.undo();
                }
                self.refresh_dirty();
                true
            }
            KeyCode::Char('y') if ctrl => {
                if let Some(area) = &mut self.area {
                    area.redo();
                }
                self.refresh_dirty();
                true
            }
            _ => {
                let Some(area) = &mut self.area else {
                    return false;
                };
                match area.handle_key(key) {
                    KeyOutcome::Ignored => false,
                    KeyOutcome::Used => true,
                    KeyOutcome::Edited => {
                        self.refresh_dirty();
                        true
                    }
                }
            }
        }
    }

    /// A key in Nav: the pane's own bindings.
    fn nav_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let page = isize::try_from(self.page.max(1)).unwrap_or(1);
        if let Some(used) = self.marked_key(key) {
            return used;
        }
        // `esc` is the app's (it puts the cursor back in the prompt), so it is not matched here.
        match key.code {
            KeyCode::Down => self.scroll_by(1),
            KeyCode::Up => self.scroll_by(-1),
            KeyCode::PageDown => self.scroll_by(page),
            KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Enter => self.enter_edit(),
            KeyCode::Char('i') if plain => self.enter_edit(),
            KeyCode::Char('t') if plain => {
                self.set_mode(self.mode.other());
                true
            }
            KeyCode::Char('b') if plain => self.b_key(),
            KeyCode::Char('j') if plain => self.scroll_by(1),
            KeyCode::Char('k') if plain => self.scroll_by(-1),
            KeyCode::Char('g') if plain => self.scroll_to(true),
            KeyCode::Char('G') if plain => self.scroll_to(false),
            KeyCode::Char('[') if plain => self.walk(-1),
            KeyCode::Char(']') if plain => self.walk(1),
            KeyCode::Char('e') if plain => self.request_external(),
            KeyCode::Char('y') if plain => self.request_copy(),
            // `p`: the page of the line on show (a LaTeX source).
            code => plain && code == KeyCode::Char('p') && self.ask_page(),
        }
    }

    /// The marked view's own keys: the walk (`[`, `]`, the `c` of `]c`), the diff-only toggle, the writes and the page.
    /// None for every other key, which the plain nav keys then take.
    fn marked_key(&mut self, key: KeyEvent) -> Option<bool> {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.mode != Mode::Marked {
            return None;
        }
        // Only staged changes: the marks are HEAD's, and the Git tab unstages them (`s` and `x` change nothing here).
        if self.marks.as_ref().is_some_and(|marks| marks.against_head)
            && matches!(key.code, KeyCode::Char('s' | 'x'))
            && plain
        {
            self.notice = Some((
                "staged changes: unstage them in the Git tab first".to_owned(),
                Level::Info,
            ));
            return Some(true);
        }
        // Marked against a branch's version, the file's changes are the branch's, not the tree's: nothing writes.
        if let Some(rev) = self.marks_base.clone()
            && matches!(key.code, KeyCode::Char('s' | 'x'))
            && plain
        {
            let base = self
                .bases
                .iter()
                .find(|base| base.rev == rev)
                .map_or(&rev, |base| &base.label);
            self.notice = Some((
                format!("read only against {base}: stage and discard in the Git tab"),
                Level::Info,
            ));
            return Some(true);
        }
        // The confirm box holds the keys: `y` or `enter` runs the discard, `n` or `esc` drops it, the rest wait.
        if let Some(write) = self.confirm.take() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.run_write(write),
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.confirm = Some(write),
            }
            return Some(true);
        }
        if !plain {
            return None;
        }
        let page = isize::try_from(self.page.max(1)).unwrap_or(1);
        Some(match key.code {
            KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::Char('[') => self.jump(-1),
            KeyCode::Char(']') => self.jump(1),
            // The `c` of `]c` and `[c`: the jump came with the bracket.
            KeyCode::Char('c') => true,
            KeyCode::Char('d') => {
                self.diff_only = !self.diff_only;
                self.scroll_to_change();
                true
            }
            KeyCode::Char('s') => {
                self.request_write(Write::StageHunk);
                true
            }
            KeyCode::Char('x') => {
                self.request_write(Write::DiscardHunk);
                true
            }
            _ => return None,
        })
    }

    /// `i`/`Enter`: enters Edit in File mode, and says what to press in Diff or Marked mode.
    fn enter_edit(&mut self) -> bool {
        if self.mode != Mode::File {
            self.notice = Some(("press t for the file to edit".to_owned(), Level::Info));
            return true;
        }
        if self.area.is_none() {
            return true;
        }
        self.focus = Focus::Edit;
        if let Some(area) = &mut self.area {
            area.set_read_only(false);
        }
        true
    }

    /// Scrolls the body by `delta` rows (the render clamps the result); the key is always the pane's.
    fn scroll_by(&mut self, delta: isize) -> bool {
        if self.mode != Mode::File {
            self.scroll = self.scroll.saturating_add_signed(delta);
            return true;
        }
        if let Some(area) = self.area.as_mut() {
            area.scroll_by(i32::try_from(delta).unwrap_or(0));
        }
        true
    }

    /// Scrolls to the first (`top`) or the last line; the key is always the pane's.
    fn scroll_to(&mut self, top: bool) -> bool {
        if self.mode != Mode::File {
            self.scroll = if top { 0 } else { usize::MAX };
            return true;
        }
        let page = self.page.max(1);
        let Some(area) = self.area.as_mut() else {
            return true;
        };
        // `G` puts the last page of lines on screen, not the last line on the first row (and the empty row a final
        // newline starts is not a line: the last page ends with the file's last line).
        let last = area.text_lines().saturating_sub(page);
        let line = if top { 0 } else { last };
        area.set_scroll_top(line);
        true
    }

    /// `[`/`]`: asks for the previous or the next changed file. The app opens it ([`EditView::take_switch`]): it owns
    /// the tabs, and asks first when this buffer has unsaved text.
    fn walk(&mut self, dir: isize) -> bool {
        let Some(root) = self.changes_root().map(Path::to_path_buf) else {
            return false;
        };
        let Some(last) = self.changes.len().checked_sub(1) else {
            return false;
        };
        let start = self.index.unwrap_or(0);
        let to = if dir < 0 {
            start.saturating_sub(1)
        } else {
            (start + 1).min(last)
        };
        let Some(change) = self.changes.get(to).cloned() else {
            return false;
        };
        let target = root.join(&change.path);
        if self.path.as_deref() != Some(target.as_path()) {
            self.switch = Some(target);
        }
        true
    }

    /// `e`: stores the path and the 1-based cursor line for `$VISUAL`/`$EDITOR`. A dirty buffer is refused: the editor
    /// would open the file on disk, without the text typed into the buffer.
    fn request_external(&mut self) -> bool {
        if self.dirty {
            self.notice = Some((UNSAVED.to_owned(), Level::Warning));
            return true;
        }
        let Some(path) = self.path.clone() else {
            return false;
        };
        let line = self.area.as_ref().map_or(1, |area| {
            u32::try_from(area.cursor_line()).unwrap_or(0).saturating_add(1)
        });
        self.external_request = Some((path, line));
        true
    }

    /// `y`: stores the absolute path to copy.
    fn request_copy(&mut self) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let absolute = path.display().to_string();
        self.copy = Some(absolute);
        true
    }

    /// `text` pasted into the buffer; true when the buffer took it.
    pub fn on_paste(&mut self, text: &str) -> bool {
        if !self.open || self.focus != Focus::Edit {
            return false;
        }
        let Some(area) = &mut self.area else {
            return false;
        };
        let inserted = area.handle_paste(text);
        if inserted {
            self.refresh_dirty();
        }
        inserted
    }

    /// Wheel scrolls, a click on a chip switches the view, a click in the body takes the keys (Edit in File mode).
    pub fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        if !self.open {
            return false;
        }
        match ev.kind {
            MouseEventKind::ScrollUp => self.scroll_by(-isize::from(wheel.lines)),
            MouseEventKind::ScrollDown => self.scroll_by(isize::from(wheel.lines)),
            MouseEventKind::Down(MouseButton::Left) => self.click(Position::new(ev.column, ev.row), area),
            _ => false,
        }
    }

    /// Shows or takes down the row that asks before this source's page is built.
    pub(crate) fn hold_build(&mut self, held: bool) {
        self.build_held = held;
    }

    /// The source whose `Build` was pressed, once.
    pub(crate) fn take_build_wanted(&mut self) -> Option<PathBuf> {
        std::mem::take(&mut self.build_wanted)
            .then(|| self.path.clone())
            .flatten()
    }

    /// `b`: `Build` where the row offers it, the next base in the diff and marked views.
    fn b_key(&mut self) -> bool {
        match self.mode {
            Mode::File if self.build_held => self.press_build(),
            Mode::Diff | Mode::Marked => self.cycle_base(),
            _ => false,
        }
    }

    fn press_build(&mut self) -> bool {
        self.build_wanted = true;
        true
    }

    /// One left click: on the title's chips, on the body, or nowhere the pane knows.
    fn click(&mut self, at: Position, area: Rect) -> bool {
        if self.build_row.is_some_and(|row| row.contains(at)) {
            return self.press_build();
        }
        if at.y == area.y {
            let Some((diff, file)) = self.chips else {
                return false;
            };
            if diff.contains(at) {
                self.set_mode(Mode::Diff);
                return true;
            }
            if file.contains(at) {
                self.set_mode(Mode::File);
                return true;
            }
            return false;
        }
        if !area.contains(at) {
            return false;
        }
        // A click on a proposal only takes the keys: `y` and `n` are next.
        if self.mode == Mode::File && !self.reviewing() {
            self.focus = Focus::Edit;
            if let Some(buffer) = &mut self.area {
                buffer.set_read_only(false);
            }
        }
        true
    }
}

impl EditView {
    /// Draws the pane into `area`: the title row, the rule, the body and the foot, as much of it as fits.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, now: Instant) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        self.chips = None;
        self.draw_title(area, buf, theme, now);
        if area.height == 1 {
            return;
        }
        let foot = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        let body = if area.height >= 3 {
            self.draw_rule(Rect::new(area.x, area.y + 1, area.width, 1), buf, theme);
            Rect::new(area.x, area.y + 2, area.width, area.height - 3)
        } else {
            Rect::new(area.x, area.y + 1, area.width, 0)
        };
        let body = self.draw_build_row(body, buf, theme);
        self.draw_body(body, buf, theme);
        self.draw_foot(foot, buf, theme);
    }

    /// The title row: the stage's badge, the path, the two chips, the line counts and, right-aligned, how old the
    /// reload is.
    fn draw_title(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, now: Instant) {
        // The badge is first and never gives way: it says what the keys do (cut on a pane narrower than it).
        let stage = self.stage();
        let badge = Rect::new(area.x, area.y, cols(stage.badge()).min(area.width), 1);
        buf.set_stringn(
            badge.x,
            badge.y,
            stage.badge(),
            usize::from(badge.width),
            badge_style(stage, theme),
        );
        let row = Rect::new(
            area.x.saturating_add(badge.width),
            area.y,
            area.width.saturating_sub(badge.width),
            1,
        );
        // The reload age gives way first: the path and the chips are what the pane is for.
        let status = self
            .status(now)
            .filter(|(text, _)| cols(text).saturating_add(GAP + MIN_PATH) <= row.width);
        let status_w = status.as_ref().map_or(0, |(text, _)| cols(text));
        let reserved = if status_w > 0 { status_w.saturating_add(GAP) } else { 0 };
        let room = row.width.saturating_sub(reserved);

        let counts = self.counts();
        let note = (self.path.is_some() && !self.compared() && self.title_override.is_none()).then_some(NOT_CHANGED);
        let counts_w = counts
            .as_ref()
            .map_or(0, |(added, removed)| {
                cols(added).saturating_add(1).saturating_add(cols(removed))
            })
            .max(note.map_or(0, cols))
            .max(self.base_note().map_or(0, |text| cols(&text)));
        let chips_w = cols(CHIP_DIFF).saturating_add(cols(CHIP_FILE));
        // What the path must keep to still say which file it is; the chips give way first (the badge already says
        // which stage is on), then the counts, so the badge never pushes the file's own name off a narrow title.
        let path_need = cols(&self.title_path()).min(MIN_PATH);
        let mut with_chips = false;
        let mut with_counts = false;
        let mut path_room = room;
        // A compare or commit tab is no file: it has no diff and file views to switch between.
        let has_views = !matches!(self.mode, Mode::Compare | Mode::Patch);
        for (chips, counts) in [(true, true), (false, true), (true, false), (false, false)] {
            let chips = chips && has_views;
            let counts = counts && counts_w > 0;
            let extra = (if chips { chips_w.saturating_add(GAP) } else { 0 }).saturating_add(if counts {
                counts_w.saturating_add(GAP)
            } else {
                0
            });
            (with_chips, with_counts, path_room) = (chips, counts, room.saturating_sub(extra));
            if path_room >= path_need {
                break;
            }
        }

        let y = area.y;
        let path = fit_left(&self.title_path(), usize::from(path_room));
        let bold = theme.fg(Token::Text).add_modifier(Modifier::BOLD);
        buf.set_stringn(row.x, y, &path, usize::from(path_room), bold);
        let mut x = row.x.saturating_add(cols(&path));
        if with_chips {
            x = x.saturating_add(GAP);
            let diff = Rect::new(x, y, cols(CHIP_DIFF), 1);
            buf.set_string(diff.x, y, CHIP_DIFF, self.chip_style(theme, Mode::Diff));
            let file = Rect::new(diff.x.saturating_add(diff.width), y, cols(CHIP_FILE), 1);
            buf.set_string(file.x, y, CHIP_FILE, self.chip_style(theme, Mode::File));
            self.chips = Some((diff, file));
            x = file.x.saturating_add(file.width);
        }
        if with_counts {
            x = x.saturating_add(GAP);
            self.draw_counts(Rect::new(x, y, area.right().saturating_sub(x), 1), buf, theme);
        }
        if let Some((text, token)) = status {
            let x = area.right().saturating_sub(status_w);
            buf.set_stringn(x, y, &text, usize::from(status_w), theme.fg(token));
        }
    }

    /// The `+N -M` counts of the open changed file in `rect`, or — for a file that is not one — the note saying so.
    fn draw_counts(&self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let room = |x: u16| usize::from(rect.right().saturating_sub(x));
        // A base other than HEAD: the title names it (and the marked view's change counter), not the session's counts.
        if let Some(text) = self.base_note() {
            buf.set_stringn(rect.x, rect.y, &text, room(rect.x), theme.fg(Token::Dim));
            return;
        }
        if self.mode == Mode::Marked {
            if let Some((at, of)) = self.change_position() {
                let note = format!("change {at}/{of}");
                buf.set_stringn(rect.x, rect.y, &note, room(rect.x), theme.fg(Token::Accent));
            }
            return;
        }
        if let Some((added, removed)) = self.counts() {
            buf.set_stringn(rect.x, rect.y, &added, room(rect.x), theme.fg(Token::Success));
            let x = rect.x.saturating_add(cols(&added)).saturating_add(1);
            buf.set_stringn(x, rect.y, &removed, room(x), theme.fg(Token::Error));
        } else if self.path.is_some() && !self.compared() && self.title_override.is_none() {
            buf.set_stringn(rect.x, rect.y, NOT_CHANGED, room(rect.x), theme.fg(Token::Dim));
        }
    }

    /// The style of a chip: the accent on the selected background when it is the active view, muted otherwise.
    fn chip_style(&self, theme: &Theme, mode: Mode) -> Style {
        if self.mode == mode || (mode == Mode::File && self.mode == Mode::Marked) {
            theme
                .bg(Token::SelectedBg)
                .patch(theme.fg(Token::Accent))
                .add_modifier(Modifier::BOLD)
        } else {
            theme.fg(Token::Muted)
        }
    }

    /// The rule under the title: in the accent while the pane has the keys, muted while the prompt has them (the two
    /// rules say which box the next key goes to).
    fn draw_rule(&self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let token = if self.is_focused() {
            Token::Accent
        } else {
            Token::BorderMuted
        };
        let rule = "─".repeat(usize::from(rect.width));
        buf.set_stringn(rect.x, rect.y, &rule, usize::from(rect.width), theme.fg(token));
    }

    /// The foot: the counts, the position and the keys that apply now, cut at the right edge.
    fn draw_foot(&self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        buf.set_stringn(
            rect.x,
            rect.y,
            if self.reviewing() {
                proposal::KEYS_PROPOSAL.into()
            } else {
                self.foot()
            },
            usize::from(rect.width),
            theme.fg(Token::Dim),
        );
    }

    /// Over a source that is not built by itself: the button and why. Returns what is left for the body.
    fn draw_build_row(&mut self, body: Rect, buf: &mut Buffer, theme: &Theme) -> Rect {
        self.build_row = None;
        if !self.build_held || self.mode != Mode::File || body.height < 2 {
            return body;
        }
        let row = Rect { height: 1, ..body };
        let text = "[b Build]  not built by itself: LuaLaTeX can write files";
        buf.set_stringn(row.x, row.y, text, usize::from(row.width), theme.fg(Token::Warning));
        self.build_row = Some(row);
        Rect {
            y: body.y + 1,
            height: body.height - 1,
            ..body
        }
    }

    /// The body: the diff's lines, or the buffer.
    fn draw_body(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        self.page = usize::from(rect.height).max(1);
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        match self.mode {
            Mode::Diff | Mode::Patch => self.draw_diff(rect, buf, theme),
            Mode::Compare => self.draw_compare(rect, buf, theme),
            Mode::File if self.reviewing() => self.draw_review(rect, buf, theme),
            Mode::File => self.draw_file(rect, buf, theme),
            Mode::Marked => {
                self.draw_marked(rect, buf, theme);
                self.draw_confirm(rect, buf, theme);
            }
        }
    }

    /// The confirm box of a pending discard: its question and the keys that answer it, on the body's last two rows.
    fn draw_confirm(&self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let Some(question) = self.confirm_question() else {
            return;
        };
        if rect.height < 2 {
            return;
        }
        let width = usize::from(rect.width);
        let y = rect.bottom().saturating_sub(2);
        buf.set_stringn(rect.x, y, " ".repeat(width), width, Style::default());
        buf.set_stringn(rect.x, y + 1, " ".repeat(width), width, Style::default());
        buf.set_stringn(rect.x, y, format!("╭ {question}?"), width, theme.fg(Token::Warning));
        buf.set_stringn(
            rect.x,
            y + 1,
            "╰ y / enter confirms · n / esc cancels",
            width,
            theme.fg(Token::Dim),
        );
    }

    /// The whole file with its changes marked: the line numbers, a mark column (`+` added, `~` replaced, `-` removed),
    /// the text in the colour of its mark (a removed line struck through), the cursor's change in bold, and a change
    /// map on the right edge when the file is longer than the body. Scrolled to `self.scroll`.
    fn draw_marked(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let page = usize::from(rect.height);
        let Some(total) = self.marks.as_ref().map(|marks| marks.shown(self.diff_only)) else {
            let note = self.error.as_deref().unwrap_or("reading the file…");
            buf.set_stringn(rect.x, rect.y, note, usize::from(rect.width), theme.fg(Token::Dim));
            return;
        };
        self.scroll = self.scroll.min(total.saturating_sub(page));
        let Some(marks) = self.marks.as_ref() else {
            return;
        };
        let gutter = marks
            .rows
            .iter()
            .filter_map(|row| row.number)
            .max()
            .map_or(0, |n| digits(u32::try_from(n).unwrap_or(u32::MAX)));
        // The change map takes the last column when the file is longer than the body.
        let map = total > page && rect.width > gutter + 8;
        let right = if map {
            rect.right().saturating_sub(1)
        } else {
            rect.right()
        };
        let text_x = rect.x.saturating_add(gutter).saturating_add(3);
        let room = usize::from(right.saturating_sub(text_x)).max(1);
        let shown = marks
            .rows
            .iter()
            .filter(|row| !self.diff_only || row.kind != Kind::Same)
            .skip(self.scroll);
        for (y, row) in (rect.y..rect.bottom()).zip(shown) {
            let (mark, style) = match row.kind {
                Kind::Same => (' ', Style::default()),
                Kind::Added => ('+', theme.fg(Token::Success)),
                Kind::Modified => ('~', theme.fg(Token::Warning)),
                Kind::Removed => ('-', theme.fg(Token::Error).add_modifier(Modifier::CROSSED_OUT)),
            };
            let current = row.hunk == Some(self.change);
            let style = if current {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            if gutter > 0 {
                let number = row.number.map_or_else(
                    || " ".repeat(usize::from(gutter)),
                    |n| format!("{n:>width$}", width = usize::from(gutter)),
                );
                buf.set_stringn(rect.x, y, number, usize::from(gutter), theme.fg(Token::Dim));
            }
            buf.set_stringn(
                rect.x.saturating_add(gutter).saturating_add(1),
                y,
                mark.to_string(),
                1,
                style,
            );
            buf.set_stringn(text_x, y, &row.text, room, style);
        }
        if map {
            self.draw_change_map(marks, rect, total, theme, buf);
        }
    }

    /// The change map on the right edge: a mark per change, at its place in the file, the cursor's in the accent.
    fn draw_change_map(&self, marks: &marks::Marks, rect: Rect, total: usize, theme: &Theme, buf: &mut Buffer) {
        let right = rect.right().saturating_sub(1);
        for (index, &row) in marks.changes.iter().enumerate() {
            let at = marks
                .position(row, self.diff_only)
                .saturating_mul(usize::from(rect.height))
                / total.max(1);
            let Ok(offset) = u16::try_from(at) else {
                continue;
            };
            let token = if index == self.change {
                Token::Accent
            } else {
                Token::Dim
            };
            buf.set_stringn(right, rect.y.saturating_add(offset), "▐", 1, theme.fg(token));
        }
    }

    /// The diff, with the new file's line numbers in a gutter; scrolled to `self.scroll`.
    fn draw_diff(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let page = usize::from(rect.height);
        let Some(total) = self.diff.as_ref().map(Vec::len) else {
            let note = if self.compared() {
                "reading the diff…"
            } else {
                NOT_CHANGED
            };
            buf.set_stringn(rect.x, rect.y, note, usize::from(rect.width), theme.fg(Token::Dim));
            return;
        };
        // A clean file has an empty diff: that is a real answer (nothing changed), and the body must say so instead of
        // leaving the operator to guess whether the pane is broken.
        if total == 0 {
            buf.set_stringn(
                rect.x,
                rect.y,
                NO_CHANGES,
                usize::from(rect.width),
                theme.fg(Token::Dim),
            );
            return;
        }
        self.scroll = self.scroll.min(total.saturating_sub(page));
        let Some(rows) = &self.diff else {
            return;
        };
        let gutter = rows.iter().filter_map(|row| row.number).max().map_or(0, digits);
        // A long diff line wraps onto the rows under it (only its first row carries the number), so nothing is cut off at
        // the pane's edge however narrow the pane gets; the scroll still counts diff lines.
        let text_x = if gutter > 0 {
            rect.x.saturating_add(gutter).saturating_add(1)
        } else {
            rect.x
        };
        let room = usize::from(rect.right().saturating_sub(text_x)).max(1);
        let pieces = rows.iter().skip(self.scroll).flat_map(|row| {
            wrap_columns(&row.text, room)
                .into_iter()
                .enumerate()
                .map(move |(piece, text)| (row, piece, text))
        });
        for (y, (row, piece, text)) in (rect.y..rect.bottom()).zip(pieces) {
            if gutter > 0 && piece == 0 {
                let number = row.number.map_or_else(
                    || " ".repeat(usize::from(gutter)),
                    |n| format!("{n:>width$}", width = usize::from(gutter)),
                );
                buf.set_stringn(rect.x, y, number, usize::from(gutter), theme.fg(Token::Muted));
            }
            buf.set_stringn(text_x, y, text, room, diff_style(&row.text, theme));
        }
    }

    /// The file's contents in the buffer, or why there is none yet.
    fn draw_file(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let style = AreaStyle::from_theme(theme);
        let mut rect = rect;
        // The last read failed (the file is gone, or no text now): the old text stays, under a line saying so.
        if let (Some(error), Some(_), false) = (&self.error, &self.area, self.loaded) {
            buf.set_stringn(rect.x, rect.y, error, usize::from(rect.width), theme.fg(Token::Error));
            rect = Rect::new(
                rect.x,
                rect.y.saturating_add(1),
                rect.width,
                rect.height.saturating_sub(1),
            );
        }
        if let Some(area) = &mut self.area {
            if area.is_empty() {
                buf.set_stringn(
                    rect.x,
                    rect.y,
                    EMPTY_FILE,
                    usize::from(rect.width),
                    theme.fg(Token::Dim),
                );
            } else {
                area.render(rect, buf, &style);
            }
            return;
        }
        let (note, token) = self
            .error
            .as_deref()
            .map_or(("reading the file…", Token::Dim), |error| (error, Token::Error));
        buf.set_stringn(rect.x, rect.y, note, usize::from(rect.width), theme.fg(token));
    }
}

/// The colour of a stage's badge: ` EDIT ` in the accent (the keys are being taken), ` VIEW ` and ` DIFF ` muted
/// (the file is being read, not edited).
fn badge_style(stage: Stage, theme: &Theme) -> Style {
    let token = match stage {
        Stage::Edit => Token::Accent,
        Stage::View | Stage::Diff | Stage::Marked | Stage::Compare | Stage::Patch => Token::Muted,
    };
    theme
        .fg(token)
        .patch(theme.bg(Token::SelectedBg))
        .add_modifier(Modifier::BOLD)
}

/// The colour of a diff line: hunk headers accent, added and removed lines green and red, the rest plain.
fn diff_style(line: &str, theme: &Theme) -> Style {
    if line.starts_with("@@") {
        theme.fg(Token::Accent)
    } else if line.starts_with('+') && !line.starts_with("+++") {
        theme.fg(Token::ToolDiffAdded)
    } else if line.starts_with('-') && !line.starts_with("---") {
        theme.fg(Token::ToolDiffRemoved)
    } else {
        Style::default()
    }
}

/// `s` cut into pieces of at most `width` columns, by graphemes (an empty line is one empty piece).
fn wrap_columns(s: &str, width: usize) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut used = 0;
    for grapheme in s.graphemes(true) {
        let w = UnicodeWidthStr::width(grapheme);
        if used + w > width && used > 0 {
            pieces.push(String::new());
            used = 0;
        }
        if let Some(last) = pieces.last_mut() {
            last.push_str(grapheme);
        }
        used += w;
    }
    pieces
}

/// Display width of `s` in terminal columns, as a `u16` for ratatui.
fn cols(s: &str) -> u16 {
    u16::try_from(UnicodeWidthStr::width(s)).unwrap_or(u16::MAX)
}

/// Columns the decimal digits of `n` take.
fn digits(n: u32) -> u16 {
    u16::try_from(n.max(1).ilog10() + 1).unwrap_or(1)
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A Notes row cut from the left fits its room, for any text.
        #[test]
        fn fit_left_fits_the_room(text in hostile_text(), max in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit_left(&text, max).as_str()) <= max);
        }

    }
}
