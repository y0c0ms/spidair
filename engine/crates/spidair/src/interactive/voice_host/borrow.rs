//! Hold to speak in a session takes the microphone from a session with voice on, for as long as it records (VM-04). The
//! recording claims `voice-borrow.json`; the session with voice on looks at it a tick at a time, mutes its helper while
//! the claim is live, and drops what that helper heard of it, so the words never become a prompt there. A claim whose
//! process is gone, or whose heartbeat is old, is over.

use std::collections::HashSet;
use std::path::Path;

use spidair_voice::owner::{OwnerFile, is_live, pid_alive};
use spidair_voice::protocol::Event;

/// The claim's file in the agent dir: one recording of hold to speak at a time.
pub(super) const BORROW_FILE: &str = "voice-borrow.json";

/// Whether another session records now.
pub(super) fn is_borrowed(agent_dir: &Path) -> bool {
    let path = agent_dir.join(BORROW_FILE);
    // Asked ten times a second: without the file nothing is locked or read.
    if !path.exists() {
        return false;
    }
    let now = spidair_types::ids::now_ms();
    OwnerFile::new(path)
        .holder()
        .ok()
        .flatten()
        .is_some_and(|by| by.pid != std::process::id() && is_live(&by, now, pid_alive(by.pid)))
}

/// What a session with voice on keeps about the recordings of other sessions.
#[derive(Default)]
pub(super) struct Borrowed {
    /// Another session records now.
    pub(super) now: bool,
    /// The utterance that has started and not ended, as the conversation knows it.
    open: Option<u64>,
    /// Utterances that started during a recording: the conversation never hears of them.
    unheard: HashSet<u64>,
    /// Utterances the conversation saw start and whose words are the other session's.
    lost: HashSet<u64>,
}

impl Borrowed {
    /// Another session started (`true`) or stopped recording.
    pub(super) fn set(&mut self, now: bool) {
        self.now = now;
        if now {
            self.lost.extend(self.open.take());
        }
    }

    /// `event` of the helper as the conversation gets it; `None`: not at all.
    pub(super) fn pass(&mut self, event: Event) -> Option<Event> {
        match &event {
            Event::SpeechStart { utt, .. } => {
                if self.now {
                    self.unheard.extend(*utt);
                    return None;
                }
                self.open = *utt;
            }
            Event::BargeConfirm { .. } if self.now => return None,
            Event::SpeechEnd { utt, .. } => {
                if utt.is_some_and(|utt| self.unheard.contains(&utt)) || (self.now && utt.is_none()) {
                    return None;
                }
                if self.open == *utt {
                    self.open = None;
                }
            }
            Event::Transcript { kind, utt, .. } => {
                if utt.is_some_and(|utt| self.unheard.contains(&utt)) {
                    return None;
                }
                if utt.is_some_and(|utt| self.lost.contains(&utt)) {
                    // Its start is on screen: it ends as an utterance without words does.
                    return (kind == "final").then(|| Event::Notice {
                        kind: "not_words".to_owned(),
                        detail: "said to another session".to_owned(),
                        utt: *utt,
                    });
                }
                // Which utterance is not said: while another session records, it is that one's.
                if self.now && utt.is_none() {
                    return None;
                }
            }
            _ => {}
        }
        Some(event)
    }
}

#[cfg(test)]
#[path = "borrow_tests.rs"]
mod tests;
