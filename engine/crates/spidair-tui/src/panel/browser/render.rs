//! Drawing the column: the header ([`header`]), the body (the newest frame, the opening notice or the idle hint) and
//! the foot row (the URL line's error, the agent step's caption or the key hint). [`BrowserView::render`] draws with
//! the built-in look; the side panel's Browser tab passes its own through [`BrowserView::render_with`]. The rectangles
//! the mouse maps into are remembered here, and the tab badge ([`BrowserView::badge`]) stays in the parent: the header
//! does not show it.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};

use super::header::{self, Header, Look};
use super::{BrowserView, DEFAULT_THEME, IDLE_HINT, OPENING, UrlLine, WAITING, geometry};
use crate::prompt_frame::icons::IconMode;
use crate::theme::Token;

impl BrowserView {
    /// Draws into `area` with the built-in theme, the unicode glyphs and the current time (see
    /// [`BrowserView::render_with`]; the side panel's Browser view passes its own look).
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let look = Look {
            theme: &DEFAULT_THEME,
            icons: IconMode::Unicode,
            now: Instant::now(),
            low_motion: false,
        };
        self.render_with(area, buf, look);
    }

    /// Draws into `area` and remembers it for the mouse: the toolbar (the buttons and the URL field, see [`header`]), the
    /// body (the newest finished frame, or the last one drawn while the next decodes; without a stream a hint, the
    /// opening notice or the failed open's error), and the foot row (the URL line's or the last input's error, the
    /// caption of the agent's step, or the key hint). The driving state is not drawn here (see [`BrowserView::badge`]).
    ///
    /// The header's left cells are the buttons (`geometry::BUTTONS_WIDTH`), a blank, then the field. A further button
    /// grows `BUTTONS_WIDTH`, adds its slot to `geometry::BUTTONS` and its glyph to `header::glyph`.
    pub fn render_with(&mut self, area: Rect, buf: &mut Buffer, look: Look<'_>) {
        self.area = area;
        self.body = Rect::default();
        if area.is_empty() {
            return;
        }
        let [header, body, foot] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area);
        self.body = body;
        self.render_header(header, buf, look);
        let idle = (!self.is_active()
            && (self.is_opening() || self.open_error.is_some() || self.last_frame_at.is_none()))
            || (self.last_frame_at.is_none() && !self.is_spinning());
        if idle {
            self.render_idle(body, buf, look);
        } else if self.last_frame_at.is_none() {
            buf.set_stringn(body.x, body.y, WAITING, usize::from(body.width), Style::default());
        } else {
            self.image.render(body, buf);
        }
        self.render_foot(foot, buf, look);
    }

    fn render_header(&self, area: Rect, buf: &mut Buffer, look: Look<'_>) {
        let state = Header {
            enabled: geometry::BUTTONS.map(|button| self.enabled(button)),
            picking: self.picking,
            loading: self.is_spinning(),
            hover: self.hover,
            editing: self.url_edit(),
            url: self.shown_url(),
            ms: u64::try_from(look.now.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX),
        };
        header::draw(area, buf, &state, look);
    }

    /// The body without a stream: the failed open's error (wrapped, in the error colour), the opening notice, or the hint.
    fn render_idle(&self, body: Rect, buf: &mut Buffer, look: Look<'_>) {
        let ellipsis = header::ellipsis(look.icons);
        let (text, token) = match (&self.open_error, self.is_opening()) {
            (Some(error), _) => (error.clone(), Token::Error),
            (None, true) => (format!("{OPENING}{ellipsis}"), Token::Muted),
            (None, false) => (IDLE_HINT.to_owned(), Token::Dim),
        };
        let style = look.theme.fg(token);
        for (i, line) in header::wrap(&text, usize::from(body.width)).iter().enumerate() {
            let Ok(dy) = u16::try_from(i) else { break };
            if dy >= body.height {
                break;
            }
            buf.set_stringn(body.x, body.y + dy, line, usize::from(body.width), style);
        }
    }

    /// Which foot hint shows: the URL line's while it is edited, the page's while it has the keys, the prompt's else.
    fn hint(&self) -> header::Hint {
        if self.url_focused() {
            header::Hint::Editing
        } else if self.has_focus() {
            header::Hint::Page
        } else {
            header::Hint::Prompt
        }
    }

    fn render_foot(&self, row: Rect, buf: &mut Buffer, look: Look<'_>) {
        let error = self.url_edit().and_then(UrlLine::error).or(self.ack_error.as_deref());
        if let Some(error) = error {
            buf.set_stringn(row.x, row.y, error, usize::from(row.width), look.theme.fg(Token::Error));
        } else if let Some(text) = &self.caption {
            let style = Style::default().add_modifier(Modifier::ITALIC);
            buf.set_stringn(row.x, row.y, text, usize::from(row.width), style);
        } else {
            header::draw_hint(row, buf, self.hint(), look);
        }
    }
}
