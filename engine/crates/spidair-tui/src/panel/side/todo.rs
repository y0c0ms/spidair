//! The Todo tab: the operator's reminders above, the model's todo list below. Also the example of a view an extension
//! writes.
//!
//! The tab is split like the Jobs tab: the upper pane is the operator's own list (see [`reminders`]), the lower one the
//! session's (its open questions and the model's `todo` list). The rule between them is dragged, or moved with
//! `alt+shift+↑`/`↓`; `tab` or a click moves the keys from one pane to the other. They start on the reminders, or on the
//! lower pane while a question waits there. Without a reminders file (see [`TodoView::set_reminders`]) the tab is the
//! lower pane alone.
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
mod reminders;

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use spidair_session::InboxItem;
use spidair_todo::{RemindersFile, TodoState};

use super::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};
use crate::todo_widget;
use questions::Questions;

/// The reminders' share of the tab in percent, until the rule is moved.
const SPLIT_DEFAULT_PCT: u16 = 50;
/// The share one `alt+shift+↑`/`↓` moves the rule by.
const SPLIT_STEP_PCT: u16 = 5;
/// The shares the rule keeps between.
const SPLIT_PCT_RANGE: std::ops::RangeInclusive<u16> = 10..=90;
/// The smallest upper pane: the heading, the add row and one reminder.
const TOP_MIN: u16 = 3;
/// The smallest lower pane: the rule and two rows.
const BOTTOM_MIN: u16 = 3;

/// The pane that has the keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Reminders,
    Agent,
}

/// Where the last render put the parts of a split tab; an empty rectangle is a part that is not shown.
#[derive(Debug, Clone, Copy, Default)]
struct Parts {
    top: Rect,
    rule: Rect,
    /// The tab's body the two panes share (what the split is a share of).
    shared: Rect,
}

/// The todo list, scrollable with `Up`/`Down` and the wheel, and the session's questions above it. See the
/// [module docs](self).
#[derive(Debug, Default)]
pub struct TodoView {
    state: Option<TodoState>,
    questions: Questions,
    /// The operator's reminders, the upper pane.
    reminders: reminders::Pane,
    /// The pane the operator gave the keys, `None` until a key or a click: then they are where [`TodoView::focus`] says.
    chosen: Option<Pane>,
    /// The reminders' share in percent once the operator moved the rule.
    split_pct: Option<u16>,
    /// A press on the rule is being dragged.
    dragging: bool,
    parts: Parts,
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

/// [`QUESTION_HINT`] in a split tab, a key at a time: a narrow column drops whole ones.
const SPLIT_QUESTION_LEGEND: &[(u8, &str)] = &[
    (1, "enter send"),
    (3, "←→ pick"),
    (4, "e write"),
    (5, "d dismiss"),
    (6, "↑↓ scroll"),
    (2, "tab reminders"),
];
/// The legend of the lower pane of a split tab while no question waits.
const AGENT_LEGEND: &[(u8, &str)] = &[(2, "↑↓ scroll"), (1, "tab reminders")];
/// The keys of the reminders, as the `?` list gives them.
const REMINDER_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "a",
        action: "add a reminder",
    },
    KeyHelp {
        key: "space",
        action: "check off",
    },
    KeyHelp {
        key: "enter / e",
        action: "edit",
    },
    KeyHelp {
        key: "d d",
        action: "delete",
    },
    KeyHelp {
        key: "↑↓ / j k",
        action: "move",
    },
    KeyHelp {
        key: "tab",
        action: "agent's list",
    },
    KeyHelp {
        key: "alt+shift+↑↓",
        action: "resize",
    },
];
/// The keys of the lower pane.
const AGENT_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "↑↓",
        action: "scroll",
    },
    KeyHelp {
        key: "tab",
        action: "reminders",
    },
    KeyHelp {
        key: "alt+shift+↑↓",
        action: "resize",
    },
];
/// The body's line while the list is empty: it names what fills it (the agent's `todo` tool), as the browser tab's
/// idle line names the key that opens a page.
const EMPTY: &str = "no items · the agent keeps its task list here while it works through several steps";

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

    /// Shows the reminders of `file` above the list from now on.
    pub fn set_reminders(&mut self, file: RemindersFile) {
        self.reminders.set_file(file);
    }

    /// Whether the tab shows reminders: it has their file.
    pub fn has_reminders(&self) -> bool {
        self.reminders.active()
    }

    /// Gives the reminders the keys and opens the row for a new one. False without a reminders file.
    pub fn new_reminder(&mut self) -> bool {
        if !self.reminders.active() {
            return false;
        }
        self.chosen = Some(Pane::Reminders);
        if !self.reminders.editing() {
            self.reminders.open_input(None);
        }
        true
    }

    /// The pane that has the keys.
    fn focus(&self) -> Pane {
        if !self.reminders.active() {
            return Pane::Agent;
        }
        self.chosen.unwrap_or(if self.questions.items().is_empty() {
            Pane::Reminders
        } else {
            Pane::Agent
        })
    }

    /// The reminders' share of `height` rows: what the operator set, else half, and more while the lower pane has less
    /// than the other half to show (not less than half: the rule must not move while a reminder is typed). A question
    /// that needs the room takes it.
    fn top_height(&self, height: u16) -> u16 {
        let max = height.saturating_sub(BOTTOM_MIN).max(TOP_MIN);
        let pct = u32::from(self.split_pct.unwrap_or(SPLIT_DEFAULT_PCT));
        let mut top = u16::try_from(u32::from(height) * pct / 100).unwrap_or(max);
        if self.split_pct.is_none() {
            // The rule and the lower pane's rows.
            let rows = self.rows.as_ref().map_or(0, |(_, _, rows)| rows.len());
            let all = u16::try_from(rows.saturating_add(1)).unwrap_or(u16::MAX);
            top = top.max(height.saturating_sub(all));
            if !self.questions.items().is_empty() {
                let question = u16::try_from(self.question_rows.saturating_add(1)).unwrap_or(u16::MAX);
                top = top.min(height.saturating_sub(question));
            }
        }
        top.clamp(TOP_MIN, max)
    }

    /// Moves the rule a step up (`false`) or down.
    fn resize(&mut self, down: bool) {
        let pct = self.split_pct.unwrap_or(SPLIT_DEFAULT_PCT);
        let pct = if down {
            pct.saturating_add(SPLIT_STEP_PCT)
        } else {
            pct.saturating_sub(SPLIT_STEP_PCT)
        };
        self.split_pct = Some(pct.clamp(*SPLIT_PCT_RANGE.start(), *SPLIT_PCT_RANGE.end()));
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
                lines.extend(super::empty_lines(EMPTY, width, theme));
            }
            None => {}
        }
        lines
    }

    /// The legend of the last row: the keys the tab answers now.
    fn legend(&self, width: usize) -> String {
        let keys: Vec<(u8, &str)> = if self.focus() == Pane::Reminders {
            self.reminders.legend()
        } else if self.questions.typing() {
            vec![(1, TYPING_HINT)]
        } else if !self.questions.items().is_empty() {
            if self.reminders.active() {
                SPLIT_QUESTION_LEGEND.to_vec()
            } else {
                vec![(1, QUESTION_HINT)]
            }
        } else if self.reminders.active() {
            AGENT_LEGEND.to_vec()
        } else {
            vec![(1, HINT)]
        };
        fit(keys, width)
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

    /// Builds the lines of the session's part at `width`, unless the built ones still hold.
    fn build(&mut self, width: u16, cx: &RenderCtx<'_>) {
        if self
            .rows
            .as_ref()
            .is_none_or(|(built, icons, _)| (*built, *icons) != (width, cx.icons))
        {
            let rows = self.body(cx.theme, width, cx.icons);
            self.question_rows = self.questions.first_rows(cx.theme, usize::from(width), cx.icons);
            self.rows = Some((width, cx.icons, rows));
            #[cfg(test)]
            {
                self.builds += 1;
            }
        }
    }

    /// Draws the session's part (questions and todo list) into `area`.
    fn render_list(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.height = area.height;
        self.build(area.width, cx);
        let rows: &[Line<'static>] = self.rows.as_ref().map_or(&[], |(_, _, rows)| rows.as_slice());
        self.len = rows.len();
        self.offset = self.offset.min(self.max_offset());
        for (i, line) in rows.iter().skip(self.offset).take(usize::from(area.height)).enumerate() {
            let y = area.y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
            buf.set_line(area.x, y, line, area.width);
        }
    }

    /// Draws the two panes into `area`, or the one with the keys when `area` is too short for both.
    fn render_split(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let focus = self.focus();
        self.parts = Parts::default();
        if area.height < TOP_MIN + BOTTOM_MIN {
            match focus {
                Pane::Reminders => {
                    self.parts.top = area;
                    self.height = 0;
                    self.reminders.render(area, buf, cx.theme, cx.icons, true);
                }
                Pane::Agent => self.render_list(area, buf, cx),
            }
            return;
        }
        // The share depends on what the lower pane has to show.
        self.build(area.width, cx);
        let height = self.top_height(area.height);
        let top = Rect { height, ..area };
        let rule = Rect {
            y: area.y + height,
            height: 1,
            ..area
        };
        let bottom = Rect {
            y: rule.y + 1,
            height: area.height - height - 1,
            ..area
        };
        self.parts = Parts {
            top,
            rule,
            shared: area,
        };
        self.reminders
            .render(top, buf, cx.theme, cx.icons, focus == Pane::Reminders);
        let has_keys = self.dragging || focus == Pane::Agent;
        let label = " Agent ";
        let line = "─".repeat(usize::from(rule.width));
        buf.set_stringn(
            rule.x,
            rule.y,
            &line,
            usize::from(rule.width),
            cx.theme.fg(Token::BorderMuted),
        );
        let token = if has_keys { Token::Accent } else { Token::Muted };
        buf.set_stringn(
            rule.x.saturating_add(1),
            rule.y,
            label,
            usize::from(rule.width.saturating_sub(1)),
            cx.theme.fg(token).add_modifier(Modifier::BOLD),
        );
        self.render_list(bottom, buf, cx);
    }

    /// A mouse event over a split tab: the rule's drag, then the pane under the pointer.
    fn split_mouse(&mut self, ev: MouseEvent, wheel: Wheel) -> bool {
        let at = ratatui::layout::Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) if self.parts.rule.contains(at) => {
                self.dragging = true;
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {
                let shared = self.parts.shared;
                let above = u32::from(ev.row.saturating_sub(shared.y));
                let pct = (above * 100).div_ceil(u32::from(shared.height.max(1)));
                let pct = u16::try_from(pct).unwrap_or(u16::MAX);
                self.split_pct = Some(pct.clamp(*SPLIT_PCT_RANGE.start(), *SPLIT_PCT_RANGE.end()));
                true
            }
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.dragging = false;
                true
            }
            _ if self.parts.top.contains(at) => {
                if ev.kind == MouseEventKind::Down(MouseButton::Left) {
                    self.chosen = Some(Pane::Reminders);
                }
                self.reminders.on_mouse(ev, u16::from(wheel.rows), Instant::now())
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.chosen = Some(Pane::Agent);
                true
            }
            MouseEventKind::ScrollUp => {
                self.scroll(usize::from(wheel.rows), false);
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll(usize::from(wheel.rows), true);
                true
            }
            _ => false,
        }
    }
}

/// The keys as many as fit `width`, in their order: the highest rank is left out first, so no key is cut mid-word.
fn fit(mut keys: Vec<(u8, &str)>, width: usize) -> String {
    loop {
        let joined = keys.iter().map(|(_, key)| *key).collect::<Vec<_>>().join(" · ");
        let least = keys
            .iter()
            .enumerate()
            .max_by_key(|(_, (rank, _))| *rank)
            .map(|(i, _)| i);
        match least {
            Some(least) if keys.len() > 1 && text::width(&joined) > width => keys.remove(least),
            _ => return joined,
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
        // In a split tab each pane says its own counts.
        if !self.reminders.active() && self.state.as_ref().is_some_and(|s| !s.items.is_empty()) {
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
        // The last row is the tab's own key legend; the panes get the rows above it. A column too short for both keeps
        // the panes.
        let legend = area.height >= LEGEND_MIN_HEIGHT;
        let area = Rect {
            height: area.height.saturating_sub(u16::from(legend)),
            ..area
        };
        if self.reminders.active() {
            self.render_split(area, buf, cx);
        } else {
            self.render_list(area, buf, cx);
        }
        if legend {
            let legend = Rect {
                y: area.bottom(),
                height: 1,
                ..area
            };
            super::foot(
                legend,
                buf,
                cx.theme,
                &[self.legend(usize::from(legend.width)).as_str()],
            );
        }
    }

    fn pane(&self) -> Option<&'static str> {
        if !self.reminders.active() {
            return None;
        }
        Some(match self.focus() {
            Pane::Reminders if self.reminders.editing() => "typing",
            Pane::Reminders => "reminders",
            Pane::Agent => "agent",
        })
    }

    fn cycle_pane(&mut self, _forward: bool) -> bool {
        if !self.reminders.active() {
            return false;
        }
        if !self.reminders.editing() && !self.questions.typing() {
            self.chosen = Some(match self.focus() {
                Pane::Reminders => Pane::Agent,
                Pane::Agent => Pane::Reminders,
            });
            self.reminders.lost_focus();
        }
        true
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.reminders.active() {
            if key.modifiers == KeyModifiers::ALT.union(KeyModifiers::SHIFT)
                && matches!(key.code, KeyCode::Up | KeyCode::Down)
            {
                self.resize(key.code == KeyCode::Down);
                return true;
            }
            if self.focus() == Pane::Reminders {
                // The keys stay where the operator uses them, whatever arrives meanwhile.
                self.chosen = Some(Pane::Reminders);
                return self.reminders.key(key);
            }
        }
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
            self.chosen = Some(Pane::Agent);
            return true;
        }
        match key.code {
            KeyCode::Up => self.scroll(1, false),
            KeyCode::Down => self.scroll(1, true),
            _ => return false,
        }
        self.chosen = Some(Pane::Agent);
        true
    }

    fn on_paste(&mut self, text: &str) -> bool {
        match self.focus() {
            Pane::Reminders => self.reminders.paste(text),
            Pane::Agent => {
                let taken = self.questions.on_paste(text);
                if taken {
                    self.rows = None;
                }
                taken
            }
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        if self.reminders.active() {
            return self.split_mouse(ev, wheel);
        }
        match ev.kind {
            MouseEventKind::ScrollUp => self.scroll(usize::from(wheel.rows), false),
            MouseEventKind::ScrollDown => self.scroll(usize::from(wheel.rows), true),
            _ => return false,
        }
        true
    }

    fn grabs_press(&self, ev: MouseEvent, _area: Rect) -> bool {
        self.parts
            .rule
            .contains(ratatui::layout::Position::new(ev.column, ev.row))
    }

    fn lost_focus(&mut self) {
        self.reminders.lost_focus();
        // What is being typed stays where it is; otherwise the keys start over.
        if !self.reminders.editing() {
            self.chosen = None;
        }
    }

    fn modal(&self) -> bool {
        self.focus() == Pane::Reminders && self.reminders.editing()
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        self.reminders.tick(now, shown)
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        self.reminders.deadline(now, shown)
    }

    fn foot_hint(&self) -> Option<&'static str> {
        // The tab's legend has the keys of the pane; the foot says the way out and where the whole list is, uncut.
        if !self.reminders.active() || self.questions.typing() {
            return None;
        }
        Some(match self.focus() {
            Pane::Reminders if self.reminders.editing() => "esc closes it",
            _ => "esc back · ? keys",
        })
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        if !self.reminders.active() {
            return &[];
        }
        match self.focus() {
            Pane::Reminders => REMINDER_KEYS,
            Pane::Agent => AGENT_KEYS,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.questions.take_request()
    }

    fn takes_esc(&self) -> bool {
        match self.focus() {
            Pane::Reminders => self.reminders.editing() || self.reminders.armed(),
            Pane::Agent => self.questions.typing(),
        }
    }

    fn takes_text(&self) -> bool {
        match self.focus() {
            Pane::Reminders => self.reminders.editing(),
            Pane::Agent => self.questions.typing(),
        }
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

#[cfg(test)]
#[path = "todo_split_tests.rs"]
mod split_tests;
