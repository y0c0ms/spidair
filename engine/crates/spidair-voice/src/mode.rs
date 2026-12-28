//! The listening mode: open mic with barge-in once voice is on, push to talk only when the canceller is not healthy
//! (VM-07, VM-08, VM-53, VM-54, VM-154). `select_mode` is in `types`; this module resolves the setting against it.

use crate::config::ModeSetting;
use crate::types::{AecState, Mode, select_mode};

/// Open mic was asked for while the canceller is not healthy (VM-08).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModeError {
    /// The message the strip shows (VM-08).
    #[error("Open mic needs the echo canceller")]
    OpenMicNeedsCanceller(AecState),
}

/// The mode for a setting and a canceller state.
///
/// # Errors
/// Returns [`ModeError::OpenMicNeedsCanceller`] when open mic is asked for without a healthy canceller (VM-08).
pub fn resolve_mode(setting: ModeSetting, aec: AecState) -> Result<Mode, ModeError> {
    match (setting, aec) {
        (ModeSetting::PushToTalk, _) => Ok(Mode::PushToTalk),
        (ModeSetting::OpenMic, AecState::Ok) => Ok(Mode::OpenMic),
        (ModeSetting::OpenMic, other) => Err(ModeError::OpenMicNeedsCanceller(other)),
        (ModeSetting::Auto, state) => Ok(select_mode(state)),
    }
}
