//! The depth rule of a lead swarm, end to end: with `mode: lead` and `maxDepth: 2`, the manager (depth 0) and the lead
//! (depth 1) are offered `subagent`, and the depth-2 worker is not: a process at the depth limit cannot spawn, so the
//! tool is not in its request. The lead's worker is started at depth 2. Unix only.

#![cfg(unix)]
use crate::support;

use serde_json::{Value, json};
use support::mock::{Reply, role, turns, user_text};
use support::{Env, depths, run_outputs};

const MANAGER_PROMPT: &str =
    "You are the swarm manager. Delegate with the subagent tool, then report the final result.";

/// The names of the tools a request offers the model.
fn offered(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

fn depth_route(body: &Value) -> Reply {
    let (name, input) = match (role(body).as_str(), turns(body)) {
        ("manager", 0) => (
            "subagent",
            json!({"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "lead-d spawn one worker"}),
        ),
        ("manager", _) if !user_text(body).contains("L-D-REPORT") => {
            return Reply::Text("MANAGER-DEPTH-WAITING: the lead is still working".into());
        }
        ("manager", _) => return Reply::Text("MANAGER-DEPTH-FINAL: the lead reported".into()),
        ("lead-d", 0) => (
            "subagent",
            json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-d write your report"}),
        ),
        ("lead-d", _) if !user_text(body).contains("WORKER-D-DONE") => {
            return Reply::Text("L-D-WAITING: the worker is still working".into());
        }
        ("lead-d", _) => return Reply::Text("L-D-REPORT: the worker reported".into()),
        // The worker's request must not offer `subagent` (it is at the depth limit); it just reports.
        ("worker-d", _) => return Reply::Text("WORKER-D-DONE: no spawn tool at this depth".into()),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn depth_limit_two_offers_subagent_to_manager_and_lead_only() {
    let env = Env::new(depth_route, &json!({"mode": "lead", "maxDepth": 2})).await;
    // The worker definition may be given the subagent tool: only the depth decides whether it is offered.
    env.write_agent("spidair-worker", "read, subagent, contact_supervisor");

    // The interactive profile: the subagent tool is not in the headless tool set.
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
            MANAGER_PROMPT,
            "manager depth check",
        ],
        &[("SPIDAIR_PROFILE", "interactive")],
    );
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("MANAGER-DEPTH-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    let requests = env.mock.requests();
    // Depth 0 and depth 1 are below the limit of 2: `subagent` is offered.
    for who in ["manager", "lead-d"] {
        let offers = requests
            .iter()
            .filter(|b| role(b) == who)
            .map(offered)
            .collect::<Vec<_>>();
        assert!(!offers.is_empty(), "no request from {who}");
        assert!(
            offers.iter().all(|o| o.iter().any(|n| n == "subagent")),
            "{who} is below the limit and must offer subagent: {offers:?}"
        );
    }
    // Depth 2 is at the limit: the worker is offered `contact_supervisor` but not `subagent`.
    let worker_offers: Vec<Vec<String>> = requests.iter().filter(|b| role(b) == "worker-d").map(offered).collect();
    assert!(!worker_offers.is_empty(), "the depth-2 worker never ran");
    for o in &worker_offers {
        assert!(
            !o.iter().any(|n| n == "subagent"),
            "depth-2 worker offered subagent: {o:?}"
        );
        assert!(
            o.iter().any(|n| n == "contact_supervisor"),
            "depth-2 worker has no supervisor tool: {o:?}"
        );
    }

    // The lead's spawn of the worker ran: the worker's report is in the lead's tool result.
    let lead_saw_worker = requests
        .iter()
        .filter(|b| role(b) == "lead-d")
        .any(|b| user_text(b).contains("WORKER-D-DONE"));
    assert!(lead_saw_worker, "the lead's spawn of a worker did not run");

    // Depths in the run tree: lead 1, worker 2. Two runs in all.
    let runs = run_outputs(env.root.path());
    assert_eq!(runs.len(), 2, "runs: {runs:#?}");
    let depth = depths(&fin.stdout);
    let lead = runs.iter().find(|r| r.text.contains("L-D-REPORT")).unwrap();
    let worker = runs.iter().find(|r| r.text.contains("WORKER-D-DONE")).unwrap();
    assert_eq!(depth.get(&lead.id), Some(&1), "depths: {depth:?}");
    assert_eq!(depth.get(&worker.id), Some(&2), "depths: {depth:?}");
    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}
