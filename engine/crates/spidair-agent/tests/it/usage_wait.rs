//! The usage-limit wait: a run that ends on a provider's usage limit waits for the reset and resumes with one turn.
//! Time is paused (tokio test-util): the wait is tokio timers, so hours pass in no real time. The wall clock does not
//! move with them, so the tests check offsets with a second of slack.
#![expect(clippy::unwrap_used, reason = "tests fail on misuse")]

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use common::{Mock, Reply, model, text};
use spidair_agent::{Agent, AgentConfig, PendingResume, ResumeSource, UsageSource, UsageWindow};
use spidair_types::{BoxFuture, Message, UserMessage, ids};
use tokio::sync::Notify;

const RATE_LIMIT: &str = r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"Number of request tokens has exceeded your per-minute rate limit"}}"#;
/// An overflow that reads like a limit too.
const OVERFLOW: &str = "429 prompt is too long: 213462 tokens > 200000 maximum";
const MIN: Duration = Duration::from_mins(1);
const HOUR: Duration = Duration::from_hours(1);
/// The slack the wall clock needs against the paused tokio clock.
const SLACK: Duration = Duration::from_secs(1);

fn now_ms() -> i64 {
    i64::try_from(ids::now_ms()).unwrap()
}

fn agent(mock: &Arc<Mock>, source: Option<Arc<dyn UsageSource>>) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), model());
    cfg.usage_source = source;
    Agent::new(cfg)
}

fn user(text: &str) -> UserMessage {
    UserMessage::new(text)
}

/// A usage source with fixed windows.
struct Windows(Vec<UsageWindow>);

impl UsageSource for Windows {
    fn windows(&self, _provider: &str) -> BoxFuture<'_, Vec<UsageWindow>> {
        let windows = self.0.clone();
        Box::pin(async move { windows })
    }
}

/// A usage source that answers only after `gate` is notified (a slow lookup).
struct Gated(Arc<Notify>, Vec<UsageWindow>);

impl UsageSource for Gated {
    fn windows(&self, _provider: &str) -> BoxFuture<'_, Vec<UsageWindow>> {
        let gate = self.0.clone();
        let windows = self.1.clone();
        Box::pin(async move {
            gate.notified().await;
            windows
        })
    }
}

/// A 5-hour window at 100 %, resetting at `resets_at_ms` (epoch ms).
fn exhausted_until(resets_at_ms: i64) -> UsageWindow {
    UsageWindow {
        label: "5h window".into(),
        utilization_pct: 100.0,
        resets_at: Some(
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(resets_at_ms) * 1_000_000)
                .unwrap()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap(),
        ),
        detail: None,
    }
}

/// Lets the spawned tasks run until a resume is scheduled.
async fn pending(agent: &Agent) -> PendingResume {
    for _ in 0..200 {
        if let Some(p) = agent.pending_resume() {
            return p;
        }
        tokio::task::yield_now().await;
    }
    panic!("no resume was scheduled");
}

fn is_resume(m: &Message) -> bool {
    matches!(m, Message::User(u) if u.content.text().starts_with("The provider's usage limit has reset"))
}

/// Requests whose conversation holds the resume message.
fn resume_turns(mock: &Mock) -> usize {
    (0..mock.count())
        .filter(|&i| mock.request(i).messages.iter().any(is_resume))
        .count()
}

/// The text of the last assistant message of the conversation (the error that ended the run).
fn last_assistant_error(agent: &Agent) -> Option<String> {
    agent.messages().iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.error_message.clone(),
        _ => None,
    })
}

#[tokio::test(start_paused = true)]
async fn a_limit_waits_for_the_probe_then_one_turn_resumes() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("resumed")]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    assert_eq!(mock.count(), 1, "the wait does not retry the failed run itself");
    assert_eq!(
        last_assistant_error(&agent).as_deref(),
        Some(RATE_LIMIT),
        "the run ended with the limit error"
    );

    let p = pending(&agent).await;
    assert_eq!(p.source, ResumeSource::Probe);
    assert!(
        p.at >= now_ms() + 15 * 60_000 - 1_000 && p.at <= now_ms() + 15 * 60_000,
        "first probe: 15 minutes"
    );
    assert!(
        agent.usage_wait_status().unwrap().contains("resuming"),
        "status line shown"
    );
    assert_eq!(mock.count(), 1, "no request while waiting");

    tokio::time::sleep(15 * MIN + SLACK).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the resume sends exactly one new turn");
    assert_eq!(resume_turns(&mock), 1);
    assert!(agent.pending_resume().is_none());
    assert!(agent.usage_wait_status().is_none());

    tokio::time::sleep(3 * HOUR).await;
    assert_eq!(mock.count(), 2, "nothing more after the resumed turn");
}

#[tokio::test(start_paused = true)]
async fn the_reset_of_an_exhausted_window_is_used_with_the_margin() {
    let reset = now_ms() + 2 * 3_600_000 + 13 * 60_000;
    let source: Arc<dyn UsageSource> = Arc::new(Windows(vec![exhausted_until(reset)]));
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("resumed")]);
    let agent = agent(&mock, Some(source));
    agent.prompt(user("go")).await;

    let p = pending(&agent).await;
    assert_eq!(p.source, ResumeSource::UsageWindow);
    assert!(
        p.at >= reset + 60_000 - 1_000 && p.at <= reset + 60_000,
        "the reset plus the 60 s margin"
    );

    tokio::time::sleep(2 * HOUR + 13 * MIN + 59 * Duration::from_secs(1)).await;
    assert_eq!(mock.count(), 1, "before the reset plus margin: no resume");
    tokio::time::sleep(2 * SLACK).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "after the reset plus margin: resumed");
}

#[tokio::test(start_paused = true)]
async fn a_reset_time_in_the_error_text_is_used() {
    let mock = Mock::new(vec![
        Reply::Fail("429 rate_limit_error: try again in 30 minutes".into()),
        text("resumed"),
    ]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;

    let p = pending(&agent).await;
    assert_eq!(p.source, ResumeSource::ErrorText);
    assert!(p.at >= now_ms() + 31 * 60_000 - 1_000 && p.at <= now_ms() + 31 * 60_000);
}

#[tokio::test(start_paused = true)]
async fn context_overflow_ends_the_run_at_once_with_no_wait() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into())]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    assert!(agent.pending_resume().is_none());
    tokio::time::sleep(5 * HOUR).await;
    assert_eq!(mock.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_transient_error_takes_the_normal_path() {
    for transient in ["529 overloaded_error: Overloaded", "connection reset by peer"] {
        let mock = Mock::new(vec![Reply::Fail(transient.into())]);
        let agent = agent(&mock, None);
        agent.prompt(user("go")).await;
        assert!(agent.pending_resume().is_none(), "{transient}");
        tokio::time::sleep(2 * HOUR).await;
        assert_eq!(mock.count(), 1, "{transient}: no resume");
    }
}

#[tokio::test(start_paused = true)]
async fn user_input_cancels_the_pending_resume() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("answer"), text("resumed")]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    pending(&agent).await;

    agent.prompt(user("hello, I am back")).await;
    assert!(agent.pending_resume().is_none(), "the user's message cancels the wait");
    assert!(!agent.cancel_usage_wait(), "nothing left to cancel");

    tokio::time::sleep(5 * HOUR).await;
    assert_eq!(mock.count(), 2, "the user's own turn only");
    assert_eq!(resume_turns(&mock), 0);
}

#[tokio::test(start_paused = true)]
async fn input_during_the_usage_lookup_schedules_nothing() {
    let gate = Arc::new(Notify::new());
    let source: Arc<dyn UsageSource> = Arc::new(Gated(gate.clone(), vec![exhausted_until(now_ms() + 3_600_000)]));
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("answer")]);
    let agent = agent(&mock, Some(source));
    agent.prompt(user("go")).await;
    tokio::task::yield_now().await;

    agent.start(user("typed while the lookup runs"));
    gate.notify_one();
    agent.wait_idle().await;
    tokio::time::sleep(5 * HOUR).await;
    assert!(agent.pending_resume().is_none());
    assert_eq!(resume_turns(&mock), 0);
}

#[tokio::test(start_paused = true)]
async fn cancel_ends_the_wait_and_no_second_request_is_sent() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("never")]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    pending(&agent).await;

    assert!(agent.cancel_usage_wait(), "a pending resume is cancelled");
    assert!(agent.pending_resume().is_none());
    assert!(agent.usage_wait_status().is_none());
    tokio::time::sleep(5 * HOUR).await;
    assert_eq!(mock.count(), 1, "no second request after the cancel");
    assert_eq!(
        last_assistant_error(&agent).as_deref(),
        Some(RATE_LIMIT),
        "the run stays ended with the limit error"
    );
}

#[tokio::test(start_paused = true)]
async fn a_limit_hit_again_after_each_resume_stops_at_five_resumes() {
    let mock = Mock::new((0..6).map(|_| Reply::Fail(RATE_LIMIT.into())).collect());
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    // Probes 15, 30, 60, 60, 60 minutes; each resume is one probe after the previous run ended.
    for (i, minutes) in [15u64, 30, 60, 60, 60].into_iter().enumerate() {
        let p = pending(&agent).await;
        assert_eq!(p.source, ResumeSource::Probe, "resume {}", i + 1);
        assert!(
            p.at >= now_ms() + i64::try_from(minutes * 60_000).unwrap() - 1_000,
            "resume {}",
            i + 1
        );
        tokio::time::sleep(Duration::from_secs(minutes * 60) + SLACK).await;
        agent.wait_idle().await;
        assert_eq!(mock.count(), i + 2, "resume {}", i + 1);
    }
    assert!(agent.pending_resume().is_none(), "the sixth limit gives up");
    tokio::time::sleep(10 * HOUR).await;
    assert_eq!(mock.count(), 6, "no sixth resume");
}

#[tokio::test(start_paused = true)]
async fn disabled_wait_ends_the_run_as_any_error() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into())]);
    let agent = agent(&mock, None);
    agent.set_usage_wait_enabled(false);
    agent.prompt(user("go")).await;
    assert!(agent.pending_resume().is_none());
    tokio::time::sleep(2 * HOUR).await;
    assert_eq!(mock.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn switching_the_wait_off_or_shutting_down_drops_the_pending_resume() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), Reply::Fail(RATE_LIMIT.into())]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    pending(&agent).await;
    agent.set_usage_wait_enabled(false);
    assert!(agent.pending_resume().is_none());
    tokio::time::sleep(2 * HOUR).await;
    assert_eq!(mock.count(), 1);

    agent.set_usage_wait_enabled(true);
    agent.prompt(user("again")).await;
    pending(&agent).await;
    agent.shutdown().await;
    assert!(agent.pending_resume().is_none());
    tokio::time::sleep(2 * HOUR).await;
    assert_eq!(mock.count(), 2, "no resume after shutdown");
}

#[tokio::test(start_paused = true)]
async fn a_run_that_ends_without_a_limit_starts_the_next_episode_afresh() {
    let mock = Mock::new(vec![
        Reply::Fail(RATE_LIMIT.into()),
        text("resumed"),
        Reply::Fail(RATE_LIMIT.into()),
        text("never"),
    ]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    pending(&agent).await;
    tokio::time::sleep(15 * MIN + SLACK).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the resumed turn ran and ended without a limit");

    agent.prompt(user("again")).await;
    let p = pending(&agent).await;
    assert_eq!(p.source, ResumeSource::Probe);
    assert!(
        p.at >= now_ms() + 15 * 60_000 - 1_000 && p.at <= now_ms() + 15 * 60_000,
        "the new episode's first probe is 15 minutes, not the next one"
    );
}

#[tokio::test(start_paused = true)]
async fn the_resumed_turn_comes_after_the_earlier_conversation() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("resumed")]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;
    pending(&agent).await;
    tokio::time::sleep(16 * MIN).await;
    agent.wait_idle().await;
    let sent = mock.request(1).messages;
    assert!(!is_resume(&sent[0]), "the first request is the user's own");
    assert!(sent.last().is_some_and(is_resume), "the resume is the new turn");
    assert_eq!(resume_turns(&mock), 1);
}

#[tokio::test(start_paused = true)]
async fn a_reset_past_the_eight_hour_cap_is_reported_and_never_resumed() {
    let reset = now_ms() + 9 * 3_600_000;
    let source: Arc<dyn UsageSource> = Arc::new(Windows(vec![exhausted_until(reset)]));
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("never")]);
    let agent = agent(&mock, Some(source));
    agent.prompt(user("go")).await;

    let mut note = None;
    for _ in 0..200 {
        note = agent.usage_wait_note();
        if note.is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let note = note.expect("the give-up note");
    assert!(
        note.starts_with("usage-wait: not resuming, the reset is at ")
            && note.ends_with(", past the 8 h wait cap. Continue by hand."),
        "{note}"
    );
    assert!(agent.pending_resume().is_none(), "nothing is scheduled");
    tokio::time::sleep(10 * HOUR).await;
    assert_eq!(mock.count(), 1, "no resume was sent");
    assert_eq!(resume_turns(&mock), 0);
}

/// Away mode does not report the work as done while a resume may come.
#[tokio::test(start_paused = true)]
async fn work_is_pending_from_the_limit_until_the_resume_is_cancelled() {
    let gate = Arc::new(Notify::new());
    let source: Arc<dyn UsageSource> = Arc::new(Gated(gate.clone(), vec![exhausted_until(now_ms() + 3_600_000)]));
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into())]);
    let agent = agent(&mock, Some(source));
    agent.prompt(user("go")).await;
    assert!(agent.is_idle() && agent.pending_resume().is_none());
    assert!(agent.work_pending(), "the reset is being looked up");
    gate.notify_one();
    pending(&agent).await;
    assert!(agent.work_pending(), "the resume is scheduled");
    assert!(agent.cancel_usage_wait());
    assert!(!agent.work_pending(), "nothing comes any more");
}

/// The user opens another session while a resume waits: "continue the previous task" must not be said to that one.
#[tokio::test(start_paused = true)]
async fn a_pending_resume_does_not_follow_into_another_session() {
    let mock = Mock::new(vec![Reply::Fail(RATE_LIMIT.into()), text("resumed")]);
    let windows: Arc<dyn UsageSource> = Arc::new(Windows(vec![exhausted_until(now_ms() + 15 * 60_000)]));
    let agent = agent(&mock, Some(windows));
    agent.set_session_id(Some("one".into()));
    agent.prompt(user("work")).await;
    pending(&agent).await;
    agent.switch_conversation(Some("two".into()), Vec::new(), true);
    assert!(agent.pending_resume().is_none());
    tokio::time::sleep(HOUR).await;
    assert_eq!(mock.count(), 1, "nothing was sent into the other session");
    assert!(!agent.work_pending());
}
