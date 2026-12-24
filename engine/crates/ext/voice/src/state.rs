//! The run state the control phrases act on (VM-61 to VM-65), the actions they decide, and the gate that keeps a run's
//! abort from landing twice (the race of a run that ends while a phrase is handled; loom: `tests/loom.rs`).

#[cfg(feature = "loom")]
use loom::sync::Mutex;
#[cfg(not(feature = "loom"))]
use std::sync::Mutex;

use crate::phrases::Control;

/// The speed in quarters: 3 is 0.75x, 4 is 1x, 8 is 2x (VM-65; the 0.25 steps are whole numbers here).
pub const SPEED_MIN: u8 = 3;
/// The fastest speed in quarters (2x).
pub const SPEED_MAX: u8 = 8;
/// The shortest spoken-progress interval in seconds (design 13).
pub const PROGRESS_MIN_SECS: u32 = 10;
/// The longest spoken-progress interval in seconds (design 13).
pub const PROGRESS_MAX_SECS: u32 = 300;

/// What the control phrases see of the voice session and its run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    /// Speech is playing now.
    pub speech_playing: bool,
    /// An agent run is active.
    pub run_active: bool,
    /// A question (approval or closed-set answer) is waiting for the voice.
    pub question_pending: bool,
    /// The tool the run is running now, if any.
    pub current_tool: Option<String>,
    /// Seconds the current tool has run, if known.
    pub elapsed_secs: Option<u64>,
    /// The speed in quarters (see [`SPEED_MIN`]).
    pub speed_quarters: u8,
    /// The spoken-progress interval, `None` while progress is off.
    pub progress_secs: Option<u32>,
    /// The setting `voice.spokenProgressSec` (the interval "update me" turns on).
    pub progress_default_secs: u32,
}

impl RunState {
    /// Nothing running, nothing playing, speed 1x, progress off, the default interval of 30 s.
    #[must_use]
    pub fn new() -> Self {
        Self {
            speech_playing: false,
            run_active: false,
            question_pending: false,
            current_tool: None,
            elapsed_secs: None,
            speed_quarters: 4,
            progress_secs: None,
            progress_default_secs: 30,
        }
    }
}

impl Default for RunState {
    fn default() -> Self {
        Self::new()
    }
}

/// What a control phrase asks the voice session to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Stop the speech now; the rest of that answer is dropped (VM-39).
    StopSpeech,
    /// Abort the agent's run (through [`RunGate::abort_if_active`]).
    AbortRun,
    /// Deny the pending question.
    DenyQuestion,
    /// Speak this sentence.
    Say(String),
    /// Show this line on the strip; nothing is spoken.
    Notice(String),
    /// Set the speed, in quarters (VM-37).
    SetSpeed(u8),
    /// Set the spoken-progress interval in seconds, `None` for off (VM-64).
    SetProgress(Option<u32>),
}

/// The label of a speed in quarters: 0.75x, 1x, 1.25x, 1.5x, 1.75x, 2x.
#[must_use]
pub fn speed_label(quarters: u8) -> String {
    let whole = quarters / 4;
    match quarters % 4 {
        0 => format!("{whole}x"),
        1 => format!("{whole}.25x"),
        2 => format!("{whole}.5x"),
        _ => format!("{whole}.75x"),
    }
}

/// The sentence "what are you doing" speaks, built from the run state only (VM-63; no model call).
#[must_use]
pub fn status_sentence(state: &RunState) -> String {
    if !state.run_active {
        return "Nothing is running.".to_owned();
    }
    match (&state.current_tool, state.elapsed_secs) {
        (Some(tool), Some(secs)) => format!("Running {tool}, {secs} seconds so far."),
        (Some(tool), None) => format!("Running {tool}."),
        (None, _) => "The run is active; no tool is running.".to_owned(),
    }
}

/// What a control phrase does in `state` (design 9.2, VM-61 to VM-65). The result is a decision: the caller applies it.
#[must_use]
pub fn decide(control: Control, state: &RunState) -> Vec<Act> {
    match control {
        Control::Stop | Control::Quiet if state.speech_playing => vec![Act::StopSpeech],
        Control::Stop if state.run_active => vec![Act::AbortRun],
        Control::Stop | Control::Quiet => vec![Act::Notice("Nothing to stop.".to_owned())],
        Control::CancelThat => {
            let mut acts = Vec::new();
            if state.speech_playing {
                acts.push(Act::StopSpeech);
            }
            if state.run_active {
                acts.push(Act::AbortRun);
            }
            if state.question_pending {
                acts.push(Act::DenyQuestion);
            }
            if acts.is_empty() {
                acts.push(Act::Notice("Nothing to cancel.".to_owned()));
            }
            acts
        }
        Control::WhatAreYouDoing => vec![Act::Say(status_sentence(state))],
        Control::UpdateMe => vec![Act::SetProgress(Some(
            state.progress_secs.unwrap_or(state.progress_default_secs),
        ))],
        Control::WorkQuietly => vec![Act::SetProgress(None)],
        Control::UpdateLessOften => {
            let base = state.progress_secs.unwrap_or(state.progress_default_secs);
            vec![Act::SetProgress(Some(
                base.saturating_mul(2).clamp(PROGRESS_MIN_SECS, PROGRESS_MAX_SECS),
            ))]
        }
        Control::EveryMinute => vec![Act::SetProgress(Some(60))],
        Control::Faster if state.speed_quarters < SPEED_MAX => vec![Act::SetSpeed(state.speed_quarters + 1)],
        Control::Faster => vec![Act::Notice(format!(
            "Speed is at its limit, {}.",
            speed_label(SPEED_MAX)
        ))],
        Control::Slower if state.speed_quarters > SPEED_MIN => vec![Act::SetSpeed(state.speed_quarters - 1)],
        Control::Slower => vec![Act::Notice(format!(
            "Speed is at its limit, {}.",
            speed_label(SPEED_MIN)
        ))],
    }
}

struct GateState {
    active: bool,
    aborts: u32,
}

/// The run's active flag and its abort count. An abort lands only on a run that is still active, once.
pub struct RunGate {
    inner: Mutex<GateState>,
}

fn lock(mutex: &Mutex<GateState>) -> impl std::ops::DerefMut<Target = GateState> + '_ {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl Default for RunGate {
    fn default() -> Self {
        Self::new()
    }
}

impl RunGate {
    /// A gate with no run.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(GateState {
                active: false,
                aborts: 0,
            }),
        }
    }

    /// A run starts.
    pub fn begin_run(&self) {
        lock(&self.inner).active = true;
    }

    /// The run ends (by itself or by an abort).
    pub fn end_run(&self) {
        lock(&self.inner).active = false;
    }

    /// Whether a run is active.
    #[must_use]
    pub fn active(&self) -> bool {
        lock(&self.inner).active
    }

    /// Aborts the run if it is still active. `true` when this call aborted it; `false` when no run was left.
    pub fn abort_if_active(&self) -> bool {
        let mut state = lock(&self.inner);
        if state.active {
            state.active = false;
            state.aborts += 1;
            true
        } else {
            false
        }
    }

    /// How many aborts the gate has applied.
    #[must_use]
    pub fn aborts(&self) -> u32 {
        lock(&self.inner).aborts
    }
}
