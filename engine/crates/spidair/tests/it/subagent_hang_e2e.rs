//! A child that hangs: its model stream goes silent, or its process neither answers nor exits. The parent's status shows
//! the run as working, `wait` keeps waiting, `stop` ends it, and a silent stream is reported as stalled. Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use spidair_subagents::model::RunStatus;
use spidair_subagents::runner::{LaunchRequest, Runner};
use spidair_subagents::settings::Settings;
use spidair_testkit::mock_anthropic::Reply;

use crate::rpc_subagent_e2e::{Env, MODEL, TIMEOUT};

/// The model with a short stream idle limit, so a silent stream is a stall within a second.
fn write_short_idle_limit(env: &Env) {
    let models = json!({"providers": {"anthropic": {
        "baseUrl": env.mock.base_url(),
        "apiKey": "mock-key-not-a-secret",
        "models": [{"id": MODEL, "compat": {"idleTimeoutSecs": 1}}],
    }}});
    std::fs::write(env.root.path().join("agent").join("models.json"), models.to_string()).unwrap();
}

fn request(env: &Env, task: &str) -> LaunchRequest {
    LaunchRequest {
        agent: None,
        task: task.into(),
        cwd: env.cwd.clone(),
        worktree: false,
        model: None,
        thinking: None,
        budget: None,
    }
}

#[tokio::test]
async fn a_model_stream_that_goes_silent_is_reported_as_stalled() {
    // The first bytes come at once, then nothing for a minute: the provider's idle limit ends each attempt.
    let silent = || Reply::Slow {
        text: "partial".into(),
        chunk_delay: Duration::from_mins(1),
    };
    let env = Env::new((0..4).map(|_| silent()).collect()).await;
    write_short_idle_limit(&env);
    let runner = env.runner(0);
    let id = runner.launch(request(&env, "hi")).unwrap();

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(runner.registry().get(&id).unwrap().status, RunStatus::Running);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), runner.wait(&id))
            .await
            .is_err(),
        "wait keeps waiting"
    );

    let segment = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
    println!("stalled segment: {} {:?}", segment.status.is_final(), segment.text);
    assert_eq!(segment.status, RunStatus::Failed, "{segment:?}");
    assert!(
        segment.text.contains("stalled"),
        "the stall is named: {:?}",
        segment.text
    );
}

#[tokio::test]
async fn a_child_process_that_never_answers_is_stopped_by_stop() {
    let env = Env::new(vec![]).await;
    let settings = Settings {
        child_command: ["/bin/sh", "-c", "sleep 600"].map(str::to_owned).to_vec(),
        ..Settings::default()
    };
    let runner: Arc<Runner> = Runner::new(
        settings,
        vec![],
        env.root.path().join("runs"),
        env.root.path().to_path_buf(),
        0,
        None,
    );
    let id = runner.launch(request(&env, "hi")).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(runner.registry().get(&id).unwrap().status, RunStatus::Running);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), runner.wait(&id))
            .await
            .is_err()
    );

    let started = Instant::now();
    runner.stop(&id).await.unwrap();
    let segment = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
    println!("stopped after {:?}: {:?}", started.elapsed(), segment.status);
    assert_eq!(segment.status, RunStatus::Stopped, "{segment:?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "stop returned in {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_child_stuck_in_a_bash_call_is_stopped_by_stop() {
    let env = Env::new(vec![Reply::ToolUse {
        id: "toolu_hang_1".into(),
        name: "bash".into(),
        input: json!({"command": "sleep 600"}),
        then_text: "never sent: the tool never ends".into(),
    }])
    .await;
    let runner = env.runner(0);
    let id = runner.launch(request(&env, "hi")).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(runner.registry().get(&id).unwrap().status, RunStatus::Running);

    let started = Instant::now();
    runner.stop(&id).await.unwrap();
    let segment = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
    println!("bash stop after {:?}: {:?}", started.elapsed(), segment.status);
    assert_eq!(segment.status, RunStatus::Stopped, "{segment:?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "stop returned in {:?}",
        started.elapsed()
    );
}
