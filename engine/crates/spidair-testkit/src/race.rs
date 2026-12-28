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
//!
//! The schedules are random but the same ones in every run: [`seed`] is fixed, so the merge gate fails for the change it
//! checks and not by luck. The nightly job gives another seed each night, and [`FINDINGS`], where a schedule that fails is saved.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, TryLockError};

use shuttle::rand::Rng as _;
use shuttle::scheduler::{PctScheduler, RandomScheduler, Scheduler, UncontrolledNondeterminismCheckScheduler};
use shuttle::{Config, FailurePersistence, Runner};
use tokio::runtime::{Builder, Runtime};

/// The seed of the schedules when `SPIDAIR_RACE_SEED` gives none. Any number does.
const SEED: u64 = 20_261_224;

/// The variable that names the folder a failing schedule of [`explore`] is saved in, under the name of its test.
const FINDINGS: &str = "SPIDAIR_RACE_FINDINGS";

/// The variable that, when it is set, makes each schedule run twice: a test whose second run differs depends on something the seed does not
/// decide (the order of a `HashMap`, a `select!` that is not `biased`), and fails.
const TWICE: &str = "SPIDAIR_RACE_TWICE";

/// The seed every exploration starts from: `SPIDAIR_RACE_SEED` when it is set, else a fixed one. A value that is no
/// number panics: a typo in the nightly run would else explore the fixed seed again, and nobody would hear of it.
pub fn seed() -> u64 {
    seed_from(std::env::var("SPIDAIR_RACE_SEED").ok())
}

fn seed_from(given: Option<String>) -> u64 {
    let Some(given) = given else {
        return SEED;
    };
    given
        .parse()
        .unwrap_or_else(|e| panic!("SPIDAIR_RACE_SEED={given:?} is not a number: {e}"))
}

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

/// A random number of the schedule: for a name that is made up, so that the same schedule makes up the same one.
pub fn number() -> u32 {
    shuttle::rand::thread_rng().r#gen()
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
/// failing schedule is printed with its seed (or saved, see [`FINDINGS`]), and [`replay`] runs it again. A test that is
/// expected to fail uses [`find`]: its failure here would be saved as a finding.
///
/// # Panics
/// When the test fails, or its tasks wait for each other, under one of them.
pub fn explore<F: Future<Output = ()> + 'static>(test: impl Fn() -> F + Send + Sync + 'static) {
    explore_many(&Exploration::new(schedules()), test);
}

/// [`explore`] for a shape that is known to be wrong (a `should_panic` test). It stops at the first schedule that fails, so it
/// has [`TO_FIND`] of them: a shape that fails rarely is found on every run, and one that is not found is no luck.
///
/// # Panics
/// As [`explore`]; it is expected to.
pub fn find<F: Future<Output = ()> + 'static>(test: impl Fn() -> F + Send + Sync + 'static) {
    explore_many(&Exploration::expected(TO_FIND), test);
}

/// The schedules of [`find`].
const TO_FIND: usize = 40_000;

fn explore_many<F: Future<Output = ()> + 'static>(run: &Exploration, test: impl Fn() -> F + Send + Sync + 'static) {
    let half = run.schedules.div_ceil(2);
    let test = Arc::new(test);
    let ordered = Arc::clone(&test);
    with_still_clock(|| {
        run.check(RandomScheduler::new_from_seed(run.seed, half), move || {
            shuttle::future::block_on(test());
        });
        run.check(PctScheduler::new_from_seed(run.seed, 3, half), move || {
            shuttle::future::block_on(ordered());
        });
    });
}

/// [`explore`] for a test of shuttle's own threads and locks (a model of a protocol), under `schedules` random schedules.
///
/// # Panics
/// As [`explore`].
pub fn explore_threads(schedules: usize, test: impl Fn() + Send + Sync + 'static) {
    let run = Exploration::new(schedules);
    run.check(RandomScheduler::new_from_seed(run.seed, schedules), test);
}

/// [`find`] for a test of shuttle's own threads and locks.
///
/// # Panics
/// As [`explore`]; it is expected to.
pub fn find_threads(test: impl Fn() + Send + Sync + 'static) {
    let run = Exploration::expected(TO_FIND);
    run.check(RandomScheduler::new_from_seed(run.seed, run.schedules), test);
}

/// One exploration: what makes it the same one again, and where its failure goes.
struct Exploration {
    seed: u64,
    schedules: usize,
    /// The folder of this test's findings; `None` when they are only printed.
    findings: Option<PathBuf>,
    /// Whether each schedule runs twice (see [`TWICE`]).
    twice: bool,
}

impl Exploration {
    fn new(schedules: usize) -> Self {
        Self {
            findings: std::env::var_os(FINDINGS).map(|root| findings_of_this_test(Path::new(&root))),
            twice: std::env::var_os(TWICE).is_some(),
            ..Self::expected(schedules)
        }
    }

    /// The exploration of a shape known to be wrong: that it fails is no finding.
    fn expected(schedules: usize) -> Self {
        Self {
            seed: seed(),
            schedules,
            findings: None,
            twice: false,
        }
    }

    fn check<S: Scheduler + 'static>(&self, scheduler: S, test: impl Fn() + Send + Sync + 'static) {
        let mut config = Config::new();
        if let Some(folder) = &self.findings {
            // A folder that cannot be made: shuttle prints the schedule then.
            let _ = std::fs::create_dir_all(folder);
            config.failure_persistence = FailurePersistence::File(Some(folder.clone()));
        }
        if self.twice {
            Runner::new(UncontrolledNondeterminismCheckScheduler::new(scheduler), config).run(test);
        } else {
            Runner::new(scheduler, config).run(test);
        }
    }
}

impl Drop for Exploration {
    /// Says how to run a failed exploration again; the schedule itself is shuttle's to print or save.
    #[expect(clippy::print_stderr, reason = "the output of a failed test, beside shuttle's own")]
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let again = format!(
            "SPIDAIR_RACE_SEED={} SPIDAIR_RACE_SCHEDULES={}",
            self.seed, self.schedules
        );
        eprintln!("the same schedules again: {again}");
        if let Some(folder) = &self.findings {
            let _ = std::fs::write(folder.join("again.txt"), format!("{again}\n"));
        }
    }
}

/// The folder under `root` for the findings of the test that runs on this thread: its binary and its name, without the `:`
/// no artifact may have in a name.
fn findings_of_this_test(root: &Path) -> PathBuf {
    let binary = std::env::var("NEXTEST_BINARY_ID").or_else(|_| std::env::var("CARGO_PKG_NAME"));
    let thread = std::thread::current();
    let name = format!("{} {}", binary.unwrap_or_default(), thread.name().unwrap_or("unnamed"));
    root.join(name.trim().replace("::", ".").replace(' ', "--"))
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
        find(|| async {
            let (_held, never) = tokio::sync::oneshot::channel::<()>();
            let _ = tokio::time::timeout(Duration::from_millis(1), never).await;
        });
    }

    /// What an exploration saw: the random number each of its schedules drew.
    fn drawn() -> Vec<u32> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        explore_threads(20, move || {
            log.lock().unwrap_or_else(PoisonError::into_inner).push(number());
        });
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.clone()
    }

    #[test]
    fn two_explorations_run_the_same_schedules_and_not_one_schedule_only() {
        let first = drawn();
        assert_eq!(first, drawn());
        // Twice as many when each schedule runs twice (see [`TWICE`]).
        assert!(first.len() >= 20, "{first:?}");
        assert!(first.iter().any(|number| *number != first[0]), "{first:?}");
    }

    #[test]
    fn the_seed_is_fixed_when_the_environment_gives_none() {
        // The nightly run gives one: then it is that one.
        let given = std::env::var("SPIDAIR_RACE_SEED").map(|seed| seed.parse::<u64>().expect("a number"));
        assert_eq!(seed(), given.unwrap_or(20_261_224));
    }

    #[test]
    #[should_panic(expected = "SPIDAIR_RACE_SEED=\"2026x\" is not a number")]
    fn a_seed_that_is_no_number_is_said() {
        assert_eq!(seed_from(None), 20_261_224);
        assert_eq!(seed_from(Some("7".into())), 7);
        seed_from(Some("2026x".into()));
    }

    #[test]
    #[should_panic(expected = "an update was lost")]
    fn a_wrong_shape_of_threads_is_found() {
        find_threads(|| {
            let count = Arc::new(shuttle::sync::Mutex::new(0));
            let add = |count: &shuttle::sync::Mutex<u32>| {
                let seen = *count.lock().unwrap_or_else(PoisonError::into_inner);
                *count.lock().unwrap_or_else(PoisonError::into_inner) = seen + 1;
            };
            let other = Arc::clone(&count);
            let task = shuttle::thread::spawn(move || add(&other));
            add(&count);
            task.join().expect("the other thread");
            assert_eq!(
                *count.lock().unwrap_or_else(PoisonError::into_inner),
                2,
                "an update was lost"
            );
        });
    }

    async fn pauses(count: usize) {
        let other = spawn(async {
            pause().await;
            pause().await;
        });
        for _ in 0..count {
            pause().await;
        }
        other.await.expect("the other task");
    }

    /// Explores a test that pauses once more in every second run, which no schedule decides.
    fn explore_undecided(twice: bool) {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut run = Exploration::expected(20);
        run.twice = twice;
        explore_many(&run, move || {
            pauses(1 + runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 2)
        });
    }

    #[test]
    #[should_panic(expected = "possible nondeterminism")]
    fn a_test_the_seed_does_not_decide_is_found_when_each_schedule_runs_twice() {
        explore_undecided(false);
        explore_undecided(true);
    }

    #[test]
    fn a_finding_is_saved_under_its_test_with_the_way_to_run_it_again() {
        let root = std::env::temp_dir().join(format!("race-findings-{}", std::process::id()));
        let run = Exploration {
            findings: Some(findings_of_this_test(&root)),
            ..Exploration::new(20)
        };
        let folder = run.findings.clone().expect("a folder");
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || explore_many(&run, two_adds)));
        assert!(failed.is_err(), "the exploration found nothing");
        let again = std::fs::read_to_string(folder.join("again.txt")).expect("again.txt");
        let name = folder
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a name")
            .to_owned();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            again,
            format!("SPIDAIR_RACE_SEED={} SPIDAIR_RACE_SCHEDULES=20\n", seed())
        );
        assert!(
            name.ends_with("a_finding_is_saved_under_its_test_with_the_way_to_run_it_again") && !name.contains(':'),
            "{name}"
        );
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
