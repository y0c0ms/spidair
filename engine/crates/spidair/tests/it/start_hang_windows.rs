//! A start on Windows that meets a share whose host is gone, in a `ConPTY` (issue #108: the engine hung before the first frame
//! on a machine with mapped network drives). The share is one on 192.0.2.1, an address no host has (RFC 5737), or the one
//! `SPIDAIR_TEST_DEAD_SHARE` names: a drive letter mapped to such a share, for a run by hand.

#![cfg(windows)]

use std::time::{Duration, Instant};

use serde_json::json;

use crate::interactive_pty::{Harness, MODEL};

/// The picture comes this fast whatever holds the start.
const PICTURE: Duration = Duration::from_secs(15);

fn share(below: &str) -> String {
    let root = std::env::var("SPIDAIR_TEST_DEAD_SHARE").unwrap_or_else(|_| r"\\192.0.2.1\share".to_owned());
    format!(r"{}\{below}", root.trim_end_matches('\\'))
}

#[test]
fn a_pin_on_a_share_without_a_host_does_not_hold_the_app() {
    let h = Harness::new(vec![]);
    let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL,
        "files": {"pins": [share("notes")]}});
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
    let mut term = h.spawn(&[]);
    term.wait_within(MODEL, PICTURE);
    term.quit();
}

#[test]
fn a_home_folder_on_a_share_without_a_host_is_named_and_the_start_can_be_ended() {
    let home = share("me");
    let h = Harness::new(vec![]);
    // Not USERPROFILE: the pty crate asks for that folder itself before it starts the engine.
    let mut term = h.spawn_with(&[], &[("HOME", &home)]);
    let begun = Instant::now();
    while !term.log_text().contains("waiting for the home folder") {
        // A network that refuses the address answers soon: there is nothing to wait for.
        if term.screen().contains(MODEL) {
            eprintln!("skipped: {home} answers here");
            return;
        }
        assert!(begun.elapsed() < PICTURE, "{}\n{}", term.screen(), term.log_text());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        term.screen().contains("Waiting for the home folder"),
        "{}",
        term.screen()
    );
    term.send(b"\x03");
    while term.is_running() {
        assert!(
            begun.elapsed() < PICTURE * 2,
            "ctrl+c did not end it:\n{}",
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
