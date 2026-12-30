//! How long a refused request waits before it is sent again, beyond the short backoff of the transient errors.
//!
//! A request that may wait (`StreamRequest::longest_wait`) does so in three cases:
//!
//! - a usage window is used up (429 with Anthropic's `anthropic-ratelimit-unified-*` headers, or any provider's
//!   `retry-after` of more than a minute): until the reset, with a check at least every [`RECHECK`], so a reset that comes
//!   early (the user spent a saved one) is picked up;
//! - the provider refused it (403): with a growing pause ([`REFUSED_FIRST`] up to [`RECHECK`]);
//! - it has waited for one of these, and a later try fails for a transient reason (no network, a 500): an outage does not end
//!   the wait. While a reset is still ahead the request goes on waiting for it, with the same checks; without one the pause
//!   grows from [`OUTAGE_FIRST`] to [`RECHECK`].
//!
//! The waits of one request together never pass its longest wait. The same bytes are sent each time. All times are wall
//! clock: a machine that slept through the reset goes on seconds after it wakes up (see [`sleep_until`]).

use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use spidair_types::{RequestWait, WaitReason};
use tokio::time::Instant;

/// The longest pause between two tries while a usage window is used up, and between two tries of a refused request.
const RECHECK: Duration = Duration::from_mins(15);
/// The request is sent this long after the reset, plus up to [`JITTER_MS`], so the window is surely open and several
/// waiting agents do not all send in the same instant.
const RESET_MARGIN: Duration = Duration::from_secs(2);
const JITTER_MS: u64 = 3_000;
/// The first pause after a 403; it doubles up to [`RECHECK`].
const REFUSED_FIRST: Duration = Duration::from_secs(5);
/// The first pause when a request that has waited then fails for a transient reason, with no reset ahead; it doubles up to
/// [`RECHECK`].
const OUTAGE_FIRST: Duration = Duration::from_secs(10);
/// How often a wait looks at the wall clock.
const CLOCK_STEP: Duration = Duration::from_secs(5);
/// A server's delay up to this long is a pause of the short retries, not a wait.
pub(crate) const SHORT_DELAY: Duration = Duration::from_mins(1);

/// What a failed response says about when the request may pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Hold {
    /// Not before `until` (epoch ms): the usage window `window` is used up, or the server asked for that pause.
    Until { until: u64, window: Option<String> },
    /// Refused (403), with no time.
    Refused,
}

/// What to do with a failed attempt.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// The short backoff of the transient errors decides.
    Backoff,
    /// Wait, then send the request again.
    Wait(RequestWait),
    /// The wait would pass the longest one: the request fails, with this said in front of its error.
    TooLong(String),
}

/// A failed attempt, as [`Waits::next`] judges it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Failed<'a> {
    pub(crate) hold: Option<&'a Hold>,
    pub(crate) status: Option<u16>,
    pub(crate) message: &'a str,
    /// Whether the short retries may repeat it, and whether they are used up.
    pub(crate) retryable: bool,
    pub(crate) spent: bool,
}

/// The waits of one request.
#[derive(Debug, Default)]
pub(crate) struct Waits {
    longest: Option<Duration>,
    since: Option<u64>,
    attempt: u32,
    /// Refusals in a row that named no time still to come: the pause grows with them.
    untimed: u32,
    /// Transient failures in a row that waited, since the last wait for a window or a refusal.
    outages: u32,
    /// The last wait for a time the server named: while that time is ahead, an outage does not end it.
    ahead: Option<RequestWait>,
}

impl Waits {
    pub(crate) fn new(longest: Option<Duration>) -> Self {
        Self {
            longest,
            ..Self::default()
        }
    }

    /// What follows the attempt that `failed` at `now` (epoch ms).
    pub(crate) fn next(&mut self, failed: Failed<'_>, now: u64) -> Next {
        let Some(longest) = self.longest else {
            return Next::Backoff;
        };
        let wait = match failed.hold {
            Some(hold) => {
                self.outages = 0;
                let wait = self.held(hold, failed, now);
                self.ahead = wait.until.is_some().then(|| wait.clone());
                wait
            }
            None if self.since.is_some() && failed.retryable => match self.through_outage(failed, now) {
                Some(wait) => wait,
                None => return Next::Backoff,
            },
            None => return Next::Backoff,
        };
        if wait.ends_at() > wait.since.saturating_add(ms(longest)) {
            return Next::TooLong(format!(
                "Not waiting: {}, which is past the longest wait of {} h (setting retry.maxWaitHours).",
                wait.status_line(now),
                longest.as_secs() / 3600
            ));
        }
        Next::Wait(wait)
    }

    /// The wait for what `hold` says.
    fn held(&mut self, hold: &Hold, failed: Failed<'_>, now: u64) -> RequestWait {
        let (until, window) = match hold {
            Hold::Until { until, window } => (Some(*until).filter(|at| *at > now), window.clone()),
            Hold::Refused => (None, None),
        };
        let next_try = if let Some(until) = until {
            self.untimed = 0;
            check_before(until, now)
        } else {
            // Refused with no time, or the reset has passed and the window is still shut (the server's clock).
            let pause = growing(REFUSED_FIRST, self.untimed);
            self.untimed += 1;
            now + pause
        };
        let reason = match (hold, failed.status) {
            (Hold::Refused, _) | (_, Some(403)) => WaitReason::Refused,
            (_, Some(429)) => WaitReason::UsageLimit,
            _ => WaitReason::Unavailable,
        };
        self.wait(failed, now, next_try, (reason, until, window))
    }

    /// The wait of a request that has waited and now fails for a transient reason: on for the reset while it is ahead (what
    /// the user was told stays true), else a growing pause once the short retries are used up (`None`: they are not).
    fn through_outage(&mut self, failed: Failed<'_>, now: u64) -> Option<RequestWait> {
        let ahead = self
            .ahead
            .clone()
            .and_then(|wait| Some((wait.until.filter(|at| *at > now)?, wait)));
        if let Some((until, told)) = ahead {
            self.attempt += 1;
            return Some(RequestWait {
                attempt: self.attempt,
                next_try: check_before(until, now),
                ..told
            });
        }
        if !failed.spent {
            return None;
        }
        let pause = growing(OUTAGE_FIRST, self.outages);
        self.outages += 1;
        Some(self.wait(failed, now, now + pause, (WaitReason::Unavailable, None, None)))
    }

    /// The next wait of this request; the first one starts its clock.
    fn wait(
        &mut self,
        failed: Failed<'_>,
        now: u64,
        next_try: u64,
        (reason, until, window): (WaitReason, Option<u64>, Option<String>),
    ) -> RequestWait {
        self.attempt += 1;
        RequestWait {
            reason,
            attempt: self.attempt,
            since: *self.since.get_or_insert(now),
            next_try,
            until,
            window,
            status: failed.status,
            message: failed.message.to_owned(),
        }
    }
}

/// When a request that waits for the reset at `until` is tried next: just after it, or at the next check before it.
fn check_before(until: u64, now: u64) -> u64 {
    (until + ms(RESET_MARGIN) + jitter(until)).min(now + ms(RECHECK))
}

/// A pause in ms: `first`, doubled `times` times, up to [`RECHECK`].
fn growing(first: Duration, times: u32) -> u64 {
    ms(first.saturating_mul(2u32.saturating_pow(times)).min(RECHECK))
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn jitter(seed: u64) -> u64 {
    RandomState::new().hash_one(seed) % JITTER_MS
}

/// What the response `status` with these headers says about when the request may pass, at `now` (epoch ms). `delay` is
/// the pause the server asked for (`retry-after`), `retryable` whether the short retries would repeat the request.
pub(crate) fn hold<'a>(
    status: u16,
    header: impl Fn(&str) -> Option<&'a str>,
    delay: Option<Duration>,
    retryable: bool,
    now: u64,
) -> Option<Hold> {
    if status == 429
        && let Some((until, window)) = used_up_window(&header, now)
    {
        return Some(Hold::Until { until, window });
    }
    let long = delay.filter(|d| *d > SHORT_DELAY);
    match (status, long) {
        (429 | 403, Some(d)) => Some(until_after(d, now)),
        (403, None) => Some(Hold::Refused),
        (_, Some(d)) if retryable => Some(until_after(d, now)),
        _ => None,
    }
}

fn until_after(delay: Duration, now: u64) -> Hold {
    Hold::Until {
        until: now.saturating_add(ms(delay)),
        window: None,
    }
}

/// The reset (epoch ms) and the name of the usage window that a 429 of Anthropic's API says is used up. `None` when no
/// window is: a 429 with status `allowed` is a burst limit, which the short retries handle.
fn used_up_window<'a>(header: &impl Fn(&str) -> Option<&'a str>, now: u64) -> Option<(u64, Option<String>)> {
    let get = |name: &str| header(&format!("anthropic-ratelimit-unified-{name}")).map(str::trim);
    let reset = |name: &str| {
        get(name)
            .and_then(|v| v.parse::<u64>().ok())
            .map(|secs| secs.saturating_mul(1000))
    };
    if get("status").is_some_and(|s| s != "rejected") {
        return None;
    }
    let windows = [("5h", "5-hour"), ("7d", "weekly")];
    if let Some(at) = reset("reset") {
        let name = match get("representative-claim") {
            Some("five_hour") => Some("5-hour"),
            Some(claim) if claim.starts_with("seven_day") => Some("weekly"),
            _ => windows
                .iter()
                .find(|(key, _)| reset(&format!("{key}-reset")) == Some(at))
                .map(|(_, name)| *name),
        };
        return Some((at, name.map(str::to_owned)));
    }
    // No overall reset: the last reset of the windows the headers call used up; when they call none so, the first reset
    // still to come (the check after it learns the rest).
    let known = || {
        windows
            .iter()
            .filter_map(|(key, name)| Some((*key, *name, reset(&format!("{key}-reset"))?)))
    };
    let used_up = known()
        .filter(|(key, ..)| get(&format!("{key}-status")) == Some("rejected"))
        .max_by_key(|(.., at)| *at);
    used_up
        .or_else(|| known().filter(|(.., at)| *at > now).min_by_key(|(.., at)| *at))
        .map(|(_, name, at)| (at, Some(name.to_owned())))
}

/// Sleeps until the wall clock `clock` (epoch ms) shows `at`. The clock is looked at every 5 seconds: a timer alone
/// stands still while the machine sleeps. A clock that is set back does not make the wait longer than it was.
pub async fn sleep_until(at: u64, clock: impl Fn() -> u64) {
    let started = Instant::now();
    let longest = Duration::from_millis(at.saturating_sub(clock()));
    loop {
        let left = Duration::from_millis(at.saturating_sub(clock())).min(longest.saturating_sub(started.elapsed()));
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left.min(CLOCK_STEP)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const NOW: u64 = 1_798_027_200_000;
    const MIN: u64 = 60_000;
    const HOUR: u64 = 60 * MIN;
    const LONGEST: Duration = Duration::from_hours(167);

    fn failed(hold: Option<&Hold>, status: u16) -> Failed<'_> {
        Failed {
            hold,
            status: Some(status),
            message: "no",
            retryable: true,
            spent: true,
        }
    }

    fn until(at: u64) -> Hold {
        Hold::Until {
            until: at,
            window: None,
        }
    }

    fn waited(next: Next) -> RequestWait {
        match next {
            Next::Wait(wait) => wait,
            other => panic!("expected a wait, got {other:?}"),
        }
    }

    /// The hold of a response with `headers`.
    fn hold_of(status: u16, headers: &[(&str, String)], delay: Option<u64>) -> Option<Hold> {
        let get = |name: &str| headers.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str());
        hold(status, get, delay.map(Duration::from_secs), true, NOW)
    }

    fn secs(at: u64) -> String {
        (at / 1000).to_string()
    }

    #[test]
    fn a_rejected_429_waits_for_the_reset_of_the_window_it_names() {
        let (five, week) = (NOW + 2 * HOUR, NOW + 90 * HOUR);
        let headers = |claim: &str, reset: u64| {
            vec![
                ("anthropic-ratelimit-unified-status", "rejected".to_owned()),
                ("anthropic-ratelimit-unified-representative-claim", claim.to_owned()),
                ("anthropic-ratelimit-unified-reset", secs(reset)),
                ("anthropic-ratelimit-unified-5h-reset", secs(five)),
                ("anthropic-ratelimit-unified-7d-reset", secs(week)),
            ]
        };
        for (claim, reset, name) in [("five_hour", five, "5-hour"), ("seven_day_opus", week, "weekly")] {
            assert_eq!(
                hold_of(429, &headers(claim, reset), Some(30)),
                Some(Hold::Until {
                    until: reset,
                    window: Some(name.to_owned())
                }),
                "{claim}: the header's reset, not the shorter retry-after"
            );
        }
        let unnamed = headers("", week);
        assert!(
            matches!(hold_of(429, &unnamed, None), Some(Hold::Until { window: Some(w), .. }) if w == "weekly"),
            "the window with the same reset names it"
        );
    }

    #[test]
    fn the_five_hour_window_is_named_by_its_claim_or_by_the_reset_it_shares() {
        let named = |headers: &[(&str, String)]| match hold_of(429, headers, None) {
            Some(Hold::Until { until, window }) => (until, window),
            other => panic!("{other:?}"),
        };
        let five = NOW + 2 * HOUR;
        let expected = (five, Some("5-hour".to_owned()));
        let mut headers = vec![
            ("anthropic-ratelimit-unified-status", "rejected".to_owned()),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "five_hour".to_owned(),
            ),
            ("anthropic-ratelimit-unified-reset", secs(five)),
        ];
        assert_eq!(named(&headers), expected, "the claim alone names it");
        headers[1].1 = "overage".to_owned();
        headers.push(("anthropic-ratelimit-unified-5h-reset", secs(five)));
        headers.push(("anthropic-ratelimit-unified-7d-reset", secs(NOW + 90 * HOUR)));
        assert_eq!(named(&headers), expected, "a claim of no known window: the same reset");
    }

    #[test]
    fn a_burst_429_of_an_open_window_is_left_to_the_short_retries() {
        let headers = [
            ("anthropic-ratelimit-unified-status", "allowed_warning".to_owned()),
            ("anthropic-ratelimit-unified-reset", secs(NOW + 4 * HOUR)),
        ];
        assert_eq!(hold_of(429, &headers, Some(20)), None);
    }

    #[test]
    fn without_an_overall_reset_the_used_up_window_decides() {
        let mut headers = vec![
            ("anthropic-ratelimit-unified-5h-reset", secs(NOW + HOUR)),
            ("anthropic-ratelimit-unified-7d-reset", secs(NOW + 50 * HOUR)),
        ];
        let at = |headers: &[(&str, String)]| match hold_of(429, headers, None) {
            Some(Hold::Until { until, .. }) => until,
            other => panic!("{other:?}"),
        };
        assert_eq!(at(&headers), NOW + HOUR, "nothing says which: the first reset to come");
        headers[0].1 = secs(NOW);
        assert_eq!(at(&headers), NOW + 50 * HOUR, "the 5-hour window has just reset");
        headers[0].1 = secs(NOW + HOUR);
        headers.push(("anthropic-ratelimit-unified-7d-status", "rejected".to_owned()));
        assert_eq!(at(&headers), NOW + 50 * HOUR);
    }

    #[test]
    fn a_long_retry_after_is_a_hold_and_a_short_one_or_another_status_is_not() {
        assert_eq!(hold_of(429, &[], Some(3600)), Some(until(NOW + HOUR)));
        assert_eq!(hold_of(503, &[], Some(3600)), Some(until(NOW + HOUR)));
        assert_eq!(hold_of(429, &[], Some(60)), None, "a minute is a short pause");
        assert_eq!(hold_of(429, &[], None), None);
        assert_eq!(hold_of(500, &[], None), None);
        assert_eq!(hold_of(403, &[], None), Some(Hold::Refused));
        let final_400 = hold(400, |_| None, Some(Duration::from_hours(1)), false, NOW);
        assert_eq!(final_400, None, "a final error does not wait, whatever delay it names");
        for status in [403, 429] {
            let named = hold(status, |_| None, Some(Duration::from_hours(1)), false, NOW);
            assert_eq!(
                named,
                Some(until(NOW + HOUR)),
                "{status}: the short retries do not repeat it, the named time still counts"
            );
        }
    }

    #[test]
    fn a_far_reset_is_checked_every_fifteen_minutes_and_sent_just_after_it() {
        let mut waits = Waits::new(Some(LONGEST));
        let hold = until(NOW + 20 * MIN);
        let first = waited(waits.next(failed(Some(&hold), 429), NOW));
        assert_eq!((first.next_try, first.until), (NOW + 15 * MIN, Some(NOW + 20 * MIN)));
        assert_eq!(first.reason, WaitReason::UsageLimit);
        let second = waited(waits.next(failed(Some(&hold), 429), NOW + 15 * MIN));
        let after = second.next_try - (NOW + 20 * MIN);
        assert!((2_000..5_000).contains(&after), "{after} ms after the reset");
        assert_eq!((second.attempt, second.since), (2, NOW));
    }

    #[test]
    fn a_reset_that_has_passed_does_not_make_a_tight_loop() {
        for reset in [NOW - 1, NOW] {
            let mut waits = Waits::new(Some(LONGEST));
            let hold = until(reset);
            let pauses: Vec<u64> = (0..3)
                .map(|_| waited(waits.next(failed(Some(&hold), 429), NOW)).next_try - NOW)
                .collect();
            assert_eq!(pauses, [5_000, 10_000, 20_000], "a reset at {reset}, now {NOW}");
        }
    }

    #[test]
    fn requests_that_wait_for_one_reset_are_not_all_sent_in_the_same_instant() {
        let hold = until(NOW + MIN);
        let sent: std::collections::BTreeSet<u64> = (0..100)
            .map(|_| waited(Waits::new(Some(LONGEST)).next(failed(Some(&hold), 429), NOW)).next_try)
            .collect();
        assert!(sent.len() > 1, "a hundred agents all send at {sent:?}");
    }

    #[test]
    fn a_refusal_is_tried_again_with_a_growing_pause_up_to_the_longest_wait() {
        let mut waits = Waits::new(Some(LONGEST));
        let mut now = NOW;
        let mut pauses = Vec::new();
        let end = loop {
            match waits.next(failed(Some(&Hold::Refused), 403), now) {
                Next::Wait(wait) => {
                    assert_eq!(wait.reason, WaitReason::Refused);
                    pauses.push(wait.next_try - now);
                    now = wait.next_try;
                }
                other => break other,
            }
        };
        assert_eq!(pauses[..3], [5_000, 10_000, 20_000]);
        assert_eq!(pauses.iter().max(), Some(&(15 * MIN)));
        assert!(matches!(end, Next::TooLong(_)), "{end:?}");
        assert!(
            now <= NOW + 167 * HOUR && now > NOW + 166 * HOUR,
            "it gave up at the cap"
        );
    }

    #[test]
    fn a_reset_past_the_longest_wait_is_not_waited_for_and_one_at_it_is() {
        let at_cap = until(NOW + 167 * HOUR);
        let mut waits = Waits::new(Some(LONGEST));
        assert!(matches!(waits.next(failed(Some(&at_cap), 429), NOW), Next::Wait(_)));
        let past = until(NOW + 167 * HOUR + 1);
        let mut waits = Waits::new(Some(LONGEST));
        let Next::TooLong(why) = waits.next(failed(Some(&past), 429), NOW) else {
            panic!("a reset past the cap is not waited for");
        };
        assert!(why.contains("167 h (setting retry.maxWaitHours)"), "{why}");
    }

    #[test]
    fn a_request_that_may_not_wait_never_does() {
        let mut waits = Waits::new(None);
        for hold in [until(NOW + HOUR), Hold::Refused] {
            assert_eq!(waits.next(failed(Some(&hold), 429), NOW), Next::Backoff);
        }
    }

    /// A failure with no hold: no network, a 500. The short retries are used up.
    fn outage() -> Failed<'static> {
        Failed {
            status: None,
            ..failed(None, 500)
        }
    }

    #[test]
    fn a_transient_failure_that_never_waited_is_left_to_the_short_retries() {
        let mut waits = Waits::new(Some(LONGEST));
        assert_eq!(waits.next(outage(), NOW), Next::Backoff);
    }

    #[test]
    fn an_outage_during_the_wait_does_not_end_it_and_the_reset_is_kept() {
        let mut waits = Waits::new(Some(LONGEST));
        let reset = NOW + 4 * HOUR + 5 * MIN;
        let mut now = waited(waits.next(failed(Some(&until(reset)), 429), NOW)).next_try;
        let mut tries = 0;
        // Every check until the reset meets no network.
        while now < reset {
            let wait = waited(waits.next(outage(), now));
            assert_eq!((wait.reason, wait.until), (WaitReason::UsageLimit, Some(reset)));
            assert_eq!(wait.attempt, tries + 2, "each try is counted, after the first wait");
            assert!(wait.next_try <= now + 15 * MIN && wait.next_try <= reset + 5_000);
            now = wait.next_try;
            tries += 1;
        }
        assert!(tries >= 15, "{tries} checks in four hours");
        assert!(now >= reset + 2_000, "the last one is after the reset");
        // The network is still gone after the reset: the pause grows, for as long as the request may wait.
        let mut pauses = Vec::new();
        for _ in 0..40 {
            let wait = waited(waits.next(outage(), now));
            assert_eq!((wait.reason, wait.until), (WaitReason::Unavailable, None));
            pauses.push(wait.next_try - now);
            now = wait.next_try;
        }
        assert_eq!(pauses[..3], [10_000, 20_000, 40_000]);
        assert_eq!(pauses.last(), Some(&(15 * MIN)));
        now = NOW + 167 * HOUR;
        assert!(matches!(waits.next(outage(), now), Next::TooLong(_)), "the cap holds");
    }

    #[test]
    fn an_outage_at_the_moment_of_the_reset_no_longer_waits_for_it() {
        let mut waits = Waits::new(Some(LONGEST));
        let reset = NOW + 10 * MIN;
        waited(waits.next(failed(Some(&until(reset)), 429), NOW));
        let wait = waited(waits.next(outage(), reset));
        assert_eq!((wait.reason, wait.until), (WaitReason::Unavailable, None));
        assert_eq!(wait.next_try, reset + 10_000);
    }

    #[test]
    fn an_outage_after_a_403_goes_on_with_a_growing_pause() {
        let mut waits = Waits::new(Some(LONGEST));
        waited(waits.next(failed(Some(&Hold::Refused), 403), NOW));
        let short = Failed {
            spent: false,
            ..outage()
        };
        assert_eq!(waits.next(short, NOW), Next::Backoff, "the short retries come first");
        let pauses: Vec<u64> = (0..12)
            .map(|_| waited(waits.next(outage(), NOW)).next_try - NOW)
            .collect();
        assert_eq!(pauses[..3], [10_000, 20_000, 40_000]);
        assert_eq!(pauses[11], 15 * MIN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_that_slept_past_the_reset_goes_on_at_the_next_look_at_the_clock() {
        let started = Instant::now();
        let looks = Cell::new(0u64);
        // The third look finds the clock five hours on, though the timers have moved a few seconds.
        let clock = || {
            looks.set(looks.get() + 1);
            NOW + 5 * HOUR * u64::from(looks.get() > 3)
        };
        sleep_until(NOW + 4 * HOUR, clock).await;
        assert!(started.elapsed() <= 2 * CLOCK_STEP, "{:?}", started.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_clock_that_stands_still_or_is_set_back_does_not_hold_the_wait() {
        let started = Instant::now();
        sleep_until(NOW + MIN, || NOW).await;
        assert_eq!(started.elapsed(), Duration::from_mins(1));
    }
}
