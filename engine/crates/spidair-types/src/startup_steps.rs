//! What a start waits for, by name, and the watchdog that says so when it takes too long.
//!
//! A start that hangs shows nothing and logs nothing, so nobody can tell which call it is stuck in (issue #108: a network
//! drive that does not answer). Every call before the first frame that can wait for something outside this process (a file
//! system, a program, the network) runs inside a [`waiting`] step. The watchdog ([`watch_slow`]) is a thread of its own, so it
//! works when the main thread or the UI thread is the one that is stuck. It reports a step that runs for [`SLOW`] and again at
//! [`VERY_SLOW`], and the time it took once it is over. A part of the start with no step of its own is reported by the last
//! [`mark`](crate::startup_mark) before it.
//!
//! What the start can do without runs [`within`] a limit, or behind the first frame ([`behind`]).

use std::sync::mpsc::channel;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// A step that runs this long is reported.
pub const SLOW: Duration = Duration::from_secs(5);
/// A step that still runs after this long is reported a second time, the last one.
pub const VERY_SLOW: Duration = Duration::from_secs(30);
/// How often the watchdog looks.
const LOOK: Duration = Duration::from_millis(250);

static STEPS: Mutex<Steps> = Mutex::new(Steps::new());

fn steps() -> MutexGuard<'static, Steps> {
    STEPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One step that runs. It ends when this is dropped.
#[must_use = "the step ends when this is dropped"]
#[derive(Debug)]
pub struct Step(u64);

impl Drop for Step {
    fn drop(&mut self) {
        steps().end(self.0, Instant::now());
    }
}

/// The start waits from now on for `what`, until the result is dropped. `what` completes "waiting for ...": it names the thing
/// and the path, the program or the host.
pub fn waiting(what: impl Into<String>) -> Step {
    Step(steps().begin(what.into(), true, Instant::now()))
}

/// As [`waiting`], for something that runs behind the first frame: the watchdog reports it too, but the start does not wait
/// for it, so the loading screen does not name it.
pub fn behind(what: impl Into<String>) -> Step {
    Step(steps().begin(what.into(), false, Instant::now()))
}

/// What the start waits for now and for how long already: the newest step that is not over. `None` when no step runs.
pub fn waited_for() -> Option<(String, Duration)> {
    steps().waited_for(Instant::now())
}

/// Runs `f` on a thread of its own and waits at most `limit` for it. `None`, and a line in the log, when it has not answered by
/// then: the thread is left to its call, which nothing can end. `what` is named as in [`waiting`].
pub fn within<T: Send + 'static>(
    limit: Duration,
    what: impl Into<String>,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let what = what.into();
    let step = waiting(what.clone());
    let (tx, rx) = channel();
    let asked = thread::Builder::new().name("spidair-probe".into()).spawn(move || {
        tx.send(f()).ok();
    });
    let answer = asked.ok().and_then(|_| rx.recv_timeout(limit).ok());
    if answer.is_none() {
        steps().give_up(step.0);
        no_answer(&what, limit);
    }
    answer
}

/// Logs that `what` has not answered within `limit` and the start goes on without it.
pub fn no_answer(what: &str, limit: Duration) {
    crate::log_line(&format!(
        "start: no answer from {what} within {}; going on without it",
        seconds(limit)
    ));
}

/// The first frame is on the screen, or the mode that has none is ready: the start is over. The watchdog ends once the steps
/// behind it are over too.
pub fn started() {
    steps().over = true;
}

/// The watchdog says nothing until the result is dropped: the start waits for the user's answer, not for a machine.
#[must_use = "the watchdog goes on when this is dropped"]
#[derive(Debug)]
pub struct Asking(());

impl Drop for Asking {
    fn drop(&mut self) {
        steps().answered(Instant::now());
    }
}

/// See [`Asking`].
pub fn asking() -> Asking {
    steps().asking += 1;
    Asking(())
}

pub(crate) fn marked(step: &str) {
    steps().marked(step, Instant::now());
}

/// Starts the watchdog. `report` gets each line, on a thread of the watchdog: it may be slow, but one that never returns (a log
/// on the share that is gone) holds only its own line.
pub fn watch_slow(report: impl Fn(&str) + Send + Sync + 'static) {
    steps().marked("process start", Instant::now());
    let report = std::sync::Arc::new(report);
    let look = move || {
        loop {
            let (lines, over) = steps().look(Instant::now());
            for line in lines {
                let report = std::sync::Arc::clone(&report);
                thread::Builder::new()
                    .name("spidair-watchdog-line".into())
                    .spawn(move || report(&line))
                    .ok();
            }
            if over {
                return;
            }
            thread::sleep(LOOK);
        }
    };
    thread::Builder::new().name("spidair-watchdog".into()).spawn(look).ok();
}

/// The steps that run, and what was reported of them.
#[derive(Debug)]
struct Steps {
    next: u64,
    running: Vec<Running>,
    /// The last mark, and how often the time since it was reported.
    mark: Option<Running>,
    /// Lines for the watchdog's next look: the steps that were reported and are over now.
    ended: Vec<String>,
    /// How many questions to the user are open.
    asking: usize,
    over: bool,
}

#[derive(Debug)]
struct Running {
    id: u64,
    what: String,
    since: Instant,
    thread: String,
    /// The start waits for it; the others run behind the first frame.
    waited: bool,
    reported: Option<Duration>,
}

impl Running {
    /// The limit it has passed since the last report, when there is one.
    fn passed(&mut self, now: Instant) -> Option<Duration> {
        let ran = now.saturating_duration_since(self.since);
        let limit = [VERY_SLOW, SLOW].into_iter().find(|limit| ran >= *limit)?;
        if self.reported.is_some_and(|reported| reported >= limit) {
            return None;
        }
        self.reported = Some(limit);
        Some(ran)
    }
}

impl Running {
    /// Its line, when one is due at `now`.
    fn line(&mut self, now: Instant) -> Option<String> {
        let ran = seconds(self.passed(now)?);
        let (what, thread) = (&self.what, &self.thread);
        Some(if self.waited {
            format!("start: {ran} waiting for {what} (thread {thread})")
        } else {
            format!("start: no answer for {ran} from {what}; the screen does not wait for it (thread {thread})")
        })
    }
}

impl Steps {
    const fn new() -> Self {
        Self {
            next: 0,
            running: Vec::new(),
            mark: None,
            ended: Vec::new(),
            asking: 0,
            over: false,
        }
    }

    fn begin(&mut self, what: String, waited: bool, now: Instant) -> u64 {
        self.next += 1;
        self.running.push(Running {
            id: self.next,
            what,
            since: now,
            thread: thread::current().name().unwrap_or("unnamed").to_owned(),
            waited,
            reported: None,
        });
        self.next
    }

    fn end(&mut self, id: u64, now: Instant) {
        let Some(at) = self.running.iter().position(|step| step.id == id) else {
            return;
        };
        let step = self.running.remove(at);
        if step.reported.is_some() {
            let took = seconds(now.saturating_duration_since(step.since));
            self.ended.push(format!("start: {} answered after {took}", step.what));
        }
        // The time a step took is not the time of the part of the start after it.
        if step.waited
            && let Some(mark) = &mut self.mark
        {
            mark.since = now;
            mark.reported = None;
        }
    }

    /// Step `id` is given up: its end is no answer.
    fn give_up(&mut self, id: u64) {
        if let Some(step) = self.running.iter_mut().find(|step| step.id == id) {
            step.reported = None;
        }
    }

    fn waited_for(&self, now: Instant) -> Option<(String, Duration)> {
        let step = self.running.iter().rev().find(|step| step.waited)?;
        Some((step.what.clone(), now.saturating_duration_since(step.since)))
    }

    fn marked(&mut self, what: &str, now: Instant) {
        self.mark = Some(Running {
            id: 0,
            what: what.to_owned(),
            since: now,
            thread: String::new(),
            waited: true,
            reported: None,
        });
    }

    /// The time of a question is the user's: every step that ran meanwhile starts again.
    fn answered(&mut self, now: Instant) {
        self.asking = self.asking.saturating_sub(1);
        for step in self.running.iter_mut().chain(&mut self.mark) {
            step.since = now;
        }
    }

    /// The lines due at `now`, and whether the watchdog is done.
    fn look(&mut self, now: Instant) -> (Vec<String>, bool) {
        let mut lines = std::mem::take(&mut self.ended);
        if self.asking > 0 {
            return (lines, false);
        }
        lines.extend(self.running.iter_mut().filter_map(|step| step.line(now)));
        // A named step says more than the mark before it.
        if !self.over
            && !self.running.iter().any(|step| step.waited)
            && let Some(mark) = &mut self.mark
            && let Some(ran) = mark.passed(now)
        {
            lines.push(format!(
                "start: {} since \"{}\" and the next step is not done",
                seconds(ran),
                mark.what
            ));
        }
        (lines, self.over && self.running.is_empty())
    }
}

/// `5 s`, or `7.2 s` for a time between two whole seconds.
fn seconds(time: Duration) -> String {
    if time.subsec_millis() < 50 {
        format!("{} s", time.as_secs())
    } else {
        format!("{:.1} s", time.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::own_process::is_own_process;

    const SHARE: &str = "the folder /mnt/share";
    const NONE: [&str; 0] = [];

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn a_slow_step_is_named_at_5_and_30_seconds_and_once_more_when_it_is_over() {
        let (mut steps, t0) = (Steps::new(), Instant::now());
        let id = steps.begin(SHARE.into(), true, t0);
        assert_eq!(steps.look(after(t0, 4)).0, NONE, "not slow yet");
        let line = steps.look(after(t0, 5)).0;
        assert_eq!(line.len(), 1, "{line:?}");
        assert!(
            line[0].starts_with("start: 5 s waiting for the folder /mnt/share (thread "),
            "{line:?}"
        );
        assert_eq!(steps.look(after(t0, 29)).0, NONE, "said once");
        assert!(steps.look(after(t0, 30)).0[0].contains("30 s waiting"));
        assert_eq!(steps.look(after(t0, 300)).0, NONE, "and not again");
        steps.end(id, after(t0, 301));
        assert_eq!(
            steps.look(after(t0, 301)).0,
            ["start: the folder /mnt/share answered after 301 s"]
        );
        assert!(!steps.look(after(t0, 301)).1, "the start goes on");
        steps.over = true;
        assert!(steps.look(after(t0, 301)).1, "the watchdog ends with it");
    }

    #[test]
    fn a_part_of_the_start_without_a_step_is_reported_by_the_mark_before_it() {
        let (mut steps, t0) = (Steps::new(), Instant::now());
        steps.marked("wiring", t0);
        assert_eq!(
            steps.look(after(t0, 6)).0,
            ["start: 6 s since \"wiring\" and the next step is not done"]
        );
        let step = steps.begin(SHARE.into(), true, after(t0, 7));
        let named = steps.look(after(t0, 31)).0;
        assert_eq!(named.len(), 1, "the step is the reason, not the mark: {named:?}");
        steps.end(step, after(t0, 32));
        assert_eq!(steps.look(after(t0, 33)).0.len(), 1, "only that the step is over");
        steps.marked("job_restore", after(t0, 40));
        assert_eq!(steps.look(after(t0, 44)).0, NONE);
        steps.over = true;
        assert!(
            steps.look(after(t0, 90)).0.is_empty(),
            "a started engine is not waiting"
        );
    }

    #[test]
    fn the_newest_step_the_start_waits_for_is_the_one_shown() {
        let (mut steps, t0) = (Steps::new(), Instant::now());
        assert_eq!(steps.waited_for(t0), None);
        for (what, waited) in [("the home folder", true), (SHARE, true), ("the pin /mnt/pin", false)] {
            steps.begin(what.into(), waited, t0);
        }
        assert_eq!(
            steps.waited_for(after(t0, 2)),
            Some((SHARE.into(), Duration::from_secs(2)))
        );
        let lines = steps.look(after(t0, 5)).0;
        assert_eq!(lines.len(), 3, "the one behind the screen is logged too: {lines:?}");
        assert!(
            lines[2].contains("from the pin /mnt/pin; the screen does not wait"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_question_to_the_user_is_not_a_slow_step() {
        let (mut steps, t0) = (Steps::new(), Instant::now());
        steps.begin(SHARE.into(), true, t0);
        steps.asking = 1;
        assert_eq!(steps.look(after(t0, 60)).0, NONE);
        steps.answered(after(t0, 60));
        assert!(
            steps.look(after(t0, 64)).0.is_empty(),
            "its time starts after the answer"
        );
        assert_eq!(steps.look(after(t0, 65)).0.len(), 1);
    }

    #[test]
    fn what_does_not_answer_within_its_limit_is_left_behind() {
        let (_hold, held) = channel::<()>();
        let asked = Instant::now();
        let answer = within(Duration::from_millis(50), "a dead share", move || held.recv().ok());
        assert_eq!(answer, None);
        assert!(asked.elapsed() < SLOW, "it did not wait for the answer");
        assert_eq!(within(SLOW, "a folder", || 7), Some(7));
    }

    /// A step of this process that began `secs` ago.
    fn step_since(secs: u64, what: &str) -> Step {
        let since = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
        Step(steps().begin(what.into(), true, since))
    }

    #[test]
    fn the_step_waited_for_is_the_newest_one_that_is_not_over() {
        const NAME: &str = "startup_steps::tests::the_step_waited_for_is_the_newest_one_that_is_not_over";
        if !is_own_process(NAME, &[]) {
            return;
        }
        let shown = || waited_for().map(|(what, _)| what);
        assert_eq!(shown(), None);
        let home = waiting("the home folder");
        let _pin = behind("the pin /mnt/pin");
        let git = step_since(7, "git --version");
        let (what, waited) = waited_for().unwrap();
        assert_eq!(what, "git --version");
        assert!(waited >= Duration::from_secs(7), "{waited:?}");
        drop(git);
        assert_eq!(shown().as_deref(), Some("the home folder"));
        drop(home);
        assert_eq!(shown(), None, "the start does not wait for the one behind the screen");
    }

    #[test]
    fn the_watchdog_reports_a_slow_step_and_its_end_and_stops_once_the_start_is_over() {
        const NAME: &str =
            "startup_steps::tests::the_watchdog_reports_a_slow_step_and_its_end_and_stops_once_the_start_is_over";
        const PATIENCE: Duration = Duration::from_secs(20);
        if !is_own_process(NAME, &[]) {
            return;
        }
        let step = step_since(6, SHARE);
        let (tx, lines) = channel();
        watch_slow(move |line| {
            tx.send(line.to_owned()).ok();
        });
        let slow = lines.recv_timeout(PATIENCE).unwrap();
        assert!(slow.contains("waiting for the folder /mnt/share"), "{slow}");
        drop(step);
        let over = lines.recv_timeout(PATIENCE).unwrap();
        assert!(
            over.starts_with("start: the folder /mnt/share answered after"),
            "{over}"
        );
        started();
        // The watchdog holds the sender: its end closes the channel.
        assert_eq!(
            lines.recv_timeout(PATIENCE),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn the_watchdog_is_silent_while_the_user_is_asked_and_counts_from_the_answer() {
        const NAME: &str =
            "startup_steps::tests::the_watchdog_is_silent_while_the_user_is_asked_and_counts_from_the_answer";
        if !is_own_process(NAME, &[]) {
            return;
        }
        let _step = step_since(6, SHARE);
        let lines_in = |secs: u64| steps().look(after(Instant::now(), secs)).0;
        let question = asking();
        assert_eq!(lines_in(0), NONE);
        drop(question);
        assert_eq!(lines_in(0), NONE, "the time of the question is the user's");
        assert_eq!(lines_in(6).len(), 1);
    }

    #[test]
    fn a_marked_step_names_the_part_of_the_start_that_is_slow() {
        const NAME: &str = "startup_steps::tests::a_marked_step_names_the_part_of_the_start_that_is_slow";
        if !is_own_process(NAME, &[]) {
            return;
        }
        crate::startup_mark("boot");
        crate::startup_mark("wiring");
        let lines = steps().look(after(Instant::now(), 6)).0;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("since \"wiring\""), "{lines:?}");
    }

    #[test]
    fn the_log_says_what_the_start_goes_on_without() {
        const NAME: &str = "startup_steps::tests::the_log_says_what_the_start_goes_on_without";
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        if !is_own_process(NAME, &[]) {
            return;
        }
        crate::set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned()));
        assert_eq!(within(SLOW, "a folder", || 7), Some(7));
        let (_hold, held) = channel::<()>();
        assert_eq!(within(Duration::from_millis(50), SHARE, move || held.recv().ok()), None);
        assert_eq!(
            *LINES.lock().unwrap(),
            ["start: no answer from the folder /mnt/share within 0.1 s; going on without it"]
        );
    }

    #[test]
    fn the_end_of_a_step_that_was_given_up_is_not_an_answer() {
        let (mut steps, t0) = (Steps::new(), Instant::now());
        let share = steps.begin(SHARE.into(), true, t0);
        let home = steps.begin("the home folder".into(), true, t0);
        assert_eq!(steps.look(after(t0, 5)).0.len(), 2);
        steps.give_up(share);
        steps.end(share, after(t0, 6));
        steps.end(home, after(t0, 6));
        assert_eq!(
            steps.look(after(t0, 6)).0,
            ["start: the home folder answered after 6 s"]
        );
    }
}
