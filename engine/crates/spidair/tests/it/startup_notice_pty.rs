//! A `settings.json` that is not valid JSON at startup (a power cut while it was written): the engine starts on the
//! defaults, the reasons are notices on the TUI's screen, and the approvals are `ask` (the strictest mode). Nothing is
//! written to the terminal before the TUI takes it (the start's notices used to be printed there). The file is left as
//! it is. Unix only (pseudo-terminals).

#![cfg(unix)]

use crate::interactive_pty::Harness;

/// The file as a power cut leaves it: the object is not closed.
const BROKEN: &str = "{\"defaultProvider\": \"anth";
/// The start of the notice's text, on the screen and in `spidair.log`.
const NOTICE: &str = "ignoring settings.json, using defaults";
/// The approval notice: the file's approvals are the strictest mode until it is fixed.
const APPROVAL_NOTICE: &str = "settings.json could not be read: approvals fall back to ask until it is fixed";
/// The escape sequence that opens the alternate screen: the TUI owns the terminal from here on.
const ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049h";

#[test]
fn a_broken_settings_json_shows_a_notice_and_nothing_raw() {
    let h = Harness::new(vec![]);
    std::fs::write(h.agent.join("settings.json"), BROKEN).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_for(NOTICE);
    term.wait_for(APPROVAL_NOTICE);
    let raw = term.raw().into_bytes();
    let position = raw
        .windows(ALTERNATE_SCREEN.len())
        .position(|w| w == ALTERNATE_SCREEN)
        .expect("the TUI takes the alternate screen");
    let before_screen = String::from_utf8_lossy(&raw[..position]);
    assert!(
        !before_screen.contains("settings.json"),
        "the notice is written to the terminal before the TUI takes it:\n{before_screen}"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(log.contains(NOTICE), "the notice is logged too:\n{log}");
    assert!(
        log.contains(APPROVAL_NOTICE),
        "the approval notice is logged too:\n{log}"
    );
    assert_eq!(
        std::fs::read_to_string(h.agent.join("settings.json")).unwrap(),
        BROKEN,
        "the file is left as it is"
    );
    term.quit();
}
