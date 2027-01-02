//! The Git tab's boxes. The commit message box sits inside the tab, under the changes, and is drawn by the tab through
//! [`GitBox::draw_inline`]. The push/pull preview (frame 2e) is centred over the whole screen and painted by the app
//! with [`SidePanel::overlay`](crate::panel::side::SidePanel::overlay).
//!
//! The message is edited through [`Area`] — the crate's `rat-text` facade, so no rat-text type is named here: multi-line
//! (Enter commits, `alt+enter` inserts a newline), no line numbers. A failed write keeps the box open with git's message
//! in red. The push/pull box: `Push` pushes, and the same box with pull's verb previews the `--ff-only` pull; `esc`
//! cancels it, and the screen outside it is dimmed, not hidden.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::editor::{Area, AreaStyle, KeyOutcome};
use crate::panel::git::status::Summary;
use crate::panel::git::wrap_words;
use crate::panel::side::{RenderCtx, ViewOverlay};
use crate::text::fit_hint;
use crate::theme::{Theme, Token};

/// Widest the box gets, borders included.
const MAX_WIDTH: u16 = 62;
/// Rows the commit message editor takes in a box of the default height.
const EDITOR_ROWS: u16 = 2;
/// Rows the inline commit box takes between its borders: the editor, the toggles, the status, the buttons.
pub(crate) const INLINE_ROWS: u16 = EDITOR_ROWS + 3;
/// Most rows the reason of a failed push or pull takes.
const ERROR_ROWS: usize = 3;
/// Subjects the push box lists under its counts.
const SUBJECTS: usize = 3;

/// What the box does when it is confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Commit the index, with the message.
    Commit,
    /// Push the branch.
    Push,
    /// Push a branch no remote has, and follow it from then on.
    Publish,
    /// Pull, always `--ff-only`.
    Pull,
}

/// A button of a box, for the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Button {
    /// Runs the box's verb.
    Verb,
    /// Leaves the box.
    Cancel,
}

impl Verb {
    /// The box's title: its name.
    fn title(self) -> &'static str {
        match self {
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::Publish => "Publish branch",
            Self::Pull => "Pull",
        }
    }

    /// The blue button's label.
    fn button(self) -> &'static str {
        match self {
            Self::Commit => "[ Commit ]",
            Self::Push => "[ Push ]",
            Self::Publish => "[ Publish ]",
            Self::Pull => "[ Pull ]",
        }
    }

    /// The hint row at the foot of the box.
    fn hint(self) -> &'static str {
        match self {
            Self::Commit => "enter commit · ctrl+enter commit & push · esc cancel",
            Self::Push => "enter push · esc cancel",
            Self::Publish => "enter publish · esc cancel",
            Self::Pull => "enter pull · esc cancel",
        }
    }

    /// What a push or a pull never does, or what a publish does beside the push.
    fn note(self) -> &'static str {
        match self {
            Self::Commit | Self::Push => "git push, never with force",
            Self::Publish => "later pushes and pulls use it too",
            Self::Pull => "fast-forward only: no merge editor",
        }
    }
}

/// Where a push sends the branch, or where a pull takes it from: `main → origin/main`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Target {
    /// The local branch.
    pub(crate) from: String,
    /// Its upstream.
    pub(crate) to: String,
}

/// What a key did to the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoxKey {
    /// `esc`: the box closes without doing anything.
    Cancel,
    /// `enter`: the box's verb runs.
    Submit,
    /// `ctrl+enter` in the commit box: the commit runs, and the branch is pushed when it lands.
    SubmitAndPush,
    /// The message editor took the key.
    Used,
    /// Not the box's: the caller may use it.
    Ignored,
}

/// One box of the Git tab. See the [module docs](self).
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the box's flags are independent one-bit states, each named after what it gates"
)]
pub(crate) struct GitBox {
    /// What confirming does.
    verb: Verb,
    /// The commit message (`None` for push and pull).
    area: Option<Area>,
    /// The line under the title: where a push goes, or where a pull comes from.
    target: Target,
    /// The commit box's status row: what the commit takes.
    status: String,
    /// The push or pull summary, once its read came back; the error of that read otherwise.
    summary: Option<Result<Summary, String>>,
    /// The write this box started is in flight.
    working: bool,
    /// Why the write failed, in red, keeping the box open.
    error: Option<String>,
    /// The commit box's `alt+a`: amend the last commit.
    amend: bool,
    /// The commit box's `alt+s`: add the `Signed-off-by` trailer.
    signoff: bool,
    /// The commit box has the keys: only then its cursor is drawn.
    focused: bool,
    /// The commit box's button: its label and its key (`Commit 2 files`, `c`).
    label: (String, &'static str),
    /// Where the last render drew the verb's button and `[ Cancel ]`; empty when it did not.
    buttons: (Rect, Rect),
}

impl GitBox {
    /// The commit box: an empty message editor, and no status row until [`GitBox::set_status`].
    pub(crate) fn commit() -> Self {
        let mut area = Area::new();
        area.set_single_line(false);
        area.set_tab_width(4);
        Self {
            verb: Verb::Commit,
            area: Some(area),
            target: Target::default(),
            status: String::new(),
            summary: None,
            working: false,
            error: None,
            amend: false,
            signoff: false,
            focused: false,
            label: (String::new(), ""),
            buttons: (Rect::ZERO, Rect::ZERO),
        }
    }

    /// The push or the pull box: the target line is known at once, the counts arrive from a read.
    pub(crate) fn transfer(verb: Verb, target: Target) -> Self {
        Self {
            verb,
            area: None,
            target,
            status: String::new(),
            summary: None,
            working: false,
            error: None,
            amend: false,
            signoff: false,
            focused: false,
            label: (String::new(), ""),
            buttons: (Rect::ZERO, Rect::ZERO),
        }
    }

    /// The row under the editor: what the commit takes, or what it did.
    pub(crate) fn set_status(&mut self, status: String) {
        self.status = status;
    }

    /// Names the commit box's button: what it takes, and the key that does it.
    pub(crate) fn set_button(&mut self, label: String, key: &'static str) {
        self.label = (label, key);
    }

    /// The button drawn at `at`.
    pub(crate) fn button_at(&self, at: Position) -> Option<Button> {
        let (verb, cancel) = self.buttons;
        if verb.contains(at) {
            Some(Button::Verb)
        } else {
            cancel.contains(at).then_some(Button::Cancel)
        }
    }

    /// Turns the amend toggle over; whether it is on now.
    pub(crate) fn toggle_amend(&mut self) -> bool {
        self.amend = !self.amend;
        self.error = None;
        self.amend
    }

    /// The typed commit message.
    pub(crate) fn message(&self) -> String {
        self.area.as_ref().map(Area::text).unwrap_or_default()
    }

    /// The write this box started is in flight.
    pub(crate) fn is_working(&self) -> bool {
        self.working
    }

    /// Says whether the write is in flight (the box stays up and says so).
    pub(crate) fn set_working(&mut self, working: bool) {
        if working {
            self.error = None;
        }
        self.working = working;
    }

    /// Keeps the box open with git's message in red.
    pub(crate) fn set_error(&mut self, error: String) {
        self.error = Some(error);
        self.working = false;
    }

    /// Takes the counts of the push (or pull) the box previews.
    pub(crate) fn set_summary(&mut self, summary: Result<Summary, String>) {
        if let Err(error) = &summary
            && self.error.is_none()
        {
            self.error = Some(error.clone());
        }
        self.summary = Some(summary);
    }

    /// A key in the box: `esc` cancels, `enter` confirms (unless a write runs), `alt+enter` and the rest go to the
    /// message editor.
    pub(crate) fn on_key(&mut self, key: KeyEvent) -> BoxKey {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let commit = self.verb == Verb::Commit;
        match key.code {
            KeyCode::Esc => BoxKey::Cancel,
            KeyCode::Enter if plain && !self.working => BoxKey::Submit,
            KeyCode::Enter if plain => BoxKey::Used,
            KeyCode::Enter if key.modifiers == KeyModifiers::CONTROL && commit && !self.working => {
                BoxKey::SubmitAndPush
            }
            KeyCode::Char('a') if key.modifiers == KeyModifiers::ALT && commit => {
                self.toggle_amend();
                BoxKey::Used
            }
            KeyCode::Char('s') if key.modifiers == KeyModifiers::ALT && commit => {
                self.signoff = !self.signoff;
                BoxKey::Used
            }
            _ => match &mut self.area {
                Some(area) => match area.handle_key(key) {
                    KeyOutcome::Ignored => BoxKey::Ignored,
                    KeyOutcome::Edited => {
                        // The reason was about the message as it was (`a commit needs a message`).
                        self.error = None;
                        BoxKey::Used
                    }
                    KeyOutcome::Used => BoxKey::Used,
                },
                None => BoxKey::Ignored,
            },
        }
    }

    /// The commit of `message` landed: the toggles go off and the box empties, unless something else was typed while it
    /// ran; that text stays as the next message. True when the box emptied.
    pub(crate) fn committed(&mut self, message: &str) -> bool {
        if self.message().trim() == message {
            *self = Self::commit();
            return true;
        }
        self.amend = false;
        self.signoff = false;
        self.error = None;
        false
    }

    /// The amend and sign-off toggles of the commit box, as `(amend, signoff)`.
    pub(crate) fn options(&self) -> (bool, bool) {
        (self.amend, self.signoff)
    }

    /// Pasted text goes into the message; `false` for a box without an editor or an empty paste.
    pub(crate) fn on_paste(&mut self, text: &str) -> bool {
        match &mut self.area {
            Some(area) => area.handle_paste(text),
            None => false,
        }
    }

    /// The box's width and height at `area`: its rows plus the two border rows.
    fn size(&self, area: Rect) -> (u16, u16) {
        let width = MAX_WIDTH.min(area.width.saturating_sub(4)).max(area.width.min(20));
        let rows = u16::try_from(self.rows(width.saturating_sub(2)).len()).unwrap_or(u16::MAX);
        let height = rows.saturating_add(2).min(area.height);
        (width.min(area.width), height)
    }

    /// The box's rectangle: centred on `area`.
    fn rect(&self, area: Rect) -> Rect {
        let (width, height) = self.size(area);
        Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        )
    }

    /// The rows between the borders, `width` columns wide, top to bottom. The red text of a failure wraps above the push
    /// box's last row; the commit box has a fixed height, so there it takes the status row (the tab's foot has it whole).
    fn rows(&self, width: u16) -> Vec<BoxRow> {
        let mut rows = match self.verb {
            Verb::Commit => self.commit_rows(usize::from(width)),
            Verb::Push | Verb::Publish | Verb::Pull => self.transfer_rows(),
        };
        let Some(error) = &self.error else {
            return rows;
        };
        let red = |line: String| BoxRow::Text(line, Token::Error);
        let last = rows.len().saturating_sub(1);
        if self.verb == Verb::Commit {
            rows.splice(last.saturating_sub(1)..last, [red(error.clone())]);
        } else {
            let lines = wrap_words(error, usize::from(width), ERROR_ROWS);
            rows.splice(last..last, lines.into_iter().map(red));
        }
        rows
    }

    /// The inline commit box's rows: the editor, the amend and sign-off toggles, the status row, the buttons.
    fn commit_rows(&self, width: usize) -> Vec<BoxRow> {
        vec![
            BoxRow::Editor,
            BoxRow::Text(self.toggles(width), Token::Dim),
            BoxRow::Text(self.status.clone(), Token::Dim),
            BoxRow::Buttons,
        ]
    }

    /// The amend and sign-off toggles as the commit box shows them: `[x]` when on, with the keys that flip them where both
    /// fit in `width` columns (the tab's key list has them too).
    fn toggles(&self, width: usize) -> String {
        let mark = |on: bool| if on { "[x]" } else { "[ ]" };
        let (amend, signoff) = (mark(self.amend), mark(self.signoff));
        let full = format!("{amend} amend (alt+a)   {signoff} sign-off (alt+s)");
        if full.width() <= width {
            full
        } else {
            format!("{amend} amend   {signoff} sign-off")
        }
    }

    /// The push (or pull) box's rows: the target, the counts, the newest subjects, the note, the buttons and the keys.
    fn transfer_rows(&self) -> Vec<BoxRow> {
        let mut rows = vec![BoxRow::Target, BoxRow::Blank];
        match &self.summary {
            Some(Ok(summary)) => {
                rows.push(BoxRow::Counts(summary.clone()));
                rows.push(BoxRow::Blank);
                for commit in summary.subjects.iter().take(SUBJECTS) {
                    rows.push(BoxRow::Text(format!("{} {}", commit.hash, commit.subject), Token::Dim));
                }
            }
            Some(Err(_)) => rows.push(BoxRow::Text("the commits cannot be read".to_owned(), Token::Dim)),
            None => rows.push(BoxRow::Text("reading the commits…".to_owned(), Token::Dim)),
        }
        rows.extend([
            BoxRow::Rule,
            BoxRow::Text(self.verb.note().to_owned(), Token::Dim),
            BoxRow::Blank,
            BoxRow::Buttons,
            BoxRow::Text(self.verb.hint().to_owned(), Token::Dim),
        ]);
        rows
    }
}

/// One row of a box.
#[derive(Debug, Clone)]
enum BoxRow {
    /// The target line, `main → origin/main`, drawn with the branches in the accent colour.
    Target,
    /// A line of text in a colour.
    Text(String, Token),
    /// The push or pull counts, with `+A` green and `-D` red.
    Counts(Summary),
    /// An empty row.
    Blank,
    /// A rule across the box.
    Rule,
    /// The commit message editor.
    Editor,
    /// `[ Cancel ]` at the left and the verb's blue button at the right.
    Buttons,
}

impl ViewOverlay for GitBox {
    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let theme = cx.theme;
        dim(area, buf);
        let rect = self.rect(area);
        if rect.width < 8 || rect.height < 3 {
            return;
        }
        Clear.render(rect, buf);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(Token::BorderAccent))
            .title(ratatui::text::Line::from(format!(" {} ", self.verb.title())));
        let inner = block.inner(rect);
        block.render(rect, buf);
        if inner.width == 0 {
            return;
        }
        self.draw_rows(inner, buf, theme);
    }
}

impl GitBox {
    /// Draws the commit box inline at `rect` (its borders included, `INLINE_ROWS` + 2 rows tall) with no dimming; `focused`
    /// is whether it has the keys.
    pub(crate) fn draw_inline(&mut self, rect: Rect, focused: bool, buf: &mut Buffer, theme: &Theme) {
        self.focused = focused;
        Clear.render(rect, buf);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(Token::Dim))
            .title(ratatui::text::Line::from(format!(" {} ", self.verb.title())));
        let inner = block.inner(rect);
        block.render(rect, buf);
        if inner.width > 0 {
            self.draw_rows(inner, buf, theme);
        }
    }

    /// Draws the rows inside `inner`, the rule rows and the buttons included.
    fn draw_rows(&mut self, inner: Rect, buf: &mut Buffer, theme: &Theme) {
        self.buttons = (Rect::ZERO, Rect::ZERO);
        let rows = self.rows(inner.width);
        // The editor takes the rows the box grew by (`+`, or a drag of its rule).
        let editor = inner.height.saturating_sub(INLINE_ROWS - EDITOR_ROWS).max(1);
        let mut y = inner.y;
        for row in &rows {
            let height = if matches!(row, BoxRow::Editor) { editor } else { 1 };
            if y.saturating_add(height) > inner.bottom() {
                break;
            }
            let rect = Rect::new(inner.x, y, inner.width, height);
            self.draw_row(row, rect, buf, theme);
            y = y.saturating_add(height);
        }
    }

    /// Draws one row of the box.
    fn draw_row(&mut self, row: &BoxRow, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let room = usize::from(rect.width);
        match row {
            BoxRow::Target => draw_target(rect, &self.target, buf, theme),
            BoxRow::Text(text, token) => {
                buf.set_stringn(rect.x, rect.y, fit_hint(text, room), room, theme.fg(*token));
            }
            BoxRow::Counts(summary) => draw_counts(rect, summary, buf, theme),
            BoxRow::Blank => {}
            BoxRow::Rule => {
                buf.set_stringn(rect.x, rect.y, "─".repeat(room), room, theme.fg(Token::BorderMuted));
            }
            BoxRow::Editor => self.draw_editor(rect, buf, theme),
            BoxRow::Buttons => self.draw_buttons(rect, buf, theme),
        }
    }

    /// The message editor; an empty one without the keys says what it is for.
    fn draw_editor(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let base = AreaStyle::from_theme(theme);
        let style = AreaStyle {
            line_numbers: false,
            cursor: if self.focused { base.cursor } else { base.text },
            ..base
        };
        let Some(area) = &mut self.area else {
            return;
        };
        area.render(rect, buf, &style);
        if !self.focused && area.text().is_empty() {
            buf.set_stringn(rect.x, rect.y, "message", usize::from(rect.width), theme.fg(Token::Dim));
        }
    }

    /// The verb's button as it fits in `room` columns: the commit box's says what it takes and its key, then what it takes.
    fn verb_button(&self, room: usize) -> String {
        let (label, key) = &self.label;
        if self.verb != Verb::Commit || label.is_empty() {
            return self.verb.button().to_owned();
        }
        [format!("[ {label}  {key} ]"), format!("[ {label} ]")]
            .into_iter()
            .find(|text| text.width() < room)
            .unwrap_or_else(|| self.verb.button().to_owned())
    }

    /// `[ Cancel ]` quiet at the left, the verb's blue button at the right (or `working…` while a write runs). The commit
    /// box has something to cancel only while it has the keys.
    fn draw_buttons(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let quiet = theme.bg(Token::SelectedBg).patch(theme.fg(Token::Muted));
        let cancel = "[ Cancel ]";
        let verb = self.verb_button(usize::from(rect.width));
        // In a narrow column there is no room for both: the verb stays, and `esc` cancels as the hint says.
        let cancels = self.verb != Verb::Commit || self.focused;
        if cancels && usize::from(rect.width) > cancel.width() + verb.width() + 1 {
            buf.set_stringn(rect.x, rect.y, cancel, cancel.width(), quiet);
            self.buttons.1 = Rect::new(rect.x, rect.y, u16::try_from(cancel.width()).unwrap_or(0), 1);
        }
        if self.is_working() {
            let text = "working…";
            let width = text.width();
            let x = rect
                .right()
                .saturating_sub(u16::try_from(width + 1).unwrap_or(u16::MAX));
            buf.set_stringn(x, rect.y, text, width, theme.fg(Token::Dim));
            return;
        }
        let width = verb.width();
        let x = rect
            .right()
            .saturating_sub(u16::try_from(width + 1).unwrap_or(u16::MAX));
        let back = theme.filled(Token::Accent);
        buf.set_stringn(x, rect.y, &verb, width, back);
        self.buttons.0 = Rect::new(x, rect.y, u16::try_from(width).unwrap_or(0), 1).intersection(rect);
    }
}

/// Dims every cell of `area` that the box will not cover: the screen stays readable under the overlay.
fn dim(area: Rect, buf: &mut Buffer) {
    buf.set_style(area, Style::new().add_modifier(Modifier::DIM));
}

/// `main → origin/main` with the branches in the accent colour and the arrow dim; where both do not fit, `→ origin/main`:
/// the branch line of the tab names the other one.
fn draw_target(rect: Rect, target: &Target, buf: &mut Buffer, theme: &Theme) {
    let room = usize::from(rect.width);
    let bold = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
    if 2 + target.from.width() + 3 + target.to.width() > room {
        buf.set_stringn(rect.x.saturating_add(2), rect.y, "→ ", 2, theme.fg(Token::Muted));
        buf.set_stringn(
            rect.x.saturating_add(4),
            rect.y,
            &target.to,
            room.saturating_sub(4),
            bold,
        );
        return;
    }
    buf.set_stringn(
        rect.x.saturating_add(2),
        rect.y,
        &target.from,
        room.saturating_sub(2),
        bold,
    );
    let x = rect
        .x
        .saturating_add(2 + u16::try_from(target.from.width()).unwrap_or(u16::MAX));
    buf.set_stringn(x, rect.y, " → ", 3, theme.fg(Token::Muted));
    let tail = room.saturating_sub(2 + target.from.width() + 3);
    buf.set_stringn(x.saturating_add(3), rect.y, &target.to, tail, bold);
}

/// `3 commits · 7 files · +210 -48`, the counts coloured as the tab colours a diff.
fn draw_counts(rect: Rect, summary: &Summary, buf: &mut Buffer, theme: &Theme) {
    let room = usize::from(rect.width);
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    // A publish counts its commits only, and may have none: the remote knows them, not the branch.
    if summary.files == 0 {
        let text = match summary.commits {
            0 => "no new commits".to_owned(),
            commits => count(commits, "commit"),
        };
        let at = rect.x.saturating_add(2);
        buf.set_stringn(at, rect.y, &text, room.saturating_sub(2), theme.fg(Token::Dim));
        return;
    }
    let head = format!(
        "{} · {} · ",
        count(summary.commits, "commit"),
        count(summary.files, "file")
    );
    buf.set_stringn(
        rect.x.saturating_add(2),
        rect.y,
        &head,
        room.saturating_sub(2),
        theme.fg(Token::Dim),
    );
    let x = rect
        .x
        .saturating_add(2 + u16::try_from(head.width()).unwrap_or(u16::MAX));
    let added = format!("+{}", summary.added);
    buf.set_stringn(x, rect.y, &added, room, theme.fg(Token::ToolDiffAdded));
    let x = x.saturating_add(u16::try_from(added.width() + 1).unwrap_or(u16::MAX));
    let removed = format!("-{}", summary.removed);
    buf.set_stringn(x, rect.y, &removed, room, theme.fg(Token::ToolDiffRemoved));
}

#[cfg(test)]
mod safe_notes_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn every_verb_names_its_own_note() {
        assert_eq!(Verb::Commit.note(), "git push, never with force");
        assert_eq!(Verb::Push.note(), "git push, never with force");
        assert_eq!(Verb::Publish.note(), "later pushes and pulls use it too");
        assert_eq!(Verb::Pull.note(), "fast-forward only: no merge editor");
    }

    #[test]
    fn the_verb_button_shows_the_commit_label_only_for_a_commit_box_that_has_one() {
        let mut commit = GitBox::commit();
        assert_eq!(commit.verb_button(60), "[ Commit ]", "no label yet");
        commit.set_button("Commit 2 files".into(), "c");
        let keyed = "[ Commit 2 files  c ]";
        let bare = "[ Commit 2 files ]";
        assert_eq!(commit.verb_button(keyed.width() + 1), keyed);
        assert_eq!(commit.verb_button(keyed.width()), bare);
        assert_eq!(commit.verb_button(bare.width() - 1), "[ Commit ]");
        let mut push = GitBox::transfer(Verb::Push, Target::default());
        push.set_button("Commit 2 files".into(), "c");
        assert_eq!(
            push.verb_button(100),
            "[ Push ]",
            "another verb never shows the commit label"
        );
    }

    fn screen_of(boxed: &mut GitBox, focused: bool) -> String {
        let mut terminal = Terminal::new(TestBackend::new(50, 12)).expect("terminal");
        terminal
            .draw(|frame| boxed.draw_inline(frame.area(), focused, frame.buffer_mut(), &Theme::default()))
            .expect("draw");
        let buf = terminal.backend().buffer().clone();
        buf.content().iter().map(ratatui::buffer::Cell::symbol).collect()
    }

    #[test]
    fn the_message_placeholder_is_shown_only_in_an_empty_editor_without_the_keys() {
        let mut boxed = GitBox::commit();
        assert!(
            screen_of(&mut boxed, false).contains("message"),
            "an empty box without keys says what it is for"
        );
        assert!(
            !screen_of(&mut boxed, true).contains("message"),
            "with the keys the cursor is the hint"
        );
        boxed.on_paste("hello there");
        let shown = screen_of(&mut boxed, false);
        assert!(shown.contains("hello there"), "{shown}");
        assert!(
            !shown.contains("message"),
            "text in the editor is not covered by the hint: {shown}"
        );
    }
}
