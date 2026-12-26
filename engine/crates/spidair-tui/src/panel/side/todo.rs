//! The todo list as a side view: the example of a view an extension writes.
//!
//! How to write a side view, in short:
//! 1. A struct holds what the view shows (here the todo state and a scroll offset).
//! 2. `impl SideView`: `id` (stable, unique), `title` and `icon` (a [`ViewIcon`]) are the only required methods
//!    besides `render`, `as_any` and `as_any_mut`.
//! 3. Optional: `meta` (short text after the title), `badge` (a count or a dot), `loading` (a shimmer) and
//!    `wanted_width` (a width on a given screen).
//! 4. `render` draws into `area` with the colours of `cx.theme`; it runs every frame, so keep it cheap.
//! 5. `on_key` and `on_mouse` return `true` for what they use; the panel passes on the rest.
//! 6. `as_any` / `as_any_mut` return `self`, so the host reaches the view with [`SidePanel::view_mut`](crate::panel::side::SidePanel::view_mut).
//! 7. The host builds the panel with the view in it and pushes data with `view_mut(..).set_state(..)`.
//! 8. An extension adds its view after the built-ins with [`SidePanel::register`](crate::panel::side::SidePanel::register): it takes the next `alt+N` number
//!    and the built-ins keep theirs. The id must be unused (a duplicate is refused with `None`).
//!
//! This Todo tab is built in: `side_panel()` in `app/side.rs` puts it in the panel with the other views. Nothing calls
//! [`SidePanel::register`](crate::panel::side::SidePanel::register) in the app yet, since Node has no side-tab registration API; step 8 is the hook for a
//! future extension bridge. The unit tests in `panel/side/tests.rs` cover `register`.
//!
//! The tab also holds the session's open questions, above the list, under Needs you (see [`questions`]): their answer
//! keys are the Board's former ones, and the host gets the same requests.
//!
//! ```ignore
//! panel.register(Box::new(MyView::default()));
//! ```

mod questions;

use std::any::Any;

use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use spidair_session::InboxItem;
use spidair_todo::TodoState;

use super::{Badge, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};
use crate::todo_widget;
use questions::Questions;

/// The todo list, scrollable with `Up`/`Down` and the wheel, and the session's questions above it. See the
/// [module docs](self).
#[derive(Debug, Default)]
pub struct TodoView {
    state: Option<TodoState>,
    questions: Questions,
    /// The first line shown (of the tab's lines, see [`TodoView::body`]).
    offset: usize,
    /// The lines of the last render, and the body height it had.
    len: usize,
    height: u16,
    /// The lines built at a width, which depend on the state, the questions and the width only (the theme is fixed for
    /// the session): `None` until the first render, and again after `set_state` or `set_questions`.
    rows: Option<(u16, IconMode, Vec<Line<'static>>)>,
    /// The rows of the first question of `rows`, with the section's head: once they are scrolled away, a key for the question
    /// shows it first.
    question_rows: usize,
    /// How many times the rows were built: the tests count them.
    #[cfg(test)]
    builds: usize,
}

/// The tab's key legend, on its last row, when there are no questions: the only key the list itself answers (the
/// panel's foot says the rest).
const HINT: &str = "↑↓ scroll";
/// The legend while a question is answered: the keys of its first question, and `↑↓` still scroll.
const QUESTION_HINT: &str = "enter send · ←→ pick · e write · d dismiss · ↑↓ scroll";
/// The legend while a typed answer is written.
const TYPING_HINT: &str = "enter send · esc drop";
/// Shortest body that keeps a list row above the legend.
const LEGEND_MIN_HEIGHT: u16 = 3;

/// The body's line while the list is empty: it names what fills it (the agent's `todo` tool), as the browser tab's
/// idle line names the key that opens a page.
const EMPTY: &str = "no items · the agent adds them with its todo tool";

impl TodoView {
    /// Shows `state` from now on (the scroll offset is kept, clamped at the next render).
    pub fn set_state(&mut self, state: TodoState) {
        self.state = Some(state);
        self.rows = None;
    }

    /// Takes the session's inbox snapshot: its open questions go above the list, under Needs you.
    pub fn set_questions(&mut self, items: &[InboxItem]) {
        self.questions.set(items);
        self.rows = None;
    }

    /// The items not done yet, 0 without a list.
    fn open(&self) -> usize {
        self.state.as_ref().map_or(0, |s| s.open_items().count())
    }

    /// The lines of the tab's body at `width`: the Needs you section, then the todo list, or the empty line when there
    /// is neither.
    fn body(&self, theme: &Theme, width: u16, icons: IconMode) -> Vec<Line<'static>> {
        let mut lines = self.questions.lines(theme, usize::from(width), icons);
        match self
            .state
            .as_ref()
            .and_then(|s| todo_widget::panel_lines(s, theme, width, icons))
        {
            Some(rows) => lines.extend(rows),
            None if lines.is_empty() => {
                let none = Line::styled(EMPTY, theme.fg(Token::Dim));
                lines.push(text::truncate(&none, usize::from(width), "…"));
            }
            None => {}
        }
        lines
    }

    /// The legend of the last row: the keys the tab answers now.
    fn legend(&self) -> &'static str {
        if self.questions.typing() {
            TYPING_HINT
        } else if self.questions.items().is_empty() {
            HINT
        } else {
            QUESTION_HINT
        }
    }

    /// The largest offset that still fills the body.
    fn max_offset(&self) -> usize {
        self.len.saturating_sub(usize::from(self.height))
    }

    /// Moves the list `rows` rows down (`true`) or up, within the lines of the last render.
    fn scroll(&mut self, rows: usize, down: bool) {
        self.offset = if down {
            (self.offset + rows).min(self.max_offset())
        } else {
            self.offset.saturating_sub(rows)
        };
    }
}

impl SideView for TodoView {
    fn id(&self) -> &'static str {
        "todo"
    }

    fn title(&self) -> &'static str {
        "Todo"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Todo
    }

    fn meta(&self) -> String {
        let mut parts = Vec::new();
        let need = self.questions.items().len();
        if need > 0 {
            parts.push(format!("{need} need you"));
        }
        if self.state.as_ref().is_some_and(|s| !s.items.is_empty()) {
            parts.push(format!("{} open", self.open()));
        }
        parts.join(" · ")
    }

    fn badge(&self) -> Badge {
        let count = self.open() + self.questions.items().len();
        match count {
            0 => Badge::None,
            n => Badge::Count(u32::try_from(n).unwrap_or(u32::MAX)),
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        // The last row is the tab's own key legend; the list gets the rows above it. A column too short for both keeps
        // the list.
        let legend = area.height >= LEGEND_MIN_HEIGHT;
        let area = Rect {
            height: area.height.saturating_sub(u16::from(legend)),
            ..area
        };
        self.height = area.height;
        if self
            .rows
            .as_ref()
            .is_none_or(|(width, icons, _)| (*width, *icons) != (area.width, cx.icons))
        {
            let rows = self.body(cx.theme, area.width, cx.icons);
            self.question_rows = self.questions.first_rows(cx.theme, usize::from(area.width), cx.icons);
            self.rows = Some((area.width, cx.icons, rows));
            #[cfg(test)]
            {
                self.builds += 1;
            }
        }
        let rows: &[Line<'static>] = self.rows.as_ref().map_or(&[], |(_, _, rows)| rows.as_slice());
        self.len = rows.len();
        self.offset = self.offset.min(self.max_offset());
        for (i, line) in rows.iter().skip(self.offset).take(usize::from(area.height)).enumerate() {
            let y = area.y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
            buf.set_line(area.x, y, line, area.width);
        }
        if legend {
            let legend = Rect {
                y: area.bottom(),
                height: 1,
                ..area
            };
            super::foot(legend, buf, cx.theme, &[self.legend()]);
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.offset > 0 && self.offset >= self.question_rows && self.questions.takes(key) {
            // The question the key is for is scrolled out of sight: it is shown, and nothing is answered unseen. Text for an
            // answer that is being written goes on into it.
            self.offset = 0;
            if !self.questions.typing() || key.code == KeyCode::Enter {
                return true;
            }
        }
        if self.questions.on_key(key) {
            // The mark or the typed answer changed: what is shown must be what Enter sends.
            self.rows = None;
            return true;
        }
        match key.code {
            KeyCode::Up => self.scroll(1, false),
            KeyCode::Down => self.scroll(1, true),
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        match ev.kind {
            MouseEventKind::ScrollUp => self.scroll(usize::from(wheel.rows), false),
            MouseEventKind::ScrollDown => self.scroll(usize::from(wheel.rows), true),
            _ => return false,
        }
        true
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.questions.take_request()
    }

    fn takes_esc(&self) -> bool {
        self.questions.typing()
    }

    fn takes_text(&self) -> bool {
        self.questions.typing()
    }

    fn on_paste(&mut self, text: &str) -> bool {
        self.questions.on_paste(text)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[path = "todo_tests.rs"]
mod tests;
