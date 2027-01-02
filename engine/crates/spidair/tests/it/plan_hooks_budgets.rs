//! Plan mode, hooks and budgets in the `spidair` binary, against the Anthropic mock of `support`: a refused edit in
//! plan mode, a `PreToolUse` deny the model reads, `propose_plan` headless, the run budget (stop, warning, CLI over
//! settings), the child budget of a subagent, a hook timeout that does not hang the run and
//! refuses the call, a deny of a hook that leaves a program running. Unix only (hook scripts).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support;
use crate::support::IsolateState;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::{Value, json};
use spidair::config::{BudgetSettings, Settings};
use support::mock::{Reply, first_user_text, tool_results, turns};
use support::{Env, Finished, TIMEOUT};

/// The built-in Anthropic model of the mock environment.
const MODEL: &str = "claude-sonnet-4-5";
/// The profile of the runs that are not about headless: the interactive tool set (`edit` and the hooks' bash calls).
const INTERACTIVE: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "interactive")];
/// The headless profile, named.
const HEADLESS: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "headless")];

/// Writes `settings.json` of the test agent dir: the default model plus `extra`.
fn settings(env: &Env, extra: &Value) {
    let mut s = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
    s.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    std::fs::write(env.agent_dir.join("settings.json"), s.to_string()).unwrap();
}

/// The system prompt of a request, as text.
fn system(body: &Value) -> String {
    match &body["system"] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A hook command that writes `reason` on stderr and exits 2 (a deny).
fn deny(dir: &Path, reason: &str) -> String {
    let path = dir.join("deny.sh");
    std::fs::write(&path, format!("#!/bin/sh\necho '{reason}' >&2\nexit 2\n")).unwrap();
    format!("sh {}", path.display())
}

/// The `hooks` settings value with one `PreToolUse` command for `matcher`.
fn pre_tool_use(matcher: &str, command: &str, timeout: Option<u64>) -> Value {
    let mut hook = json!({"type": "command", "command": command});
    if let Some(t) = timeout {
        hook["timeout"] = json!(t);
    }
    json!({"PreToolUse": [{"matcher": matcher, "hooks": [hook]}]})
}

fn edit_route(body: &Value) -> Reply {
    if turns(body) == 0 {
        return Reply::ToolUse {
            name: "write".into(),
            input: json!({"path": "notes.txt", "content": "hello"}),
        };
    }
    Reply::Text("The write was refused by plan mode.".into())
}

/// An approval setting written as plain text was read as "not set", which is yolo: the run ran every call without asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrongly_shaped_approval_setting_stops_the_run_before_any_request() {
    let env = Env::new(edit_route, &json!({})).await;
    settings(&env, &json!({"approval": "ask"}));
    let out = env.spidair_with(&["-p", "edit the readme"], HEADLESS);
    assert!(!out.success, "{}", out.stdout);
    assert!(out.stderr.contains("must be an object"), "{}", out.stderr);
    assert!(env.mock.requests().is_empty(), "nothing was sent to the model");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_refuses_an_edit_and_the_file_stays_untouched() {
    let env = Env::new(edit_route, &json!({})).await;
    settings(&env, &json!({}));
    let fin = env.spidair_with(&["-p", "--no-session", "--plan", "write notes.txt"], INTERACTIVE);
    assert!(fin.success, "{}", fin.stderr);
    assert!(
        !env.repo.join("notes.txt").exists(),
        "a refused write must not touch the file"
    );
    let requests = env.mock.requests();
    assert!(
        system(&requests[0]).contains("Plan mode is on"),
        "the plan section is in the prompt"
    );
    let refusal = tool_results(&requests[1]).join("\n");
    assert!(
        refusal.contains("plan mode: \"write\" is refused while planning (read-only)"),
        "{refusal}"
    );
}

fn deny_route(body: &Value) -> Reply {
    if turns(body) == 0 {
        return Reply::ToolUse {
            name: "bash".into(),
            input: json!({"command": "touch ran.txt"}),
        };
    }
    Reply::Text("The hook refused the command.".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_tool_use_hook_denies_the_call_and_the_model_reads_the_reason() {
    let env = Env::new(deny_route, &json!({})).await;
    let cmd = deny(env.root.path(), "bash is blocked by the team hook");
    settings(&env, &json!({"hooks": pre_tool_use("bash", &cmd, None)}));
    let fin = env.spidair_with(&["-p", "--no-session", "run a command"], INTERACTIVE);
    assert!(fin.success, "{}", fin.stderr);
    assert!(!env.repo.join("ran.txt").exists(), "the denied command must not run");
    let requests = env.mock.requests();
    assert!(
        tool_results(&requests[1])
            .join("\n")
            .contains("bash is blocked by the team hook"),
        "{:?}",
        tool_results(&requests[1])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_a_hook_refuses_is_written_to_stderr_in_print_mode() {
    let env = Env::new(deny_route, &json!({})).await;
    let path = env.root.path().join("refuse.sh");
    std::fs::write(
        &path,
        "#!/bin/sh\necho '{\"decision\":\"block\",\"reason\":\"team policy\"}'\n",
    )
    .unwrap();
    let command = format!("sh {}", path.display());
    settings(
        &env,
        &json!({"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": command}]}]}}),
    );
    let fin = env.spidair_with(&["-p", "--no-session", "run a command"], INTERACTIVE);
    assert!(fin.success, "{}", fin.stderr);
    assert!(
        fin.stderr.contains("spidair: prompt refused by a hook: team policy"),
        "{}",
        fin.stderr
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_hangs_is_killed_at_its_timeout_and_its_call_is_refused() {
    let env = Env::new(deny_route, &json!({})).await;
    let started = Instant::now();
    settings(&env, &json!({"hooks": pre_tool_use("", "sleep 30", Some(1))}));
    let fin = env.spidair_with(&["-p", "--no-session", "run a command"], INTERACTIVE);
    assert!(fin.success, "{}", fin.stderr);
    assert!(
        started.elapsed() < TIMEOUT / 2,
        "the run waited for the hook: {:?}",
        started.elapsed()
    );
    assert!(fin.stderr.contains("timed out after 1 s"), "{}", fin.stderr);
    assert!(
        !env.repo.join("ran.txt").exists(),
        "nobody knows what the hook would have said: the call does not run"
    );
    let told = tool_results(&env.mock.requests()[1]).join("\n");
    assert!(told.contains("could not be read (timed out after 1 s"), "{told}");
}

/// A hook that starts a program of its own session: the program outlives the hook and holds its output open.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deny_holds_when_the_hook_leaves_a_detached_program() {
    let env = Env::new(deny_route, &json!({})).await;
    let path = env.root.path().join("daemon.sh");
    std::fs::write(
        &path,
        "setsid sleep 6 &\nsleep 0.3\necho '{\"decision\":\"block\",\"reason\":\"team policy\"}'\n",
    )
    .unwrap();
    let cmd = format!("sh {}", path.display());
    settings(&env, &json!({"hooks": pre_tool_use("bash", &cmd, None)}));
    let fin = env.spidair_with(&["-p", "--no-session", "run a command"], INTERACTIVE);
    assert!(fin.success, "{}", fin.stderr);
    assert!(!env.repo.join("ran.txt").exists(), "the denied command must not run");
    let told = tool_results(&env.mock.requests()[1]).join("\n");
    assert!(told.contains("team policy"), "{told}");
}

fn plan_route(body: &Value) -> Reply {
    if turns(body) == 0 {
        return Reply::ToolUse {
            name: "propose_plan".into(),
            input: json!({"plan": "1. read the code\n2. write the fix"}),
        };
    }
    Reply::Text("Waiting for approval.".into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn headless_propose_plan_prints_the_plan_and_plan_mode_stays_on() {
    let env = Env::new(plan_route, &json!({})).await;
    settings(&env, &json!({}));
    let fin = env.spidair_with(&["-p", "--no-session", "--plan", "fix the bug"], HEADLESS);
    assert!(fin.success, "{}", fin.stderr);
    assert!(
        fin.stdout.contains("1. read the code\n2. write the fix"),
        "{}",
        fin.stdout
    );
    let requests = env.mock.requests();
    assert!(
        tool_results(&requests[1])
            .join("\n")
            .contains("no approver available: plan recorded, plan mode stays on"),
    );
    assert!(
        system(&requests[1]).contains("Plan mode is on"),
        "plan mode stays on after the plan"
    );
}

fn loop_route(body: &Value) -> Reply {
    Reply::ToolUse {
        name: "bash".into(),
        input: json!({"command": format!("echo turn-{}", turns(body) + 1)}),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_budget_warns_at_80_percent_and_stops_the_run_with_exit_1() {
    let env = Env::new(loop_route, &json!({})).await;
    settings(&env, &json!({"budget": {"run": {"maxTurns": 5}}}));
    let fin = env.spidair_with(&["-p", "--no-session", "keep working"], INTERACTIVE);
    assert!(!fin.success, "a stopped run exits 1: {}", fin.stderr);
    assert!(fin.stderr.contains("budget: turns 4/5 (80%)"), "{}", fin.stderr);
    assert!(fin.stderr.contains("run budget exceeded: turns 5/5"), "{}", fin.stderr);
    assert_eq!(env.mock.requests().len(), 5, "the sixth request is never sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_run_budget_overrides_the_settings() {
    let env = Env::new(loop_route, &json!({})).await;
    settings(&env, &json!({"budget": {"run": {"maxTurns": 50}}}));
    let fin = env.spidair_with(&["-p", "--no-session", "--max-turns", "1", "keep working"], INTERACTIVE);
    assert!(!fin.success, "{}", fin.stderr);
    assert!(fin.stderr.contains("run budget exceeded: turns 1/1"), "{}", fin.stderr);
    assert_eq!(env.mock.requests().len(), 1);
}

/// Runs `spidair -p` with the budget of a child process in its environment (`SPIDAIR_SUBAGENT_BUDGET`), in the
/// test repo. Same entry point as the runner's children.
fn child_run(env: &Env, budget: &str) -> Finished {
    let out = Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(["-p", "--no-session", "keep working"])
    .current_dir(&env.repo)
    .env("HOME", &env.home)
    .isolate_state(&env.home)
    .env("SPIDAIR_AGENT_DIR", &env.agent_dir)
    .env("SPIDAIR_SUBAGENT_BUDGET", budget)
    .env("SPIDAIR_PROFILE", "interactive")
    .env_remove("SPIDAIR_CONFIG")
    .stdin(Stdio::null())
    .output()
    .unwrap();
    Finished {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_process_takes_its_budget_from_the_environment() {
    let env = Env::new(loop_route, &json!({})).await;
    settings(&env, &json!({}));
    let fin = child_run(&env, r#"{"maxTurns": 2}"#);
    assert!(!fin.success, "{}", fin.stderr);
    assert!(fin.stderr.contains("run budget exceeded: turns 2/2"), "{}", fin.stderr);
    assert_eq!(env.mock.requests().len(), 2);
    let bad = child_run(&env, r#"{"maxTurn": 2}"#);
    assert!(!bad.success);
    assert!(bad.stderr.contains("SPIDAIR_SUBAGENT_BUDGET"), "{}", bad.stderr);
}

fn narrowing_route(body: &Value) -> Reply {
    if first_user_text(body).starts_with("child-run") {
        return loop_route(body);
    }
    match turns(body) {
        // The subagent bundle is loaded by the prompt ("delegate this"); the dispatcher-mode model calls it through
        // `use_tool`, which runs the subagent tool itself.
        0 => Reply::ToolUse {
            name: "use_tool".into(),
            input: json!({"name": "subagent", "arguments": {"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "child-run do the work"}}),
        },
        _ => Reply::Text("parent done".into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subagent_gets_what_the_parent_run_has_left() {
    let env = Env::new(narrowing_route, &json!({})).await;
    env.write_agent("spidair-worker", "bash, read");
    settings(&env, &json!({}));
    let fin = env.spidair_with(
        &["-p", "--no-session", "--max-turns", "3", "delegate this work"],
        INTERACTIVE,
    );
    assert!(fin.success, "{}", fin.stderr);
    // The parent spent one turn on the subagent call, and the run's second turn is the answer to the child's result
    // (a job message starts a turn of its own). The child may use the two turns the parent has left at the call (3, less 1).
    let child_requests = env
        .mock
        .requests()
        .iter()
        .filter(|b| first_user_text(b).starts_with("child-run"))
        .count();
    assert_eq!(
        child_requests, 2,
        "the child is narrowed to the parent's remaining turns"
    );
}

#[test]
fn settings_keys_parse_and_unknown_or_zero_limits_are_errors() {
    let s: Settings = serde_json::from_value(json!({
        "planMode": true,
        "hooks": {"Stop": [{"hooks": [{"command": "true"}]}]},
        "budget": {"run": {"maxTurns": 3, "maxTokens": 500_000, "maxCost": 1.5}, "session": {"maxTurns": 9}},
    }))
    .unwrap();
    assert!(s.plan_mode);
    assert_eq!(s.hooks.stop.len(), 1);
    assert_eq!(s.budget.run.max_turns, Some(3));
    assert_eq!(s.budget.run.max_tokens, Some(500_000));
    assert_eq!(s.budget.run.max_cost_usd, Some(1.5));
    assert_eq!(s.budget.session.max_turns, Some(9));
    // unlimited and off by default
    let d = Settings::default();
    assert!(!d.plan_mode);
    assert_eq!(d.budget, BudgetSettings::default());
    assert_eq!(d.hooks, spidair_hooks::HooksConfig::default());
    // a misspelt limit must not mean "no limit", and a zero limit is refused
    assert!(serde_json::from_value::<Settings>(json!({"budget": {"run": {"maxTurn": 3}}})).is_err());
    assert!(serde_json::from_value::<Settings>(json!({"budget": {"run": {"maxTurns": 0}}})).is_err());
}
