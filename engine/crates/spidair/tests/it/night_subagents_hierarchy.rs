//! Night track B, issue #16: a child whose agent definition lists `subagent` must be offered it at the depth the swarm
//! allows. Unix only.

#![cfg(unix)]
use crate::support;

use std::path::PathBuf;

use serde_json::{Value, json};
use spidair_session::Session;
use support::Env;
use support::mock::{Reply, role, tool_results, turns, user_text};

const TOP_PROMPT: &str = "You are the top session. Delegate with the subagent tool, then report the final result.";

/// The names of the tools a request offers the model.
fn offered(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

fn route(body: &Value) -> Reply {
    let (name, input) = match (role(body).as_str(), turns(body)) {
        ("night-top", 0) => (
            "subagent",
            json!({"agent": "spidair-manager", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-mgr split the goal"}),
        ),
        // The top answers once the manager's report has come back as a job result (never before the child returned).
        ("night-top", _) if !user_text(body).contains("NIGHT-MGR-REPORT") => {
            return Reply::Text("NIGHT-TOP-WAITING: the manager is still working".into());
        }
        ("night-top", _) => return Reply::Text("NIGHT-TOP-FINAL: the manager reported".into()),
        ("night-mgr", 0) => (
            "subagent",
            json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-dev write your report"}),
        ),
        ("night-mgr", _) if !user_text(body).contains("NIGHT-DEV-REPORT") => {
            return Reply::Text("NIGHT-MGR-WAITING: the worker is still working".into());
        }
        ("night-mgr", _) => return Reply::Text("NIGHT-MGR-REPORT: the worker reported".into()),
        ("night-dev", _) => return Reply::Text("NIGHT-DEV-REPORT: done".into()),
        (other, _) => {
            return Reply::Error {
                status: 400,
                body: format!("unrouted request for role {other:?}"),
            };
        }
    };
    Reply::ToolUse {
        name: name.into(),
        input,
    }
}

/// Simple mode (the default: no `maxDepth`, flat config, no Leads switch): the top session starts a manager from the
/// shipped agent's tool list, the manager is offered `subagent`, its worker's result reaches it, and its own result
/// reaches the top session. Before the fix the depth-1 manager got no `subagent`, because the default limit was 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_manager_started_by_the_top_session_is_offered_subagent_and_starts_a_worker() {
    let env = Env::new(route, &json!({})).await;
    env.write_agent(
        "spidair-manager",
        "read, bash, subagent, subagent_supervisor, bg_wait, contact_supervisor",
    );
    env.write_agent("spidair-worker", "read, bash, contact_supervisor");

    let fin = env.spidair_with(
        &[
            "-p",
            "--mode",
            "json",
            "--tools",
            "subagent",
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--system-prompt",
            TOP_PROMPT,
            "night-top start the team",
        ],
        &[("SPIDAIR_PROFILE", "interactive")],
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("NIGHT-TOP-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    let requests = env.mock.requests();
    let manager = requests
        .iter()
        .filter(|b| role(b) == "night-mgr")
        .map(offered)
        .collect::<Vec<_>>();
    let top_offers: Vec<Vec<String>> = requests
        .iter()
        .filter(|b| role(b) == "night-top")
        .map(offered)
        .collect();
    assert!(
        !manager.is_empty(),
        "the manager never ran (top offers {top_offers:?}): {}",
        fin.stdout.lines().last().unwrap_or("")
    );
    assert!(
        manager.iter().all(|o| o.iter().any(|n| n == "subagent")),
        "the manager lists subagent and must be offered it: {manager:?}"
    );
    let manager_saw_worker = requests
        .iter()
        .filter(|b| role(b) == "night-mgr")
        .any(|b| user_text(b).contains("NIGHT-DEV-REPORT"));
    assert!(manager_saw_worker, "the manager's worker result did not reach it");
    let top_saw_manager = requests
        .iter()
        .filter(|b| role(b) == "night-top")
        .any(|b| user_text(b).contains("NIGHT-MGR-REPORT"));
    assert!(top_saw_manager, "the manager's result did not reach the top session");
    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

/// Simple mode, one level below the manager: a worker's agent lists `subagent`, but its spawn depth (2) is the limit, so
/// its request does not offer it and the list it would show does not name it. It still gets `contact_supervisor`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_two_levels_down_is_not_offered_subagent_in_simple_mode() {
    let env = Env::new(route, &json!({})).await;
    env.write_agent(
        "spidair-manager",
        "read, bash, subagent, subagent_supervisor, bg_wait, contact_supervisor",
    );
    env.write_agent("spidair-worker", "read, bash, subagent, contact_supervisor");

    let fin = env.spidair_with(
        &[
            "-p",
            "--mode",
            "json",
            "--tools",
            "subagent",
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--system-prompt",
            TOP_PROMPT,
            "night-top start the team",
        ],
        &[("SPIDAIR_PROFILE", "interactive")],
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("NIGHT-TOP-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    let requests = env.mock.requests();
    let worker = requests
        .iter()
        .filter(|b| role(b) == "night-dev")
        .map(offered)
        .collect::<Vec<_>>();
    assert!(!worker.is_empty(), "the worker never ran");
    for o in &worker {
        assert!(
            !o.iter().any(|n| n == "subagent"),
            "a worker at the limit was offered subagent: {o:?}"
        );
        assert!(
            o.iter().any(|n| n == "contact_supervisor"),
            "a worker has no supervisor tool: {o:?}"
        );
    }
    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

/// The Leads route: the top session starts a manager, the manager starts a lead, the lead starts a worker.
fn leads_route(body: &Value) -> Reply {
    let (name, input) = match (role(body).as_str(), turns(body)) {
        ("night-top", 0) => (
            "subagent",
            json!({"agent": "spidair-manager", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-mgr split the goal"}),
        ),
        // The top answers once the manager's report has come back as a job result (never before the child returned).
        ("night-top", _) if !user_text(body).contains("NIGHT-MGR-REPORT") => {
            return Reply::Text("NIGHT-TOP-WAITING: the manager is still working".into());
        }
        ("night-top", _) => return Reply::Text("NIGHT-TOP-FINAL: the manager reported".into()),
        ("night-mgr", 0) => (
            "subagent",
            json!({"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-lead split the area"}),
        ),
        ("night-mgr", _) if !user_text(body).contains("NIGHT-LEAD-REPORT") => {
            return Reply::Text("NIGHT-MGR-WAITING: the lead is still working".into());
        }
        ("night-mgr", _) => return Reply::Text("NIGHT-MGR-REPORT: the lead reported".into()),
        ("night-lead", 0) => (
            "subagent",
            json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-dev write your report"}),
        ),
        // A lead that was refused `subagent` has no worker to wait for.
        ("night-lead", _)
            if tool_results(body).iter().any(|r| r.starts_with("Started"))
                && !user_text(body).contains("NIGHT-DEV-REPORT") =>
        {
            return Reply::Text("NIGHT-LEAD-WAITING: the worker is still working".into());
        }
        ("night-lead", _) => return Reply::Text("NIGHT-LEAD-REPORT: the worker reported".into()),
        ("night-dev", _) => return Reply::Text("NIGHT-DEV-REPORT: done".into()),
        (other, _) => {
            return Reply::Error {
                status: 400,
                body: format!("unrouted request for role {other:?}"),
            };
        }
    };
    Reply::ToolUse {
        name: name.into(),
        input,
    }
}

/// The arguments of a top session that runs the Leads route in print or rpc mode (`mode` is `-p` or `--mode rpc`).
/// The session file is the one `seed_leads_session` wrote, when `session` is given.
fn top_args<'a>(mode: &[&'a str], session: Option<&'a str>) -> Vec<&'a str> {
    let mut args = mode.to_vec();
    if let Some(path) = session {
        args.extend(["--session", path]);
    }
    args.extend(["--tools", "subagent", "--system-prompt", TOP_PROMPT]);
    args
}

/// A session file in the test home whose stored swarm mode is Leads (`leadsMode: true`), as a TUI session keeps it.
#[expect(clippy::unwrap_used, reason = "test setup: a failure should fail the test loudly")]
fn seed_leads_session(env: &Env) -> PathBuf {
    let path = env.home.join("leads-session.jsonl");
    let mut seeded = Session::create_at(&path, &env.repo).unwrap();
    seeded.set_leads_mode(true).unwrap();
    seeded.flush_pending().unwrap();
    path
}

/// The Leads chain as the mock recorded it: the lead is offered `subagent`, the worker (at the Leads limit) is not,
/// and each result reaches the session that started its child.
fn assert_leads_chain(env: &Env, stdout: &str) {
    assert!(stdout.contains("NIGHT-TOP-FINAL"), "final text missing: {stdout}");
    let requests = env.mock.requests();
    let lead = requests
        .iter()
        .filter(|b| role(b) == "night-lead")
        .map(offered)
        .collect::<Vec<_>>();
    assert!(!lead.is_empty(), "the lead never ran");
    assert!(
        lead.iter().all(|o| o.iter().any(|n| n == "subagent")),
        "a lead in Leads mode must be offered subagent: {lead:?}"
    );
    let worker = requests
        .iter()
        .filter(|b| role(b) == "night-dev")
        .map(offered)
        .collect::<Vec<_>>();
    assert!(!worker.is_empty(), "the worker never ran");
    for o in &worker {
        assert!(
            !o.iter().any(|n| n == "subagent"),
            "a worker at the Leads limit was offered subagent: {o:?}"
        );
        assert!(
            o.iter().any(|n| n == "contact_supervisor"),
            "a worker has no supervisor tool: {o:?}"
        );
    }
    let results_of = |who: &str| {
        requests
            .iter()
            .filter(|b| role(b) == who)
            .map(user_text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        results_of("night-lead").contains("NIGHT-DEV-REPORT"),
        "the worker's result did not reach the lead"
    );
    assert!(
        results_of("night-mgr").contains("NIGHT-LEAD-REPORT"),
        "the lead's result did not reach the manager"
    );
    assert!(
        results_of("night-top").contains("NIGHT-MGR-REPORT"),
        "the manager's result did not reach the top session"
    );
    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

/// Leads mode in print mode: a `-p` top that opens a session whose stored swarm mode is Leads starts its children at
/// the Leads depth (limit 3): manager, then lead (depth 2, offered `subagent`), then worker (depth 3, not offered it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leads_session_runs_manager_lead_worker_in_print_mode() {
    let env = Env::new(leads_route, &json!({})).await;
    env.write_agent(
        "spidair-manager",
        "read, bash, subagent, subagent_supervisor, bg_wait, contact_supervisor",
    );
    env.write_agent("spidair-worker", "read, bash, subagent, contact_supervisor");
    let session = seed_leads_session(&env);
    let session = session.to_str().unwrap();

    let fin = env.spidair_with(
        &[
            top_args(&["-p", "--mode", "json"], Some(session)),
            vec!["--no-context-files", "--no-skills", "night-top start the team"],
        ]
        .concat(),
        &[("SPIDAIR_PROFILE", "interactive")],
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert_leads_chain(&env, &fin.stdout);
}

/// Leads mode in rpc mode: an rpc top that opens a Leads session starts the same chain as the print top above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leads_session_runs_manager_lead_worker_in_rpc_mode() {
    let env = Env::new(leads_route, &json!({})).await;
    env.write_agent(
        "spidair-manager",
        "read, bash, subagent, subagent_supervisor, bg_wait, contact_supervisor",
    );
    env.write_agent("spidair-worker", "read, bash, subagent, contact_supervisor");
    let session = seed_leads_session(&env);
    let session = session.to_str().unwrap();

    let fin = env.spidair_rpc(
        &top_args(&["--mode", "rpc"], Some(session)),
        &[("SPIDAIR_PROFILE", "interactive")],
        "night-top start the team",
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert_leads_chain(&env, &fin.stdout);
}

/// An explicit `subagents.maxDepth` wins over the stored Leads mode: with a limit of 2 the lead (depth 2) is not offered
/// `subagent`, and no worker is started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leads_session_with_an_explicit_max_depth_keeps_that_limit() {
    let env = Env::new(leads_route, &json!({"maxDepth": 2})).await;
    env.write_agent(
        "spidair-manager",
        "read, bash, subagent, subagent_supervisor, bg_wait, contact_supervisor",
    );
    env.write_agent("spidair-worker", "read, bash, subagent, contact_supervisor");
    let session = seed_leads_session(&env);
    let session = session.to_str().unwrap();

    let fin = env.spidair_with(
        &[
            top_args(&["-p", "--mode", "json"], Some(session)),
            vec!["--no-context-files", "--no-skills", "night-top start the team"],
        ]
        .concat(),
        &[("SPIDAIR_PROFILE", "interactive")],
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("NIGHT-TOP-FINAL"),
        "final text missing: {}",
        fin.stdout
    );
    let requests = env.mock.requests();
    let lead = requests
        .iter()
        .filter(|b| role(b) == "night-lead")
        .map(offered)
        .collect::<Vec<_>>();
    assert!(!lead.is_empty(), "the lead never ran");
    for o in &lead {
        assert!(
            !o.iter().any(|n| n == "subagent"),
            "a lead at the explicit limit 2 was offered subagent: {o:?}"
        );
    }
    assert!(
        !requests.iter().any(|b| role(b) == "night-dev"),
        "a worker was started past the explicit limit"
    );
    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}
