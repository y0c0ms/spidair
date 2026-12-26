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
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use crate::editor::{Area, AreaStyle, KeyOutcome};
use crate::panel::git::status::Summary;
use crate::panel::side::{RenderCtx, ViewOverlay};
use crate::theme::{Theme, Token};

/// Widest the box gets, borders included.
const MAX_WIDTH: u16 = 62;
/// Rows the commit message editor takes.
const EDITOR_ROWS: u16 = 2;
/// Rows the inline commit box takes between its borders: the editor, the toggles, the status, the buttons.
pub(crate) const INLINE_ROWS: u16 = EDITOR_ROWS + 3;
/// Subjects the push box lists under its counts.
const SUBJECTS: usize = 3;

/// What the box does when it is confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Commit the index, with the message.
    Commit,
    /// Push the branch.
    Push,
    /// Pull, always `--ff-only`.
    Pull,
}

impl Verb {
    /// The box's title: its name.
    fn title(self) -> &'static str {
        match self {
            Self::Commit => "Commit",
            Self::Push => "Push",
            Self::Pull => "Pull",
        }
    }

    /// The blue button's label.
    fn button(self) -> &'static str {
        match self {
            Self::Commit => "[ Commit ]",
            Self::Push => "[ Push ]",
            Self::Pull => "[ Pull ]",
        }
    }

    /// The hint row at the foot of the box.
    fn hint(self) -> &'static str {
        match self {
            Self::Commit => "enter commit · ctrl+enter commit & push · esc cancel",
            Self::Push => "enter push · esc cancel",
            Self::Pull => "enter pull · esc cancel",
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
        }
    }

    /// The row under the editor: what the commit takes, or what it did.
    pub(crate) fn set_status(&mut self, status: String) {
        self.status = status;
    }

    /// What confirming runs.
    pub(crate) fn verb(&self) -> Verb {
        self.verb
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
                self.amend = !self.amend;
                BoxKey::Used
            }
            KeyCode::Char('s') if key.modifiers == KeyModifiers::ALT && commit => {
                self.signoff = !self.signoff;
                BoxKey::Used
            }
            _ => match &mut self.area {
                Some(area) => match area.handle_key(key) {
                    KeyOutcome::Ignored => BoxKey::Ignored,
                    KeyOutcome::Used | KeyOutcome::Edited => BoxKey::Used,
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
        let rows = u16::try_from(self.rows().len()).unwrap_or(u16::MAX);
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

    /// The rows between the borders, top to bottom: the box's own rows, then the red row of a failure above the last.
    fn rows(&self) -> Vec<BoxRow> {
        let mut rows = match self.verb {
            Verb::Commit => self.commit_rows(),
            Verb::Push | Verb::Pull => self.transfer_rows(),
        };
        if let Some(error) = &self.error {
            let at = rows.len().saturating_sub(1);
            rows.insert(at, BoxRow::Text(error.clone(), Token::Error));
        }
        rows
    }

    /// The inline commit box's rows: the editor, the amend and sign-off toggles, the status row, the buttons.
    fn commit_rows(&self) -> Vec<BoxRow> {
        vec![
            BoxRow::Editor,
            BoxRow::Text(self.toggles(), Token::Dim),
            BoxRow::Text(self.status.clone(), Token::Dim),
            BoxRow::Buttons,
        ]
    }

    /// The amend and sign-off toggles as the commit box shows them: `[x]` when on, with the keys that flip them.
    fn toggles(&self) -> String {
        let mark = |on: bool| if on { "[x]" } else { "[ ]" };
        format!(
            "{} amend (alt+a)   {} sign-off (alt+s)",
            mark(self.amend),
            mark(self.signoff)
        )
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
            BoxRow::Text("pull is --ff-only: never a merge editor".to_owned(), Token::Dim),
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
    /// Draws the commit box inline at `rect` (its borders included, `INLINE_ROWS` + 2 rows tall) with no dimming.
    pub(crate) fn draw_inline(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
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
        let rows = self.rows();
        let mut y = inner.y;
        for row in &rows {
            let height = u16::from(matches!(row, BoxRow::Editor)) * (EDITOR_ROWS - 1) + 1;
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
                buf.set_stringn(rect.x, rect.y, text, room, theme.fg(*token));
            }
            BoxRow::Counts(summary) => draw_counts(rect, summary, buf, theme),
            BoxRow::Blank => {}
            BoxRow::Rule => {
                buf.set_stringn(rect.x, rect.y, "─".repeat(room), room, theme.fg(Token::BorderMuted));
            }
            BoxRow::Editor => {
                if let Some(area) = &mut self.area {
                    let style = AreaStyle {
                        line_numbers: false,
                        ..AreaStyle::from_theme(theme)
                    };
                    area.render(rect, buf, &style);
                }
            }
            BoxRow::Buttons => self.draw_buttons(rect, buf, theme),
        }
    }

    /// `[ Cancel ]` quiet at the left, the verb's blue button at the right (or `working…` while a write runs).
    fn draw_buttons(&self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let quiet = theme.bg(Token::SelectedBg).patch(theme.fg(Token::Muted));
        let cancel = "[ Cancel ]";
        buf.set_stringn(rect.x, rect.y, cancel, usize::from(rect.width), quiet);
        if self.is_working() {
            let text = "working…";
            let width = text.width();
            let x = rect
                .right()
                .saturating_sub(u16::try_from(width + 1).unwrap_or(u16::MAX));
            buf.set_stringn(x, rect.y, text, width, theme.fg(Token::Dim));
            return;
        }
        let verb = self.verb.button();
        let width = verb.width();
        let x = rect
            .right()
            .saturating_sub(u16::try_from(width + 1).unwrap_or(u16::MAX));
        let back = theme.filled(Token::Accent);
        buf.set_stringn(x, rect.y, verb, width, back);
    }
}

/// Dims every cell of `area` that the box will not cover: the screen stays readable under the overlay.
fn dim(area: Rect, buf: &mut Buffer) {
    buf.set_style(area, Style::new().add_modifier(Modifier::DIM));
}

/// `main → origin/main` with the branches in the accent colour and the arrow dim.
fn draw_target(rect: Rect, target: &Target, buf: &mut Buffer, theme: &Theme) {
    let room = usize::from(rect.width);
    let bold = theme.fg(Token::Accent).add_modifier(Modifier::BOLD);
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
    let head = format!("{} commits · {} files · ", summary.commits, summary.files);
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
