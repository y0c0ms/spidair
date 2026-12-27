//! The library crates' log lines: `spidair.log`, through the sink the host sets at startup. A library crate that cannot
//! return an error to its caller and must not write to the terminal (the TUI owns it) logs here. Without a sink, or when
//! the host has none, the lines are dropped.

use std::sync::OnceLock;

type LogHook = Box<dyn Fn(&str) + Send + Sync>;

static LOG_HOOK: OnceLock<LogHook> = OnceLock::new();

/// Sets where the library crates' log lines go (the host's `spidair.log`). The first call wins.
pub fn set_log_hook(hook: impl Fn(&str) + Send + Sync + 'static) {
    LOG_HOOK.set(Box::new(hook)).ok();
}

/// Logs `line` through the hook set by [`set_log_hook`], if there is one. The host adds the `spidair:` prefix.
pub fn log_line(line: &str) {
    if let Some(hook) = LOG_HOOK.get() {
        hook(line);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Sets the crate's one test hook (the process has one) and gives the lines it has received.
    pub(crate) fn recorded_lines() -> &'static Mutex<Vec<String>> {
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned()));
        &LINES
    }

    #[test]
    fn the_host_hook_receives_each_line() {
        let lines = recorded_lines();
        log_line("session not saved: disk full");
        assert!(
            lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l == "session not saved: disk full"),
            "the line reached the host hook"
        );
    }
}
