//! The decision on a proposed plan, in the prompt area: Accept, Deny or Comment. Comment hands the prompt to the app as the
//! feedback box ([`PlanChoice::uses_editor`]); the app sends the comment back with [`PlanChoice::submit`], or returns to
//! the choice with [`PlanChoice::back`]. The plan itself is in the Plan tab, not here.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{Chrome, DialogOutcome, is_chord, option_row};
use crate::component::{Component, Handled};
use crate::theme::Theme;

/// The rows of the choice, in order.
const CHOICES: [Choice; 3] = [Choice::Accept, Choice::Deny, Choice::Comment];
/// The choice's rows: one per [`CHOICES`] entry.
const CHOICE_ROWS: u16 = 3;
const HINTS: &[(&str, &str)] = &[("a", "accept"), ("d", "deny"), ("c", "comment"), ("esc", "dismiss")];
const TITLE: &str = "Plan ready for your decision";
const DESCRIPTION: &str = "The plan is in the Plan tab. Accept leaves plan mode.";

/// One row of the plan's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    /// Leave plan mode and proceed.
    Accept,
    /// Not this plan: the model is told to revise it, with no words of the user's.
    Deny,
    /// Turn the prompt into the feedback box for the model.
    Comment,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Accept => "Accept",
            Self::Deny => "Deny",
            Self::Comment => "Comment",
        }
    }
}

/// The plan's decision: the choice (`a`, `d`, `c`, the arrows and Enter), then, after Comment, the feedback box.
#[derive(Debug, Clone)]
pub struct PlanChoice {
    chrome: Chrome,
    selected: Choice,
    /// The Comment row was chosen: the prompt is the feedback box until the comment is sent or dropped.
    commenting: bool,
    outcome: Option<DialogOutcome>,
}

impl Default for PlanChoice {
    fn default() -> Self {
        Self::new()
    }
}

impl PlanChoice {
    /// The choice with Accept highlighted.
    pub fn new() -> Self {
        Self {
            chrome: Chrome::new(TITLE, Some(DESCRIPTION.to_owned()), HINTS),
            selected: Choice::Accept,
            commenting: false,
            outcome: None,
        }
    }

    /// `Some` once accepted, denied, commented or dismissed.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    /// Whether the prompt is the feedback box now (the app types into the editor, not into this choice).
    pub fn uses_editor(&self) -> bool {
        self.commenting && self.outcome.is_none()
    }

    /// Ends the choice with the feedback `text` (the app sends what was typed in the feedback box).
    pub fn submit(&mut self, text: String) {
        self.outcome = Some(DialogOutcome::Submitted(text));
    }

    /// Leaves the feedback box for the choice again, with Comment highlighted.
    pub fn back(&mut self) {
        self.commenting = false;
        self.selected = Choice::Comment;
    }

    /// Answers the row `choice` as Enter on it would.
    fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Accept => self.outcome = Some(DialogOutcome::Confirmed(true)),
            Choice::Deny => self.outcome = Some(DialogOutcome::Confirmed(false)),
            Choice::Comment => self.commenting = true,
        }
    }

    /// The row after (`forward`) or before the highlighted one, wrapping.
    fn step(&mut self, forward: bool) {
        let at = CHOICES.iter().position(|c| *c == self.selected).unwrap_or(0);
        let next = if forward { at + 1 } else { at + CHOICES.len() - 1 };
        self.selected = CHOICES[next % CHOICES.len()];
    }
}

impl Component for PlanChoice {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome.height(CHOICE_ROWS, width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let body = CHOICES
            .iter()
            .map(|c| option_row(c.label(), *c == self.selected, theme))
            .collect();
        self.chrome
            .render(area, buf, theme, ratatui::text::Line::default(), body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        // A chord is no answer: Ctrl+A goes to the start of the prompt's line, it does not accept the plan.
        if self.uses_editor() || is_chord(key) {
            return Handled::Ignored;
        }
        match key.code {
            KeyCode::Char('a' | 'A') => self.choose(Choice::Accept),
            KeyCode::Char('d' | 'D') => self.choose(Choice::Deny),
            KeyCode::Char('c' | 'C') => self.choose(Choice::Comment),
            KeyCode::Enter => self.choose(self.selected),
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab => self.step(false),
            KeyCode::Down | KeyCode::Right | KeyCode::Tab => self.step(true),
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn answer(keys: &[KeyCode]) -> PlanChoice {
        let mut plan = PlanChoice::new();
        for k in keys {
            plan.handle_key(key(*k));
        }
        plan
    }

    #[test]
    fn letters_and_enter_answer_the_choice() {
        let cases = [
            (vec![KeyCode::Char('a')], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Char('d')], DialogOutcome::Confirmed(false)),
            (vec![KeyCode::Enter], DialogOutcome::Confirmed(true)),
            (vec![KeyCode::Down, KeyCode::Enter], DialogOutcome::Confirmed(false)),
            (
                vec![KeyCode::Up, KeyCode::Up, KeyCode::Enter],
                DialogOutcome::Confirmed(false),
            ),
            (vec![KeyCode::Esc], DialogOutcome::Cancelled),
        ];
        for (keys, want) in cases {
            assert_eq!(answer(&keys).outcome(), Some(want), "{keys:?}");
        }
    }

    #[test]
    fn comment_opens_the_feedback_box_and_nothing_is_answered_yet() {
        let mut plan = answer(&[KeyCode::Char('c')]);
        assert!(plan.uses_editor());
        assert_eq!(plan.outcome(), None);
        // In the feedback box the choice takes no keys: the app types into the editor.
        assert_eq!(plan.handle_key(key(KeyCode::Char('a'))), Handled::Ignored);
        plan.submit("split step 2".into());
        assert_eq!(plan.outcome(), Some(DialogOutcome::Submitted("split step 2".into())));
    }

    #[test]
    fn back_returns_to_the_choice_with_comment_highlighted() {
        let mut plan = answer(&[KeyCode::Char('c')]);
        plan.back();
        assert!(!plan.uses_editor());
        assert_eq!(plan.selected, Choice::Comment);
        assert_eq!(plan.outcome(), None);
    }

    #[test]
    fn arrows_wrap_around_the_three_rows() {
        let plan = answer(&[KeyCode::Up]);
        assert_eq!(plan.selected, Choice::Comment);
        let plan = answer(&[KeyCode::Down, KeyCode::Down, KeyCode::Down]);
        assert_eq!(plan.selected, Choice::Accept);
    }

    #[test]
    fn other_keys_are_not_the_choice() {
        let mut plan = PlanChoice::new();
        assert_eq!(plan.handle_key(key(KeyCode::Char('x'))), Handled::Ignored);
        assert_eq!(plan.outcome(), None);
    }
}
