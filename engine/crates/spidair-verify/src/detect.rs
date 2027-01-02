//! Finds the verify command and the test runner family. Pure: a command runs without a shell, so it must be plain words
//! that match a known runner form (see `parse_runner`).

use regex::Regex;
use std::sync::LazyLock;

/// The test runner family; it picks the output rules (`shape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// pytest.
    Pytest,
    /// go test.
    Go,
    /// cargo test.
    Cargo,
    /// npm, pnpm and yarn test, node --test, jest and vitest.
    Js,
}

/// A verify command: its words joined by one space, the program and its arguments, and the runner family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    /// The words of the command, joined by one space.
    pub command: String,
    /// The first word.
    pub program: String,
    /// The other words.
    pub args: Vec<String>,
    /// The family of the runner.
    pub family: Family,
}

const FORMS: &[(&[&str], Family)] = &[
    (&["pytest"], Family::Pytest),
    (&["python", "-m", "pytest"], Family::Pytest),
    (&["python3", "-m", "pytest"], Family::Pytest),
    (&["npm", "test"], Family::Js),
    (&["pnpm", "test"], Family::Js),
    (&["yarn", "test"], Family::Js),
    (&["go", "test"], Family::Go),
    (&["cargo", "test"], Family::Cargo),
    (&["node", "--test"], Family::Js),
    (&["jest"], Family::Js),
    (&["vitest"], Family::Js),
];

/// The shell metacharacters, plus newlines.
const METACHARS: &[char] = &[';', '&', '|', '<', '>', '`', '$', '(', ')', '{', '}', '\r', '\n'];

/// A pattern written in this file. It compiles, or the tests that build it fail.
#[expect(clippy::expect_used, reason = "static patterns, checked by the tests")]
fn static_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern compiles")
}

static WORD: LazyLock<Regex> = LazyLock::new(|| static_regex(r"^[A-Za-z0-9_@%+=:,./-]+$"));
static BACKTICKED: LazyLock<Regex> = LazyLock::new(|| static_regex(r"`([^`\r\n]+)`"));

/// The runner for one command string, or `None` when it has a metacharacter, a word that is not plain, or no known
/// form. Quotes, backslashes and globs are rejected, not parsed.
#[must_use]
pub fn parse_runner(text: &str) -> Option<Runner> {
    if text.contains(METACHARS) {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() || !words.iter().all(|w| WORD.is_match(w)) {
        return None;
    }
    let (_, family) = FORMS
        .iter()
        .find(|(form, _)| form.len() <= words.len() && form.iter().zip(&words).all(|(f, w)| f == w))?;
    Some(Runner {
        command: words.join(" "),
        program: words[0].to_owned(),
        args: words[1..].iter().map(|w| (*w).to_owned()).collect(),
        family: *family,
    })
}

/// The first backticked span of a prompt that parses as a runner, or `None`. Other spans are skipped.
#[must_use]
pub fn runner_from_prompt(text: &str) -> Option<Runner> {
    BACKTICKED.captures_iter(text).find_map(|m| parse_runner(&m[1]))
}

/// Source order: the setting, then the environment, then the prompt. The first non-blank of the first two decides, and
/// if it does not parse there is no command: nothing falls through to the prompt.
#[must_use]
pub fn pick_runner(configured: Option<&str>, env: Option<&str>, prompt: Option<Runner>) -> Option<Runner> {
    let explicit = [configured, env]
        .into_iter()
        .map(|v| v.unwrap_or("").trim())
        .find(|v| !v.is_empty());
    match explicit {
        Some(command) => parse_runner(command),
        None => prompt,
    }
}

static TEST_BASENAMES: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        static_regex(r"^test_.*\.py$"),
        static_regex(r"_test\.py$"),
        static_regex(r"\.test\."),
        static_regex(r"\.spec\."),
        static_regex(r"_test\.go$"),
    ]
});

/// True for a test file: `test_*.py`, `*_test.py`, `*.test.*`, `*.spec.*`, `*_test.go`, or anything under a `tests`
/// directory. Backslashes count as separators, so Windows paths are read the same way.
#[must_use]
pub fn is_test_path(path: &str) -> bool {
    let normalized = path.strip_prefix('@').unwrap_or(path).replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let base = parts.last().copied().unwrap_or("");
    if TEST_BASENAMES.iter().any(|r| r.is_match(base)) {
        return true;
    }
    parts[..parts.len() - 1].contains(&"tests")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{starts_verify, verify_enabled};

    fn cmd(runner: Option<Runner>) -> Option<(String, Family)> {
        runner.map(|r| (r.command, r.family))
    }

    #[test]
    fn prompts_with_a_backticked_known_runner_give_the_runner() {
        assert_eq!(
            cmd(runner_from_prompt("Fix it. Check with `pytest -q`.")),
            Some(("pytest -q".into(), Family::Pytest))
        );
        assert_eq!(
            cmd(runner_from_prompt("Run `go test ./...` after.")),
            Some(("go test ./...".into(), Family::Go))
        );
        assert_eq!(
            cmd(runner_from_prompt("Use `cargo test -p x`")),
            Some(("cargo test -p x".into(), Family::Cargo))
        );
    }

    #[test]
    fn the_first_backticked_runner_wins_and_other_spans_are_skipped() {
        assert_eq!(
            cmd(runner_from_prompt("`rm -rf build` then `npm test` and `pytest`")),
            Some(("npm test".into(), Family::Js))
        );
    }

    #[test]
    fn prompts_without_a_usable_backticked_runner_give_nothing() {
        assert_eq!(runner_from_prompt("Just run the tests, no backticks: pytest"), None);
        assert_eq!(runner_from_prompt("Clean up with `rm -rf build`."), None);
        assert_eq!(runner_from_prompt("Check `pytest\nnext line`"), None);
    }

    #[test]
    fn a_metacharacter_anywhere_in_the_command_rejects_it() {
        for text in [
            "pytest -q | tail",
            "pytest; rm x",
            "pytest $HOME",
            "npm test && echo",
            "pytest `x`",
            "pytest (x)",
            "pytest\n-q",
        ] {
            assert_eq!(parse_runner(text), None, "{text}");
        }
    }

    #[test]
    fn parse_runner_needs_the_exact_runner_words_in_front_and_plain_words_after_them() {
        assert_eq!(
            cmd(parse_runner("python3 -m pytest tests/")),
            Some(("python3 -m pytest tests/".into(), Family::Pytest))
        );
        assert_eq!(parse_runner("python -m unittest"), None);
        assert_eq!(parse_runner("npm run build"), None);
        assert_eq!(parse_runner("pytest 'a b'"), None);
        assert_eq!(parse_runner("pytest a*.py"), None);
        assert_eq!(parse_runner(""), None);
        let r = parse_runner("node --test  test/a.js").expect("runner");
        assert_eq!(r.program, "node");
        assert_eq!(r.args, ["--test", "test/a.js"]);
        assert_eq!(r.command, "node --test test/a.js");
    }

    #[test]
    fn the_setting_wins_over_the_environment_and_the_environment_over_the_prompt() {
        let prompt = || parse_runner("pytest");
        assert_eq!(
            pick_runner(Some("go test ./..."), Some("npm test"), prompt()).map(|r| r.family),
            Some(Family::Go)
        );
        assert_eq!(
            pick_runner(None, Some("npm test"), prompt()).map(|r| r.family),
            Some(Family::Js)
        );
        assert_eq!(
            pick_runner(Some("  "), Some("cargo test"), prompt()).map(|r| r.family),
            Some(Family::Cargo)
        );
        assert_eq!(
            pick_runner(None, None, prompt()).map(|r| r.family),
            Some(Family::Pytest)
        );
    }

    #[test]
    fn a_configured_command_that_does_not_parse_gives_nothing_even_with_a_prompt_runner() {
        assert_eq!(pick_runner(Some("rm -rf ."), None, parse_runner("pytest")), None);
        assert_eq!(
            pick_runner(Some("rm -rf ."), Some("go test"), parse_runner("pytest")),
            None
        );
    }

    #[test]
    fn no_source_gives_nothing() {
        assert_eq!(pick_runner(None, None, None), None);
        assert_eq!(pick_runner(Some(""), Some("   "), None), None);
    }

    #[test]
    fn test_files_are_recognised_by_name_and_by_a_tests_directory() {
        for path in [
            "tests/robot.py",
            "pkg/tests/x.go",
            "robot_test.py",
            "test_robot.py",
            "robot.test.ts",
            "src/robot.spec.js",
            "pkg/robot_test.go",
            "@tests/a.py",
            "tests\\win.py",
        ] {
            assert!(is_test_path(path), "{path}");
        }
    }

    #[test]
    fn source_files_are_not_test_files() {
        for path in [
            "robot.py",
            "src/robot.ts",
            "robot.go",
            "src/contest/x.py",
            "testing/robot.py",
            "src/attest.py",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    #[test]
    fn verify_enabled_matrix() {
        // Off unless settings.json turns it on, whatever the mode (operator, 30 Dec 2026).
        assert!(!verify_enabled(None, None));
        assert!(!verify_enabled(Some(false), None));
        assert!(verify_enabled(Some(true), None));
        // A saved session entry can turn it off, never on.
        assert!(!verify_enabled(Some(true), Some(false)));
        assert!(!verify_enabled(None, Some(true)));
        assert!(verify_enabled(Some(true), Some(true)));
    }

    #[test]
    fn starts_verify_needs_an_edit_tool_and_a_source_file() {
        assert!(starts_verify("edit", "robot.py"));
        assert!(starts_verify("write", "src/a.rs"));
        assert!(!starts_verify("edit", "tests/robot.py"));
        assert!(!starts_verify("bash", "robot.py"));
    }
}
