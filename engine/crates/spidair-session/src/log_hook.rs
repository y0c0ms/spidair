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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn the_host_hook_receives_each_line() {
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned()));
        log_line("session not saved: disk full");
        assert!(
            LINES
                .lock()
                .unwrap()
                .iter()
                .any(|l| l == "session not saved: disk full"),
            "the line reached the host hook"
        );
    }
}
