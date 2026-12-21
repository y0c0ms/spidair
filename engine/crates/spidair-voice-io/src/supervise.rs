//! The helper's supervisor (VM-150, F16): the process exit or a missed heartbeat turns voice off, shows a notice with a
//! restart control, and leaves the TUI and the agent running.
//!
//! The supervisor keeps the helper's child, turns voice off on its exit or a missed heartbeat, and never ends the TUI or
//! the agent (F16).

use std::process::Child;

/// The notice the strip shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// The text of the notice.
    pub text: String,
    /// Whether the notice carries a restart control.
    pub restart_control: bool,
}

/// What the supervisor reports after a fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Whether voice is still on (it is off after a helper fault).
    pub voice_on: bool,
    /// The notice, when voice turned off.
    pub notice: Option<Notice>,
    /// Whether the TUI keeps running.
    pub tui_running: bool,
    /// Whether the agent keeps running.
    pub agent_running: bool,
}

/// The text of the notice when voice turns off after a helper fault.
const FAULT_TEXT: &str = "Voice is off: the voice helper stopped. Restart voice to try again.";

/// The supervisor of one helper.
#[derive(Debug)]
pub struct Supervisor {
    voice_on: bool,
    utterance: bool,
    child: Option<Child>,
}

impl Supervisor {
    /// A supervisor with voice off.
    #[must_use]
    pub fn new() -> Self {
        Self {
            voice_on: false,
            utterance: false,
            child: None,
        }
    }

    /// Voice on: the helper is running and an open is sent.
    pub fn start(&mut self) {
        self.voice_on = true;
        self.utterance = false;
    }

    /// Marks an utterance as open (the helper is mid-utterance).
    pub fn utterance_open(&mut self) {
        self.utterance = true;
    }

    /// Whether voice is on (false after a fault until the next start).
    #[must_use]
    pub fn voice_on(&self) -> bool {
        self.voice_on
    }

    /// Whether an utterance was open when the helper last changed state.
    #[must_use]
    pub fn mid_utterance(&self) -> bool {
        self.utterance
    }

    /// The helper's process ended with `code` (None when killed by a signal).
    pub fn helper_exited(&mut self, code: Option<i32>) -> Outcome {
        let _ = code;
        self.fault()
    }

    /// The helper's heartbeat was missed.
    pub fn heartbeat_missed(&mut self) -> Outcome {
        self.fault()
    }

    /// Takes the helper's child process; `poll` then reports its exit.
    pub fn attach(&mut self, child: Child) {
        self.child = Some(child);
    }

    /// The outcome once the attached child has exited (None while it runs, or when none is attached).
    pub fn poll(&mut self) -> Option<Outcome> {
        let child = self.child.as_mut()?;
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                Some(self.helper_exited(status.code()))
            }
            Ok(None) => None,
            Err(_) => {
                self.child = None;
                Some(self.fault())
            }
        }
    }

    /// Voice turns off with the restart notice; the TUI and the agent are not touched.
    fn fault(&mut self) -> Outcome {
        self.voice_on = false;
        self.utterance = false;
        Outcome {
            voice_on: false,
            notice: Some(Notice {
                text: FAULT_TEXT.to_owned(),
                restart_control: true,
            }),
            tui_running: true,
            agent_running: true,
        }
    }
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}
