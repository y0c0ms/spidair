//! omp's `loop.mode` and `loop.conditionTimeoutMs`: what happens between rounds, and how long one condition command
//! may run before it counts as broken.

use serde_json::Value;

/// The default of [`Settings::condition_timeout_ms`] (omp's `loop.conditionTimeoutMs`: 30 seconds).
const DEFAULT_CONDITION_TIMEOUT_MS: u64 = 30_000;

/// What happens between rounds (omp's `loop.mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// Re-submit the loop prompt (the default).
    #[default]
    Prompt,
    /// Compact the conversation first.
    Compact,
}

/// The `loop` block of settings.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// What happens between rounds.
    pub mode: Mode,
    /// How long one condition command may run, in milliseconds (`0` waits indefinitely).
    pub condition_timeout_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Prompt,
            condition_timeout_ms: DEFAULT_CONDITION_TIMEOUT_MS,
        }
    }
}

impl Settings {
    /// Reads `{"mode": "compact", "conditionTimeoutMs": 5000}`; a missing or malformed field keeps the default.
    ///
    /// omp also has a `reset` mode (start a new session). This engine has no such round, so `"reset"` reads as the
    /// default [`Mode::Prompt`] rather than failing the whole block.
    pub fn from_json(value: &Value) -> Self {
        let mut settings = Self::default();
        if let Some(mode) = value.get("mode").and_then(Value::as_str) {
            settings.mode = match mode {
                "compact" => Mode::Compact,
                "prompt" => Mode::Prompt,
                _ => settings.mode,
            };
        }
        if let Some(timeout) = value.get("conditionTimeoutMs").and_then(Value::as_u64) {
            settings.condition_timeout_ms = timeout;
        }
        settings
    }
}
