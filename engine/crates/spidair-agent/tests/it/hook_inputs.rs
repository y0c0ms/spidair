//! The configured `PostToolUse` command (spidair-hooks) behind the agent: calls of one batch run at the same time, and each
//! result must reach the command with its own call's input.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on misuse")]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, HookChain};
use spidair_hooks::{HooksConfig, ShellHooks};
use spidair_types::{BoxFuture, Job, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserMessage};

use crate::common::{self, Mock, call, calls, kind, text, until};

/// A job that gives `result` after `wait`.
fn job(tag: &str, wait: Duration, result: ToolOutput) -> ToolOutcome {
    let (job, done) = Job::new(format!("fetching {tag}"));
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        done.complete(result);
    });
    ToolOutcome::Pending(job)
}

/// `work {tag}`: answers `result of <tag>`; `ms` delays it, `partial` streams a part first, `job` makes it a job.
struct Work;

impl Tool for Work {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "work".into(),
            description: "mock work".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let tag = args["tag"].as_str().unwrap().to_owned();
            let wait = Duration::from_millis(args["ms"].as_u64().unwrap_or(0));
            let result = ToolOutput::text(format!("result of {tag}"));
            if args["job"] == true {
                return Ok(job(&tag, wait, result));
            }
            if args["partial"] == true {
                ctx.updates.send(ToolOutput::text(format!("part of {tag}")));
            }
            tokio::time::sleep(wait).await;
            Ok(ToolOutcome::Done(result))
        })
    }
}

#[tokio::test]
async fn post_tool_use_gets_the_input_of_the_call_it_answers() {
    let dir = tempfile::tempdir().unwrap();
    let config: HooksConfig = serde_json::from_value(json!({"PostToolUse": [
        {"matcher": "work", "hooks": [{"type": "command", "command": "cat > post.$$"}]}
    ]}))
    .unwrap();
    let hooks = Arc::new(ShellHooks::new(
        config,
        dir.path(),
        "s",
        Arc::new(|text| panic!("{text}")),
    ));
    let mock = Mock::new(vec![
        calls(vec![
            call("c1", "work", json!({"tag": "A", "ms": 500, "partial": true})),
            call("c2", "work", json!({"tag": "B"})),
            call("c3", "work", json!({"tag": "J", "ms": 800, "job": true})),
            call("c4", "work", json!({"tag": "K"})),
        ]),
        text("started"),
        text("got it"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Work)];
    cfg.job_grace = Duration::ZERO;
    cfg.tool_hook = Some(Arc::new(HookChain::new(vec![hooks])));
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    until(&mut rx, |e| kind(e) == "job_finished").await;
    agent.wait_idle().await;

    let mut seen: Vec<(String, String)> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|file| {
            let payload: Value = serde_json::from_slice(&std::fs::read(file.unwrap().path()).unwrap()).unwrap();
            let tag = payload["tool_input"]["tag"].as_str().unwrap_or("none").to_owned();
            (
                tag,
                payload["tool_response"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect();
    seen.sort();
    // The partial and the final result of A, B, K, and J's receipt and job result.
    assert_eq!(seen.len(), 6, "{seen:?}");
    for (tag, response) in &seen {
        assert!(
            response.contains(tag.as_str()),
            "the input of {tag} with the response {response:?}: {seen:?}"
        );
    }
}
