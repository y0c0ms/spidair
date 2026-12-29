//! The plan tab: a proposed plan as a main view, read in full, with the decision in the prompt area (see
//! [`PlanChoice`](crate::dialog::PlanChoice)). The plan is the transcript's markdown, kept with its revision and how it was decided; the tab's strip
//! entry is [`Tabs::set_plan`](crate::panel::tabs::Tabs::set_plan). The keys of the decision are here too: the choice's
//! letters, arrows and Enter, the scroll keys on the plan, and the feedback box's keys once Comment is chosen.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use time::OffsetDateTime;

use super::{App, AppCommand};
use crate::component::{Component, Handled};
use crate::dialog::{Dialog, DialogOutcome};
use crate::keys::Action;
use crate::panel::tabs::Current;
use crate::theme::{Theme, Token};
use crate::transcript::Transcript;

/// What a plan's decision did with a key: nothing (the key goes on as it always does), or it was used, and sent this
/// command for the host, if any.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PlanKey {
    Passed,
    Used(Option<AppCommand>),
}

/// How a plan was decided, as the plan tab's header says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Decision {
    /// Accepted, at this local time (`HH:MM`).
    Accepted(String),
    Denied,
    /// Sent back with a comment, which the agent gets as its feedback.
    Revision,
    /// Escape: the choice was dismissed (the agent is told so).
    Dismissed,
}

/// The plan tab's content: the plan, which revision of the session it is, and its decision once made.
pub(super) struct PlanView {
    pub(super) transcript: Transcript,
    /// 1 for the session's first plan in this tab, 2 for a revision that replaced it, and so on.
    revision: u32,
    /// `None` while the decision is waited for.
    decision: Option<Decision>,
}

impl PlanView {
    /// The header row: the revision (from 2 on) and the state of the decision.
    fn header(&self) -> (String, Token) {
        let (state, token) = match &self.decision {
            None => ("awaiting your decision".to_owned(), Token::Warning),
            Some(Decision::Accepted(at)) => (format!("accepted {at}"), Token::Muted),
            Some(Decision::Denied) => ("denied".to_owned(), Token::Muted),
            Some(Decision::Revision) => ("revision requested".to_owned(), Token::Muted),
            Some(Decision::Dismissed) => ("dismissed".to_owned(), Token::Muted),
        };
        let text = if self.revision > 1 {
            format!("revision {} · {state}", self.revision)
        } else {
            state
        };
        (text, token)
    }

    /// Paints the header row, then the plan below it.
    pub(super) fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let [head, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let (text, token) = self.header();
        // Under the plan's own left margin.
        let line = Line::styled(text, theme.fg(token));
        buf.set_line(head.x + 1, head.y, &line, head.width.saturating_sub(1));
        self.transcript.render(body, buf, theme);
    }
}

/// The local time as `HH:MM` (UTC when the machine does not say its offset).
fn clock() -> String {
    let now = OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc());
    format!("{:02}:{:02}", now.hour(), now.minute())
}

/// How the dialog's outcome decided the plan.
pub(super) fn decision_of(outcome: &DialogOutcome) -> Decision {
    match outcome {
        DialogOutcome::Confirmed(true) => Decision::Accepted(clock()),
        DialogOutcome::Confirmed(false) => Decision::Denied,
        DialogOutcome::Submitted(_) => Decision::Revision,
        _ => Decision::Dismissed,
    }
}

impl App {
    /// A plan the agent proposed: the plan tab shows it in front and waits for the decision. A revision replaces the
    /// open tab's plan and counts up; a plan after the tab was closed starts again at the first.
    pub(super) fn show_plan(&mut self, plan: &str, now: Instant) {
        let revision = self.plan_view.as_ref().map_or(1, |view| view.revision + 1);
        let mut transcript = self.transcript.fresh_like();
        transcript.push_markdown(plan, now);
        transcript.scroll_to_top();
        self.plan_view = Some(PlanView {
            transcript,
            revision,
            decision: None,
        });
        self.tabs.set_plan(true);
        self.show_main(Current::Plan);
    }

    /// The operator's answer: the plan tab stays, read-only, with how the plan was decided and its `×` back.
    pub(super) fn decide_plan(&mut self, decision: Decision) {
        if let Some(view) = self.plan_view.as_mut() {
            view.decision = Some(decision);
        }
        self.tabs.set_plan(false);
    }

    /// Drops the plan and its tab (its `×`). The view on show is moved by the caller.
    pub(super) fn drop_plan(&mut self) {
        self.plan_view = None;
        self.tabs.close_plan();
    }

    /// Whether the prompt area is a plan's feedback box now (the editor takes the keys and the paste).
    pub(super) fn plan_feedback(&self) -> bool {
        matches!(self.dialogs.front(), Some((dialog, _)) if dialog.uses_editor())
    }

    /// The keys of a plan's decision while it is in front. `Some` when the decision took the key (with what it sent):
    /// the feedback box takes every key (Enter sends, Esc goes back to the choice); the choice takes its letters, the
    /// arrows and Enter, and on the plan tab the scroll keys move the plan. `None` for every other dialog and for keys the
    /// choice does not use, which go on as they always do.
    pub(super) fn plan_decision_key(&mut self, key: KeyEvent, now: Instant) -> PlanKey {
        let is_plan = matches!(self.dialogs.front(), Some((Dialog::Plan(_), _)));
        if !is_plan {
            return PlanKey::Passed;
        }
        if self.plan_feedback() {
            return PlanKey::Used(self.feedback_key(key, now));
        }
        let scrolls = key.modifiers == KeyModifiers::NONE
            && self.main_view() == &Current::Plan
            && matches!(key.code, KeyCode::Char('j' | 'k' | 'g' | 'G'));
        if scrolls {
            let transcript = self.shown_transcript_mut();
            match key.code {
                KeyCode::Char('j') => transcript.scroll_by(1),
                KeyCode::Char('k') => transcript.scroll_by(-1),
                KeyCode::Char('g') => transcript.scroll_to_top(),
                _ => transcript.scroll_to_bottom(),
            }
            self.dirty = true;
            return PlanKey::Used(None);
        }
        self.choice_key(key, now)
    }

    /// A key on the choice: `None` when the dialog ignores it. Comment turns the prompt into the feedback box.
    fn choice_key(&mut self, key: KeyEvent, now: Instant) -> PlanKey {
        let Some((dialog, _)) = self.dialogs.front_mut() else {
            return PlanKey::Passed;
        };
        if dialog.handle_key(key) == Handled::Ignored {
            return PlanKey::Passed;
        }
        if self.plan_feedback() {
            self.begin_feedback();
        }
        PlanKey::Used(self.finish_dialog(now))
    }

    /// The prompt becomes the feedback box: what was typed so far is kept aside, its pastes and images with it, and the
    /// box starts empty.
    fn begin_feedback(&mut self) {
        self.plan_draft = self.editor.take_draft();
        self.dirty = true;
    }

    /// Puts the typed-so-far prompt back in the editor, once the feedback box is left.
    fn restore_draft(&mut self) {
        let draft = std::mem::take(&mut self.plan_draft);
        self.editor.put_draft(draft);
    }

    /// A key in the feedback box: Esc goes back to the choice (the comment is dropped), Enter sends the comment as the
    /// plan's answer, and every other key is typed into the box.
    fn feedback_key(&mut self, key: KeyEvent, now: Instant) -> Option<AppCommand> {
        self.dirty = true;
        match key.code {
            KeyCode::Esc => {
                if let Some((Dialog::Plan(plan), _)) = self.dialogs.front_mut() {
                    plan.back();
                }
                self.restore_draft();
                None
            }
            KeyCode::Enter if !key.modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => {
                self.editor.handle_key(key);
                let comment = self.editor.take_submit()?;
                if let Some((Dialog::Plan(plan), _)) = self.dialogs.front_mut() {
                    plan.submit(comment);
                }
                self.restore_draft();
                self.finish_dialog(now)
            }
            // The keymap's paste key reads the clipboard here too: it is how an image gets into the comment.
            _ if self.keymap.action(key) == Some(Action::PasteImage) => {
                self.paste_clipboard(now);
                None
            }
            _ => {
                self.editor.handle_key(key);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_says_how_the_plan_was_decided() {
        let view = |revision, decision| PlanView {
            transcript: Transcript::new(),
            revision,
            decision,
        };
        assert_eq!(view(1, None).header().0, "awaiting your decision");
        assert_eq!(view(2, None).header().0, "revision 2 · awaiting your decision");
        assert_eq!(
            view(1, Some(Decision::Accepted("01:23".into()))).header().0,
            "accepted 01:23"
        );
        assert_eq!(view(1, Some(Decision::Denied)).header().0, "denied");
        assert_eq!(
            view(3, Some(Decision::Revision)).header().0,
            "revision 3 · revision requested"
        );
        assert_eq!(view(1, Some(Decision::Dismissed)).header().0, "dismissed");
    }

    #[test]
    fn the_dialog_outcome_decides_the_plan() {
        assert_eq!(decision_of(&DialogOutcome::Confirmed(false)), Decision::Denied);
        assert_eq!(decision_of(&DialogOutcome::Submitted("x".into())), Decision::Revision);
        assert_eq!(decision_of(&DialogOutcome::Cancelled), Decision::Dismissed);
        assert!(matches!(decision_of(&DialogOutcome::Confirmed(true)), Decision::Accepted(at) if at.len() == 5));
    }
}
