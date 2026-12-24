//! Dialogs shown in place of the editor, after Pi's extension selector and input (`ui.select`, `ui.input`,
//! `ui.confirm`): [`Select`], [`Input`] and [`Confirm`]. Each is a [`Component`]; the app feeds it keys until
//! [`outcome`](Dialog::outcome) is `Some`, then removes it. No callbacks, no async.
//!
//! The look is Pi's: a rule above and below, the title in accent bold, an optional description, the body, and a
//! line of key hints.

mod approval;
mod ask;
mod input;
mod overlay;
mod plan;
mod report;
mod select;

use crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub use approval::ApprovalDialog;
pub use ask::AskDialog;
pub use input::Input;
pub use overlay::{Anchor, Margin, OverlayOptions, SizeValue, overlay_rect};
pub use plan::PlanChoice;
pub use report::Report;
pub use select::{Select, SelectItem};

use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// How a dialog ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogOutcome {
    /// [`Select`]: the index of the chosen item in the list given to [`Select::new`].
    Selected(usize),
    /// [`Input`]: the entered text.
    Submitted(String),
    /// [`Confirm`]: yes (`true`) or no.
    Confirmed(bool),
    /// Esc (and, in a [`Report`], Enter or `q`).
    Cancelled,
    /// [`AskDialog`]: every question answered or submitted; the answers come from [`Dialog::into_answers`].
    Answered,
}

/// Any of the dialogs, for an app that shows one at a time.
#[derive(Debug, Clone)]
pub enum Dialog {
    /// A list to pick from.
    Select(Select),
    /// A text shown to read: no answer, Esc closes it.
    Report(Report),
    /// A line of text.
    Input(Input),
    /// Yes or no.
    Confirm(Confirm),
    /// The `ask_user_question` questionnaire.
    Ask(AskDialog),
    /// A tool call that needs the user's leave: allow once, allow for this session, or deny.
    Approval(ApprovalDialog),
    /// A proposed plan's decision: accept, deny or comment.
    Plan(PlanChoice),
}

/// What a question says while the typed keys still go to the prompt.
const TYPING_HOLD: &str = "Still typing: the keys go to your prompt. Pause a second to answer.";
/// [`TYPING_HOLD`] on a narrow screen.
const TYPING_HOLD_SHORT: &str = "Typing to prompt; pause 1 s to answer";

macro_rules! each {
    ($self:ident, $d:ident => $e:expr) => {
        match $self {
            Dialog::Select($d) => $e,
            Dialog::Report($d) => $e,
            Dialog::Input($d) => $e,
            Dialog::Confirm($d) => $e,
            Dialog::Ask($d) => $e,
            Dialog::Approval($d) => $e,
            Dialog::Plan($d) => $e,
        }
    };
}

impl Dialog {
    /// `Some` once the dialog is done.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        each!(self, d => d.outcome())
    }

    /// Whether the prompt area is the editor while this dialog is in front (a plan's feedback box), not the dialog.
    pub fn uses_editor(&self) -> bool {
        matches!(self, Dialog::Plan(plan) if plan.uses_editor())
    }

    /// Writes [`TYPING_HOLD`] over the row of key hints of the dialog painted in `area`: those keys do not answer yet. A dialog
    /// taller than its area has no such row on screen, and its last row is taken.
    pub(crate) fn render_typing_hold(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let below = match self {
            Dialog::Ask(_) => 1,
            _ => 2,
        };
        let below = if self.height(area.width) > area.height {
            0
        } else {
            below
        };
        if area.height <= below {
            return;
        }
        let row = Rect::new(area.x, area.bottom() - 1 - below, area.width, 1);
        buf.set_style(row, Style::reset());
        for x in row.left()..row.right() {
            buf[(x, row.y)].set_symbol(" ");
        }
        let text = if usize::from(area.width) > TYPING_HOLD.len() {
            TYPING_HOLD
        } else {
            TYPING_HOLD_SHORT
        };
        let line = Line::styled(text, theme.fg(Token::Warning));
        buf.set_line(row.x + 1, row.y, &line, row.width.saturating_sub(1));
    }

    /// The answers of a finished [`Dialog::Ask`]; `None` for every other dialog and for an abandoned questionnaire.
    pub fn into_answers(self) -> Option<spidair_ask::Answers> {
        match self {
            Dialog::Ask(ask) => ask.into_answers(),
            _ => None,
        }
    }
}

impl Component for Dialog {
    fn height(&mut self, width: u16) -> u16 {
        each!(self, d => d.height(width))
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        each!(self, d => d.render(area, buf, theme));
    }
    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        each!(self, d => d.handle_key(key))
    }
    fn handle_paste(&mut self, text: &str) -> Handled {
        each!(self, d => d.handle_paste(text))
    }
    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        each!(self, d => d.handle_mouse(event))
    }
    fn cursor(&self, area: Rect) -> Option<Position> {
        each!(self, d => d.cursor(area))
    }
}

/// A yes/no question (Pi `ui.confirm(title, message)`): `y`/`n`, or arrows and Enter; Esc cancels.
#[derive(Debug, Clone)]
pub struct Confirm {
    chrome: Chrome,
    yes: bool,
    outcome: Option<DialogOutcome>,
}

impl Confirm {
    /// Asks `title`, explained by `message` (may be empty). "Yes" is highlighted first.
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        let message = message.into();
        let chrome = Chrome::new(title, (!message.is_empty()).then_some(message), CONFIRM_HINTS);
        Self {
            chrome,
            yes: true,
            outcome: None,
        }
    }

    /// Asks like [`Confirm::new`], with "No" highlighted first: Enter answers no (for a question whose yes does harm).
    pub fn new_default_no(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            yes: false,
            ..Self::new(title, message)
        }
    }

    /// `Some` once answered or cancelled.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }
}

const CONFIRM_HINTS: &[(&str, &str)] = &[("y/n", "answer"), ("enter", "select"), ("esc", "cancel")];

impl Component for Confirm {
    fn height(&mut self, _width: u16) -> u16 {
        self.chrome.height(2)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let body = vec![option_row("Yes", self.yes, theme), option_row("No", !self.yes, theme)];
        self.chrome.render(area, buf, theme, Line::default(), body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        match key.code {
            KeyCode::Char('y' | 'Y') => self.outcome = Some(DialogOutcome::Confirmed(true)),
            KeyCode::Char('n' | 'N') => self.outcome = Some(DialogOutcome::Confirmed(false)),
            KeyCode::Enter => self.outcome = Some(DialogOutcome::Confirmed(self.yes)),
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.yes = !self.yes;
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

/// A list row: `→ label` in accent when selected, else `  label`.
fn option_row(label: &str, selected: bool, theme: &Theme) -> Line<'static> {
    if selected {
        Line::from(vec![
            Span::styled("→ ", theme.fg(Token::Accent)),
            Span::styled(label.to_owned(), theme.fg(Token::Accent)),
        ])
    } else {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(label.to_owned(), theme.fg(Token::Text)),
        ])
    }
}

/// Paints `lines` from the top of `area`. The first and last rows are rules and span the full width; everything
/// between gets Pi's one column of padding.
fn paint(area: Rect, buf: &mut Buffer, lines: &[Line<'_>]) {
    for (i, line) in lines.iter().enumerate() {
        let Some(y) = u16::try_from(i).ok().filter(|&i| i < area.height) else {
            break;
        };
        let pad = u16::from(i != 0 && i + 1 != lines.len());
        buf.set_line(area.x + pad, area.y + y, line, area.width.saturating_sub(pad));
    }
}

/// Everything around a dialog body: rules, title, description, a gap line (blank or a status such as the filter)
/// and the key hints.
#[derive(Debug, Clone)]
struct Chrome {
    title: String,
    description: Option<String>,
    hints: &'static [(&'static str, &'static str)],
}

impl Chrome {
    fn new(
        title: impl Into<String>,
        description: Option<String>,
        hints: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            title: title.into(),
            description,
            hints,
        }
    }

    fn description_rows(&self) -> u16 {
        self.description
            .as_deref()
            .map_or(0, |d| u16::try_from(d.lines().count() + 1).unwrap_or(u16::MAX))
    }

    /// Row of the first body line, relative to the dialog's top.
    fn body_row(&self) -> u16 {
        4 + self.description_rows()
    }

    /// Height with `body` rows: rule, blank, title, (blank, description), gap, body, blank, hints, blank, rule.
    fn height(&self, body: u16) -> u16 {
        self.body_row().saturating_add(body).saturating_add(4)
    }

    fn render(&self, area: Rect, buf: &mut Buffer, theme: &Theme, gap: Line<'static>, body: Vec<Line<'static>>) {
        let rule = Line::styled("─".repeat(usize::from(area.width)), theme.fg(Token::Border));
        let title = Line::styled(self.title.clone(), theme.fg(Token::Accent).add_modifier(Modifier::BOLD));
        let mut lines = vec![rule.clone(), Line::default(), title];
        if let Some(d) = &self.description {
            lines.push(Line::default());
            lines.extend(d.lines().map(|l| Line::styled(l.to_owned(), theme.fg(Token::Text))));
        }
        lines.push(gap);
        lines.extend(body);
        lines.extend([Line::default(), self.hint_line(theme), Line::default(), rule]);
        paint(area, buf, &lines);
    }

    fn hint_line(&self, theme: &Theme) -> Line<'static> {
        let mut spans = Vec::new();
        for (i, (key, what)) in self.hints.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(*key, theme.fg(Token::Dim)));
            spans.push(Span::styled(format!(" {what}"), theme.fg(Token::Muted)));
        }
        Line::from(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn confirm_keys() {
        let cases = [
            (vec![KeyCode::Char('y')], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Char('N')], DialogOutcome::Confirmed(false)),
            (vec![KeyCode::Enter], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Confirmed(false)),
            (
                vec![KeyCode::Tab, KeyCode::Left, KeyCode::Enter],
                DialogOutcome::Confirmed(true),
            ),
            (vec![KeyCode::Esc], DialogOutcome::Cancelled),
        ];
        for (keys, want) in cases {
            let mut c = Dialog::Confirm(Confirm::new("Delete?", ""));
            assert_eq!(c.outcome(), None);
            for k in keys {
                assert_eq!(c.handle_key(key(k)), Handled::Consumed);
            }
            assert_eq!(c.outcome(), Some(want));
        }
        let mut c = Confirm::new("Delete?", "really");
        assert_eq!(c.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(c.handle_paste("y"), Handled::Ignored);
        assert_eq!(c.height(40), 12);
    }
}
