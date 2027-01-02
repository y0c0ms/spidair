//! One press answers one question. The next approval or plan comes to the front the moment the one before it is
//! answered, so a key pressed twice, or held, would answer it before anyone read it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};

use super::{App, AppCommand};
use crate::component::{Component, Handled};
use crate::dialog::Dialog;

/// The same answer key again within this time is the same press: a double tap, or a held key's repeats.
pub(super) const SAME_PRESS: Duration = Duration::from_millis(400);

/// `code` with its letter in lower case: Shift or Caps Lock does not make it another key.
fn unshifted(code: KeyCode) -> KeyCode {
    match code {
        KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
        other => other,
    }
}

impl App {
    /// True when `key` must not reach the approval or plan in front: it is the key that answered the question before it,
    /// pressed again within [`SAME_PRESS`] (each such press starts the wait again, so a held key never gets through), or
    /// any key just after the question in front before it expired.
    pub(super) fn answer_repeats(&mut self, key: KeyEvent, now: Instant) -> bool {
        let asked = matches!(
            self.dialogs.front(),
            Some((dialog @ (Dialog::Approval(_) | Dialog::Plan(_)), _)) if !dialog.uses_editor()
        );
        if !asked {
            return false;
        }
        let code = unshifted(key.code);
        let again = key.kind == KeyEventKind::Repeat
            || self.last_answer.is_some_and(|(answered, at)| {
                answered.is_none_or(|last| unshifted(last) == code) && now.saturating_duration_since(at) < SAME_PRESS
            });
        if again {
            self.last_answer = Some((Some(key.code), now));
        }
        again
    }

    /// True when a left press must not answer the approval in front: it came within [`SAME_PRESS`] after the last dialog
    /// was answered, expired or withdrawn, or after this approval was drawn in front (it may have come to the front as
    /// the one before it vanished, under the press).
    fn click_repeats(&self, now: Instant) -> bool {
        let recent = |at: Instant| now.saturating_duration_since(at) < SAME_PRESS;
        match self.dialogs.front() {
            Some((Dialog::Approval(_), _)) => {
                self.last_answer.is_some_and(|(_, at)| recent(at))
                    || self.front_approval.is_some_and(|(_, since)| recent(since))
            }
            _ => false,
        }
    }

    /// A mouse press for the dialog in front (see [`App::mouse`]). `Ok` when the dialog took it, with the command its
    /// answer sent; `Err` when the press is for the app. A dialog answered by a press counts as answered by a key: the
    /// presses within [`SAME_PRESS`] after it answer nothing (an approval behind it included).
    pub(super) fn dialog_mouse(&mut self, m: MouseEvent, now: Instant) -> Result<Option<AppCommand>, ()> {
        let held = m.kind == MouseEventKind::Down(MouseButton::Left) && self.click_repeats(now);
        let (dialog, _) = self.dialogs.front_mut().ok_or(())?;
        let used = match dialog {
            Dialog::Approval(question) => question.press(m, held),
            other => other.handle_mouse(m),
        };
        if used != Handled::Consumed {
            return Err(());
        }
        self.dirty = true;
        let queued = self.dialogs.len();
        let command = self.finish_dialog(now);
        // any press that took a dialog away: a second press on the next dialog answers nothing
        if self.dialogs.len() < queued {
            self.last_answer = Some((None, now));
        }
        Ok(command)
    }
}
