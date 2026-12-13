//! Night track B, issue #16: a child whose agent definition lists `subagent` must be offered it at the depth the swarm
//! allows. Unix only.

#![cfg(unix)]
use crate::support;

use serde_json::{Value, json};
use support::Env;
use support::mock::{Reply, role, tool_results, turns};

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
        ("night-top", _) => return Reply::Text("NIGHT-TOP-FINAL: the manager reported".into()),
        ("night-mgr", 0) => (
            "subagent",
            json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "night-dev write your report"}),
        ),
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
        .any(|b| tool_results(b).iter().any(|r| r.contains("NIGHT-DEV-REPORT")));
    assert!(manager_saw_worker, "the manager's worker result did not reach it");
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
