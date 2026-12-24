//! Whole-suite test runs: a child agent that starts a whole suite is blocked (`test.unfiltered-suite`); the main agent
//! and filtered runs are not. Ported from the Node child-only guard (`extensions/test-scope-guard/index.test.ts`).
//!
//! Node's note-on-result cases (the note appended to the tool result, the note added once) do not apply: the guard
//! blocks the call before it runs, so there is no result to annotate.

use serde_json::json;
use spidair_guard::{Context, Verdict, check};

fn cx(child: bool) -> Context {
    Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child,
    }
}

/// The rule that blocks `command` for a child agent, or `None` when it is allowed.
fn child_rule(command: &str) -> Option<&'static str> {
    match check("bash", &json!({ "command": command }), &cx(true)) {
        Verdict::Allow => None,
        Verdict::Block { rule, reason, .. } => {
            assert!(!reason.is_empty(), "{rule} has no message");
            Some(rule)
        }
    }
}

fn blocked(command: &str) {
    assert_eq!(
        child_rule(command),
        Some("test.unfiltered-suite"),
        "{command:?} should be blocked for a child"
    );
}

fn allowed(command: &str) {
    assert_eq!(child_rule(command), None, "{command:?} should be allowed for a child");
}

// ports test-scope-guard/index.test.ts: 'each unfiltered form gets the note'. Also the npm test and vitest run forms.
#[test]
fn each_unfiltered_form_blocked_for_child() {
    for command in [
        "npm test",
        "npx vitest run",
        "npx jest",
        "cargo test",
        "pytest -q",
        "go test ./...",
    ] {
        blocked(command);
    }
}

// ports test-scope-guard/index.test.ts: 'a filtered run of the same tools gets no note'
#[test]
fn filtered_runs_allowed_for_child() {
    for command in [
        "npx vitest run src/a.test.ts",
        "npx jest -t 'adds two'",
        "cargo test parses_empty",
        "pytest tests/test_auth.py",
        "go test -run TestLogin ./...",
    ] {
        allowed(command);
    }
}

// ports test-scope-guard/index.test.ts: 'a call that is not a suite run, or not bash, gets no note'
#[test]
fn not_a_suite_run_or_not_bash_allowed_for_child() {
    allowed("git status");
    assert_eq!(
        check("read", &json!({ "path": "npm test" }), &cx(true)),
        Verdict::Allow,
        "a read of a file named like a suite is not a run"
    );
}

// Our forms beyond the Node list, same family: the package-manager and runner spellings.
#[test]
fn runner_spellings_blocked_for_child() {
    for command in [
        "npm run test",
        "npm t",
        "npx -y vitest",
        "vitest",
        "npx jest --coverage",
        "pnpm exec vitest run",
        "python -m pytest",
        "uv run pytest",
        "cargo test -p spidair-guard",
        "cargo test -- --nocapture",
        "cargo test -- --test-threads 1",
        "go test ./pkg/...",
        "env CI=1 npm test",
        "timeout 600 npm test",
        "/usr/bin/pytest -q",
    ] {
        blocked(command);
    }
}

#[test]
fn runner_spellings_with_a_filter_allowed_for_child() {
    for command in [
        "npm test -- src/a.test.ts",
        "npm run test -- -t login",
        "npx vitest run -t 'adds'",
        "npx vitest --changed",
        "npx jest src/a.test.ts",
        "cargo test --test suite",
        "cargo test -p spidair-guard parses",
        "cargo test -- parses --exact",
        "cargo test -p spidair-guard -- --nocapture parses",
        "pytest -k login",
        "pytest --lf",
        "go test ./pkg",
        "go test ./pkg -run TestX",
        "go test -run=TestX ./...",
        "go test",
    ] {
        allowed(command);
    }
}

// Wrapped and chained runs: the suite run is found through shells, pipes, substitutions and `&&`.
#[test]
fn wrapped_and_chained_runs_blocked_for_child() {
    for command in [
        "cd app && npm test",
        "npm test | tail -20",
        "echo start; npx vitest run; echo done",
        "bash -c 'cargo test'",
        "sh -lc \"pytest -q\"",
        "echo $(npm test)",
        "npx vitest run src/a.test.ts && npx vitest",
    ] {
        blocked(command);
    }
}

// The main agent is not a child: the same unfiltered commands are allowed.
#[test]
fn non_child_allows_the_same_command() {
    let main = cx(false);
    for command in ["npm test", "npx vitest run", "cargo test", "pytest -q", "go test ./..."] {
        assert_eq!(
            check("bash", &json!({ "command": command }), &main),
            Verdict::Allow,
            "{command:?} must be allowed for the main agent"
        );
    }
}
