//! Randomised schedules of `/loop` and the switch to another session, with `shuttle` (see `spidair_testkit::race`): the
//! round of a loop that is about to be sent, and the operator's `/new`. The loop's state, its pause and
//! [`start_if_current`] are the production ones; the agent is a list of the sessions its runs go to.

use std::sync::Arc;

use spidair_testkit::race;

use super::*;

/// The session in place, and the session each run in progress was started in.
struct Host {
    looping: Mutex<Loop>,
    session: Mutex<u32>,
    runs: Mutex<Vec<u32>>,
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    race::before_lock(state);
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A round that was decided for this session is sent while the operator opens another one, as `Controls::new_session` does:
/// the loop is paused, the run in progress ends, the session changes. No round of the loop runs in the new session.
async fn a_round_during_a_switch(send: fn(&Host, u64)) {
    let host = Arc::new(Host {
        looping: Mutex::new(Loop::new(&serde_json::Value::Null)),
        session: Mutex::new(1),
        runs: Mutex::new(Vec::new()),
    });
    lock(&host.looping).command("", 0.0);
    let decided = lock(&host.looping).0.generation;
    let sending = Arc::clone(&host);
    let round = race::spawn(async move { send(&sending, decided) });
    lock(&host.looping).pause(SESSION_LEFT);
    locked(&host.runs).clear();
    *locked(&host.session) = 2;
    round.await.expect("the round");
    assert!(
        locked(&host.runs).is_empty(),
        "a round of the loop was sent after the switch"
    );
}

fn start(host: &Host) {
    let session = *locked(&host.session);
    locked(&host.runs).push(session);
}

#[test]
fn no_round_is_sent_into_another_session() {
    race::explore(|| a_round_during_a_switch(|host, decided| start_if_current(&host.looping, decided, || start(host))));
}

/// The check as it was: the round is sent some time after it.
#[test]
#[should_panic(expected = "a round of the loop was sent after the switch")]
fn a_round_sent_after_its_check_is_found_by_exploration() {
    race::find(|| {
        a_round_during_a_switch(|host, decided| {
            if lock(&host.looping).0.generation == decided {
                start(host);
            }
        })
    });
}
