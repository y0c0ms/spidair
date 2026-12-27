//! Race model of the barge-in state (design 5.4, 5.2; VM-51, VM-52, VM-57; F15), by randomised schedules (shuttle, as in
//! `race_model.rs`). The audio thread feeds capture frames; the UI thread starts and stops playback. In every schedule:
//! a confirm needs an armed barge-in and playing audio of that generation, no generation is confirmed twice, and the run
//! is never aborted (the barge rule has no action but the confirm).

use std::sync::Arc;

use shuttle::sync::Mutex as ShuttleMutex;
use shuttle::thread;
use spidair_testkit::race;
use spidair_voice::AecState;
use spidair_voice::barge::{Action, Barge, FRAME_MS};

/// The rule and what plays, under one lock, so a confirm is judged against the playback of the same instant.
struct Rig {
    barge: Barge,
    playing: Option<u64>,
    frames: u64,
}

type Shared = Arc<ShuttleMutex<Rig>>;
/// A confirm: its generation, its onset and what played when it was given.
type Log = Arc<ShuttleMutex<Vec<(u64, u64, Option<u64>)>>>;

const FRAMES: u64 = 24;
/// More frames than a confirm needs.
const STOPPED_FRAMES: u64 = 9;

fn lock(rig: &Shared) -> shuttle::sync::MutexGuard<'_, Rig> {
    rig.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The audio thread: voiced frames at 32 ms steps, each under the lock; a confirm is logged.
fn audio(rig: &Shared, log: &Log) {
    for i in 0..FRAMES {
        let mut held = lock(rig);
        let action = held.barge.frame(i * FRAME_MS, true, false);
        held.frames += 1;
        if let Some(Action::Confirm { generation, onset_ms }) = action {
            log.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((generation, onset_ms, held.playing));
        }
    }
}

fn play(rig: &Shared, generation: u64) {
    let mut held = lock(rig);
    held.barge.playback_started(generation);
    held.playing = Some(generation);
}

/// The UI thread: generation 1 plays and is stopped by the barge-in path; frames keep coming with nothing playing; then
/// generation 2 plays.
fn ui(rig: &Shared) {
    play(rig, 1);
    let stopped_at = {
        let mut held = lock(rig);
        held.barge.playback_stopped();
        held.playing = None;
        held.frames
    };
    while lock(rig).frames < (stopped_at + STOPPED_FRAMES).min(FRAMES) {
        thread::yield_now();
    }
    play(rig, 2);
}

fn scenario() {
    let mut rule = Barge::new(true);
    rule.voice_on(0);
    assert!(rule.probe_result(AecState::Ok, 0).is_none());
    let shared: Shared = Arc::new(ShuttleMutex::new(Rig {
        barge: rule,
        playing: None,
        frames: 0,
    }));
    let log: Log = Arc::new(ShuttleMutex::new(Vec::new()));
    let (a_rig, a_log) = (Arc::clone(&shared), Arc::clone(&log));
    let a = thread::spawn(move || audio(&a_rig, &a_log));
    let u_rig = Arc::clone(&shared);
    let u = thread::spawn(move || ui(&u_rig));
    a.join().unwrap_or_else(|_| panic!("the audio thread panicked"));
    u.join().unwrap_or_else(|_| panic!("the UI thread panicked"));

    let confirms = log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(confirms.len() <= 2, "at most one confirm per generation: {confirms:?}");
    let generations: Vec<u64> = confirms.iter().map(|(g, _, _)| *g).collect();
    let mut unique = generations.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        generations.len(),
        "a generation was confirmed twice: {confirms:?}"
    );
    for (generation, onset, playing) in &confirms {
        assert_eq!(
            *playing,
            Some(*generation),
            "a confirm names the generation playing at that moment: {confirms:?}"
        );
        assert!(
            *onset < FRAMES * FRAME_MS,
            "the onset is a frame of the audio thread: {confirms:?}"
        );
    }
}

#[test]
fn race_barge_state_holds_under_random_schedules() {
    race::explore_threads(race::schedules().max(2_000), scenario);
}
