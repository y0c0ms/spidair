//! The run profile, end to end: the `spidair` binary sends a first chat request whose tool names, system prompt sections
//! and first user message depend on the profile it resolved (`--profile`, `SPIDAIR_PROFILE`, else `interactive`; `auto`
//! only when named). Each launch
//! gets a fresh home and agent dir (the swarm `Env`), and the model is the routed Anthropic mock, which records the
//! request body. The unit rules of `profile.rs` and `prompt.rs` are tested there; these tests prove what the binary
//! sends.
//!
//! Decided behaviour (Node parity, `config/profiles.json`, `lib/profiles.mjs` `resolveProfileName`): an unset profile is
//! interactive. Headless sends exactly `read`, `bash`, `edit` and `write`, the lean prompt (one-line docs, efficiency
//! section), and the workspace brief on the first user message; no auto-verify text. Interactive keeps Pi's prompt and
//! the same four core tools -- `ls`, `grep` and `find` are folded into `bash`, as in Node, whose tool list offers no
//! such tools -- and the workspace brief is on by default (Node's `workspace-brief` DEFAULTS `enabled: true`).

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use serde_json::{Value, json};

use crate::support::Env;
use crate::support::mock::Reply;

/// The prompt every launch sends.
const PROMPT: &str = "hi";
/// The project instructions file the repo carries, so the `project_context` section is present in every launch.
const AGENTS: &str = "Project rule: keep the tests green.";
/// The one docs line of the headless prompt.
const LEAN_DOCS: &str = "Pi documentation is not needed in this run.";
/// The first line of the efficiency section of the headless prompt.
const LEAN_EFFICIENCY: &str = "Batch independent read-only tool calls in one response.";
/// The workspace brief marker on the first user message.
const BRIEF: &str = "<workspace>";
/// Text of the auto-verify verdicts (`spidair-verify`): a run that makes no edit must carry none of them.
const VERIFY_MARKERS: [&str; 3] = ["All tests pass", "Tests did not finish", "auto-verify"];

/// A fixture for one launch: a fresh environment whose repo has an AGENTS.md, and the mock answers `ok`.
async fn fixture() -> Env {
    let env = Env::new(|_| Reply::Text("ok".into()), &json!({})).await;
    std::fs::write(env.repo.join("AGENTS.md"), AGENTS).unwrap();
    env
}

/// Runs `spidair` with `args` and the variables `vars` in a fresh fixture; returns the first chat request the mock
/// got. Panics unless the run succeeded.
async fn first_request(vars: &[(&str, &str)], args: &[&str]) -> Value {
    let env = fixture().await;
    let out = env.spidair_with(args, vars);
    assert!(out.success, "spidair {args:?} failed: {}", out.stderr);
    env.mock
        .requests()
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the run made no chat request"))
}

/// The names of the tools offered in a request, sorted.
fn tool_names(request: &Value) -> Vec<String> {
    let mut names: Vec<String> = request["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The core tools of an interactive run, in the order the engine builds them: `bash` carries the file operations
/// (`ls`, `grep`, `find`), as in Node. The folded three are never offered, so every interactive assertion uses this.
fn assert_interactive_tool_set(names: &[String], label: &str) {
    for tool in ["read", "bash", "write", "edit"] {
        assert!(
            names.iter().any(|n| n == tool),
            "{tool} is offered in {label}: {names:?}"
        );
    }
    for folded in ["ls", "grep", "find"] {
        assert!(
            !names.iter().any(|n| n == folded),
            "{folded} is folded into bash and absent from {label}: {names:?}"
        );
    }
}

/// The system prompt of a request as text: `system` is a string, or an array of text blocks.
fn system_text(request: &Value) -> String {
    match &request["system"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The text of every user message of a request (a plain string, or the text blocks), in order.
fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            other => other.to_string(),
        })
        .collect()
}

/// The checks every launch shares: the sections the prompt renders, the project instructions, and no auto-verify text.
fn assert_common_shape(request: &Value) {
    let system = system_text(request);
    assert!(system.starts_with("You are a coding assistant"), "preamble: {system}");
    for section in ["<tools>\n", "<rules>\n", "<cwd>\n", "<date>\n"] {
        assert!(system.contains(section), "section {section:?} missing: {system}");
    }
    assert!(
        system.contains("Project-specific instructions"),
        "project_context: {system}"
    );
    assert!(system.contains(AGENTS), "the AGENTS.md text is in the prompt: {system}");
    let everything = request.to_string();
    for marker in VERIFY_MARKERS {
        assert!(
            !everything.contains(marker),
            "no auto-verify text ({marker:?}) in the request"
        );
    }
    let users = user_texts(request);
    assert!(
        users.iter().any(|t| t.contains(PROMPT)),
        "the prompt is sent: {users:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unset_profile_with_print_and_no_terminal_is_interactive() {
    // A: no SPIDAIR_PROFILE, `-p` with stdin not a terminal: an unset profile is interactive (Node's default), never
    // headless. The full tool set and Pi's prompt; a print run sends no brief (measured against Node's `-p`, 2026-12-01).
    let req = first_request(&[], &["-p", PROMPT]).await;
    assert_common_shape(&req);
    let names = tool_names(&req);
    assert_interactive_tool_set(&names, "interactive");
    let system = system_text(&req);
    assert!(!system.contains(LEAN_DOCS), "no lean docs line: {system}");
    assert!(!system.contains("<efficiency>"), "no efficiency section: {system}");
    let users = user_texts(&req);
    assert!(
        users.first().is_some_and(|t| t.contains(PROMPT) && !t.contains(BRIEF)),
        "a print run carries no brief: {users:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn explicit_auto_with_print_and_no_terminal_is_headless() {
    // A2: SPIDAIR_PROFILE=auto named: `-p` with stdin not a terminal resolves to headless.
    let req = first_request(&[("SPIDAIR_PROFILE", "auto")], &["-p", PROMPT]).await;
    assert_common_shape(&req);
    assert_eq!(
        tool_names(&req),
        ["bash", "edit", "read", "todo", "usage", "write"],
        "headless tool set (the four file, shell and edit tools plus `todo` and `usage`: a headless run keeps its task list and can read the quota report)"
    );
    assert!(system_text(&req).contains(LEAN_DOCS), "the one-line docs section");
}

#[tokio::test(flavor = "multi_thread")]
async fn flag_auto_with_print_and_no_terminal_is_headless() {
    // A3: --profile auto named by the flag: the same headless run as A2.
    let req = first_request(&[], &["--profile", "auto", "-p", PROMPT]).await;
    assert_common_shape(&req);
    assert_eq!(
        tool_names(&req),
        ["bash", "edit", "read", "todo", "usage", "write"],
        "headless tool set"
    );
    assert!(system_text(&req).contains(LEAN_DOCS), "the one-line docs section");
}

#[tokio::test(flavor = "multi_thread")]
async fn interactive_env_sends_the_full_tool_set_and_pi_prompt() {
    // B: SPIDAIR_PROFILE=interactive: the full tool set, Pi's prompt (no lean docs or efficiency). No brief: this is a
    // print run, and a print run sends none (measured 2026-12-01 against Node's `-p`).
    let req = first_request(&[("SPIDAIR_PROFILE", "interactive")], &["-p", PROMPT]).await;
    assert_common_shape(&req);
    let names = tool_names(&req);
    assert_interactive_tool_set(&names, "interactive");
    let system = system_text(&req);
    assert!(!system.contains(LEAN_DOCS), "no lean docs line: {system}");
    assert!(!system.contains("<efficiency>"), "no efficiency section: {system}");
    let users = user_texts(&req);
    assert!(
        users.first().is_some_and(|t| t.contains(PROMPT) && !t.contains(BRIEF)),
        "a print run carries no brief, in any profile: {users:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn headless_env_sends_the_lean_run() {
    // C: SPIDAIR_PROFILE=headless, named: the same run as launch A2.
    let req = first_request(&[("SPIDAIR_PROFILE", "headless")], &["-p", PROMPT]).await;
    assert_common_shape(&req);
    assert_eq!(
        tool_names(&req),
        ["bash", "edit", "read", "todo", "usage", "write"],
        "headless tool set"
    );
    let system = system_text(&req);
    assert!(system.contains(LEAN_DOCS), "the one-line docs section: {system}");
    assert!(
        !system.contains(spidair_tui::panel::diagram::PROMPT_HINT),
        "no diagram hint in headless (Node's headless loads no rich-markdown): {system}"
    );
    assert!(
        system.contains(&format!("<efficiency>\n{LEAN_EFFICIENCY}")),
        "efficiency section: {system}"
    );
    let users = user_texts(&req);
    // A print run sends no brief: measured 2026-12-01, Node's `-p` sends a 36-character user turn and no <workspace>
    // block. The brief is for a UI session (the TUI, the line mode), where it costs its tokens once per conversation.
    assert!(
        users.first().is_some_and(|t| t.contains(PROMPT) && !t.contains(BRIEF)),
        "a print run carries no brief: {users:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_flag_wins_over_the_environment_variable() {
    // D: the flag says interactive while the variable says headless: the run is interactive.
    let req = first_request(
        &[("SPIDAIR_PROFILE", "headless")],
        &["--profile", "interactive", "-p", PROMPT],
    )
    .await;
    assert_common_shape(&req);
    let names = tool_names(&req);
    assert_interactive_tool_set(&names, "interactive (the flag wins)");
    assert!(!system_text(&req).contains(LEAN_DOCS), "no lean prompt");
    assert!(
        !user_texts(&req).iter().any(|t| t.contains(BRIEF)),
        "a print run carries no brief, whichever profile won"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_profile_exits_2_and_names_the_valid_values() {
    // E: a name that is not interactive, headless or auto is a usage error (exit 2), from the variable or the flag, and
    // the run makes no chat request.
    for (vars, args) in [
        (vec![("SPIDAIR_PROFILE", "quiet")], vec!["-p", PROMPT]),
        (vec![], vec!["--profile", "quiet", "-p", PROMPT]),
    ] {
        let env = fixture().await;
        let (code, stderr) = run_status(&env, &args, &vars);
        assert_eq!(code, Some(2), "exit status 2 for {args:?}: {stderr}");
        assert!(
            stderr.contains("unknown profile \"quiet\"")
                && stderr.contains("interactive")
                && stderr.contains("headless")
                && stderr.contains("auto"),
            "the message names the valid values: {stderr}"
        );
        assert!(env.mock.requests().is_empty(), "no chat request for a bad profile");
    }
}

/// Nobody watches a print run: one whose budget cannot be read does not go on without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_print_run_whose_budget_cannot_be_read_does_not_start() {
    let env = fixture().await;
    let settings = env.agent_dir.join("settings.json");
    std::fs::write(&settings, json!({"budget": {"run": {"maxTurn": 3}}}).to_string()).unwrap();
    let (code, stderr) = run_status(&env, &["-p", PROMPT], &[]);
    assert_ne!(code, Some(0), "{stderr}");
    assert!(
        stderr.contains("`budget` cannot be read") && stderr.contains("maxTurn"),
        "{stderr}"
    );
    assert!(env.mock.requests().is_empty(), "no request without the limit");
    std::fs::write(
        &settings,
        json!({"budget": {"run": {"maxTurns": 3}}, "enabledModels": null}).to_string(),
    )
    .unwrap();
    let (code, stderr) = run_status(&env, &["-p", PROMPT], &[]);
    assert_eq!(code, Some(0), "another bad setting stops nothing: {stderr}");
}

/// The exit code and stderr of `spidair args` with `vars` in `env` (stdin not a terminal).
fn run_status(env: &Env, args: &[&str], vars: &[(&str, &str)]) -> (Option<i32>, String) {
    let mut cmd = std::process::Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    );
    cmd.args(args)
        .current_dir(&env.repo)
        .env("HOME", &env.home)
        .isolate_state(&env.home)
        .env("SPIDAIR_AGENT_DIR", &env.agent_dir)
        .env("SPIDAIR_CONFIG", &env.config)
        .env_remove("SPIDAIR_PROFILE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}
