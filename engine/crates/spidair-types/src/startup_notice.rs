//! The startup notices: the diagnostics of starting the engine that the user must see (a `settings.json` that is not
//! valid JSON, an MCP server that did not load, a token refresh that is off). They are collected while the engine
//! starts; the TUI shows them once it takes the screen, and print, line and rpc modes write them to stderr. Each is
//! logged too.

use std::sync::{Mutex, PoisonError};

use crate::log_line;

/// The notices of the start, in the order given; `None` once they are taken (a line then is only logged).
static NOTICES: Mutex<Option<Vec<String>>> = Mutex::new(Some(Vec::new()));

/// Logs `text` and keeps it for the user, who gets it from [`take_startup_notices`]. A text already kept is not kept
/// twice (a file read by several parts of the start). Once the notices are taken, `text` is only logged.
pub fn startup_notice(text: &str) {
    log_line(text);
    if let Some(notices) = NOTICES.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
        && !notices.iter().any(|kept| kept == text)
    {
        notices.push(text.to_owned());
    }
}

/// The startup notices in the order given. The first call takes them; later calls return nothing.
pub fn take_startup_notices() -> Vec<String> {
    NOTICES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test: the notices are one process-wide list, so the steps of the collection cannot run in parallel tests.
    #[test]
    fn the_notices_are_kept_in_order_once_each_until_taken_then_only_logged() {
        let lines = crate::log_hook::tests::recorded_lines();
        startup_notice("first notice");
        startup_notice("second notice");
        startup_notice("first notice");
        assert_eq!(take_startup_notices(), ["first notice", "second notice"]);
        startup_notice("after the take");
        assert!(take_startup_notices().is_empty(), "a notice after the take is not kept");
        assert!(
            lines.lock().unwrap().iter().any(|l| l == "after the take"),
            "a notice after the take is logged"
        );
    }
}
