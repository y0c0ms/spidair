//! Barge-in rules: armed only with a healthy reference (VM-50), 250 ms of the user's voice (VM-51), stop without an abort (VM-52,
//! VM-57), the probe schedule (VM-54), the probe's notice and listening mode (VM-53, F9), and the one timer of the module,
//! held only while voice is on (VM-190). The rule is pure: the helper gives it the voiced flag of each frame and the echo
//! flag of the capture; the turn gets the confirm as `Event::BargeIn`.

use crate::types::{AecState, Mode, select_mode};

/// Voiced audio needed to confirm a barge-in, during playback (VM-51).
pub const CONFIRM_MS: u64 = 250;
/// The length of one capture frame the rule counts (32 ms, design 5.1).
pub const FRAME_MS: u64 = 32;
/// The probe runs at least this often while voice is on (VM-54).
pub const PROBE_EVERY_MS: u64 = 60_000;
/// The notice shown when the probe fails (VM-53, F1).
pub const BARGE_OFF_NOTICE: &str = "Barge-in off: echo reference not active";

/// What the barge rule asks of the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// A barge-in is confirmed: the caller stops generation `generation`. There is no other action: a barge-in never
    /// aborts the agent's run (VM-57).
    Confirm {
        /// The generation that was playing.
        generation: u64,
        /// The onset of the user's voice, in milliseconds on the caller's clock.
        onset_ms: u64,
    },
}

/// The barge-in state of one voice session.
#[derive(Debug, Default)]
pub struct Barge {
    /// The setting `voice.bargeIn`.
    allowed: bool,
    /// Barge-in is armed without a passing probe (`voice.bargeInWithoutCanceller`, see `without_canceller`).
    trusted: bool,
    on: bool,
    /// The last probe's result; `None` until a probe has run since voice turned on.
    aec: Option<AecState>,
    /// The probe timer: due at this time (VM-54). Held only while voice is on (VM-190).
    probe_due_ms: Option<u64>,
    /// The generation that plays, if any.
    playing: Option<u64>,
    /// The voiced audio counted so far in the current run.
    run_ms: u64,
    /// The onset of the current run.
    onset_ms: Option<u64>,
    /// The generation already confirmed: one confirm per generation.
    confirmed: Option<u64>,
}

impl Barge {
    /// A barge-in rule with the setting `voice.bargeIn`; voice is off.
    #[must_use]
    pub fn new(barge_in: bool) -> Self {
        Self {
            allowed: barge_in,
            ..Self::default()
        }
    }

    /// Arms barge-in without a passing probe when `on` (the headphones setting `voice.bargeInWithoutCanceller`): then
    /// the echo of a reply is not a canceller's job, so barge-in is armed as with a passing probe.
    #[must_use]
    pub fn without_canceller(mut self, on: bool) -> Self {
        self.trusted = on;
        self
    }

    /// Voice turns on: the first probe is due now (VM-54). The canceller state is missing until that probe runs.
    pub fn voice_on(&mut self, now_ms: u64) {
        self.on = true;
        self.aec = None;
        self.probe_due_ms = Some(now_ms);
    }

    /// Voice turns off: the timer is dropped and barge-in is disarmed (VM-190).
    pub fn voice_off(&mut self) {
        *self = Self {
            allowed: self.allowed,
            trusted: self.trusted,
            ..Self::default()
        };
    }

    /// Whether barge-in is armed: voice on, the setting on, and the last probe passed (VM-50) or barge-in is trusted
    /// without a canceller.
    #[must_use]
    pub fn armed(&self) -> bool {
        self.on && self.allowed && (self.trusted || self.aec == Some(AecState::Ok))
    }

    /// Whether a probe is due at `now_ms` (VM-54).
    #[must_use]
    pub fn probe_due(&self, now_ms: u64) -> bool {
        self.on && self.probe_due_ms.is_some_and(|due| now_ms >= due)
    }

    /// An answer is about to be spoken: a probe is due before its first sentence (VM-54).
    pub fn before_answer(&mut self, now_ms: u64) {
        if self.on {
            self.probe_due_ms = Some(now_ms);
        }
    }

    /// A probe result. A passing one arms barge-in (when the setting is on) and returns no notice. A failed one turns it
    /// off and returns the notice (VM-53); a failed probe during an answer stops nothing.
    pub fn probe_result(&mut self, aec: AecState, now_ms: u64) -> Option<&'static str> {
        if !self.on {
            return None;
        }
        self.aec = Some(aec);
        self.probe_due_ms = Some(now_ms.saturating_add(PROBE_EVERY_MS));
        match aec {
            AecState::Ok => None,
            AecState::Missing | AecState::Failed => Some(BARGE_OFF_NOTICE),
        }
    }

    /// The listening mode now: open mic only with a healthy reference (VM-07, VM-53, F9). Before any probe the canceller is
    /// missing, so the mode is push to talk.
    #[must_use]
    pub fn listening_mode(&self) -> Mode {
        select_mode(self.aec.unwrap_or(AecState::Missing))
    }

    /// Playback of generation `generation` started.
    pub fn playback_started(&mut self, generation: u64) {
        self.playing = Some(generation);
        self.reset_run();
    }

    /// Playback of `generation` goes on after a pause: what interrupted it was not the user, who may still do so.
    pub fn playback_resumed(&mut self, generation: u64) {
        self.confirmed = None;
        self.playback_started(generation);
    }

    /// Playback stopped or ended.
    pub fn playback_stopped(&mut self) {
        self.playing = None;
        self.reset_run();
    }

    /// One frame of the capture at `now_ms`: whether it is voiced, and whether it matches the agent's own speech (the
    /// echo matcher, VM-56). Returns the confirm when 250 ms of voiced, non-echo audio arrive during playback (VM-51).
    pub fn frame(&mut self, now_ms: u64, voiced: bool, echo: bool) -> Option<Action> {
        let Some(generation) = self.playing else {
            self.reset_run();
            return None;
        };
        if !self.armed() || self.confirmed == Some(generation) || !voiced || echo {
            self.reset_run();
            return None;
        }
        let onset_ms = *self.onset_ms.get_or_insert(now_ms);
        self.run_ms += FRAME_MS;
        if self.run_ms < CONFIRM_MS {
            return None;
        }
        self.confirmed = Some(generation);
        self.reset_run();
        Some(Action::Confirm { generation, onset_ms })
    }

    /// The timers held now: the probe timer while voice is on (VM-190).
    #[must_use]
    pub fn timer_count(&self) -> usize {
        usize::from(self.probe_due_ms.is_some())
    }

    fn reset_run(&mut self) {
        self.run_ms = 0;
        self.onset_ms = None;
    }
}
