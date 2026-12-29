//! One press answers one question. The next approval or plan comes to the front the moment the one before it is
//! answered, so a key pressed twice, or held, would answer it before anyone read it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

use super::App;
use crate::dialog::Dialog;

/// The same answer key again within this time is the same press: a double tap, or a held key's repeats.
const SAME_PRESS: Duration = Duration::from_millis(400);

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
}
