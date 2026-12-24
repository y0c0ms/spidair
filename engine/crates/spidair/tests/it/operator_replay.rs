//! Replay of a copy of an operator session across a compaction and two queued prompts, on the real provider against the
//! mock. The session is read from `SPIDAIR_REPLAY_SESSION` (a COPY of a session file: the test never writes to it). Every
//! body the agent sends must pass the API's request shape rules, and the cache may only break at the declared compaction.
//!
//! Ignored by default (it needs the copy and a long run). Run it with:
//! `SPIDAIR_REPLAY_SESSION=<copy>.jsonl cargo nextest run -p spidair --features gemini --test it operator_replay --run-ignored all`

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction};
use spidair_lazy::{Bundle, Registry};
use spidair_provider::{Auth, CacheOptions, provider_with_cache};
use spidair_session::Session;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    BoxFuture, CancelToken, Message, Model, Result, Secret, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
    UserMessage,
};

const MODEL: &str = "claude-opus-5-5";

fn model(base_url: &str) -> Model {
    Model {
        id: MODEL.into(),
        name: MODEL.into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: base_url.to_owned(),
        context_window: 200_000,
        max_tokens: 8192,
        // A Claude 5.x model with native mid-conversation tool changes and system messages.
        compat: Some(serde_json::json!({
            "supportsMidConvoSystemMessages": true,
            "supportsMidConvoToolChanges": true,
        })),
        ..Model::default()
    }
}

/// The compaction of the replay: one summary message, as the agent's own compaction writes it.
struct Summary;

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            let mut text = String::from("The conversation history before this point was compacted:\n\n<summary>\n");
            let _ = write!(text, "{} messages. ", messages.len());
            text.push_str("the session wrote code and ran tests.\n</summary>");
            Ok(CompactOutcome {
                messages: vec![UserMessage::new(text).into()],
                summary: "a summary of the session".into(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

/// A dormant tool of a bundle: it answers `ran <name>`.
struct Dormant(&'static str);

impl Tool for Dormant {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.0.into(),
            description: format!("the {} tool of a bundle", self.0),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let answer = format!("ran {}", self.0);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(answer))) })
    }
}

fn plan_bundle() -> Bundle {
    Bundle::new("plan", &[], vec![Arc::new(Dormant("propose_plan")) as Arc<dyn Tool>])
}

#[tokio::test]
#[ignore = "needs SPIDAIR_REPLAY_SESSION: a copy of an operator session file"]
async fn operator_session_replays_across_a_compaction_and_two_queued_prompts() {
    let path = std::env::var("SPIDAIR_REPLAY_SESSION").expect("SPIDAIR_REPLAY_SESSION names a copy of a session file");
    let session = Session::open(Path::new(&path)).expect("the copy opens");
    let messages = session.build_context().expect("the context builds").messages;
    let restored = messages.len();

    let mock = MockAnthropic::start(Vec::new()).await;
    let cache = CacheOptions {
        long_retention: Some(false),
        ..CacheOptions::default()
    };
    let m = model(&mock.base_url());
    let provider = provider_with_cache(&m, Auth::ApiKey(Secret("test-key".into())), cache).expect("provider");
    let mut cfg = AgentConfig::new(provider, m);
    cfg.session_id = Some("operator-replay".into());
    cfg.compaction = Some(Arc::new(Summary));
    cfg.lazy_tools = Some(Registry::new(Vec::new(), vec![plan_bundle()], None));
    let agent = Agent::new(cfg);
    agent.replace_messages(messages);

    // A prompt on the restored session.
    mock.push_replies(vec![Reply::Text("continuing".into())]);
    agent.prompt(UserMessage::new("continue where we stopped")).await;

    // A lazy bundle loads before the compaction: its change is recorded at the turn it was loaded after.
    mock.push_replies(vec![
        Reply::ToolUse {
            id: "toolu_plan".into(),
            name: "enable_tools".into(),
            input: serde_json::json!({"bundle": "plan"}),
            then_text: "plan tools are loaded".into(),
        },
        Reply::Text("planned".into()),
    ]);
    agent.prompt(UserMessage::new("make a plan tool available")).await;

    // The compaction, declared: the first request after it may rebuild the cache. The change moves to the summary turn.
    mock.expect_bust("compaction");
    agent.compact().await.expect("the compaction runs");

    // Two queued prompts (one steered, one follow-up) and a prompt, with no reply between the summary and them: the live
    // shape of a change anchored to a user turn that another user turn follows (the 400 of build 4fe60c82).
    mock.push_replies(vec![
        Reply::Text("one".into()),
        Reply::Text("two".into()),
        Reply::Text("three".into()),
    ]);
    agent.steer(UserMessage::new("queued prompt one"));
    agent.follow_up(UserMessage::new("queued prompt two"));
    agent.prompt(UserMessage::new("prompt after the compaction")).await;
    agent.wait_idle().await;

    let bodies = mock.requests();
    assert!(bodies.len() >= 3, "the replay sent {} requests", bodies.len());
    for (i, body) in bodies.iter().enumerate() {
        if let Err(why) = spidair_testkit::request_shape::check(body) {
            panic!(
                "request {i} of {} (restored {restored} messages) breaks the API's shape rules: {why}",
                bodies.len()
            );
        }
    }
    let roles: Vec<Vec<String>> = bodies
        .iter()
        .map(|b| {
            b["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m: &Value| m["role"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .collect();
    assert!(
        roles.iter().all(|r| r.first().map(String::as_str) == Some("user")),
        "every body opens on a user turn"
    );
    eprintln!("restored {restored} messages; {} requests", bodies.len());
    for (i, r) in roles.iter().enumerate() {
        let tail = &r[r.len().saturating_sub(5)..];
        let systems = r.iter().filter(|x| x.as_str() == "system").count();
        eprintln!("request {i}: {} turns, {systems} system, ends {tail:?}", r.len());
    }
}
