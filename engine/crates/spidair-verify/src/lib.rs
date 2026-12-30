//! Auto-verify and the effort ladder, ported from the Node extensions `auto-verify` and `effort-ladder`.
//!
//! After a successful edit of a non-test file the project's test command runs and its result is appended to the
//! edit's result (the model sees it there), when `settings.json` turns it on and the agent's bash gate lets the
//! command run as a bash call of that agent; bash output of a known test runner is shortened. The effort ladder starts
//! the model at `low` thinking and moves it to `medium` once, after the first failed verify.
//!
//! This crate holds the pure parts: the command rules, the output shaping, the verdict text, the on/off decisions and
//! the ladder state. [`Verify`] is the hook that ties them to an agent (a tool hook after each batch, a lifecycle hook
//! for the first prompt and the per-request thinking); [`process`] runs the command (no shell, a time limit, the
//! process group killed at the limit or on abort). The spidair crate's wiring builds the hook for each run.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod detect;
mod hook;
mod ladder;
mod process;
mod report;
mod settings;
mod shape;

pub use detect::{Family, Runner, is_test_path, parse_runner, pick_runner, runner_from_prompt};
pub use hook::{ENABLED_ENTRY, LADDER_ENTRY, PROMPT_ENTRY, SessionLog, Verify, VerifyInputs};
pub use ladder::{AFTER_FAILURE, Ladder, START, ladder_enabled};
pub use process::{Exec, MAX_OUTPUT, Process};
pub use report::{
    PASS_LINE, RunResult, RunStatus, TIMEOUT_SECS, VerifyReport, report, shape_bash_output, verdict_line,
};
pub use settings::VerifySettings;
pub use shape::{SHAPE_CAP, failed_names, result_counts, shape_test_output};

/// Tools whose successful call may change code (the verify runs after them).
pub const EDIT_TOOLS: [&str; 2] = ["write", "edit"];

/// Auto-verify runs only when `settings.json` turns it on (`autoVerify.enabled: true`), in every mode: it runs a
/// command the model can change (a `test` script, `conftest.py`), so it is never on by itself (operator, 30 Dec 2026).
/// A session's saved entry can only turn it off.
#[must_use]
pub fn verify_enabled(setting: Option<bool>, saved: Option<bool>) -> bool {
    setting == Some(true) && saved != Some(false)
}

/// Whether a tool call of `tool` on `path` starts a verify: an edit tool on a file that is not a test file.
#[must_use]
pub fn starts_verify(tool: &str, path: &str) -> bool {
    EDIT_TOOLS.contains(&tool) && !is_test_path(path)
}
