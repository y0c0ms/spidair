//! The text the model sees after a verify, and the shaping of a bash result of a known runner. Pure.

use crate::detect::{Family, Runner};
use crate::shape::{SHAPE_CAP, failed_names, result_counts, shape_test_output};

/// The verify run's time limit, in seconds.
pub const TIMEOUT_SECS: u64 = 60;
/// The last line of a passing block: the model may stop.
pub const PASS_LINE: &str = "All tests pass. If the task is complete, reply in one short line and stop.";
const MAX_NAMES_IN_VERDICT: usize = 5;

/// How a verify run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStatus {
    /// The process exited; `None` when it was ended by a signal.
    Exit(Option<i32>),
    /// Killed at the time limit.
    Timeout,
    /// Stopped by the run's abort.
    Aborted,
    /// The program did not start (the message says why).
    Error(String),
}

/// One verify run: how it ended and its combined output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    /// How it ended.
    pub status: RunStatus,
    /// Stdout and stderr, in the order they arrived.
    pub output: String,
}

/// The verify outcome: whether the tests passed (for the ladder) and the text to append to the edit's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    /// True only for exit code 0.
    pub ok: bool,
    /// The appended block.
    pub text: String,
}

fn exit_text(code: Option<i32>) -> String {
    code.map_or_else(|| "null".to_owned(), |c| c.to_string())
}

/// The first line of the appended block. It says that the harness ran the tests, not the model: "Tests already ran" read
/// as a claim about the model's own actions, and in the 2026-12-02 bench three of thirty runs said the note was unclear
/// ("claiming tests had already run before I ran them myself"). It says there is no need to run them again unless the
/// code changed. A failure names the failing tests and never tells the model to skip them.
#[must_use]
pub fn verdict_line(family: Family, result: &RunResult, status: &str) -> String {
    let RunStatus::Exit(code) = result.status else {
        return format!("Tests did not finish after this edit ({status}).");
    };
    let names = failed_names(family, &result.output);
    let mut shown = names
        .iter()
        .take(MAX_NAMES_IN_VERDICT)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX_NAMES_IN_VERDICT {
        shown = format!("{shown}, +{} more", names.len() - MAX_NAMES_IN_VERDICT);
    }
    let which = if names.is_empty() {
        String::new()
    } else {
        format!(" Failing: {shown}.")
    };
    let counts = result_counts(family, &result.output);
    if code == Some(0) {
        let tally = counts.map_or_else(
            || "exit 0, all passed".to_owned(),
            |(p, f)| format!("{p} pass, {f} fail"),
        );
        return format!(
            "The harness ran the tests automatically after this edit (you did not): {tally}. No need to run them again unless you change code."
        );
    }
    let tally = counts.map_or_else(
        || format!("exit {}", exit_text(code)),
        |(p, f)| format!("{p} pass, {f} fail"),
    );
    format!(
        "The harness ran the tests automatically after this edit (you did not): {tally}.{which} Fix the failing tests before running them again."
    )
}

/// The report of one verify run. `redact` masks secrets in the output before it reaches the model (the caller passes the
/// secret guard's redaction; a function that returns its input leaves the output as it is).
#[must_use]
pub fn report(runner: &Runner, result: &RunResult, redact: &dyn Fn(&str) -> String) -> VerifyReport {
    let status = match &result.status {
        RunStatus::Timeout => format!("killed after {TIMEOUT_SECS} s"),
        RunStatus::Aborted => "aborted".to_owned(),
        RunStatus::Error(message) => format!("failed to start: {message}"),
        RunStatus::Exit(code) => format!("exit {}", exit_text(*code)),
    };
    let ok = result.status == RunStatus::Exit(Some(0));
    let body = shape_test_output(runner.family, &redact(result.output.trim()), SHAPE_CAP);
    let mut lines = vec![
        verdict_line(runner.family, result, &status),
        format!("[auto-verify] {} -> {status}", runner.command),
    ];
    if !body.is_empty() {
        lines.push(body);
    }
    if ok {
        lines.push(PASS_LINE.to_owned());
    }
    VerifyReport {
        ok,
        text: lines.join("\n"),
    }
}

/// The shortened text of a bash result when `command` is a known test runner; `None` when the command is not one, or
/// when the text is left as it is.
#[must_use]
pub fn shape_bash_output(command: &str, text: &str) -> Option<String> {
    let runner = crate::detect::parse_runner(command)?;
    let shaped = shape_test_output(runner.family, text, SHAPE_CAP);
    (shaped != text).then_some(shaped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::parse_runner;

    fn pytest() -> Runner {
        parse_runner("pytest -q").expect("runner")
    }

    fn exit(code: i32, output: &str) -> RunResult {
        RunResult {
            status: RunStatus::Exit(Some(code)),
            output: output.to_owned(),
        }
    }

    fn keep(text: &str) -> String {
        text.to_owned()
    }

    #[test]
    fn a_passing_run_says_the_tests_ran_and_ends_with_the_pass_line() {
        let r = report(&pytest(), &exit(0, "2 passed in 0.01s"), &keep);
        assert!(r.ok);
        assert_eq!(
            r.text,
            format!(
                "The harness ran the tests automatically after this edit (you did not): 2 pass, 0 fail. No need to run them again unless you change code.\n[auto-verify] pytest -q -> exit 0\n2 passed in 0.01s\n{PASS_LINE}"
            )
        );
    }

    #[test]
    fn the_first_line_gives_the_counts_and_says_not_to_run_the_tests_again() {
        let r = report(&pytest(), &exit(0, "=== 5 passed, 2 warnings in 0.3s ==="), &keep);
        assert_eq!(
            r.text.lines().next(),
            Some(
                "The harness ran the tests automatically after this edit (you did not): 5 pass, 0 fail. No need to run them again unless you change code."
            )
        );
    }

    #[test]
    fn a_failing_run_names_the_failing_tests_with_the_counts_and_never_says_to_skip_them() {
        let output = "FAILED tests/test_robot.py::test_name_is_stable - AssertionError\nFAILED tests/test_robot.py::test_names_are_unique - assert 1 == 2\n=== 2 failed, 3 passed in 0.2s ===";
        let r = report(&pytest(), &exit(1, output), &keep);
        assert!(!r.ok);
        let first = r.text.lines().next().unwrap_or_default();
        assert_eq!(
            first,
            "The harness ran the tests automatically after this edit (you did not): 3 pass, 2 fail. Failing: tests/test_robot.py::test_name_is_stable, tests/test_robot.py::test_names_are_unique. Fix the failing tests before running them again."
        );
        assert!(!r.text.contains(PASS_LINE));
        assert!(!r.text.to_lowercase().contains("skip"));
        assert!(r.text.contains("[auto-verify] pytest -q -> exit 1"));
    }

    #[test]
    fn verdict_without_counts_falls_back_to_the_exit_code_and_a_long_list_says_how_many_more() {
        let go = parse_runner("go test ./...").expect("runner");
        assert_eq!(
            verdict_line(go.family, &exit(0, "ok  \texample.com/x\t0.01s"), "exit 0"),
            "The harness ran the tests automatically after this edit (you did not): exit 0, all passed. No need to run them again unless you change code."
        );
        assert_eq!(
            verdict_line(go.family, &exit(1, "--- FAIL: TestX (0.00s)"), "exit 1"),
            "The harness ran the tests automatically after this edit (you did not): exit 1. Failing: TestX. Fix the failing tests before running them again."
        );
        let failures = (0..7)
            .map(|i| format!("FAILED t.py::test_{i} - x"))
            .collect::<Vec<_>>()
            .join("\n");
        let many = format!("{failures}\n=== 7 failed in 1s ===");
        assert_eq!(
            verdict_line(Family::Pytest, &exit(1, &many), "exit 1"),
            "The harness ran the tests automatically after this edit (you did not): 0 pass, 7 fail. Failing: t.py::test_0, t.py::test_1, t.py::test_2, t.py::test_3, t.py::test_4, +2 more. Fix the failing tests before running them again."
        );
    }

    #[test]
    fn a_failing_run_appends_the_shaped_output_without_the_pass_line() {
        let long = format!(
            "{}=== 1 failed in 0.1s ===",
            "=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)
        );
        let r = report(&pytest(), &exit(1, &long), &keep);
        assert!(r.text.starts_with("The harness ran the tests automatically after this edit (you did not): 0 pass, 1 fail. Fix the failing tests before running them again.\n[auto-verify] pytest -q -> exit 1"));
        assert!(r.text.contains("=== 1 failed in 0.1s ==="));
        assert!(!r.text.contains(PASS_LINE));
    }

    #[test]
    fn a_run_killed_at_the_timeout_has_no_ok_and_says_so() {
        let npm = parse_runner("npm test").expect("runner");
        let r = report(
            &npm,
            &RunResult {
                status: RunStatus::Timeout,
                output: String::new(),
            },
            &keep,
        );
        assert!(!r.ok);
        assert_eq!(
            r.text,
            "Tests did not finish after this edit (killed after 60 s).\n[auto-verify] npm test -> killed after 60 s"
        );
    }

    #[test]
    fn a_signal_exit_is_not_ok_and_prints_null() {
        let r = report(
            &pytest(),
            &RunResult {
                status: RunStatus::Exit(None),
                output: String::new(),
            },
            &keep,
        );
        assert!(!r.ok);
        assert!(r.text.contains("[auto-verify] pytest -q -> exit null"));
    }

    #[test]
    fn a_program_that_does_not_start_is_reported_and_not_ok() {
        let r = report(
            &pytest(),
            &RunResult {
                status: RunStatus::Error("No such file".into()),
                output: String::new(),
            },
            &keep,
        );
        assert!(!r.ok);
        assert!(
            r.text
                .starts_with("Tests did not finish after this edit (failed to start: No such file).")
        );
    }

    #[test]
    fn the_output_goes_through_the_redaction_before_it_is_shaped() {
        let r = report(&pytest(), &exit(0, "token=SECRET 2 passed"), &|t: &str| {
            t.replace("SECRET", "[redacted]")
        });
        assert!(r.text.contains("token=[redacted] 2 passed"));
        assert!(!r.text.contains("SECRET"));
    }

    #[test]
    fn a_bash_result_of_a_known_runner_is_shaped_and_others_are_left_alone() {
        let long = format!(
            "{}=== 1 failed in 0.1s ===",
            "=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)
        );
        let shaped = shape_bash_output("pytest -q", &long).expect("shaped");
        assert!(shaped.chars().count() <= SHAPE_CAP);
        assert!(shaped.ends_with("=== 1 failed in 0.1s ==="));
        assert_eq!(shape_bash_output("make test", &long), None);
        assert_eq!(shape_bash_output("pytest -q | tail", &long), None);
        assert_eq!(shape_bash_output("pytest -q", "short"), None);
    }
}
