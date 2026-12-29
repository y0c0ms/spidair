//! A request whose input leaves the context window no room for an answer is not sent with a clamped output limit. It fails
//! as a context overflow, the conversation is compacted once, and the retry goes out with the model's normal limit. Runs the
//! real Anthropic provider against the mock API.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction, context_tokens};
use spidair_provider::{Auth, CacheOptions, provider_with_cache};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{BoxFuture, CancelToken, Message, Model, Result, Secret, StopReason, UserMessage};

/// 339,500 characters are 97,000 estimated input tokens (2 characters per 7 tokens): 3,000 short of the window.
const WINDOW: u64 = 100_000;
const PROMPT_CHARS: usize = 339_500;
const MODEL_MAX_TOKENS: u64 = 8192;

/// Replaces the conversation with one short summary and counts the compactions.
#[derive(Default)]
struct Summary {
    calls: AtomicUsize,
}

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn recovers_overflow(&self) -> bool {
        true
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(CompactOutcome {
                messages: vec![UserMessage::new("SUMMARY").into()],
                summary: "sum".to_owned(),
                tokens_before: context_tokens(messages),
                first_kept_entry_id: None,
            })
        })
    }
}

fn model(base_url: &str) -> Model {
    Model {
        id: "claude-opus-5-5".into(),
        name: "claude-opus-5-5".into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: base_url.to_owned(),
        context_window: WINDOW,
        max_tokens: MODEL_MAX_TOKENS,
        compat: Some(json!({"supportsMidConvoSystemMessages": true})),
        ..Model::default()
    }
}

#[tokio::test]
async fn a_request_with_no_room_for_an_answer_is_compacted_and_retried_with_the_normal_limit() {
    let mock = MockAnthropic::start(vec![Reply::Text("answered".into())]).await;
    let model = model(&mock.base_url());
    let provider = provider_with_cache(&model, Auth::ApiKey(Secret("test-key".into())), CacheOptions::default())
        .expect("provider");
    let compaction = Arc::new(Summary::default());
    let mut cfg = AgentConfig::new(provider, model);
    cfg.compaction = Some(compaction.clone() as Arc<dyn Compaction>);
    let agent = Agent::new(cfg);

    agent.prompt(UserMessage::new("x".repeat(PROMPT_CHARS))).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 1, "one compaction");
    assert_eq!(
        mock.request_count(),
        1,
        "the overflowing request is not sent; only the retry reaches the API"
    );
    let retry = &mock.requests()[0];
    assert_eq!(
        retry["max_tokens"],
        json!(MODEL_MAX_TOKENS),
        "the retry is sent with the normal output limit"
    );
    let last = agent
        .messages()
        .into_iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        })
        .expect("the retry's answer");
    assert_eq!(last.stop_reason, StopReason::Stop, "the answer is not a truncated one");
    assert_eq!(last.error_message, None);
}
