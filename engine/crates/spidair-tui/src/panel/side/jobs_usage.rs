//! The CPU, memory and GPU use of the Jobs tab's running rows. A background thread takes a reading of each row's process
//! tree every [`SAMPLE_EVERY`] and hands the readings over; the tab takes them on its tick, so no reading is taken on the
//! UI thread or per frame. Linux only: elsewhere no thread starts and no row shows a usage.
//!
//! The numbers and how they are read are [`spidair_proctree::usage`]; this module is the cadence, the thread and the
//! labels the rows show.

use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::{Receiver, Sender};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use spidair_proctree::usage::Usage;

/// How often each running row's process tree is read.
#[cfg(target_os = "linux")]
const SAMPLE_EVERY: Duration = Duration::from_secs(2);

/// A row's id and the root process id of its tree.
type Target = (String, u32);

/// When the next reading is due: `every` after the last one, and at once before the first.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct Cadence {
    every: Duration,
    last: Option<Instant>,
}

#[cfg(target_os = "linux")]
impl Cadence {
    /// A cadence with a reading every `every`, the first one due at once.
    #[must_use]
    fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    /// Whether a reading is due at `now`.
    #[must_use]
    fn due(&self, now: Instant) -> bool {
        self.last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.every)
    }

    /// How long from `now` until the next reading is due (zero when it is due).
    #[must_use]
    fn wait(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |last| {
            self.every.saturating_sub(now.saturating_duration_since(last))
        })
    }

    /// Records that a reading was taken at `now`.
    fn mark(&mut self, now: Instant) {
        self.last = Some(now);
    }
}

/// The Jobs tab's usage readings: the targets it wants read, and the latest readings the thread sent back.
#[derive(Default)]
pub(super) struct UsageWatch {
    /// The targets the rows need, last set by [`UsageWatch::set_targets`].
    set: Vec<Target>,
    /// Whether the Jobs tab is on screen. The thread reads only while it is: hidden, the sampler is given no targets.
    active: bool,
    /// The targets last given to the thread, so an unchanged set is not sent again.
    sent: Vec<Target>,
    /// The thread's inbox of target sets; `None` until the first target is sent (and on other platforms).
    targets: Option<Sender<Vec<Target>>>,
    /// The thread's outbox of readings.
    readings: Option<Receiver<Vec<(String, Usage)>>>,
    /// The latest reading of each row that had one; a row that is no longer read has none.
    latest: HashMap<String, Usage>,
}

impl UsageWatch {
    /// Sets the rows to read: each row's id and root process id.
    pub(super) fn set_targets(&mut self, mut targets: Vec<Target>) {
        targets.sort();
        self.set = targets;
        self.send();
    }

    /// Turns the reading on (the Jobs tab is shown) or off (it is hidden): hidden, the thread is given no targets and
    /// takes no reading. The readings already taken stay in [`UsageWatch::usage`].
    pub(super) fn set_active(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            self.send();
        }
    }

    /// Gives the thread the targets it should read now: the rows when active, none when not. An unchanged set is not sent.
    fn send(&mut self) {
        let wanted = if self.active { self.set.clone() } else { Vec::new() };
        if wanted == self.sent {
            return;
        }
        if self.targets.is_none() && !wanted.is_empty() {
            self.start();
        }
        if let Some(inbox) = &self.targets {
            // A thread that ended (its readings were dropped) leaves the readings empty: nothing shows.
            let _ = inbox.send(wanted.clone());
        }
        self.sent = wanted;
    }

    /// Takes the readings the thread sent since the last call. Returns true when there were any.
    pub(super) fn poll(&mut self) -> bool {
        let Some(outbox) = &self.readings else {
            return false;
        };
        let mut batch = None;
        while let Ok(readings) = outbox.try_recv() {
            batch = Some(readings);
        }
        let Some(readings) = batch else {
            return false;
        };
        self.record(readings);
        true
    }

    /// Hands `readings` over as the sampling thread would, for the next [`UsageWatch::poll`].
    #[cfg(test)]
    pub(super) fn deliver(&mut self, readings: Vec<(String, Usage)>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(readings);
        self.readings = Some(rx);
    }

    /// Replaces the latest readings with `readings` (one per row that has a usage now).
    pub(super) fn record(&mut self, readings: Vec<(String, Usage)>) {
        self.latest = readings.into_iter().collect();
    }

    /// The latest reading of the row `id`, if it has one.
    #[must_use]
    pub(super) fn usage(&self, id: &str) -> Option<Usage> {
        self.latest.get(id).copied()
    }

    #[cfg(target_os = "linux")]
    fn start(&mut self) {
        let (inbox, targets) = std::sync::mpsc::channel();
        let (outbox, readings) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("jobs-usage".to_owned())
            .spawn(move || sample_loop(&targets, &outbox));
        if spawned.is_ok() {
            self.targets = Some(inbox);
            self.readings = Some(readings);
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[expect(clippy::unused_self, reason = "only Linux starts the sampling thread")]
    fn start(&mut self) {}
}

/// The thread: reads the current targets every [`SAMPLE_EVERY`] while there are any, and sends each reading. It ends
/// when the tab drops its inbox.
#[cfg(target_os = "linux")]
fn sample_loop(inbox: &Receiver<Vec<Target>>, outbox: &Sender<Vec<(String, Usage)>>) {
    use spidair_proctree::usage::sampler::Sampler;

    let mut sampler = Sampler::new();
    let mut cadence = Cadence::new(SAMPLE_EVERY);
    let mut current: Vec<Target> = Vec::new();
    loop {
        let received = if current.is_empty() {
            inbox.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            inbox.recv_timeout(cadence.wait(Instant::now()))
        };
        match received {
            Ok(next) => current = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Instant::now();
        if current.is_empty() || !cadence.due(now) {
            continue;
        }
        cadence.mark(now);
        if outbox.send(sampler.sample(&current, now)).is_err() {
            return;
        }
    }
}

/// The usage as the row's title line shows it: `cpu 340% · 2.1G · gpu 12%` (the memory and the gpu part only when they
/// are given), or the cpu part alone when `full` is false. The cpu is a percentage of one core.
#[must_use]
pub(super) fn usage_label(usage: &Usage, full: bool) -> String {
    let mut parts = vec![format!("cpu {}%", whole(usage.cpu_percent))];
    if full {
        parts.push(memory_label(usage.rss_bytes));
        if whole(usage.gpu_percent) > 0 {
            parts.push(format!("gpu {}%", whole(usage.gpu_percent)));
        }
    }
    parts.join(" · ")
}

/// Whether a row's usage is idle: under 1% cpu and no gpu (such a row is drawn dim).
#[must_use]
pub(super) fn is_idle(usage: &Usage) -> bool {
    whole(usage.cpu_percent) == 0 && whole(usage.gpu_percent) == 0
}

/// A percentage rounded to the nearest whole number, never negative.
fn whole(percent: f64) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a percentage is rounded and clamped to 0 or more before the cast; a process tree stays far below u64"
    )]
    {
        percent.round().max(0.0) as u64
    }
}

/// Resident memory in mebibytes below a gibibyte (`340M`), in gibibytes with one decimal above (`2.1G`).
fn memory_label(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a resident set is far below 2^53 bytes, so the conversion keeps its digits"
    )]
    let bytes = bytes as f64;
    if bytes >= GIB {
        format!("{:.1}G", bytes / GIB)
    } else {
        format!("{:.0}M", bytes / MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    const ONE_SECOND: Duration = Duration::from_secs(1);

    fn usage(cpu: f64, rss: u64, gpu: f64) -> Usage {
        Usage {
            cpu_percent: cpu,
            rss_bytes: rss,
            gpu_percent: gpu,
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_first_reading_is_due_at_once_and_then_every_two_seconds_on_a_fake_clock() {
        let t0 = Instant::now();
        let mut cadence = Cadence::new(SAMPLE_EVERY);
        assert!(cadence.due(t0), "the first reading is due at once");
        assert_eq!(cadence.wait(t0), Duration::ZERO);
        cadence.mark(t0);
        assert!(!cadence.due(t0 + ONE_SECOND), "not 1 s later");
        assert_eq!(cadence.wait(t0 + ONE_SECOND), Duration::from_secs(1));
        assert!(!cadence.due(t0 + Duration::from_millis(1999)), "not 1.999 s later");
        assert!(cadence.due(t0 + Duration::from_secs(2)), "due at exactly 2 s");
        cadence.mark(t0 + Duration::from_secs(2));
        assert!(cadence.due(t0 + Duration::from_secs(4)), "and again 2 s on");
        assert_eq!(
            cadence.wait(t0 + Duration::from_secs(10)),
            Duration::ZERO,
            "a late wake does not wait"
        );
    }

    #[test]
    fn the_memory_label_is_mebibytes_below_a_gibibyte_and_gibibytes_above() {
        assert_eq!(memory_label(340 * 1024 * 1024), "340M");
        assert_eq!(memory_label(0), "0M");
        assert_eq!(memory_label(2_254_857_830), "2.1G");
    }

    #[test]
    fn the_label_has_cpu_memory_and_gpu_only_when_the_gpu_runs() {
        assert_eq!(
            usage_label(&usage(340.4, 2_254_857_830, 12.2), true),
            "cpu 340% · 2.1G · gpu 12%"
        );
        assert_eq!(usage_label(&usage(3.0, 340 * 1024 * 1024, 0.2), true), "cpu 3% · 340M");
        assert_eq!(usage_label(&usage(340.4, 2_254_857_830, 12.2), false), "cpu 340%");
    }

    #[test]
    fn a_tree_under_one_percent_with_no_gpu_is_idle() {
        assert!(is_idle(&usage(0.4, 1, 0.2)));
        assert!(!is_idle(&usage(1.0, 1, 0.0)));
        assert!(!is_idle(&usage(0.0, 1, 0.6)));
    }

    #[test]
    fn set_targets_sends_a_change_and_an_unchanged_set_is_not_sent_again() {
        let mut watch = UsageWatch::default();
        // The test is the sampler's inbox, so no thread starts and every set sent is seen.
        let (inbox, sent) = std::sync::mpsc::channel();
        watch.targets = Some(inbox);
        watch.set_active(true);
        let job = ("job-a".to_owned(), u32::MAX - 2);
        watch.set_targets(vec![job.clone()]);
        watch.set_targets(vec![job.clone()]);
        assert_eq!(sent.try_iter().collect::<Vec<_>>(), [vec![job]], "sent once");
        watch.set_targets(Vec::new());
        assert_eq!(sent.try_iter().collect::<Vec<_>>(), [Vec::new()], "a change is sent");
    }

    #[test]
    fn a_hidden_tab_gives_the_sampler_no_targets_and_showing_it_gives_them_back() {
        let mut watch = UsageWatch::default();
        watch.set_targets(vec![("job-a".to_owned(), 7)]);
        assert!(watch.sent.is_empty(), "hidden: nothing is read");
        watch.set_active(true);
        assert_eq!(watch.sent, [("job-a".to_owned(), 7)]);
        watch.set_active(false);
        assert!(watch.sent.is_empty(), "hidden again: the sampler stops");
    }

    #[test]
    fn the_latest_readings_are_the_ones_last_recorded_and_a_row_missing_from_them_has_none() {
        let mut watch = UsageWatch::default();
        watch.record(vec![("job-a".to_owned(), usage(90.0, 1, 0.0))]);
        assert_eq!(watch.usage("job-a").map(|u| u.cpu_percent), Some(90.0));
        watch.record(vec![("job-b".to_owned(), usage(5.0, 1, 0.0))]);
        assert_eq!(watch.usage("job-a"), None);
        assert!(!watch.poll(), "nothing was sent to the tab");
    }
}
