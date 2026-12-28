//! The Git tab outside a repository and its repository list: the one explanation line (wrapped, with the full path), the
//! way to make a repository there (`I`), and the repositories below the folder that the picker lists (`enter` picks,
//! `R` reopens it inside a repository). No section, counter, button or hint of the repository view is drawn here.

use ratatui::layout::Rect;
use ratatui::style::Style;

use super::repos;
use super::view::Canvas;
use super::{GitView, Row};
use crate::panel::side::foot_row;
use crate::prompt_frame::icons::glyphs;
use crate::theme::Token;

/// Draws `lines` from row `y` down, as far as `area` goes.
fn draw_rows_of_text(area: Rect, y: u16, lines: &[String], canvas: &mut Canvas<'_>) {
    for (offset, line) in lines.iter().enumerate() {
        let row = y.saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
        if row < area.bottom() {
            canvas
                .buf
                .set_stringn(area.x, row, line, usize::from(area.width), canvas.theme.fg(Token::Text));
        }
    }
}

impl GitView {
    /// Whether the tab shows the repository list (outside any repository, or `R` inside one) instead of a repository.
    pub(super) fn repo_mode(&self) -> bool {
        self.outside.is_some() || self.repo_list_open
    }

    /// The rows of the repository list: one per repository below the active folder.
    pub(super) fn repo_rows(&self) -> Vec<Row> {
        (0..self.repos.len()).map(Row::Repo).collect()
    }

    /// Draws the repository pane: the explanation and the init line outside a repository, the list's header, the list
    /// and the foot (a failed write, the `git init` question).
    pub(super) fn draw_repo_pane(&mut self, area: Rect, canvas: &mut Canvas<'_>) {
        let theme = canvas.theme;
        let mut y = area.y;
        // Nothing of the repository view is drawn: its rectangles of the last frame must not take a click.
        self.chip = Rect::default();
        self.message_area = Rect::default();
        self.graph_area = Rect::default();
        self.graph_hits.clear();
        if let Some(dir) = self.outside.clone() {
            let text = format!("{} is not inside a git repository.", dir.display());
            let lines = repos::wrap(&text, usize::from(area.width));
            draw_rows_of_text(area, y, &lines, canvas);
            y = y.saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
            y = y.saturating_add(1);
            foot_row(
                area,
                y,
                canvas.buf,
                theme,
                "I  git init here (asks first)",
                Token::Accent,
            );
            y = y.saturating_add(2);
        }
        if self.repo_list_open || !self.repos.is_empty() {
            let header = if self.repos.is_empty() {
                "no repository below here"
            } else {
                "repos here: (enter picks · esc back)"
            };
            foot_row(area, y, canvas.buf, theme, header, Token::Dim);
            y = y.saturating_add(1);
        }
        let asks = self.confirm.is_some() || self.error.is_some() || self.warning.is_some();
        let foot = if asks { self.foot_rows(area) } else { 0 };
        let below = Rect::new(area.x, y, area.width, area.bottom().saturating_sub(y)).intersection(area);
        let list = Rect::new(below.x, below.y, below.width, below.height.saturating_sub(foot));
        self.draw_rows(list, canvas);
        let foot = foot.min(area.height);
        self.draw_foot(Rect::new(area.x, area.bottom() - foot, area.width, foot), canvas);
    }

    /// One row of the repository list: the repository's path relative to the active folder, with a `▸`.
    pub(super) fn draw_repo(&self, index: usize, rect: Rect, base: Style, canvas: &mut Canvas<'_>) {
        let Some(path) = self.repos.get(index) else {
            return;
        };
        let active = self.sources.as_ref().map_or(path.as_path(), |sources| sources.active());
        let rel = repos::slash_path(path.strip_prefix(active).unwrap_or(path));
        canvas.buf.set_stringn(
            rect.x,
            rect.y,
            format!("{} {rel}", glyphs(self.icons).closed),
            usize::from(rect.width),
            base.patch(canvas.theme.fg(Token::Text)),
        );
    }
}
