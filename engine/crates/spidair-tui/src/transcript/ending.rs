//! How a finished call really ended, where its error flag says it badly: a call the guard or the operator refused did not
//! fail, it did not run; a check piped into another command ends with the pipe's exit code, so its failures look green.
//! Only the screen reads this: what the model is sent does not change.

use serde_json::Value;

use super::view::{Outcome, outcome_of};

/// The starts of the messages a refused call gets instead of a result (guard, approval mode, checkpoint, the operator).
const REFUSALS: [&str; 3] = ["Blocked by ", "Blocked: ", "Denied by the user: "];

/// Whether the failed result `output` says the call was refused. A program's own output carries its exit code, so a
/// command that printed one of these words and failed stays a failure.
fn refused(output: &str) -> bool {
    let refusal = REFUSALS.iter().any(|start| output.starts_with(start))
        || (output.starts_with("no answer within ") && !output.contains("timed out"));
    refusal && !output.contains("Command exited with code")
}

/// Whether the first words of a pipeline run a check whose failure its exit code would report.
fn runs_a_check(stage: &str) -> bool {
    let words: Vec<&str> = stage.split_whitespace().collect();
    // A search for those words in a file runs nothing.
    if matches!(
        words.first(),
        Some(&("grep" | "rg" | "cat" | "echo" | "printf" | "tail" | "head" | "sed" | "awk" | "git"))
    ) {
        return false;
    }
    let name = |word: &str| word.rsplit('/').next().unwrap_or_default().to_owned();
    words.iter().enumerate().any(|(at, word)| {
        let next = words.get(at + 1).copied().unwrap_or_default();
        match name(word).as_str() {
            "pytest" | "jest" | "vitest" | "tsc" | "ctest" | "make" | "mvn" | "gradle" | "gradlew" => true,
            "cargo" => matches!(next, "test" | "nextest" | "build" | "check" | "clippy"),
            "npm" | "yarn" | "pnpm" => matches!(next, "test" | "run" | "t"),
            "go" => matches!(next, "test" | "build" | "vet"),
            "-m" => matches!(next, "pytest" | "unittest"),
            _ => false,
        }
    })
}

/// Whether `command` pipes a check into another command without `pipefail`, so that its exit code is the other one's.
fn hides_the_exit_code(command: &str) -> bool {
    if command.contains("pipefail") {
        return false;
    }
    // `||` is not a pipe: it is taken out first, with the other ways one command follows another.
    command
        .replace("||", "\n")
        .replace("&&", "\n")
        .replace(';', "\n")
        .lines()
        .any(|pipeline| pipeline.split_once('|').is_some_and(|(first, _)| runs_a_check(first)))
}

/// Whether `line` reads as a test or build tool reporting a failure.
fn reports_a_failure(line: &str) -> bool {
    const STARTS: [&str; 10] = [
        "test result: FAILED",
        "error: test failed",
        "error: test run failed",
        "error: could not compile",
        "error[E",
        "FAIL [",
        "FAILED ",
        "--- FAIL:",
        "npm ERR!",
        "make: ***",
    ];
    let line = line.trim();
    STARTS.iter().any(|start| line.starts_with(start)) || line.contains(": error TS") || counts_failures(line)
}

/// A summary line that counts failed tests (`1 failed, 4 passed in 0.1s`, `Tests: 2 failed`), not `0 failed`.
fn counts_failures(line: &str) -> bool {
    let summary =
        line.contains("passed") || line.starts_with('=') || line.starts_with("Tests") || line.contains(" in ");
    let words: Vec<&str> = line.split_whitespace().collect();
    summary
        && words.windows(2).any(|pair| {
            let failed = pair[1].trim_end_matches([',', ';', '|']) == "failed";
            failed && pair[0].parse::<u32>().is_ok_and(|count| count > 0)
        })
}

/// How the finished call `tool` with `args` ended, given its error flag and its output.
pub(super) fn outcome(tool: &str, args: &Value, is_error: bool, output: &str) -> Option<Outcome> {
    if is_error {
        return if refused(output) {
            Some(Outcome::NotRun)
        } else {
            outcome_of(is_error, output)
        };
    }
    let command = args.get("command").and_then(Value::as_str).filter(|_| tool == "bash")?;
    (hides_the_exit_code(command) && output.lines().any(reports_a_failure)).then_some(Outcome::HiddenFailure)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn piped(command: &str, output: &str) -> bool {
        outcome("bash", &json!({ "command": command }), false, output) == Some(Outcome::HiddenFailure)
    }

    #[test]
    fn a_check_piped_away_that_reports_failures_is_not_green() {
        let runs = [
            "pytest | tail -8",
            "cd app && timeout 60 cargo test 2>&1 | tail -5",
            "cargo nextest run -p x 2>&1 | grep FAIL",
            "npm test 2>&1 | tee log",
            "python3 -m pytest -q | head",
            "python3 -m unittest discover | tail",
            "go test ./... | tail",
            "./gradlew test | tail",
        ];
        for command in runs {
            assert!(piped(command, "1 failed, 4 passed in 0.12s"), "{command}");
        }
        let outputs = [
            "test result: FAILED. 1 passed; 1 failed; 0 ignored",
            "error: could not compile `x` (lib) due to 1 previous error",
            "error[E0599]: no method named `pick`",
            "        FAIL [   0.1s] x::y",
            "FAILED tests/x.py::y - assert 1 == 2",
            "--- FAIL: TestX (0.00s)",
            "src/a.ts(1,2): error TS2322: no",
            "npm ERR! Test failed.",
            "make: *** [Makefile:2: test] Error 1",
            "===== 2 failed =====",
            "Tests: 1 failed, 3 total",
            "error: test failed, to rerun pass `--lib`",
            "error: test run failed",
        ];
        for output in outputs {
            assert!(piped("cargo test | tail", output), "{output}");
        }
    }

    #[test]
    fn a_success_stays_green_without_evidence() {
        let clean = "test result: ok. 5 passed; 0 failed; 0 ignored\n12 tests run: 12 passed, 0 skipped";
        assert!(!piped("cargo test | tail", clean), "nothing failed");
        // Not a check, not a pipe, a pipe that keeps the exit code, or words in a file.
        let others = [
            "cargo test",
            "cargo test || true",
            "cargo test && echo a | tail",
            "set -o pipefail; cargo test | tail",
            "grep 'cargo test' log | tail",
            "cat log | tail",
            "cargo fmt | tail",
            "ls | grep make",
            "npm view x | tail",
        ];
        for command in others {
            assert!(!piped(command, "1 failed, 4 passed"), "{command}");
        }
        assert!(
            !piped("pytest | tail", "the job that failed was retried 3 times"),
            "prose"
        );
        assert_eq!(
            outcome(
                "read",
                &json!({ "command": "pytest | tail" }),
                false,
                "1 failed, 2 passed"
            ),
            None,
            "only a command's output"
        );
    }

    #[test]
    fn a_refused_call_did_not_run() {
        let refused = [
            "Blocked by the command guard (git.reset-hard): no",
            "Blocked by approval mode ask: bash `rm x` needs approval and nobody can answer here.",
            "Blocked: could not checkpoint a (denied). Nothing was changed.",
            "Denied by the user: bash `rm x`. Do not retry it; ask the user how to proceed.",
            "no answer within 30 s: Blocked by the command guard (git.reset-hard): no",
        ];
        for output in refused {
            assert_eq!(
                outcome("bash", &json!({}), true, output),
                Some(Outcome::NotRun),
                "{output}"
            );
        }
        let failed = [
            "Blocked: the port is taken\n\nCommand exited with code 1",
            "no such file",
            "no answer within 5 s\ncommand timed out after 5 seconds",
        ];
        for output in failed {
            assert_ne!(
                outcome("bash", &json!({}), true, output),
                Some(Outcome::NotRun),
                "{output}"
            );
        }
    }
}
