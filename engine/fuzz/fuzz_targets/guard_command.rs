#![no_main]
// Guard command check: any bash command string must classify without a panic or a hang.
use libfuzzer_sys::fuzz_target;
use spidair_guard::{Context, check};
use std::sync::mpsc;
use std::time::Duration;

/// A verdict that takes longer than this is a hang.
const HANG: Duration = Duration::from_secs(5);

fuzz_target!(|data: &[u8]| {
    let command = String::from_utf8_lossy(data).into_owned();
    let cx = Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child: data.first().is_some_and(|b| b % 2 == 1),
    };
    let input = serde_json::json!({ "command": command });
    let (tx, rx) = mpsc::channel();
    // The check runs on a watchdog thread so a hang is reported instead of stalling the fuzzer.
    std::thread::spawn(move || {
        let _ = tx.send(check("bash", &input, &cx));
    });
    match rx.recv_timeout(HANG) {
        Ok(_) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("guard check hung on {command:?}"),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("guard check panicked on {command:?}"),
    }
});
