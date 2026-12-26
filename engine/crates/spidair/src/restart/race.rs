//! Randomised schedules of the restart's pending slot, with `shuttle`: the requests of the restart tool and of `/restart`
//! run the same [`store_once`] the production code runs, on a model-checked lock, and each step that is not a lock is a
//! yield point where the other requests may run. A schedule that breaks the invariant is found by the random search, not
//! hoped for. `SPIDAIR_RACE_SCHEDULES` sets the schedules per test (default 300; the nightly gate sets more).
//!
//! The invariants: a restart is scheduled at most once (a second request that checked the slot before the first stored
//! its restart is refused, and does not overwrite it), and a scheduled restart is handed over exactly once, to whoever
//! takes it.

use shuttle::sync::{Arc, Mutex as ShuttleMutex};
use shuttle::thread;

use super::{Slot, store_once};

/// Schedules per exploration test: `SPIDAIR_RACE_SCHEDULES` when it is a number, else 300.
fn schedules() -> usize {
    std::env::var("SPIDAIR_RACE_SCHEDULES")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(300)
}

impl<T> Slot<T> for ShuttleMutex<T> {
    fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        change(&mut self.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// A request as `Handle::request` runs it: the early check, the preflight (a yield point here, where the other requests
/// run), then the store. Answers whether it stored its restart.
fn request(slot: &ShuttleMutex<Option<usize>>, id: usize) -> bool {
    if slot.update(|current| current.is_some()) {
        return false;
    }
    thread::yield_now();
    store_once(slot, id)
}

/// The shape before the fix (`request` without the store's check): the early check, the preflight, then an unconditional
/// store. Answers whether it stored its restart.
fn naive_request(slot: &ShuttleMutex<Option<usize>>, id: usize) -> bool {
    let empty = slot.update(|current| current.is_none());
    if !empty {
        return false;
    }
    thread::yield_now();
    slot.update(|current| *current = Some(id));
    true
}

/// Joins the requests and answers the ids of those that stored a restart.
fn stored_ids(requests: Vec<thread::JoinHandle<(usize, bool)>>) -> Vec<usize> {
    let mut winners = Vec::new();
    for request in requests {
        let (id, stored) = request.join().expect("a request");
        if stored {
            winners.push(id);
        }
    }
    winners
}

/// Three requests race through their preflights: exactly one stores, and the slot holds that one's restart.
#[test]
fn racing_restart_requests_store_exactly_one() {
    shuttle::check_random(
        || {
            let slot = Arc::new(ShuttleMutex::new(None));
            let mut requests = Vec::new();
            for id in 0..3 {
                let slot = Arc::clone(&slot);
                requests.push(thread::spawn(move || (id, request(&slot, id))));
            }
            let winners = stored_ids(requests);
            assert_eq!(winners.len(), 1, "stored restarts: {winners:?}");
            assert_eq!(slot.update(|current| *current), Some(winners[0]));
        },
        schedules(),
    );
}

/// The shape before the fix: the check before the preflight is the only check, and the store is unconditional. The
/// exploration must find a schedule where two requests store, or the invariant above is not tested at all.
#[test]
#[should_panic(expected = "stored restarts: [")]
fn the_check_before_the_preflight_alone_is_found_by_exploration() {
    shuttle::check_random(
        || {
            let slot = Arc::new(ShuttleMutex::new(None::<usize>));
            let mut requests = Vec::new();
            for id in 0..3 {
                let slot = Arc::clone(&slot);
                requests.push(thread::spawn(move || (id, naive_request(&slot, id))));
            }
            let winners = stored_ids(requests);
            assert_eq!(winners.len(), 1, "stored restarts: {winners:?}");
        },
        schedules(),
    );
}

/// A scheduled restart is taken once: two hand-overs race for it while a request stores, and the restart is either
/// taken by exactly one of them or still pending, never lost and never taken twice.
#[test]
fn a_scheduled_restart_is_handed_over_exactly_once() {
    shuttle::check_random(
        || {
            let slot = Arc::new(ShuttleMutex::new(None::<usize>));
            let writer = {
                let slot = Arc::clone(&slot);
                thread::spawn(move || {
                    thread::yield_now();
                    store_once(&*slot, 7)
                })
            };
            let mut takers = Vec::new();
            for _ in 0..2 {
                let slot = Arc::clone(&slot);
                takers.push(thread::spawn(move || slot.update(Option::take)));
            }
            let stored = writer.join().expect("the request");
            let mut handed: Vec<usize> = Vec::new();
            for taker in takers {
                handed.extend(taker.join().expect("a hand-over"));
            }
            handed.extend(slot.update(Option::take));
            assert_eq!(
                handed.len(),
                usize::from(stored),
                "handed over: {handed:?}, stored: {stored}"
            );
        },
        schedules(),
    );
}
