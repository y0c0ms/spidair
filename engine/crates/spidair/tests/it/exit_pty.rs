//! The end of the interactive engine: at once and with its own code, also when its terminal is gone.
#![cfg(target_os = "linux")]

use std::io::Read as _;
use std::time::{Duration, Instant};

use crate::interactive_pty::{Harness, MODEL};

/// The exit handlers of the C libraries take the crypto library's locks down; a thread that opened a TLS connection at that
/// moment ended the engine with SIGABRT. The loader logs each library it finishes, which only a run of the handlers does.
#[test]
fn the_engine_ends_without_the_exit_handlers_of_its_libraries() {
    if std::env::var_os("LLVM_PROFILE_FILE").is_some() {
        return; // a coverage build needs them: one writes its counts
    }
    let h = Harness::new(vec![]);
    let trace = h.agent.join("loader");
    let mut term = h.spawn_with(
        &[],
        &[("LD_DEBUG", "files"), ("LD_DEBUG_OUTPUT", trace.to_str().unwrap())],
    );
    term.wait_for(MODEL);
    let log = trace.with_extension(term.pid().unwrap().to_string());
    term.quit();
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("calling init"), "the loader wrote its log");
    assert!(!log.contains("calling fini"), "the exit handlers ran");
}

/// A terminal window that is closed: the engine ends with the code of the hang-up, or 1 when the dead screen is noticed first. It
/// used to panic while it reported, on the terminal that was gone, that the cursor could not be shown; a second panic in that
/// report was an abort.
#[test]
fn a_closed_terminal_ends_the_engine_without_a_crash() {
    let h = Harness::new(vec![]);
    let (mut child, master) = h.spawn_bare();
    let mut output = master.try_clone_reader().unwrap();
    let (mut seen, mut buf) = (Vec::new(), [0u8; 4096]);
    while !String::from_utf8_lossy(&seen).contains(MODEL) {
        let n = output.read(&mut buf).unwrap();
        seen.extend_from_slice(&buf[..n]);
    }
    drop(output);
    drop(master);
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "still running");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.signal(), None);
    assert!([1, 129].contains(&status.exit_code()), "{status:?}");
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panic in thread"), "{log}");
}
