//! A lead swarm on the engine, end to end: the top-level `spidair` process (print mode, `--mode json` so the run tree is
//! in the stream) runs a manager that delegates to two leads; each lead runs workers, one in a git worktree, one that
//! asks its supervisor a question, one that fails, one that is stopped. The model is the routed mock: every role
//! (manager, lead, worker) gets its replies from the first word of its task.
//!
//! Children are this same binary, started by the subagent runner with `SPIDAIR_SUBAGENT_DEPTH` set. Needs the `subagent`
//! tool in the bin (and the agent tool names resolved), so it fails until those are merged. Unix only.

#![cfg(unix)]
use crate::support;
use crate::support::IsolateState;

use serde_json::{Value, json};
use support::mock::{Reply, role, run_ids, tool_results, turns, user_text};
use support::{Env, RunOutput, depths, describe_tree, git, run_outputs, run_tree, statuses};

const MANAGER_PROMPT: &str =
    "You are the swarm manager. Delegate with the subagent tool, then report the final result.";

/// The top-level process runs the interactive profile: the subagent tool is not in the headless tool set.
const INTERACTIVE: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "interactive")];

/// The arguments of the top-level process for `prompt`: print mode with the JSON event stream, the subagent tool only.
fn args(prompt: &str) -> Vec<&str> {
    vec![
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
        prompt,
    ]
}

fn text(s: impl Into<String>) -> Reply {
    Reply::Text(s.into())
}

fn call(name: &str, input: &Value) -> Reply {
    Reply::ToolUse {
        name: name.into(),
        input: input.clone(),
    }
}

fn unrouted(body: &Value) -> Reply {
    Reply::Error {
        status: 400,
        body: format!("unrouted request for role {:?}", role(body)),
    }
}

/// The id of the run that is waiting for its supervisor in a foreground result (`### run-x spidair-worker waiting`).
fn waiting_id(result: &str) -> String {
    result
        .lines()
        .find(|l| l.starts_with("### ") && l.contains(" waiting"))
        .and_then(|l| run_ids(l).into_iter().next())
        .unwrap_or_default()
}

/// The manager: it starts the two leads, then waits for both reports.
fn manager_route(body: &Value) -> Reply {
    if turns(body) == 0 {
        return call(
            "subagent",
            &json!({"tasks": [
                {"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "lead-1 split the work between two workers"},
                {"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "lead-2 run one worker that fails and one that hangs"}
            ]}),
        );
    }
    // Both leads' reports come back as job results; the manager answers only then.
    let seen = user_text(body);
    if seen.contains("L1-REPORT") && seen.contains("L2-REPORT") {
        text("MANAGER-FINAL: both leads reported")
    } else {
        text("MANAGER-WAITING: the leads are still working")
    }
}

/// The first lead: two workers, one of which asks a question it answers.
fn lead_one_route(body: &Value) -> Reply {
    if turns(body) == 0 {
        return call(
            "subagent",
            &json!({"tasks": [
                {"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-a write your report", "worktree": true},
                {"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-b ask your supervisor one question first"}
            ]}),
        );
    }
    // worker-b's question comes back in the job result of its first call (the answer is sent once, by the first result
    // that names it); its own result comes back as a job result too.
    let seen = user_text(body);
    let receipts = tool_results(body).iter().filter(|r| r.starts_with("Started")).count();
    if seen.contains("B-DONE") && seen.contains("A-REPORT") {
        text("L1-REPORT: worker-a reported and worker-b got its answer")
    } else if receipts == 1 && !waiting_id(&seen).is_empty() {
        call(
            "subagent",
            &json!({"action": "reply", "id": waiting_id(&seen), "message": "ANSWER: use the main branch"}),
        )
    } else {
        text("L1-WAITING: the workers are still working")
    }
}

/// Routes the lead swarm: manager, two leads, and their workers.
fn swarm_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "manager" => manager_route(body),
        "lead-1" => lead_one_route(body),
        "lead-2" => match turns(body) {
            0 => call(
                "subagent",
                &json!({"async": true, "tasks": [{"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-hang never finishes"}]}),
            ),
            1 => call(
                "subagent",
                &json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-fail do your part"}),
            ),
            2 => {
                let receipt = tool_results(body).into_iter().next().unwrap_or_default();
                let hang = run_ids(&receipt).into_iter().next().unwrap_or_default();
                call("subagent", &json!({"action": "stop", "id": hang}))
            }
            // worker-fail's failure comes back as a job result; the stop is in the call results.
            _ => {
                let stopped = tool_results(body).iter().any(|r| r.starts_with("Stopped"));
                if user_text(body).contains("FAIL-MARK") && stopped {
                    text("L2-REPORT: worker-fail failed and worker-hang was stopped")
                } else {
                    text("L2-WAITING: the worker is still running")
                }
            }
        },
        "worker-a" => text("A-REPORT: worker a wrote its report"),
        "worker-b" => {
            if user_text(body).contains("ANSWER:") {
                text("B-DONE: got the answer and finished")
            } else if turns(body) == 0 {
                call(
                    "contact_supervisor",
                    &json!({"reason": "need_decision", "message": "B-QUESTION: which branch should I use?"}),
                )
            } else {
                text("B-WAITING: asked the question, waiting for the answer")
            }
        }
        // Not retried by the provider (only 408, 409, 429 and 5xx are), so the run fails at once.
        "worker-fail" => Reply::Error {
            status: 400,
            body: r#"{"type":"error","error":{"type":"invalid_request_error","message":"FAIL-MARK: refused"}}"#.into(),
        },
        "worker-hang" => Reply::Hold,
        _ => unrouted(body),
    }
}

/// Routes the async variant: the manager starts a lead in the background, ends its turn, and gets the lead's report
/// as the job result message (print mode waits for the open job before it exits; `job` is not offered here).
fn async_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "manager-async" => {
            if user_text(body).contains("ASYNC-REPORT") {
                text("MANAGER-ASYNC-FINAL: the lead reported")
            } else {
                match turns(body) {
                    0 => call(
                        "subagent",
                        &json!({"async": true, "tasks": [{"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "lead-async write the report"}]}),
                    ),
                    _ => text("MANAGER-ASYNC-WAITING: no result arrived yet"),
                }
            }
        }
        "lead-async" => text("ASYNC-REPORT: the lead finished its report"),
        _ => unrouted(body),
    }
}

/// The one run whose output has `marker` and exactly the segment statuses `statuses`.
fn pick<'a>(runs: &'a [RunOutput], marker: &str, statuses: &[&str]) -> &'a RunOutput {
    let found: Vec<&RunOutput> = runs
        .iter()
        .filter(|r| r.text.contains(marker) && r.statuses == statuses)
        .collect();
    assert_eq!(found.len(), 1, "runs with {marker:?} and {statuses:?}: {runs:#?}");
    found[0]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: each requirement of the swarm is checked in turn"
)]
async fn lead_swarm_runs_on_the_engine() {
    let env = Env::new(swarm_route, &json!({"mode": "lead"})).await;
    let head_before = git(&env.repo, &["rev-parse", "HEAD"]);

    let fin = env.spidair_with(&args("manager run the swarm"), INTERACTIVE);
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("MANAGER-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    // One output file per run: 2 leads and 4 workers, with their segment statuses.
    let runs = run_outputs(env.root.path());
    assert_eq!(runs.len(), 6, "runs: {runs:#?}");
    let lead1 = pick(&runs, "L1-REPORT", &["done"]);
    let lead2 = pick(&runs, "L2-REPORT", &["done"]);
    let worker_a = pick(&runs, "A-REPORT", &["done"]);
    let worker_b = pick(&runs, "B-DONE", &["waiting", "done"]);
    let worker_fail = pick(&runs, "", &["failed"]);
    let worker_hang = pick(&runs, "", &["stopped"]);

    // Depth: the leads are depth 1 under the manager, their workers depth 2. The hung worker is started in the
    // background, so it is not in a foreground result and has no depth in the stream.
    let depth = depths(&fin.stdout);
    assert_eq!(depth.get(&lead1.id), Some(&1), "depths: {depth:?}");
    assert_eq!(depth.get(&lead2.id), Some(&1), "depths: {depth:?}");
    for worker in [worker_a, worker_b, worker_fail] {
        assert_eq!(depth.get(&worker.id), Some(&2), "depths: {depth:?}");
    }
    // The run tree the manager received shows each run's final state, the stopped worker included.
    let state = statuses(&fin.stdout);
    assert_eq!(
        state.get(&worker_hang.id).map(String::as_str),
        Some("stopped"),
        "tree: {state:?}"
    );
    assert_eq!(
        state.get(&worker_fail.id).map(String::as_str),
        Some("failed"),
        "tree: {state:?}"
    );
    assert_eq!(
        state.get(&worker_a.id).map(String::as_str),
        Some("done"),
        "tree: {state:?}"
    );
    assert_eq!(
        state.get(&worker_b.id).map(String::as_str),
        Some("done"),
        "tree: {state:?}"
    );

    // The worker in a git worktree: `<parent of repo>/.<repo>-subagents/<id>` on branch `subagent/<id>`.
    let worktrees = env.root.path().join("work/.repo-subagents");
    let worktree = worktrees.join(&worker_a.id);
    assert!(worktree.is_dir(), "no worktree at {}", worktree.display());
    assert_eq!(
        git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("subagent/{}", worker_a.id)
    );
    assert_eq!(
        std::fs::read_dir(&worktrees).map_or(0, Iterator::count),
        1,
        "only the worktree run has a worktree"
    );
    assert!(
        git(&env.repo, &["worktree", "list"]).contains(&worker_a.id),
        "git lists the worktree"
    );
    assert_eq!(
        git(&env.repo, &["rev-parse", "HEAD"]),
        head_before,
        "parent checkout moved"
    );
    assert_eq!(
        git(&env.repo, &["status", "--porcelain"]),
        "",
        "parent checkout changed"
    );

    // The question reached the lead as a waiting segment and the reply went to the worker.
    let asked = env.mock.requests();
    assert!(
        asked
            .iter()
            .any(|b| role(b) == "worker-b" && user_text(b).contains("ANSWER: use the main branch")),
        "the worker got the answer as its next prompt"
    );
    assert!(
        asked
            .iter()
            .any(|b| role(b) == "worker-fail" && user_text(b).contains("worker-fail")),
        "the failing worker ran"
    );
    assert!(
        worker_hang.text.contains("## stopped"),
        "the hung worker was stopped: {}",
        worker_hang.text
    );

    // The demo: the run tree the manager received, for a human to read (see docs/engine/subagents.md, Demo).
    print!("{}", describe_tree(&run_tree(&fin.stdout)));

    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_lead_result_reaches_the_manager() {
    let env = Env::new(async_route, &json!({"mode": "lead"})).await;

    let fin = env.spidair_with(&args("manager-async run the lead in the background"), INTERACTIVE);
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("MANAGER-ASYNC-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    // The lead's report reached the manager: the mock saw it in a request of the manager.
    let seen = env
        .mock
        .requests()
        .iter()
        .any(|b| role(b) == "manager-async" && user_text(b).contains("ASYNC-REPORT"));
    assert!(seen, "the lead's result never reached the manager");

    let runs = run_outputs(env.root.path());
    assert_eq!(runs.len(), 1, "runs: {runs:#?}");
    assert_eq!(runs[0].statuses, ["done"]);
    assert!(runs[0].text.contains("ASYNC-REPORT"));

    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

/// Routes the solo chain: the manager starts one lead, the lead starts one worker, the worker reports.
fn solo_route(body: &Value) -> Reply {
    match role(body).as_str() {
        "manager-solo" => match turns(body) {
            0 => call(
                "subagent",
                &json!({"agent": "spidair-lead", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "lead-solo start one worker"}),
            ),
            // The lead's report comes back as a job result; the manager answers only then.
            _ if !user_text(body).contains("SOLO-LEAD-REPORT") => text("SOLO-WAITING: the lead is still working"),
            _ => text("SOLO-FINAL: the lead reported"),
        },
        "lead-solo" => match turns(body) {
            0 => call(
                "subagent",
                &json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-solo do your part"}),
            ),
            // The worker's report comes back as a job result; the lead answers only then.
            _ if !user_text(body).contains("SOLO-WORKER-DONE") => {
                text("SOLO-LEAD-WAITING: the worker is still working")
            }
            _ => text("SOLO-LEAD-REPORT: the worker reported"),
        },
        "worker-solo" => text("SOLO-WORKER-DONE: the worker finished"),
        _ => unrouted(body),
    }
}

/// The tool names in the first request the mock saw from the role `role_name`.
fn offered_tools(bodies: &[Value], role_name: &str) -> Vec<String> {
    bodies
        .iter()
        .find(|b| role(b) == role_name)
        .and_then(|b| b["tools"].as_array())
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The top-level process with `SPIDAIR_CONFIG` unset: the engine must find its settings some other way.
#[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
fn spidair_unconfigured(env: &Env, args: &[&str]) -> std::process::Output {
    std::process::Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(args)
    .current_dir(&env.repo)
    .env("HOME", &env.home)
    .isolate_state(&env.home)
    .env("SPIDAIR_AGENT_DIR", &env.agent_dir)
    .env_remove("SPIDAIR_CONFIG")
    .env_remove("ANTHROPIC_API_KEY")
    .env_remove("ANTHROPIC_OAUTH_TOKEN")
    .stdin(std::process::Stdio::null())
    .output()
    .unwrap()
}

/// With no `SPIDAIR_CONFIG`, the engine reads the user config file (`~/.config/spidair/config.json`): a lead started
/// there is offered `subagent` and starts a worker (depth 2), and the worker is offered `contact_supervisor` only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_starts_worker_with_no_spidair_config_set() {
    let env = Env::new(solo_route, &json!({})).await;
    let user_config = env.home.join(".config/spidair/config.json");
    std::fs::write(&user_config, json!({"subagents": {"mode": "lead"}}).to_string()).unwrap();

    let out = spidair_unconfigured(&env, &args("manager-solo run one lead"));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "spidair failed\nstderr: {stderr}\nstdout: {stdout}"
    );
    assert!(stdout.contains("SOLO-FINAL"), "final text missing: {stdout}");

    let runs = run_outputs(env.root.path());
    assert_eq!(runs.len(), 2, "runs: {runs:#?}");
    let lead = pick(&runs, "SOLO-LEAD-REPORT", &["done"]);
    let worker = pick(&runs, "SOLO-WORKER-DONE", &["done"]);
    let depth = depths(&stdout);
    assert_eq!(depth.get(&lead.id), Some(&1), "depths: {depth:?}");
    assert_eq!(depth.get(&worker.id), Some(&2), "depths: {depth:?}");

    let bodies = env.mock.requests();
    let worker_tools = offered_tools(&bodies, "worker-solo");
    assert!(
        worker_tools.iter().any(|t| t == "contact_supervisor"),
        "worker tools: {worker_tools:?}"
    );
    assert!(
        !worker_tools.iter().any(|t| t == "subagent"),
        "worker tools: {worker_tools:?}"
    );
}
