//! The messages of `spidair send`, on the side of the session that gets them: its mailbox (see [`crate::send`]) follows the
//! session in place, the relay's one-second tick looks into it, and the command loop takes one message at a time. A message
//! waits in its file while the loop is busy (a question is open, a restart is under way), so none is lost with this process.

use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;

use super::Controls;
use crate::compact_host::session_facts;
use crate::ext_host::log_line;
use crate::send::{About, Mailbox};

/// The mailbox of the session in place, and the signal that something is in it.
#[derive(Default)]
pub(crate) struct Mail {
    mailbox: Mutex<Option<Mailbox>>,
    came: Notify,
}

impl Mail {
    /// Opens the mailbox of the session `controls` has now, in place of the one before.
    pub(super) fn follow(&self, controls: &Controls) {
        let mut mailbox = self.mailbox.lock().unwrap_or_else(PoisonError::into_inner);
        *mailbox = None;
        let Some((id, file)) = session_facts(controls.session.as_ref()) else {
            return;
        };
        let about = About::here(id, file, controls.cwd());
        match Mailbox::open(&controls.agent_dir, &about) {
            Ok(opened) => *mailbox = opened,
            Err(e) => log_line(&format!("spidair send cannot reach this session: {e}")),
        }
    }

    /// Wakes [`Mail::next`] when a message waits.
    pub(super) fn look(&self) {
        let mailbox = self.mailbox.lock().unwrap_or_else(PoisonError::into_inner);
        if mailbox.as_ref().is_some_and(Mailbox::has_mail) {
            self.came.notify_one();
        }
    }

    /// The next message, once there is one. Dropping the future loses none.
    pub(super) async fn next(&self) -> String {
        loop {
            self.came.notified().await;
            let taken = {
                let mailbox = self.mailbox.lock().unwrap_or_else(PoisonError::into_inner);
                mailbox.as_ref().and_then(Mailbox::take)
            };
            if let Some(text) = taken {
                self.look();
                return text;
            }
        }
    }
}
