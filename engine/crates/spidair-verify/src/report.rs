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

/// True when the output shows no test ran: zero pass and zero fail, or only `[no test files]` lines.
fn no_tests_ran(family: Family, output: &str) -> bool {
    match result_counts(family, output) {
        Some((0, 0)) => true,
        Some(_) => false,
        None => {
            let mut lines = output.lines().map(str::trim).filter(|l| !l.is_empty()).peekable();
            // A quiet runner prints nothing at all; that says nothing about how many tests ran.
            lines.peek().is_some() && lines.all(|l| l.contains("[no test files]"))
        }
    }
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
        if no_tests_ran(family, &result.output) {
            return "The harness ran the tests automatically after this edit (you did not): no tests ran. Check the test command's filter or the test files before trusting this result.".to_owned();
        }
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
    let ok = result.status == RunStatus::Exit(Some(0)) && !no_tests_ran(runner.family, &result.output);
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

fn is_bash_status(line: &str) -> bool {
    line.starts_with("Command timed out after ")
        || line == "Command aborted"
        || line == "Command terminated without an exit code"
        || (line.starts_with("exit ") && line.ends_with(" (last command)"))
}

fn is_bash_notice(line: &str) -> bool {
    line.contains("Full output: ") || line.contains("Could not save the full output:")
}

/// Splits off bash's trailing status and `Full output:` notice; the flag says the run timed out or was aborted.
fn split_bash_suffix(text: &str) -> (String, String, bool) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let mut start = end;
    let mut stopped = false;
    if end > 0 && is_bash_status(lines[end - 1]) {
        let status = lines[end - 1];
        stopped = status.starts_with("Command timed out after ") || status == "Command aborted";
        start = end - 1;
        let mut before = start;
        while before > 0 && lines[before - 1].trim().is_empty() {
            before -= 1;
        }
        if before > 0 && is_bash_notice(lines[before - 1]) {
            start = before - 1;
        }
    } else if end > 0 && is_bash_notice(lines[end - 1]) {
        start = end - 1;
    }
    if start == end {
        return (text.to_owned(), String::new(), false);
    }
    (lines[..start].join("\n"), lines[start..].join("\n"), stopped)
}

/// The shortened text of a bash result when `command` is a known test runner; `None` when the command is not one, or
/// when the text is left as it is. A run that timed out or was aborted is left whole.
#[must_use]
pub fn shape_bash_output(command: &str, text: &str) -> Option<String> {
    let runner = crate::detect::parse_runner(command)?;
    let (body, suffix, stopped) = split_bash_suffix(text);
    if stopped {
        return None;
    }
    let shaped = shape_test_output(runner.family, &body, SHAPE_CAP);
    let mut out = shaped;
    if !suffix.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&suffix);
    }
    (out != text).then_some(out)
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
        assert!(shaped.contains("=== 1 failed in 0.1s ==="));
        assert_eq!(shape_bash_output("make test", &long), None);
        assert_eq!(shape_bash_output("pytest -q | tail", &long), None);
        assert_eq!(shape_bash_output("pytest -q", "short"), None);
    }

    #[test]
    fn bash_status_and_full_output_lines_are_kept_after_shaping() {
        let long = format!(
            "{}=== 1 failed in 0.1s ===",
            "=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)
        );
        let with_exit = format!("{long}\nexit 101 (last command)");
        let shaped = shape_bash_output("pytest -q", &with_exit).expect("shaped");
        assert!(
            shaped.ends_with("\nexit 101 (last command)"),
            "on its own line: {shaped}"
        );
        let with_full = format!("{long}\n[Showing lines 1-200 of 200. Full output: /tmp/full.log]");
        let shaped = shape_bash_output("pytest -q", &with_full).expect("shaped");
        assert!(shaped.contains("Full output: /tmp/full.log"), "{shaped}");
        let timed_out = format!("{long}\n\nCommand timed out after 100 seconds");
        assert_eq!(shape_bash_output("pytest -q", &timed_out), None, "left whole");
        let aborted = format!("{long}\n\nCommand aborted");
        assert_eq!(shape_bash_output("pytest -q", &aborted), None, "left whole");
    }

    #[test]
    fn zero_tests_ran_says_so_and_never_says_all_tests_pass() {
        let r = report(
            &parse_runner("cargo test -p x wrong_filter").expect("runner"),
            &exit(0, "test result: ok. 0 passed; 0 failed; 0 ignored"),
            &keep,
        );
        assert!(!r.text.contains(PASS_LINE), "{}", r.text);
        assert!(r.text.contains("no tests ran"), "{}", r.text);
        assert!(!r.text.contains("All tests pass"), "{}", r.text);
        let go = parse_runner("go test ./...").expect("runner");
        let r = report(&go, &exit(0, "?   example.com/x [no test files]"), &keep);
        assert!(!r.text.contains(PASS_LINE), "{}", r.text);
        assert!(r.text.contains("no tests ran"), "{}", r.text);
        assert!(!r.ok);
        let quiet = parse_runner("yarn test").expect("runner");
        let r = report(&quiet, &exit(0, ""), &keep);
        assert!(r.ok, "no output is not 'no tests': {}", r.text);
    }

    #[test]
    fn only_bashs_own_trailing_lines_are_split_off_the_output() {
        const EXIT: &str = "exit 1 (last command)";
        const NOTICE: &str = "[Full output: /tmp/full.log]";
        // (text, body, suffix): the body is shaped, the suffix is kept as bash wrote it. An empty suffix: nothing split.
        let cases = [
            (format!("out\n{EXIT}"), "out", EXIT.to_owned()),
            (format!("out\n{EXIT}\n\n"), "out", format!("{EXIT}\n\n")),
            (format!("out\n{NOTICE}\n\n{EXIT}"), "out", format!("{NOTICE}\n\n{EXIT}")),
            (format!("out\n{NOTICE}"), "out", NOTICE.to_owned()),
            (format!("\n\n{EXIT}"), "\n", EXIT.to_owned()),
            (EXIT.to_owned(), "", EXIT.to_owned()),
            ("out\nexit the loop".to_owned(), "out\nexit the loop", String::new()),
            (
                "out\nran (last command)".to_owned(),
                "out\nran (last command)",
                String::new(),
            ),
            ("\n\n".to_owned(), "\n\n", String::new()),
        ];
        for (text, body, suffix) in cases {
            let (got_body, got_suffix, stopped) = split_bash_suffix(&text);
            assert_eq!((got_body.as_str(), got_suffix), (body, suffix), "{text:?}");
            assert!(!stopped, "{text:?}");
        }
    }
}
