//! More runs than active-run slots: the runs queue in launch order, a queued run answers steer, stop and status,
//! and the results come back in launch order. The child is the engine's `spidair --mode rpc`, the provider the
//! Anthropic mock (see `rpc_subagent_e2e`). Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::time::Duration;

use spidair_subagents::model::RunStatus;
use spidair_subagents::runner::LaunchRequest;
use spidair_testkit::mock_anthropic::Reply;

use crate::rpc_subagent_e2e::{Env, TIMEOUT, user_texts};

/// A reply that holds its run's slot for a while: nine text deltas, each after `Duration`.
fn slow(text: &str) -> Reply {
    Reply::Slow {
        text: text.to_owned(),
        chunk_delay: Duration::from_millis(150),
    }
}

fn launch(env: &Env, runner: &std::sync::Arc<spidair_subagents::runner::Runner>, task: &str) -> String {
    let req = LaunchRequest {
        agent: None,
        task: task.into(),
        cwd: env.cwd.clone(),
        worktree: false,
        model: None,
        thinking: None,
        budget: None,
    };
    runner.launch(req).unwrap()
}

#[tokio::test]
async fn runs_beyond_the_slots_start_in_launch_order_and_report_in_order() {
    let env = Env::new(vec![
        slow("first answer, long enough to hold its slot"),
        slow("second answer, long enough to hold its slot"),
        slow("third answer, long enough to hold its slot"),
    ])
    .await;
    // Each child is its own conversation; the mock sees them in the order they send their first request.
    env.mock.new_session();
    env.mock.new_session();
    let runner = env.runner_with_slots(0, 1);
    let ids: Vec<String> = ["task-a", "task-b", "task-c"]
        .iter()
        .map(|t| launch(&env, &runner, t))
        .collect();

    // Only the first run is working; the others are queued behind its slot.
    let status = |id: &str| runner.registry().get(id).unwrap().status;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(status(&ids[0]), RunStatus::Running);
    assert_eq!(status(&ids[1]), RunStatus::Queued);
    assert_eq!(status(&ids[2]), RunStatus::Queued);

    // A queued run has no child yet: steer says so, stop ends it for good.
    let steer = runner.steer(&ids[2], "change of plan").await.unwrap_err().to_string();
    println!("steer on a queued run: {steer}");

    // The three results, in launch order.
    let mut segments = Vec::new();
    for id in &ids {
        segments.push(tokio::time::timeout(TIMEOUT, runner.wait(id)).await.unwrap().unwrap());
    }
    let texts: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
    assert!(texts[0].contains("first answer"), "{texts:?}");
    assert!(texts[1].contains("second answer"), "{texts:?}");
    assert!(texts[2].contains("third answer"), "{texts:?}");

    // The model saw the prompts in launch order.
    let order: Vec<String> = env.mock.requests().iter().flat_map(user_texts).collect();
    assert_eq!(order, ["task-a", "task-b", "task-c"], "start order");
}

#[tokio::test]
async fn a_queued_run_stopped_before_it_starts_never_starts() {
    let env = Env::new(vec![slow("first answer, long enough to hold its slot")]).await;
    let runner = env.runner_with_slots(0, 1);
    let first = launch(&env, &runner, "task-a");
    let queued = launch(&env, &runner, "task-b");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(runner.registry().get(&queued).unwrap().status, RunStatus::Queued);

    runner.stop(&queued).await.unwrap();
    assert_eq!(runner.registry().get(&queued).unwrap().status, RunStatus::Stopped);

    let segment = tokio::time::timeout(TIMEOUT, runner.wait(&first))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(segment.status, RunStatus::Done, "{segment:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked: Vec<String> = env.mock.requests().iter().flat_map(user_texts).collect();
    assert_eq!(asked, ["task-a"], "the stopped run never reached the model");
    let stopped = tokio::time::timeout(TIMEOUT, runner.wait(&queued))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped.status, RunStatus::Stopped);
}

/// The engine runs on a multi-thread runtime: a burst of launches must still take the one slot in launch order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_burst_of_launches_takes_one_slot_in_launch_order() {
    const RUNS: usize = 8;
    let env = Env::new((0..RUNS).map(|n| Reply::Text(format!("answer {n}"))).collect()).await;
    for _ in 1..RUNS {
        env.mock.new_session();
    }
    let runner = env.runner_with_slots(0, 1);
    let tasks: Vec<String> = (0..RUNS).map(|n| format!("task-{n}")).collect();
    let ids: Vec<String> = tasks.iter().map(|t| launch(&env, &runner, t)).collect();
    for id in &ids {
        let segment = tokio::time::timeout(TIMEOUT, runner.wait(id)).await.unwrap().unwrap();
        assert_eq!(segment.status, RunStatus::Done, "{segment:?}");
    }
    let asked: Vec<String> = env.mock.requests().iter().flat_map(user_texts).collect();
    assert_eq!(asked, tasks, "start order");
}
