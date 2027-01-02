//! The messages a restart took out of the queues and no engine ever sent: the old engine had stopped, and the new build did not
//! start.

use serde_json::json;
use spidair_session::Entry;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::Message;
use tokio::sync::mpsc::UnboundedSender;

use super::{CARRIED_ENTRY, CARRIED_FROM, CarriedQueues, carried_entries, log_hand_over};
use crate::compact_host::{SharedSession, lock};

/// The queued messages of the newest hand-over of `entries` (see [`carried_entries`]), when no engine came up after it: its
/// state entry has no marker behind it.
fn unsent(entries: &[Entry]) -> Vec<String> {
    let newest = entries.iter().rev().find_map(|entry| match entry {
        Entry::Custom(custom) => Some(custom),
        _ => None,
    });
    let queued: CarriedQueues = newest
        .filter(|custom| custom.custom_type == CARRIED_ENTRY)
        .and_then(|custom| custom.data.as_ref()?.get("queued"))
        .and_then(|queued| serde_json::from_value(queued.clone()).ok())
        .unwrap_or_default();
    let messages = queued.steering.into_iter().chain(queued.follow_up);
    messages
        .filter_map(|message| match message {
            Message::User(user) => Some(spidair_types::without_voice_note(&user.content.text()).to_owned()),
            _ => None,
        })
        .collect()
}

/// An ordinary start of `session`: messages that were queued when a restart failed go to the editor, once. They are not sent
/// by themselves: the user may have typed them again meanwhile.
pub(crate) fn offer_unsent(session: &SharedSession, ui: &UnboundedSender<UiRequest>) {
    let texts = unsent(&carried_entries(&lock(session)));
    if texts.is_empty() {
        return;
    }
    // A state entry of no build: nothing restores it, and the next start finds no queue in it.
    if let Err(e) = lock(session).append_custom(CARRIED_ENTRY, Some(json!({CARRIED_FROM: ""}))) {
        log_hand_over(&format!(
            "restart: the messages of a failed restart will be offered again: {e}"
        ));
    }
    ui.send(UiRequest::Dequeued(texts)).ok();
    ui.send(UiRequest::Notify {
        // One line on a narrow screen; the line above it says that the messages are in the editor.
        text: "The last restart failed: this was not sent.".to_owned(),
        level: Level::Warning,
    })
    .ok();
}
