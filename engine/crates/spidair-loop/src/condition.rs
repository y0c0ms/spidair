//! omp's `loop-condition.ts`: the `--until` / `--while` command and the verdict its exit status gives.
//!
//! Exit status is authoritative and stdout is ignored (`echo false` exits 0, so output and status disagree on the same
//! command, and every predicate an operator already reaches for — `test`, `grep -q`, `git diff --quiet` — speaks exit
//! codes). **Exit 1 is the only "the condition answered no" status.** Anything above that (127 command not found, 126
//! not executable, 2 syntax error) or no status at all means the condition itself is broken, and is reported as an
//! error text rather than read as "false": otherwise a typo'd condition ends a loop looking exactly like finished work,
//! which is the failure mode the condition exists to avoid.
//!
//! This module does no I/O. The host runs the command and fills a [`ConditionRun`].

use crate::decide::{Cause, Stop};
use crate::limit::short_duration;

/// The longest first line of output or of a start error that a notice quotes.
const QUOTE_CHARS: usize = 200;

/// The longest command text the footer label keeps.
const LABEL_CHARS: usize = 40;

/// `--until '<cmd>'` (stop when the command exits 0) or `--while '<cmd>'` (stop when it does not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// The shell command as the operator gave it.
    pub command: String,
    /// `true` for `--until` (continue while the command fails), `false` for `--while` (continue while it succeeds).
    pub until: bool,
}

impl Condition {
    /// `until `cargo test` succeeds` / `while `cargo test` succeeds`: the sentence the enable notice uses.
    pub fn describe(&self) -> String {
        format!("{} `{}` succeeds", self.word(), self.command)
    }

    /// The footer's short form: `until cargo test`. One line, whitespace collapsed, at most 40 characters of command.
    pub fn label(&self) -> String {
        format!("{} {}", self.word(), one_line(&self.command, LABEL_CHARS))
    }

    /// The flag the condition was given as, which is also the word its sentence starts with.
    fn word(&self) -> &'static str {
        if self.until { "until" } else { "while" }
    }
}

/// What running the command produced. The host runs it (this crate does no I/O); these are the facts it reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConditionRun {
    /// The exit status, when the command ran to the end (`None`: killed by a signal, or no status at all).
    pub exit_code: Option<i32>,
    /// The deadline passed before the command finished.
    pub timed_out: bool,
    /// The operator cancelled it (Esc).
    pub cancelled: bool,
    /// Captured stdout and stderr. The first non-empty line is quoted in an error, at most 200 characters of it.
    pub output: String,
    /// Why the command could not be started at all (`No such file or directory`, a spawn error).
    pub start_error: Option<String>,
}

/// What the condition says about continuing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The condition allows another round.
    Continue,
    /// The condition answered: stop, with the notice the host shows.
    Stop(Stop),
    /// The operator cancelled the command; the caller owns that UX, so there is no text.
    Aborted,
}

/// omp's `runLoopCondition` decision, with its wording: a broken condition is an error stop, never a "no".
///
/// A timed-out run also reports `cancelled`, so the deadline is checked first: a deadline is a broken condition, Esc
/// is not.
pub fn evaluate(condition: &Condition, run: &ConditionRun, timeout_ms: u64) -> Verdict {
    if let Some(error) = &run.start_error {
        return Verdict::Stop(Stop::new(
            Cause::Condition,
            format!(
                "Loop condition `{}` could not run: {}. Loop mode disabled.",
                condition.command,
                one_line(error, QUOTE_CHARS)
            ),
        ));
    }
    if run.timed_out {
        return Verdict::Stop(Stop::new(
            Cause::Condition,
            format!(
                "Loop condition `{}` timed out after {}. Loop mode disabled.",
                condition.command,
                short_duration(timeout_ms)
            ),
        ));
    }
    if run.cancelled {
        return Verdict::Aborted;
    }
    let stop = |text: String| Verdict::Stop(Stop::new(Cause::Condition, text));
    match (run.exit_code, condition.until) {
        (Some(0), true) => stop(format!(
            "Loop condition `{}` is now satisfied. Loop mode disabled.",
            condition.command
        )),
        (Some(1), false) => stop(format!(
            "Loop condition `{}` no longer holds. Loop mode disabled.",
            condition.command
        )),
        (Some(0), false) | (Some(1), true) => Verdict::Continue,
        (code, _) => stop(broken(&condition.command, code, &run.output)),
    }
}

/// The broken-condition sentence: the exit status, the first output line after a colon, then the same tail.
fn broken(command: &str, code: Option<i32>, output: &str) -> String {
    let status = match code {
        Some(n) => format!("exit {n}"),
        None => "no exit status".to_owned(),
    };
    let line = one_line(output, QUOTE_CHARS);
    let detail = if line.is_empty() {
        String::new()
    } else {
        format!(": {line}")
    };
    format!("Loop condition `{command}` failed ({status}){detail}. Loop mode disabled.")
}

/// The first non-empty line of `text`, its runs of whitespace collapsed to one space, at most `max` characters: a
/// notice and a footer line must stay one line.
fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}
