//! Race model of the barge-in state (design 5.4, 5.2; VM-51, VM-52, VM-57; F15), by randomised schedules (shuttle, as in
//! `race_model.rs`). The audio thread feeds capture frames; the UI thread starts and stops playback. In every schedule:
//! a confirm needs an armed barge-in and playing audio of that generation, no generation is confirmed twice, and the run
//! is never aborted (the barge rule has no action but the confirm).

use std::sync::Arc;

use shuttle::sync::Mutex as ShuttleMutex;
use shuttle::thread;
use spidair_voice::AecState;
use spidair_voice::barge::{Action, Barge, FRAME_MS};

type Shared = Arc<ShuttleMutex<Barge>>;

/// The audio thread: voiced frames at 32 ms steps, each under the lock; a confirm is logged with its generation.
fn audio(barge: &Shared, log: &Arc<ShuttleMutex<Vec<(u64, u64)>>>) {
    for i in 0..24u64 {
        let action = barge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .frame(i * FRAME_MS, true, false);
        if let Some(Action::Confirm { generation, onset_ms }) = action {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((generation, onset_ms));
        }
    }
}

/// The UI thread: generation 1 plays, is stopped by the barge-in path, and generation 2 plays after it.
fn ui(barge: &Shared) {
    barge
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .playback_started(1);
    barge
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .playback_stopped();
    barge
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .playback_started(2);
}

fn scenario() {
    let mut rule = Barge::new(true);
    rule.voice_on(0);
    assert!(rule.probe_result(AecState::Ok, 0).is_none());
    let shared: Shared = Arc::new(ShuttleMutex::new(rule));
    let log = Arc::new(ShuttleMutex::new(Vec::<(u64, u64)>::new()));
    let (a_barge, a_log) = (Arc::clone(&shared), Arc::clone(&log));
    let a = thread::spawn(move || audio(&a_barge, &a_log));
    let u_barge = Arc::clone(&shared);
    let u = thread::spawn(move || ui(&u_barge));
    a.join().unwrap_or_else(|_| panic!("the audio thread panicked"));
    u.join().unwrap_or_else(|_| panic!("the UI thread panicked"));

    let confirms = log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(confirms.len() <= 2, "at most one confirm per generation: {confirms:?}");
    let generations: Vec<u64> = confirms.iter().map(|(g, _)| *g).collect();
    let mut unique = generations.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        generations.len(),
        "a generation was confirmed twice: {confirms:?}"
    );
    for (generation, onset) in &confirms {
        assert!(
            *generation == 1 || *generation == 2,
            "a confirm names a generation that played: {confirms:?}"
        );
        assert!(
            *onset < 24 * FRAME_MS,
            "the onset is a frame of the audio thread: {confirms:?}"
        );
    }
}

fn schedules() -> usize {
    std::env::var("SPIDAIR_VOICE_SCHEDULES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000)
}

#[test]
fn race_barge_state_holds_under_random_schedules() {
    shuttle::check_random(scenario, schedules());
}
