//! The settle timeout of `settle_events` (issue #32): an effects subscriber that does not pull its events within the settle
//! wait. The run goes on, the timeout is one line in `spidair.log`, and none of its text is drawn over the TUI.
//!
//! The app runs as a child (this test binary, `child_run`, selected by `--exact`) in a pty, with a test-only user extension
//! whose handler sleeps on `turn_end`. The relay that pulls the events runs the extensions' handlers, so it pulls nothing
//! while the handler sleeps. Unix only (pseudo-terminals).

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use spidair::run_with_args;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term};

/// Set for the child, which runs the app; unset, `child_run` does nothing.
const CHILD_VAR: &str = "SPIDAIR_SLOW_SUBSCRIBER_CHILD";
/// The handler's sleep: longer than the settle wait (2 s), so the relay pulls no event meanwhile.
const HANDLER_SLEEP: Duration = Duration::from_secs(4);
/// The line the timeout writes (`spidair.log` adds the `spidair: ` prefix).
const TIMEOUT_LINE: &str = "the subscribers did not handle the turn's events within 2 s; the run goes on";
/// The text the mock answers with: on the screen once the run has gone on.
const ANSWER: &str = "The slow run goes on.";
/// How long `spidair.log` may take to show the line: the settle wait, then the write.
const LOG_WAIT: Duration = Duration::from_secs(20);
/// The test-only extension's manifest, as `run_with_args` takes it.
const MANIFEST: &str = r#"id = "slow-subscriber"
name = "Slow subscriber"
version = "0.1.0"
api = "^1"
default_on = true
description = "Test-only user extension, compiled into the test binary."
"#;

/// A user extension whose handler on `turn_end` is slower than the settle wait.
struct SlowSubscriber;

impl Extension for SlowSubscriber {
    fn name(&self) -> &'static str {
        "slow-subscriber"
    }
    fn handles(&self, name: EventName) -> bool {
        name == EventName::TurnEnd
    }
    fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
        std::thread::sleep(HANDLER_SLEEP);
        Value::Null
    }
}

/// The child: runs the app with the slow extension when the parent set `CHILD_VAR`. Otherwise a no-op.
#[test]
fn child_run() {
    if std::env::var_os(CHILD_VAR).is_none() {
        return;
    }
    let extra: Vec<Box<dyn Extension>> = vec![Box::new(SlowSubscriber)];
    let _ = run_with_args(vec!["spidair"], extra, vec![MANIFEST]);
}

/// Panics with what the step was waiting for, the app's exit status, its log, its screen and the end of its output.
fn fail_step(term: &mut Term, log: &Path, step: &str) -> ! {
    let log_text = std::fs::read_to_string(log).unwrap_or_default();
    let raw = term.raw();
    let tail: String = raw
        .chars()
        .rev()
        .take(1500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    panic!(
        "{step} within {LOG_WAIT:?}; the app's exit code: {:?}\nspidair.log:\n{log_text}\nscreen:\n{}\nlast output:\n{tail}",
        term.exit_code(),
        term.screen()
    )
}

/// The timeout is in `spidair.log`, the screen holds none of its text, and the run goes on to its answer.
#[test]
fn a_slow_subscriber_is_logged_and_draws_nothing_on_the_screen() {
    let exe = std::env::current_exe().unwrap().display().to_string();
    a_slow_handler_does_not_hold_the_run(&exe, &[]);
}

/// The same for an engine that has one CPU, as in a container: it had one worker thread then, the handler held it, and
/// neither the wait nor anything else went on until the handler was done.
#[cfg(target_os = "linux")]
#[test]
fn with_one_cpu_a_slow_subscriber_still_does_not_hold_the_run() {
    let exe = std::env::current_exe().unwrap().display().to_string();
    a_slow_handler_does_not_hold_the_run("taskset", &["--cpu-list", &first_cpu(), &exe]);
}

/// The first CPU this process may run on.
#[cfg(target_os = "linux")]
fn first_cpu() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap();
    allowed.trim().split([',', '-']).next().unwrap().to_owned()
}

/// Runs the app with the slow extension as `program` with `before` ahead of the test binary's own arguments.
fn a_slow_handler_does_not_hold_the_run(program: &str, before: &[&str]) {
    let h = Harness::new(vec![Reply::Text(ANSWER.into())]);
    let mut args = before.to_vec();
    args.extend([
        "--exact",
        "slow_subscriber_pty::child_run",
        "--nocapture",
        "--test-threads=1",
    ]);
    let mut term = h.spawn_program(program, &args, &[(CHILD_VAR, "1")]);
    let log = h.agent.join("spidair.log");
    term.wait_for(MODEL);
    term.type_line("hello");
    let deadline = Instant::now() + LOG_WAIT;
    while !std::fs::read_to_string(&log).unwrap_or_default().contains(TIMEOUT_LINE) {
        if Instant::now() >= deadline {
            fail_step(&mut term, &log, &format!("{TIMEOUT_LINE:?} was not logged"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let screen = term.screen();
    if screen.contains("did not handle the turn's events") {
        fail_step(&mut term, &log, "the settle timeout is drawn over the TUI");
    }
    let deadline = Instant::now() + LOG_WAIT;
    while !term.screen().contains(ANSWER) {
        if Instant::now() >= deadline {
            fail_step(
                &mut term,
                &log,
                &format!("{ANSWER:?} was not drawn: the run did not go on"),
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    term.quit();
}
