//! Shapes test output for the model: the failed test names, the first failure blocks and the summary, within a cap.
//! Short output is returned as it is, and so is output of an unknown runner. Pure.

use std::sync::LazyLock;

use regex::Regex;

use crate::detect::Family;

/// The longest shaped text, in characters.
pub const SHAPE_CAP: usize = 1500;
const MAX_BLOCKS: usize = 2;
const BLOCK_CAP: usize = 600;
const MAX_NAMES: usize = 20;
const TAIL_LINES: usize = 10;
const NOTICE: &str = "\n[auto-verify: output shortened]";

/// The patterns of one runner family.
struct Rules {
    /// The first line of a failure block.
    start: Regex,
    /// A line that closes a block, besides the next block start and the summary.
    stop: Option<Regex>,
    /// Takes the indented lines just above the start line too (go prints a test's log before its FAIL line).
    leading: bool,
    /// Summary lines; they are kept at the end.
    summary: Regex,
    /// The failed test name on a line, if the line names one.
    name: fn(&str) -> Option<&str>,
    /// A line prefix that keeps the block open although `stop` matches (go's `panic:` line).
    keep_stop: Option<&'static str>,
    /// A line the start pattern and the name rule skip (jest's `● Console`, node's `✖ failing tests:`).
    skip: Option<fn(&str) -> bool>,
}

fn group1<'a>(re: &Regex, line: &'a str) -> Option<&'a str> {
    re.captures(line).and_then(|c| c.get(1)).map(|m| m.as_str())
}

/// A pattern written in this file. It compiles, or the tests that build it fail.
#[expect(clippy::expect_used, reason = "static patterns, checked by the tests")]
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern compiles")
}

static PYTEST: LazyLock<Rules> = LazyLock::new(|| Rules {
    start: re(r"^_{3,} .+ _{3,}\s*$"),
    stop: Some(re(r"^=+ .* =+\s*$")),
    leading: false,
    summary: re(r"^=+ .*\b(?:passed|failed|errors?|no tests ran)\b.* =+\s*$"),
    name: pytest_name,
    keep_stop: None,
    skip: None,
});

/// The test name of a pytest `FAILED` line: up to ` - ` or the end of the line, so a bracket with a space is kept.
fn pytest_name(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("FAILED ")?;
    Some(rest.split(" - ").next().unwrap_or(rest).trim_end())
}

static GO: LazyLock<Rules> = LazyLock::new(|| Rules {
    start: re(r"^--- FAIL: "),
    stop: Some(re(r"^\S")),
    leading: true,
    summary: re(r"^(?:FAIL|ok|PASS)\b"),
    name: |line| group1(&GO_FAIL, line),
    keep_stop: Some("panic:"),
    skip: None,
});
static GO_FAIL: LazyLock<Regex> = LazyLock::new(|| re(r"^--- FAIL: (\S+)"));

static CARGO: LazyLock<Rules> = LazyLock::new(|| Rules {
    start: re(r"^---- .+ stdout ----\s*$"),
    stop: Some(re(r"^(?:failures:|test result:)")),
    leading: false,
    summary: re(r"^test result: "),
    name: |line| group1(&CARGO_STDOUT, line).or_else(|| group1(&CARGO_FAILED, line)),
    keep_stop: None,
    skip: None,
});
static CARGO_STDOUT: LazyLock<Regex> = LazyLock::new(|| re(r"^---- (.+) stdout ----\s*$"));
static CARGO_FAILED: LazyLock<Regex> = LazyLock::new(|| re(r"^test (\S+) \.\.\. FAILED$"));

static JS: LazyLock<Rules> = LazyLock::new(|| Rules {
    start: re(r"^\s*(?:✖|×|✕|●|not ok\b)"),
    stop: None,
    leading: false,
    summary: re(
        r"^ℹ (?:tests|suites|pass|fail|cancelled|skipped|todo|duration_ms)\b|^# (?:tests|suites|pass|fail|cancelled|skipped|todo|duration_ms)\b|^\s*(?:Tests|Test Suites|Test Files)\b.*\d",
    ),
    name: js_name,
    keep_stop: None,
    skip: Some(js_skip),
});
static JS_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*(?:✖|×|✕|●|not ok \d+ -)\s*(.+?)(?:\s+\(\d+(?:\.\d+)?\s?m?s\))?\s*$"));

/// Lines jest and node print as headings, not failed tests.
fn js_skip(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("● Console") || t.starts_with("✖ failing tests")
}

fn js_name(line: &str) -> Option<&str> {
    if js_skip(line) {
        return None;
    }
    group1(&JS_NAME, line)
}

fn rules(family: Family) -> &'static Rules {
    match family {
        Family::Pytest => &PYTEST,
        Family::Go => &GO,
        Family::Cargo => &CARGO,
        Family::Js => &JS,
    }
}

/// The failed test names in the output, in order, without repeats.
#[must_use]
pub fn failed_names(family: Family, text: &str) -> Vec<String> {
    let rules = rules(family);
    let mut names: Vec<String> = Vec::new();
    for line in text.split('\n') {
        if rules.skip.is_some_and(|skip| skip(line)) {
            continue;
        }
        if let Some(name) = (rules.name)(line)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

static PASSED: LazyLock<Regex> = LazyLock::new(|| re(r"(\d+) passed\b"));
static FAILED_OR_ERRORS: LazyLock<Regex> = LazyLock::new(|| re(r"(\d+) (?:failed|errors?)\b"));
static COUNT_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*=*\s*\d+ (?:passed|failed|errors?)\b"));
static NODE_PASS: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:ℹ|#) pass\s+(\d+)"));
static NODE_FAIL: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:ℹ|#) fail\s+(\d+)"));

/// Pass and fail counts from the runner's summary lines, or `None` when the output has none (go test, for one).
#[must_use]
pub fn result_counts(family: Family, text: &str) -> Option<(u64, u64)> {
    let rules = rules(family);
    let (mut pass, mut fail, mut found) = (0u64, 0u64, false);
    for line in text.split('\n') {
        // pytest -q prints its summary without the === frame.
        if !rules.summary.is_match(line) && !COUNT_LINE.is_match(line) {
            continue;
        }
        // Jest and vitest print a file count and a test count; only the tests line is the count.
        if family == Family::Js {
            let t = line.trim_start();
            if t.starts_with("Test Suites") || t.starts_with("Test Files") {
                continue;
            }
        }
        for m in PASSED.captures_iter(line) {
            pass += m[1].parse::<u64>().unwrap_or(0);
            found = true;
        }
        for m in FAILED_OR_ERRORS.captures_iter(line) {
            fail += m[1].parse::<u64>().unwrap_or(0);
            found = true;
        }
        // node --test prints "ℹ pass 2" and "ℹ fail 0".
        if let Some(m) = NODE_PASS.captures(line) {
            pass += m[1].parse::<u64>().unwrap_or(0);
            found = true;
        }
        if let Some(m) = NODE_FAIL.captures(line) {
            fail += m[1].parse::<u64>().unwrap_or(0);
            found = true;
        }
    }
    found.then_some((pass, fail))
}

/// The first line of a block that starts at `i`, taking the indented lines above it (not before `claimed`).
fn leading_start(lines: &[&str], claimed: usize, i: usize) -> usize {
    let mut from = i;
    while from > claimed && lines[from - 1].starts_with(char::is_whitespace) {
        from -= 1;
    }
    from
}

/// The blocks of failure lines, each as its own list of lines (trailing blank lines dropped).
fn blocks_of(lines: &[&str], rules: &Rules) -> Vec<Vec<String>> {
    let mut blocks: Vec<Vec<String>> = Vec::new();
    // The block still taking lines, as an index into `blocks`.
    let mut open: Option<usize> = None;
    // Lines before this index already belong to a block, or closed one.
    let mut claimed = 0;
    for (i, line) in lines.iter().enumerate() {
        if rules.start.is_match(line) && !rules.skip.is_some_and(|skip| skip(line)) {
            let from = if rules.leading {
                leading_start(lines, claimed, i)
            } else {
                i
            };
            blocks.push(lines[from..=i].iter().map(|l| (*l).to_owned()).collect());
            open = Some(blocks.len() - 1);
            // The start line is not indented, so the walk up from a later block stops at it.
            claimed = i;
        } else if rules.summary.is_match(line)
            || (rules.stop.as_ref().is_some_and(|s| s.is_match(line))
                && !rules.keep_stop.is_some_and(|prefix| line.starts_with(prefix)))
        {
            open = None;
            claimed = i + 1;
        } else if let Some(b) = open {
            blocks[b].push((*line).to_owned());
            claimed = i + 1;
        }
    }
    for block in &mut blocks {
        while block.last().is_some_and(|l| l.trim().is_empty()) {
            block.pop();
        }
    }
    blocks
}

/// The last `n` non-blank lines, trailing whitespace trimmed.
fn last_lines(lines: &[&str], n: usize) -> Vec<String> {
    let kept: Vec<&str> = lines.iter().copied().filter(|l| !l.trim().is_empty()).collect();
    kept[kept.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.trim_end().to_owned())
        .collect()
}

fn dedup_keep_order(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// The shaped text for one run. Text within `cap` characters is returned as it is.
#[must_use]
pub fn shape_test_output(family: Family, text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_owned();
    }
    let rules = rules(family);
    let lines: Vec<&str> = text.split('\n').collect();
    let names = dedup_keep_order(lines.iter().filter_map(|l| (rules.name)(l).map(str::to_owned)));
    let blocks = blocks_of(&lines, rules);
    let detailed: Vec<&Vec<String>> = blocks.iter().filter(|b| b.len() > 1).collect();
    let chosen_src: Vec<&Vec<String>> = if detailed.is_empty() {
        blocks.iter().collect()
    } else {
        detailed
    };
    let chosen: Vec<String> = chosen_src
        .into_iter()
        .take(MAX_BLOCKS)
        .map(|b| b.join("\n").chars().take(BLOCK_CAP).collect())
        .collect();
    let summary = dedup_keep_order(
        lines
            .iter()
            .filter(|l| rules.summary.is_match(l))
            .map(|l| l.trim_end().to_owned()),
    );
    let tail_summary = if summary.is_empty() {
        last_lines(&lines, 1)
    } else {
        summary.clone()
    };

    let counts = result_counts(family, text);
    // Read only where no name was found (the branch with a summary and no blocks).
    let failed_run = counts.is_some_and(|(_, fail)| fail > 0)
        || summary.iter().any(|l| {
            ["FAIL", "failed", "error", "not ok", "✖", "[build failed]"]
                .iter()
                .any(|m| l.contains(m))
        });

    let mut parts: Vec<String> = Vec::new();
    if !names.is_empty() {
        let shown = names.iter().take(MAX_NAMES).cloned().collect::<Vec<_>>().join(", ");
        let more = if names.len() > MAX_NAMES {
            format!(" (+{} more)", names.len() - MAX_NAMES)
        } else {
            String::new()
        };
        parts.push(format!("Failed: {shown}{more}"));
    }
    if !chosen.is_empty() {
        parts.extend(chosen);
        parts.extend(tail_summary);
    } else if !names.is_empty() {
        parts.extend(tail_summary);
    } else if !summary.is_empty() {
        parts.extend(summary);
        if failed_run {
            parts.push(last_lines(&lines, TAIL_LINES).join("\n"));
        }
    } else {
        parts.push(last_lines(&lines, TAIL_LINES).join("\n"));
    }

    let out = parts.join("\n");
    let keep = cap.saturating_sub(NOTICE.chars().count());
    if out.chars().count() <= keep {
        return format!("{out}{NOTICE}");
    }
    let head: String = out.chars().take(keep).collect();
    format!("{head}{NOTICE}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(family: Family, text: &str) -> String {
        shape_test_output(family, text, SHAPE_CAP)
    }

    fn push(out: &mut String, text: &str) {
        out.push_str(text);
    }

    fn block(title: &str, body: &str) -> String {
        format!("_____ {title} _____\n{body}\n")
    }

    #[test]
    fn pytest_failures_keep_the_names_the_first_two_blocks_and_the_summary() {
        let mut out = String::new();
        for i in 0..6 {
            out.push_str(&block(
                &format!("test_case_{i}"),
                &format!("E       assert {i} == 2\n{}", "x".repeat(400)),
            ));
            push(
                &mut out,
                &format!("FAILED tests/test_a.py::test_case_{i} - AssertionError\n"),
            );
        }
        out.push_str("=========== 6 failed, 2 passed in 0.31s ===========\n");
        let s = shaped(Family::Pytest, &out);
        assert!(s.chars().count() <= SHAPE_CAP);
        assert!(s.starts_with("Failed: tests/test_a.py::test_case_0, tests/test_a.py::test_case_1"));
        assert!(s.contains("_____ test_case_0 _____"));
        assert!(s.contains("_____ test_case_1 _____"));
        assert!(!s.contains("_____ test_case_2 _____"));
        assert!(s.contains("=========== 6 failed, 2 passed in 0.31s ==========="));
        assert!(s.ends_with(NOTICE));
    }

    #[test]
    fn go_failures_keep_the_names_and_the_package_summary() {
        let mut out = String::new();
        for i in 0..4 {
            push(
                &mut out,
                &format!("=== RUN   TestX{i}\n    x_test.go:{i}: expected {}\n", "y".repeat(400)),
            );
            push(&mut out, &format!("--- FAIL: TestX{i} (0.00s)\n"));
        }
        out.push_str("FAIL\texample.com/x\t0.01s\n");
        let s = shaped(Family::Go, &out);
        assert!(s.starts_with("Failed: TestX0, TestX1, TestX2, TestX3"));
        assert!(s.contains("--- FAIL: TestX0 (0.00s)"));
        assert!(s.contains("FAIL\texample.com/x\t0.01s"));
        assert!(s.ends_with(NOTICE));
    }

    #[test]
    fn cargo_failures_keep_the_names_the_first_block_and_the_result_line() {
        let mut out = String::from("running 2 tests\n");
        push(
            &mut out,
            &format!(
                "test a::one ... FAILED\ntest a::two ... FAILED\n\nfailures:\n\n---- a::one stdout ----\n{}\n",
                "z".repeat(1600)
            ),
        );
        out.push_str("---- a::two stdout ----\nboom\n---- a::three stdout ----\nbang\n\nfailures:\n    a::one\n\ntest result: FAILED. 0 passed; 3 failed; 0 ignored\n");
        let s = shaped(Family::Cargo, &out);
        assert!(s.starts_with("Failed: a::one, a::two, a::three"));
        assert!(s.contains("---- a::one stdout ----"));
        assert!(s.contains("---- a::two stdout ----"));
        assert!(!s.contains("---- a::three stdout ----"));
        assert!(s.contains("test result: FAILED. 0 passed; 3 failed; 0 ignored"));
        assert!(s.ends_with(NOTICE));
    }

    #[test]
    fn node_test_failures_keep_the_names_and_the_summary() {
        let mut out = String::new();
        for i in 0..3 {
            push(&mut out, &format!("✖ case {i} ({i}ms)\n  {}\n", "q".repeat(500)));
        }
        out.push_str("ℹ tests 3\nℹ pass 0\nℹ fail 3\n");
        let s = shaped(Family::Js, &out);
        assert!(s.starts_with("Failed: case 0, case 1, case 2"));
        assert!(s.contains("ℹ tests 3\nℹ pass 0\nℹ fail 3"));
        assert!(s.ends_with(NOTICE));
    }

    #[test]
    fn long_passing_output_keeps_only_the_summary_line() {
        let out = format!("{}\n=== 40 passed in 1.2s ===", "ok line\n".repeat(400));
        assert_eq!(
            shaped(Family::Pytest, &out),
            format!("=== 40 passed in 1.2s ==={NOTICE}")
        );
    }

    #[test]
    fn output_that_is_already_short_is_returned_unchanged_failures_included() {
        let out = "FAILED t.py::a - x\n=== 1 failed in 0.1s ===";
        assert_eq!(shaped(Family::Pytest, out), out);
    }

    #[test]
    fn a_failure_without_a_block_or_name_falls_back_to_the_last_lines_within_the_cap() {
        let out = format!("{}last words", "noise line here\n".repeat(200));
        // The end of the output is what is kept, with the notice that says the rest is gone.
        let s = shape_test_output(Family::Js, &out, SHAPE_CAP);
        assert!(s.chars().count() <= SHAPE_CAP);
        assert!(s.ends_with(&format!("noise line here\nlast words{NOTICE}")), "{s:?}");
        // A cap smaller than those lines still holds, and says that it cut.
        let cut = shape_test_output(Family::Js, &out, 200);
        assert!(cut.chars().count() <= 200);
        assert!(cut.ends_with(NOTICE), "{cut:?}");
    }

    #[test]
    fn the_cap_holds_with_a_notice_when_the_text_is_cut() {
        let out = format!(
            "FAILED t.py::a - x\n_____ a _____\n{}\n=== 1 failed ===",
            "w".repeat(3000)
        );
        let s = shape_test_output(Family::Pytest, &out, 120);
        assert!(s.chars().count() <= 120);
        assert!(s.ends_with(NOTICE));
        let fits = shape_test_output(Family::Pytest, &out, SHAPE_CAP);
        assert!(fits.chars().count() <= SHAPE_CAP);
        assert!(fits.ends_with(NOTICE), "removed lines are always noted");
    }

    #[test]
    fn result_counts_reads_each_runners_summary_and_none_when_there_is_none() {
        assert_eq!(
            result_counts(Family::Pytest, "=== 5 passed, 2 warnings in 0.3s ==="),
            Some((5, 0))
        );
        assert_eq!(
            result_counts(Family::Pytest, "2 failed, 3 passed in 0.2s"),
            Some((3, 2))
        );
        assert_eq!(result_counts(Family::Js, "ℹ pass 2\nℹ fail 1"), Some((2, 1)));
        assert_eq!(result_counts(Family::Go, "ok  \texample.com/x\t0.01s"), None);
        assert_eq!(
            result_counts(Family::Cargo, "test result: ok. 4 passed; 0 failed; 0 ignored"),
            Some((4, 0))
        );
    }

    #[test]
    fn failed_names_lists_each_failing_test_once_in_order() {
        let out = "FAILED t.py::b - x\nFAILED t.py::a - y\nFAILED t.py::b - x";
        assert_eq!(failed_names(Family::Pytest, out), ["t.py::b", "t.py::a"]);
        assert_eq!(
            failed_names(Family::Go, "--- FAIL: TestX (0.00s)\n--- FAIL: TestX (0.00s)"),
            ["TestX"]
        );
    }
    #[test]
    fn a_failed_run_with_no_block_keeps_the_last_lines_including_the_compile_error() {
        let mut out = String::new();
        for i in 0..30 {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("ok  \texample.com/m/p{i}\t0.01s\n"));
        }
        out.push_str("FAIL\texample.com/m/a [build failed]\n# example.com/m/a\na/a.go:3:2: undefined: foo\n");
        let s = shaped(Family::Go, &out);
        assert!(s.contains("FAIL\texample.com/m/a [build failed]"), "{s}");
        assert!(s.contains("a/a.go:3:2: undefined: foo"), "{s}");
    }

    #[test]
    fn a_go_panic_line_stays_in_its_failure_block() {
        let body = "x\n".repeat(900);
        let out = format!(
            "--- FAIL: TestX (0.00s)\n    x_test.go:1: boom\npanic: runtime error: index out of range [0]\ngoroutine 1 [running]:\n{body}FAIL\texample.com/x\t0.01s\n"
        );
        let s = shaped(Family::Go, &out);
        assert!(s.contains("panic: runtime error: index out of range [0]"), "{s}");
        assert!(s.ends_with(NOTICE), "{s}");
    }

    #[test]
    fn failed_names_skip_jest_and_node_headings_and_keep_a_pytest_bracket_name() {
        assert_eq!(
            failed_names(
                Family::Js,
                "● Console\n  log line\n● real test (2 ms)\n✖ failing tests:\n"
            ),
            ["real test"]
        );
        let js = "Test Suites: 1 failed, 1 passed\nTests: 1 failed, 5 passed\n";
        assert_eq!(result_counts(Family::Js, js), Some((5, 1)));
        let vitest = "Test Files  1 failed | 1 passed (2)\n     Tests  5 passed (5)\n";
        assert_eq!(result_counts(Family::Js, vitest), Some((5, 0)));
        assert_eq!(
            result_counts(Family::Js, "# tests 3\n# pass 2\n# fail 1\n"),
            Some((2, 1))
        );
        assert_eq!(
            failed_names(Family::Pytest, "FAILED test_a.py::test_x[a b] - AssertionError\n"),
            ["test_a.py::test_x[a b]"]
        );
    }

    #[test]
    fn zero_counts_can_never_be_read_as_tests_that_passed() {
        // shape only carries text; the report decides the pass line.
        assert_eq!(
            result_counts(Family::Cargo, "test result: ok. 0 passed; 0 failed; 0 ignored"),
            Some((0, 0))
        );
    }

    #[test]
    fn a_failure_block_ends_at_a_summary_or_a_section_line() {
        // `noise` is long enough that the output is shaped, and belongs to no block.
        let noise = "noise after the block\n".repeat(100);
        for (family, output) in [
            (
                Family::Pytest,
                format!("_____ test_a _____\nE assert 0\n=== warnings summary ===\n{noise}=== 1 failed in 1s ==="),
            ),
            // Jest's and node's blocks have no stop pattern: the summary ends them.
            (Family::Js, format!("✖ adds\n  expected 2\nℹ fail 1\n{noise}")),
        ] {
            let out = shaped(family, &output);
            assert!(!out.contains("noise"), "{family:?}: {out}");
        }
    }

    #[test]
    fn a_failed_run_with_a_summary_and_no_block_keeps_the_last_lines() {
        let noise = "compiling\n".repeat(200);
        for (family, output) in [
            // Node's `fail 1` is a failure by its count alone.
            (Family::Js, format!("ℹ pass 3\nℹ fail 1\n{noise}TypeError: boom")),
            // go's `[build failed]` has no count.
            (Family::Go, format!("FAIL\tx [build failed]\n{noise}TypeError: boom")),
        ] {
            let out = shaped(family, &output);
            assert!(out.contains("TypeError: boom"), "{family:?}: {out}");
        }
        let passing = format!("ℹ pass 3\nℹ fail 0\n{noise}TypeError: boom");
        assert!(
            !shaped(Family::Js, &passing).contains("TypeError"),
            "a pass keeps the summary only"
        );
    }
}
