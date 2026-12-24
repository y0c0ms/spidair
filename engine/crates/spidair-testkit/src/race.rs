//! Randomised schedules of production code, with `shuttle` (`docs/engine/design/race-testing.md`).
//!
//! A race test runs the production code itself, not a copy of it: the tasks of the test are tasks of shuttle's executor,
//! which decides at every scheduling point which one goes on. Three things make engine code run there, all of them compiled
//! into the unit tests of a crate only:
//!
//! - [`before_lock`] in front of each lock of a `std::sync::Mutex` that is a protocol's state: the other tasks may run
//!   before it, as they may on another thread. A lock that is held while another one of these is taken needs it too: all
//!   tasks share one thread, and a plain `lock` that meets a task which waits elsewhere with the guard blocks it for good
//!   (the test hangs, with every thread asleep);
//! - [`spawn`] in place of `tokio::spawn`, where the code under test starts a task;
//! - the channels, semaphores and locks of `tokio::sync` need nothing: they run on any executor. A step inside one of them
//!   is no scheduling point (their own correctness is tokio's business), an `await` that has to wait is.
//!
//! The clock stands still: a timer that is waited for never fires, so what is found does not depend on the machine, and a
//! limit such as "at most 2 s" is never what ends a wait. A task that waits for ever is reported as a deadlock.
//!
//! Outside an exploration all of it is off, so the other tests of the crate are not touched.

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, TryLockError};

use shuttle::rand::Rng as _;
use tokio::runtime::{Builder, Runtime};

/// Schedules per exploration: `SPIDAIR_RACE_SCHEDULES` when it is a number (`gate.sh race` sets 20,000), else 300.
pub fn schedules() -> usize {
    std::env::var("SPIDAIR_RACE_SCHEDULES")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(300)
}

/// Whether the caller runs inside an exploration.
pub fn exploring() -> bool {
    shuttle::current::try_get_current_task().is_some()
}

/// A scheduling point: any other task may run here.
pub fn point() {
    if exploring() && !std::thread::panicking() {
        // A load of shuttle's own atomic is a scheduling point and nothing else.
        shuttle::sync::atomic::AtomicBool::new(false).load(std::sync::atomic::Ordering::SeqCst);
    }
}

/// To call right before `lock` is locked: a scheduling point, then a wait until no other task holds it.
pub fn before_lock<T: ?Sized>(lock: &Mutex<T>) {
    if !exploring() || std::thread::panicking() {
        return;
    }
    point();
    while matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
        shuttle::thread::yield_now();
    }
}

/// Waits a moment: every other task may run, any number of steps, before the caller goes on.
pub async fn pause() {
    shuttle::future::yield_now().await;
}

/// Waits for some time, another one in each schedule: up to `most` [`pause`]s. For what may come at any moment of something
/// long, which a task that goes on at once nearly always meets at its start.
pub async fn some_time(most: usize) {
    let pauses = shuttle::rand::thread_rng().gen_range(0..=most);
    for _ in 0..pauses {
        pause().await;
    }
}

/// Gives the tasks nobody waits for the time to do what they still have to (many pauses: it is a chance, not a proof).
pub async fn quiet() {
    for _ in 0..50 {
        pause().await;
    }
}

/// Starts `task` on the exploration's executor.
///
/// # Panics
/// Outside an exploration.
pub fn spawn<T: Send + 'static>(task: impl Future<Output = T> + Send + 'static) -> shuttle::future::JoinHandle<T> {
    shuttle::future::spawn(task)
}

/// Runs `test` under [`schedules`] schedules: half of them switch the task at random at every point, the other half (PCT)
/// keep to an order of the tasks and change it at three random points, which finds what needs one task held back for long. A
/// failing schedule is printed, and [`replay`] runs it again.
///
/// # Panics
/// When the test fails, or its tasks wait for each other, under one of them.
pub fn explore<F: Future<Output = ()> + 'static>(test: impl Fn() -> F + Send + Sync + 'static) {
    explore_many(schedules(), test);
}

/// [`explore`] for a shape that is known to be wrong (a `should_panic` test). It stops at the first schedule that fails, so it
/// has [`TO_FIND`] of them: a shape that fails rarely is found on every run, and one that is not found is no luck.
///
/// # Panics
/// As [`explore`]; it is expected to.
pub fn find<F: Future<Output = ()> + 'static>(test: impl Fn() -> F + Send + Sync + 'static) {
    explore_many(TO_FIND, test);
}

/// The schedules of [`find`].
const TO_FIND: usize = 40_000;

fn explore_many<F: Future<Output = ()> + 'static>(schedules: usize, test: impl Fn() -> F + Send + Sync + 'static) {
    let half = schedules.div_ceil(2);
    let test = Arc::new(test);
    let ordered = Arc::clone(&test);
    with_still_clock(|| {
        shuttle::check_random(move || shuttle::future::block_on(test()), half);
        shuttle::check_pct(move || shuttle::future::block_on(ordered()), half, 3);
    });
}

/// Runs `test` under every schedule there is: for a state small enough to end, in which no lock is held while another is
/// taken (a task that waits in [`before_lock`] spins, and one schedule is that it spins for ever).
///
/// # Panics
/// As [`explore`].
pub fn explore_all<F: Future<Output = ()> + 'static>(test: impl Fn() -> F + Send + Sync + 'static) {
    with_still_clock(|| shuttle::check_dfs(move || shuttle::future::block_on(test()), None));
}

/// Runs `test` under the one `schedule` a failed exploration printed.
///
/// # Panics
/// When the test fails, or the code has changed so that the schedule does not fit it any more (record it again then).
pub fn replay<F: Future<Output = ()> + 'static>(schedule: &str, test: impl Fn() -> F + Send + Sync + 'static) {
    with_still_clock(|| shuttle::replay(move || shuttle::future::block_on(test()), schedule));
}

/// Runs `explore` where timers can be made but none fires: in a runtime that nothing drives. It is never dropped: its end
/// would wake the timers a failed schedule left behind, on an executor that is gone.
fn with_still_clock(explore: impl FnOnce()) {
    static CLOCK: OnceLock<Runtime> = OnceLock::new();
    let clock = CLOCK.get_or_init(|| match Builder::new_current_thread().enable_time().build() {
        Ok(clock) => clock,
        Err(e) => panic!("no runtime for the exploration's clock: {e}"),
    });
    let _still = clock.enter();
    explore();
}

#[cfg(test)]
mod tests {
    use std::sync::PoisonError;
    use std::time::Duration;

    use super::*;

    fn add(count: &Mutex<u32>) {
        let read = || *count.lock().unwrap_or_else(PoisonError::into_inner);
        before_lock(count);
        let seen = read();
        before_lock(count);
        *count.lock().unwrap_or_else(PoisonError::into_inner) = seen + 1;
    }

    /// The lost update of a read and a write in two lock sections.
    async fn two_adds() {
        let count = Arc::new(Mutex::new(0));
        let other = Arc::clone(&count);
        let task = spawn(async move { add(&other) });
        add(&count);
        task.await.expect("the other task");
        assert_eq!(
            *count.lock().unwrap_or_else(PoisonError::into_inner),
            2,
            "an update was lost"
        );
    }

    #[test]
    #[should_panic(expected = "an update was lost")]
    fn a_step_before_a_std_lock_lets_the_other_tasks_in() {
        explore_all(two_adds);
    }

    #[test]
    #[should_panic(expected = "deadlock")]
    fn a_wait_that_nothing_ends_is_a_deadlock_and_no_timer_ends_it() {
        explore(|| async {
            let (_held, never) = tokio::sync::oneshot::channel::<()>();
            let _ = tokio::time::timeout(Duration::from_millis(1), never).await;
        });
    }

    #[test]
    fn outside_an_exploration_the_seams_do_nothing() {
        let lock = Mutex::new(());
        let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
        before_lock(&lock);
        point();
        assert!(!exploring());
    }
}
