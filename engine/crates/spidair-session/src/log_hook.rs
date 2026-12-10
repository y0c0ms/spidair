//! The host's log line for the failures the session crate does not return to a caller: a side file that could not be
//! written, an event the saver could not write. The host installs its log once at startup; without one the lines are
//! dropped.

use std::sync::OnceLock;

type LogHook = Box<dyn Fn(&str) + Send + Sync>;

static LOG_HOOK: OnceLock<LogHook> = OnceLock::new();

/// Sets where the session crate's log lines go (the host's `spidair.log`). The first call wins.
pub fn set_log_hook(hook: impl Fn(&str) + Send + Sync + 'static) {
    LOG_HOOK.set(Box::new(hook)).ok();
}

/// Logs `line` through the hook set by [`set_log_hook`], if there is one.
pub(crate) fn log_line(line: &str) {
    if let Some(hook) = LOG_HOOK.get() {
        hook(line);
    }
}
