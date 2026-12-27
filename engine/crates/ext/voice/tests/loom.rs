//! Interleavings of the registry's check-then-act and of a run that ends while a phrase aborts it. Run with
//! `RUSTFLAGS="--cfg loom" cargo test -p ext-voice --test loom`.

#![cfg(feature = "loom")]
#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use std::sync::Arc;

use ext_voice::{PhraseRegistry, RunGate};

#[test]
fn loom_registry_no_two_extensions_win_the_same_phrase() {
    loom::model(|| {
        let phrases = Arc::new(PhraseRegistry::new());
        let a = {
            let phrases = Arc::clone(&phrases);
            loom::thread::spawn(move || phrases.register("ext-a", "restart preview", "d", "c", "").is_ok())
        };
        let b = {
            let phrases = Arc::clone(&phrases);
            loom::thread::spawn(move || phrases.register("ext-b", "restart preview", "d", "c", "").is_ok())
        };
        let wins = usize::from(a.join().unwrap()) + usize::from(b.join().unwrap());
        assert_eq!(wins, 1, "exactly one extension wins the phrase");
    });
}

#[test]
fn loom_a_run_ending_during_a_stop_aborts_at_most_once() {
    loom::model(|| {
        let gate = Arc::new(RunGate::new());
        gate.begin_run();
        let abort = || {
            let gate = Arc::clone(&gate);
            loom::thread::spawn(move || gate.abort_if_active())
        };
        let (first, second) = (abort(), abort());
        let ender = {
            let gate = Arc::clone(&gate);
            loom::thread::spawn(move || gate.end_run())
        };
        let aborted = u32::from(first.join().unwrap()) + u32::from(second.join().unwrap());
        ender.join().unwrap();
        assert!(aborted <= 1, "at most one abort");
        assert_eq!(gate.aborts(), aborted);
        assert!(!gate.active());
    });
}
