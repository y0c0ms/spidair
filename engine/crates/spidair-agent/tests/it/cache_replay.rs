//! Cache replay gate (docs/engine/CACHE-INVARIANT.md): one session in one process, driven through the real agent and the
//! real Anthropic provider against the scripted mock. The mock records every request body; each consecutive pair (k, k+1)
//! must satisfy the invariant: the `tools`, the `system` prompt and `messages[0..len_k-1]` of request k are a byte-identical
//! prefix of request k+1 (per block, roles included), and the last message of k only grows by appended blocks. Cache
//! markers are not content and are ignored. The allowed exceptions are the first request after a compaction and the
//! first request after a model switch: each must be reported by the provider's bust detector, and no other request may be.
//!
//! The session is the live case of 2026-12-11 (the `propose_plan` announcement after a compaction): a bundle loads before
//! the compaction, the conversation shrinks below the position the load was recorded at, and the turns after it carry
//! thinking blocks with their signatures. Every step of the run is one that a real session takes.

#![expect(clippy::expect_used, clippy::unwrap_used, reason = "tests fail loudly")]

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction};
use spidair_lazy::{Bundle, Registry};
use spidair_provider::{Auth, BustCause, CacheOptions, provider_with_cache};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    BoxFuture, CancelToken, Message, Model, Result, Secret, ThinkingLevel, Tool, ToolContext, ToolDef, ToolOutcome,
    ToolOutput,
};
use spidair_types::{VOICE_NOTE, VOICE_NOTE_ANEW, VOICE_OFF_NOTE, voice_note_due, voice_off_due};

use crate::cache_common::{bundle, notice, tool_use, user};

/// The two models of the switch: the same family, both with native mid-conversation tool changes.
const MODEL: &str = "claude-opus-5-5";
const OTHER_MODEL: &str = "claude-opus-5-4";

/// A tool that echoes its arguments.
struct Echo;

impl Tool for Echo {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "echo".into(),
            description: "Echo the arguments".into(),
            parameters: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(args.to_string()))) })
    }
}

/// A dormant tool of a bundle: it answers `ran <name>`.
/// A Claude 5.x model with native mid-conversation tool changes and system messages.
fn native_model(id: &str, base_url: &str) -> Model {
    Model {
        id: id.into(),
        name: id.into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: base_url.to_owned(),
        context_window: 200_000,
        max_tokens: 8192,
        // A model switch is reported only for a model whose input is billed: both models of the switch carry a price.
        cost: spidair_types::ModelCost {
            input: 1.0,
            ..spidair_types::ModelCost::default()
        },
        compat: Some(json!({
            "supportsMidConvoSystemMessages": true,
            "supportsMidConvoToolChanges": true,
        })),
        ..Model::default()
    }
}

/// A hidden custom message, as a notice the engine injects (a todo feed, a job result) arrives.
/// A reasoning reply: a thinking block with `signature`, then `text`.
fn thinking(n: usize, text: &str) -> Reply {
    Reply::Thinking {
        thinking: format!("reasoning for turn {n}: the question has one answer"),
        signature: format!("EqQBsignature{n:04}"),
        text: text.into(),
    }
}

/// A prompt that fills the history (about 7000 tokens): the detector reports a rewrite only against a large request.
fn large() -> String {
    "lorem ipsum dolor sit amet ".repeat(1000)
}

/// One step of the session.
enum Step {
    /// A prompt, answered from `replies` in order (one per request it causes).
    Prompt {
        label: &'static str,
        prompt: Box<Message>,
        replies: Vec<Reply>,
    },
    /// A compaction: the history is rewritten to one summary message. Allowed to bust (the next request).
    Compact,
    /// A model switch within the same family. Allowed to bust (the next request).
    Switch,
    /// The provider is built again for the same model with the same cache stats (a sign-in or a settings change). Not
    /// allowed to bust: the tools loaded so far must stay where they were declared.
    Rebuild,
}

impl Step {
    fn prompt(label: &'static str, prompt: Message, replies: Vec<Reply>) -> Self {
        Self::Prompt {
            label,
            prompt: Box::new(prompt),
            replies,
        }
    }
}

/// The steps before the compaction: plain turns, a tool call and result, a lazy bundle load, thinking turns, and the
/// large turn that fills the history.
fn before_compaction() -> Vec<Step> {
    vec![
        Step::prompt("plain turn", user("hello"), vec![thinking(1, "hi")]),
        Step::prompt("plain turn", user("how are you"), vec![thinking(2, "fine")]),
        Step::prompt(
            "tool call and result (echo)",
            user("echo this"),
            vec![tool_use("toolu_echo", "echo", json!({"text": "a"}), "echoed")],
        ),
        // The lazy load BEFORE the compaction: its announcement is recorded at the message count it was loaded at.
        Step::prompt(
            "lazy bundle load before the compaction (enable_tools plan)",
            user("make a plan tool available"),
            vec![tool_use(
                "toolu_plan",
                "enable_tools",
                json!({"bundle": "plan"}),
                "plan tools are loaded",
            )],
        ),
        Step::prompt("turn with thinking", user("plan the work"), vec![thinking(5, "a plan")]),
        Step::prompt(
            "turn with thinking",
            user("and then?"),
            vec![thinking(6, "then the rest")],
        ),
        Step::prompt(
            "large turn (fills the history)",
            user(&large()),
            vec![thinking(7, "ok")],
        ),
    ]
}

/// The steps after the compaction, up to the model switch: the first turns, a notice, a lazy load after the
/// compaction, thinking turns, and the large turn before the switch. `rebuild` adds a provider rebuild right after the
/// compaction.
fn after_compaction(rebuild: bool) -> Vec<Step> {
    let mut steps = vec![
        Step::Compact,
        Step::prompt(
            "first turn after the compaction (thinking)",
            user("after compact"),
            vec![thinking(8, "still here")],
        ),
        // The conversation grows past the announcement: the detector reports a move only when the part after it is over
        // its tail tolerance (1024 tokens), as in the live session, where every turn after the compaction was reported.
        Step::prompt(
            "large turn after the compaction (the conversation grows past the announcement)",
            user(&large()),
            vec![thinking(10, "ok")],
        ),
    ];
    if rebuild {
        steps.push(Step::Rebuild);
    }
    steps.extend([
        Step::prompt(
            "hidden notice (todo feed)",
            notice("Todo list: 1. a (pending)"),
            vec![thinking(9, "noted")],
        ),
        Step::prompt(
            "lazy bundle load after the compaction (enable_tools web)",
            user("enable the web tools"),
            vec![tool_use(
                "toolu_web",
                "enable_tools",
                json!({"bundle": "web"}),
                "web tools are loaded",
            )],
        ),
        Step::prompt("turn with thinking", user("keep going"), vec![thinking(11, "going")]),
        Step::prompt("turn with thinking", user("and more"), vec![thinking(12, "more")]),
        Step::prompt("turn with thinking", user("one more"), vec![thinking(13, "one more")]),
        Step::prompt("turn with thinking", user("and another"), vec![thinking(14, "another")]),
        Step::prompt(
            "large turn before the model switch",
            user(&large()),
            vec![thinking(15, "ok")],
        ),
    ]);
    steps
}

/// The session: the steps before the compaction, the compaction and what follows it, then the model switch and the
/// turns after it. `rebuild` adds a provider rebuild right after the compaction.
fn session(rebuild: bool) -> Vec<Step> {
    let mut steps = before_compaction();
    steps.extend(after_compaction(rebuild));
    steps.extend([
        Step::Switch,
        Step::prompt(
            "first turn after the model switch",
            user("still there?"),
            vec![thinking(16, "yes")],
        ),
        Step::prompt(
            "plain turn after the switch",
            user("and now?"),
            vec![Reply::Text("fine".into())],
        ),
    ]);
    steps
}

/// The compaction of the replay: it answers with one summary message, long enough for the detector to report the rewrite.
struct Summary;

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            let mut text = String::from("The conversation history before this point was compacted:\n\n<summary>\n");
            let _ = write!(text, "{} messages. ", messages.len());
            text.push_str(&"the session wrote code and ran tests. ".repeat(400));
            text.push_str("\n</summary>");
            Ok(CompactOutcome {
                messages: vec![user(&text)],
                summary: "a summary of the session".into(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

/// A run of the session: the capture server, the agent on the real provider, and the busts the provider reported.
struct Replay {
    mock: MockAnthropic,
    agent: Agent,
    /// The bust warnings the provider emitted, in order.
    busts: Arc<Mutex<Vec<String>>>,
    /// The model the agent runs on now (a switch changes it).
    model_id: &'static str,
    /// The cache options every provider of the run is built with (a rebuild reuses them, the stats included).
    cache: CacheOptions,
}

impl Replay {
    async fn start() -> Self {
        Self::start_with(vec![bundle("plan", "propose_plan"), bundle("web", "web_search")]).await
    }

    /// The run with the lazy bundles `bundles` (the standard ones of the voice session, or the replay's own).
    async fn start_with(bundles: Vec<Bundle>) -> Self {
        let mock = MockAnthropic::start(Vec::new()).await;
        let model = native_model(MODEL, &mock.base_url());
        let busts: Arc<Mutex<Vec<String>>> = Arc::default();
        let collected = Arc::clone(&busts);
        let cache = CacheOptions {
            notify: Some(Arc::new(move |text: &str, _: BustCause| {
                collected.lock().unwrap().push(text.to_owned());
            })),
            long_retention: Some(false),
            ..CacheOptions::default()
        };
        let provider =
            provider_with_cache(&model, Auth::ApiKey(Secret("test-key".into())), cache.clone()).expect("provider");
        let registry = Registry::new(Vec::new(), bundles, None);
        let mut cfg = AgentConfig::new(provider, model);
        // A system prompt of the size of a real run (about 3000 tokens): a change in it or in `tools` is reported.
        cfg.system_prompt = "You are a coding assistant running inside spidair.\n".repeat(200);
        cfg.session_id = Some("cache-replay".into());
        cfg.tools = vec![Arc::new(Echo)];
        cfg.lazy_tools = Some(registry);
        cfg.compaction = Some(Arc::new(Summary));
        Self {
            mock,
            agent: Agent::new(cfg),
            busts,
            model_id: MODEL,
            cache,
        }
    }

    /// Sends one prompt and checks its busts against the expectation: exactly one after a compaction or a switch, none
    /// otherwise. Returns the number of busts seen so far.
    async fn prompt(
        &mut self,
        label: &'static str,
        prompt: Message,
        replies: Vec<Reply>,
        expect_bust: bool,
        seen: usize,
    ) -> usize {
        let before = self.mock.requests().len();
        self.mock.push_replies(replies);
        self.agent.prompt(prompt).await;
        assert!(self.mock.requests().len() > before, "step {label:?} sent no request");
        let new: Vec<String> = self.busts.lock().unwrap()[seen..].to_vec();
        if expect_bust {
            assert_eq!(
                new.len(),
                1,
                "step {label:?} must report exactly one bust (the declared one): {new:#?}"
            );
        } else {
            assert!(new.is_empty(), "step {label:?} busted the prompt cache: {new:#?}");
        }
        seen + new.len()
    }

    /// Provider rebuilt for the current model with the same cache options and stats.
    fn rebuild(&mut self) {
        let model = native_model(self.model_id, &self.mock.base_url());
        let provider =
            provider_with_cache(&model, Auth::ApiKey(Secret("test-key".into())), self.cache.clone()).expect("provider");
        self.agent.set_selection(provider, model);
    }

    /// Runs the session. A prompt right after a compaction or a switch is the one allowed to bust.
    async fn run(&mut self, steps: Vec<Step>) {
        let mut seen = 0;
        let mut expect_bust = false;
        for step in steps {
            match step {
                Step::Prompt { label, prompt, replies } => {
                    seen = self.prompt(label, *prompt, replies, expect_bust, seen).await;
                    expect_bust = false;
                }
                Step::Compact => {
                    self.mock.expect_bust("compaction");
                    self.agent.compact().await.expect("compacts");
                    expect_bust = true;
                }
                Step::Switch => {
                    self.mock.expect_bust("model switch");
                    self.model_id = other_model(self.model_id);
                    self.agent.set_model(native_model(self.model_id, &self.mock.base_url()));
                    expect_bust = true;
                }
                Step::Rebuild => self.rebuild(),
            }
        }
    }
}

/// The other model of the switch.
fn other_model(id: &str) -> &'static str {
    if id == MODEL { OTHER_MODEL } else { MODEL }
}

/// Replays the session. The mock checks the invariant of every request against the one before it, with the compaction and
/// the switch declared; this asserts that it refused none, and that the provider reported the busts it should.
async fn replay(rebuild: bool) {
    let mut replay = Replay::start().await;
    replay.run(session(rebuild)).await;
    let requests = replay.mock.requests();
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    assert!(
        requests.len() >= 12,
        "a replay of at least 12 turns: {} requests",
        requests.len()
    );
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved in {} of {} requests:\n{}\nprovider busts: {:#?}",
        violations.len(),
        requests.len(),
        violations.join("\n"),
        replay.busts.lock().unwrap()
    );
}

/// The live case: a lazy bundle loaded before a compaction that shrinks the conversation below its position, then turns
/// with thinking blocks, in one process. The announcement must stay where it was declared.
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_a_lazy_load_before_a_compaction_keeps_the_prefix() {
    replay(false).await;
}

/// The same session with the provider rebuilt right after the compaction (a sign-in or a settings change): the record of
/// the loaded tools lives with the cache stats, so the rebuilt provider must not move the announcement either.
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_a_provider_rebuild_after_the_compaction_keeps_the_prefix() {
    replay(true).await;
}

/// A level change in the middle of a session with thinking in its history: the chosen level reaches the model in the new
/// user turn, every request sends the thinking fields of the first one (the request effort is fixed for the session), and
/// the prefix holds, so no request busts the cache.
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_a_level_change_keeps_the_thinking_fields_and_the_prefix() {
    let mut replay = Replay::start().await;
    // The replay model takes no thinking; this session does, so its requests carry the thinking fields.
    let mut model = replay.agent.config().model;
    model.reasoning = true;
    replay.agent.set_model(model);
    replay.agent.set_thinking(ThinkingLevel::Medium);
    let mut seen = replay
        .prompt("plain turn", user("hello"), vec![thinking(1, "hi")], false, 0)
        .await;
    seen = replay
        .prompt(
            "plain turn",
            user("how are you"),
            vec![thinking(2, "fine")],
            false,
            seen,
        )
        .await;
    replay.agent.set_thinking(ThinkingLevel::High);
    seen = replay
        .prompt(
            "turn after the change",
            user("and now?"),
            vec![thinking(3, "ok")],
            false,
            seen,
        )
        .await;
    replay
        .prompt(
            "tool loop after the change",
            user("echo this"),
            vec![tool_use("toolu_echo", "echo", json!({"text": "b"}), "echoed")],
            false,
            seen,
        )
        .await;
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    let bodies = replay.mock.requests();
    let fields = |body: &Value| (body["thinking"].clone(), body["output_config"].clone());
    let fixed = fields(&bodies[0]);
    assert_ne!(fixed.0, Value::Null, "the requests send thinking");
    for (i, body) in bodies.iter().enumerate() {
        assert_eq!(
            fields(body),
            fixed,
            "request {i} sends the thinking fields of the first request"
        );
    }
    let turn = bodies[2]["messages"]
        .as_array()
        .expect("messages")
        .last()
        .expect("the new turn")
        .to_string();
    assert!(
        !turn.contains("[reasoning effort"),
        "the new turn is the user's text alone: {turn}"
    );
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved:\n{}",
        violations.join("\n")
    );
    assert!(
        replay.busts.lock().unwrap().is_empty(),
        "no request busts the cache: {:#?}",
        replay.busts.lock().unwrap()
    );
    // The operator's hard rule: the request after the change (and every request after that) reads at least the whole
    // cache of the one before it, apart from the new turn.
    let cache = replay.mock.cache_usage();
    for (i, pair) in cache.windows(2).enumerate() {
        let (previous_read, previous_write) = pair[0];
        let (read, _) = pair[1];
        assert!(
            read >= previous_read + previous_write,
            "request {} read {read} cached tokens, less than the previous request's cacheRead + cacheWrite = {}",
            i + 2,
            previous_read + previous_write
        );
    }
}

/// The conversation after a switch and a switch back. Both switches are allowed busts, the history is kept across
/// them, and each same-model follow-up reads the whole cache of the previous request (`cacheRead >= previous
/// cacheRead + cacheWrite`, the operator's hard rule).
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_a_switch_and_a_switch_back_keep_the_conversation_and_the_cache() {
    let mut replay = Replay::start().await;
    let large = large();
    let mut seen = plain_turn(
        &mut replay,
        "first turn on the first model",
        "hello first",
        "first answer",
        false,
        0,
    )
    .await;
    seen = plain_turn(
        &mut replay,
        "fill the history before the switch",
        &large,
        "filled",
        false,
        seen,
    )
    .await;
    switch_to(&mut replay, OTHER_MODEL);
    seen = plain_turn(
        &mut replay,
        "first turn on the other model",
        "hello other",
        "other answer",
        true,
        seen,
    )
    .await;
    seen = plain_turn(
        &mut replay,
        "second turn on the other model",
        "still other",
        "other again",
        false,
        seen,
    )
    .await;
    assert_last_request_reads_the_previous_cache(&replay.mock, "after the switch to the other model");
    switch_to(&mut replay, MODEL);
    seen = plain_turn(
        &mut replay,
        "first turn back on the first model",
        "hello back",
        "back answer",
        true,
        seen,
    )
    .await;
    plain_turn(
        &mut replay,
        "second turn back on the first model",
        "still back",
        "back again",
        false,
        seen,
    )
    .await;
    assert_last_request_reads_the_previous_cache(&replay.mock, "after the switch back");
    assert_switch_back_kept_the_conversation(&replay);
}

/// One prompt answered by a text reply through the replay's real provider and capture server.
async fn plain_turn(
    replay: &mut Replay,
    label: &'static str,
    text: &str,
    answer: &str,
    expect_bust: bool,
    seen: usize,
) -> usize {
    replay
        .prompt(label, user(text), vec![Reply::Text(answer.into())], expect_bust, seen)
        .await
}

/// Switches the replay to the model `id`: a declared bust, as the app's model switch is.
fn switch_to(replay: &mut Replay, id: &'static str) {
    replay.mock.expect_bust("model switch");
    replay.model_id = id;
    replay.agent.set_model(native_model(id, &replay.mock.base_url()));
}

/// Asserts the request timeline of the switch-and-back session: both models appear in order, the conversation is
/// kept across both switches, and only the two switches busted the cache.
fn assert_switch_back_kept_the_conversation(replay: &Replay) {
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    let bodies = replay.mock.requests();
    let models: Vec<&str> = bodies
        .iter()
        .map(|body| body["model"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        models,
        [MODEL, MODEL, OTHER_MODEL, OTHER_MODEL, MODEL, MODEL],
        "the requests switch to the other model and back"
    );
    let after_switch = bodies[2].to_string();
    assert!(
        after_switch.contains("hello first") && after_switch.contains("first answer"),
        "the conversation reaches the other model: {after_switch}"
    );
    let after_switch_back = bodies[4].to_string();
    for kept in [
        "hello first",
        "first answer",
        "hello other",
        "other answer",
        "hello back",
    ] {
        assert!(
            after_switch_back.contains(kept),
            "the conversation after the switch back lost {kept:?}: {after_switch_back}"
        );
    }
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved:\n{}",
        violations.join("\n")
    );
    assert!(
        replay.busts.lock().unwrap().len() == 2,
        "only the two switches busted the cache: {:#?}",
        replay.busts.lock().unwrap()
    );
}

/// Asserts the operator's cache rule for the last request of `mock`: its `cacheRead` is at least the previous
/// request's `cacheRead + cacheWrite`.
fn assert_last_request_reads_the_previous_cache(mock: &MockAnthropic, when: &str) {
    let cache = mock.cache_usage();
    assert!(cache.len() >= 2, "{when}: at least two requests: {cache:?}");
    let (previous_read, previous_write) = cache[cache.len() - 2];
    let (read, _) = cache[cache.len() - 1];
    assert!(
        read >= previous_read + previous_write,
        "{when}: cacheRead {read} < previous cacheRead {previous_read} + cacheWrite {previous_write}"
    );
}

/// The session of the marker test: a model that takes mid-conversation effort, two turns at medium, then a change to high
/// with a turn after it and a tool loop.
async fn mid_convo_session() -> Replay {
    let mut replay = Replay::start().await;
    let mut model = replay.agent.config().model;
    model.reasoning = true;
    model.compat = Some(json!({
        "supportsMidConvoEffort": true,
        "supportsMidConvoSystemMessages": true,
        "supportsMidConvoToolChanges": true,
    }));
    replay.agent.set_model(model);
    replay.agent.set_thinking(ThinkingLevel::Medium);
    let mut seen = replay
        .prompt("plain turn", user("hello"), vec![thinking(1, "hi")], false, 0)
        .await;
    seen = replay
        .prompt(
            "plain turn",
            user("how are you"),
            vec![thinking(2, "fine")],
            false,
            seen,
        )
        .await;
    replay.agent.set_thinking(ThinkingLevel::High);
    seen = replay
        .prompt(
            "turn after the change",
            user("and now?"),
            vec![thinking(3, "ok")],
            false,
            seen,
        )
        .await;
    replay
        .prompt(
            "tool loop after the change",
            user("echo this"),
            vec![tool_use("toolu_echo", "echo", json!({"text": "b"}), "echoed")],
            false,
            seen,
        )
        .await;
    replay
}

/// A level change on a model that takes mid-conversation effort (`supportsMidConvoEffort`): the change reaches the model
/// on the markers, not in the text. The thinking fields and the top-level effort stay as the first request sent them, each
/// reply is marked with the level it was made at, the request ends with a marker of the active level, and the prefix holds.
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_a_level_change_on_a_mid_convo_model_moves_only_the_markers() {
    let replay = mid_convo_session().await;
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    let bodies = replay.mock.requests();
    let fields = |body: &Value| (body["thinking"].clone(), body["output_config"].clone());
    let fixed = fields(&bodies[0]);
    assert_ne!(fixed.0, Value::Null, "the requests send thinking");
    for (i, body) in bodies.iter().enumerate() {
        assert_eq!(
            fields(body),
            fixed,
            "request {i} keeps the thinking fields of the first request"
        );
        assert!(
            !body.to_string().contains("[reasoning effort"),
            "request {i} names no level in its text"
        );
    }
    // The system turns that carry an effort: the reply before, made at medium, and the request's own marker at high.
    let markers = |body: &Value| -> Vec<String> {
        body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["output_config"]["effort"].as_str().map(str::to_owned))
            .collect()
    };
    assert_eq!(
        markers(&bodies[2]),
        ["medium", "medium", "high"],
        "the change is the last marker"
    );
    assert_eq!(
        markers(&bodies[3]).last().map(String::as_str),
        Some("high"),
        "the tool loop keeps the level"
    );
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved:\n{}",
        violations.join("\n")
    );
    assert!(
        replay.busts.lock().unwrap().is_empty(),
        "no request busts the cache: {:#?}",
        replay.busts.lock().unwrap()
    );
}

/// A request's messages as the cache reads them: without the cache breakpoints, a lone text block as its text.
fn cached_messages(body: &Value) -> Vec<Value> {
    let mut messages = body["messages"].as_array().expect("messages").clone();
    for message in &mut messages {
        if let Some(blocks) = message["content"].as_array_mut() {
            for block in blocks.iter_mut() {
                block.as_object_mut().expect("block").remove("cache_control");
            }
            if let [block] = blocks.as_slice()
                && block["type"] == "text"
            {
                message["content"] = block["text"].clone();
            }
        }
    }
    messages
}

/// A session imported from another client has replies without a recorded level. Its first request sends them without an
/// effort marker, so no later request puts one before them, in the same process or after a resume (issue #53: the second
/// request wrote the whole conversation again).
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_an_imported_session_gets_no_marker_before_content_already_sent() {
    let mut replay = Replay::start().await;
    let mut model = replay.agent.config().model;
    model.reasoning = true;
    model.compat = Some(json!({
        "supportsMidConvoEffort": true,
        "supportsMidConvoSystemMessages": true,
        "supportsMidConvoToolChanges": true,
    }));
    replay.agent.set_model(model);
    let imported = |content: Value| -> Message {
        serde_json::from_value(json!({
            "role": "assistant", "content": content, "api": "anthropic-messages", "provider": "anthropic",
            "model": MODEL, "usage": spidair_types::Usage::default(), "stopReason": "stop", "timestamp": 0,
        }))
        .expect("an imported reply")
    };
    let result = serde_json::from_value(json!({
        "role": "toolResult", "toolCallId": "toolu_old", "toolName": "echo",
        "content": [{"type": "text", "text": "a"}], "isError": false, "timestamp": 0,
    }))
    .expect("an imported tool result");
    replay.agent.replace_messages(vec![
        user("an earlier question"),
        imported(json!([{"type": "toolCall", "id": "toolu_old", "name": "echo", "arguments": {"text": "a"}}])),
        result,
        imported(json!([{"type": "text", "text": "an earlier answer"}])),
    ]);
    replay.agent.set_thinking(ThinkingLevel::High);
    let mut seen = replay
        .prompt("first request", user("hello"), vec![thinking(1, "hi")], false, 0)
        .await;
    seen = replay
        .prompt("second request", user("and now?"), vec![thinking(2, "ok")], false, seen)
        .await;
    // A resume: a new agent over the stored messages.
    let stored = serde_json::to_value(replay.agent.messages()).expect("stored");
    let config = replay.agent.config();
    replay.agent = Agent::new(config);
    replay
        .agent
        .replace_messages(serde_json::from_value(stored).expect("loaded"));
    replay
        .prompt(
            "after a resume",
            user("still here?"),
            vec![thinking(3, "yes")],
            false,
            seen,
        )
        .await;
    let bodies = replay.mock.requests();
    assert_eq!(bodies.len(), 3);
    for (k, pair) in bodies.windows(2).enumerate() {
        let (earlier, later) = (cached_messages(&pair[0]), cached_messages(&pair[1]));
        assert_eq!(
            later[..earlier.len()],
            earlier[..],
            "request {} starts with all of request {}",
            k + 2,
            k + 1
        );
    }
    let violations = replay.mock.cache_violations();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

// ---- voice mode (design 19.4; spec VM-06, VM-100, VM-106). Each scenario is one process against the scripted mock. ----

/// One voice-session prompt: a text answer, no bust expected (every voice step is an append or nothing).
async fn voice_turn(replay: &mut Replay, seen: usize, label: &'static str, text: &str, answer: &str) -> usize {
    replay
        .prompt(label, user(text), vec![Reply::Text(answer.into())], false, seen)
        .await
}

/// No request busted the prompt, and the mock refused none (the voice steps are appends or nothing at all).
fn assert_no_voice_bust(replay: &Replay, seen: usize) {
    assert_eq!(replay.busts.lock().unwrap().len(), seen, "no bust beyond the expected");
}

/// How many copies of the voice note and of the off note each request carried, in order.
fn voice_notes(replay: &Replay) -> Vec<(usize, usize)> {
    replay
        .mock
        .requests()
        .iter()
        .map(|body| {
            let text = body.to_string();
            let copies = |note: &str| text.matches(note).count();
            (copies(VOICE_NOTE) + copies(VOICE_NOTE_ANEW), copies(VOICE_OFF_NOTE))
        })
        .collect()
}

/// What the user says, as voice mode sends it.
fn spoken(replay: &Replay, words: &str) -> String {
    match replay.agent.read_messages(voice_note_due) {
        Some(note) => format!("{note}\n\n[voice] {words}"),
        None => format!("[voice] {words}"),
    }
}

/// What the user types with voice off, as the host sends it.
fn typed(replay: &Replay, words: &str) -> String {
    if replay.agent.read_messages(voice_off_due) {
        format!("{VOICE_OFF_NOTE}\n\n{words}")
    } else {
        words.to_owned()
    }
}

/// Voice on: the first spoken message carries the note; turns before and after keep the prefix (VM-06, VM-100, VM-101).
#[tokio::test(flavor = "multi_thread")]
async fn voice_on_then_turns() {
    let mut replay = Replay::start().await;
    let mut seen = 0;
    for words in ["hello", "again"] {
        let text = typed(&replay, words);
        seen = voice_turn(&mut replay, seen, "plain turn", &text, "hi").await;
    }
    for words in ["one", "two", "three"] {
        let text = spoken(&replay, words);
        seen = voice_turn(&mut replay, seen, "voice turn", &text, "yes").await;
    }
    assert_no_voice_bust(&replay, seen);
    assert_eq!(voice_notes(&replay), [(0, 0), (0, 0), (1, 0), (1, 0), (1, 0)]);
}

/// Voice off in the middle, in a session that holds the note of an earlier build: the first typed message says that it is
/// off, voice on again overrules the old note, and nothing before the new message changes (VM-06, VM-100).
#[tokio::test(flavor = "multi_thread")]
async fn voice_off_mid_session() {
    let mut replay = Replay::start().await;
    let old = "[Voice mode. Messages tagged [voice], this one included, are speech the user said. Reply with only a line \
               starting `SPOKEN:`.]\n\n[voice] hello";
    let mut seen = voice_turn(&mut replay, 0, "voice turn", old, "SPOKEN: hi").await;
    for words in ["two", "three"] {
        let text = typed(&replay, words);
        seen = voice_turn(&mut replay, seen, "plain turn", &text, "yes").await;
    }
    for words in ["four", "five"] {
        let text = spoken(&replay, words);
        seen = voice_turn(&mut replay, seen, "voice turn", &text, "yes").await;
    }
    let text = typed(&replay, "six");
    seen = voice_turn(&mut replay, seen, "plain turn", &text, "yes").await;
    assert_no_voice_bust(&replay, seen);
    assert_eq!(voice_notes(&replay), [(0, 0), (0, 1), (0, 1), (1, 1), (1, 1), (1, 2)]);
    let violations = replay.mock.cache_violations();
    assert!(violations.is_empty(), "the request prefix moved: {violations:?}");
}

/// A tool that waits for the test to release it, so a steer can arrive during the run.
struct Gated {
    gate: Arc<tokio::sync::Notify>,
    entered: Arc<tokio::sync::Notify>,
}

impl Tool for Gated {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "gated".into(),
            description: "Waits for the test".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let (gate, entered) = (Arc::clone(&self.gate), Arc::clone(&self.entered));
        Box::pin(async move {
            entered.notify_one();
            gate.notified().await;
            Ok(ToolOutcome::Done(ToolOutput::text("ran gated")))
        })
    }
}

/// A steer during a run (VM-106): it is delivered at the tool boundary of the same run, as an appended message, so the
/// run takes two requests and no bust (design 19.4).
#[tokio::test(flavor = "multi_thread")]
async fn voice_steer_during_run() {
    let mut replay = Replay::start().await;
    let mut seen = 0;
    seen = voice_turn(&mut replay, seen, "plain turn", "hello", "hi").await;
    let (gate, entered) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    replay.agent.set_tools(vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })]);
    let before = replay.mock.requests().len();
    replay
        .mock
        .push_replies(vec![tool_use("c1", "gated", json!({}), "steered answer")]);
    replay.agent.start(user("run the tests"));
    entered.notified().await;
    replay.agent.steer(user("just check it, don't change anything"));
    gate.notify_one();
    replay.agent.wait_idle().await;
    assert_eq!(
        replay.mock.requests().len() - before,
        2,
        "the steer rides the run's tool boundary: two requests"
    );
    let requests = replay.mock.requests();
    assert!(
        serde_json::to_string(&requests[requests.len() - 1]).is_ok_and(|s| s.contains("don't change anything")),
        "the steer is in the request after the tool"
    );
    assert_no_voice_bust(&replay, seen);
}

/// The navigation tool of the `ui-navigation` bundle (VM-66): the TUI registers the real one; the replay only needs its
/// name and its schema in the request.
struct OpenView;

impl Tool for OpenView {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "open_view".into(),
            description: "Open or switch to a side view by name".into(),
            parameters: json!({"type": "object", "properties": {"view": {"type": "string"}}}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text("opened".to_owned()))) })
    }
}

/// A voice session: the steps before the compaction, the compaction, then the first turn after it loads the
/// `ui-navigation` bundle, and turns after that.
fn voice_session() -> Vec<Step> {
    let mut steps = before_compaction();
    steps.extend([
        Step::Compact,
        Step::prompt(
            "first turn after the compaction loads the navigation bundle (enable_tools ui-navigation)",
            user("open the git view"),
            vec![tool_use(
                "toolu_nav",
                "enable_tools",
                json!({"bundle": "ui-navigation"}),
                "navigation tools are loaded",
            )],
        ),
        Step::prompt(
            "turn with thinking",
            user("and now the files"),
            vec![thinking(9, "files")],
        ),
        Step::prompt("turn with thinking", user("keep going"), vec![thinking(10, "going")]),
        Step::prompt("large turn", user(&large()), vec![thinking(11, "ok")]),
    ]);
    steps
}

/// VM-66 (`voice_bundle_load_after_compaction`): the navigation bundle is loaded in the first turn after a compaction. The
/// only bust is the compaction; the load is anchored to its turn; and the bundle's tool is declared from the request
/// after the load.
#[tokio::test(flavor = "multi_thread")]
async fn cache_replay_voice_bundle_load_after_compaction_busts_only_the_compaction() {
    let navigation = Bundle::standard("ui-navigation", vec![Arc::new(OpenView) as Arc<dyn Tool>])
        .expect("ui-navigation is a standard bundle");
    let mut replay = Replay::start_with(vec![
        bundle("plan", "propose_plan"),
        bundle("web", "web_search"),
        navigation,
    ])
    .await;
    replay.run(voice_session()).await;
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved:\n{}\nprovider busts: {:#?}",
        violations.join("\n"),
        replay.busts.lock().unwrap()
    );
    // A native model's `tools` array never grows: a tool loaded later travels as a `tool_addition` block of a
    // mid-conversation system message (spidair-provider tools_wire, native_tools).
    let last = replay.mock.requests().pop().expect("the session sent requests");
    let added = last["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .any(|block| block["type"] == "tool_addition" && block.to_string().contains("open_view"));
    assert!(added, "open_view travels as a tool_addition block after the load");
}

/// VM-100 (spec scenario "Speed change"): the speed changes between two requests, through the real settings reader
/// (`voice.speed` 1.25 saved, read by the core and applied to the helper's speaker). The second request's prefix equals the
/// first's: the speed is helper-side, so the mock sees the same tools, system prompt and messages. The assert that the
/// speaker changed makes the test fail if the change were lost.
#[tokio::test(flavor = "multi_thread")]
async fn vm100_speed_change_keeps_the_request_prefix() {
    let mut replay = Replay::start().await;
    let seen = voice_turn(&mut replay, 0, "first request", "hello", "hi").await;
    let saved = serde_json::json!({"voice.speed": 1.25});
    let config = spidair_voice::VoiceConfig::from_map(saved.as_object().expect("an object")).expect("1.25 accepted");
    let mut speaker = spidair_voice::tts::Speaker::new();
    // Speeds are 0.5 to 2.0 in steps of 0.05: exact enough in f32.
    #[expect(clippy::cast_possible_truncation, reason = "a speed in 0.5..=2.0")]
    let speed = config.speed.get() as f32;
    speaker.set_speed(speed);
    assert!(
        (speaker.speed() - 1.25).abs() < f32::EPSILON,
        "the change reached the speaker"
    );
    let seen = voice_turn(&mut replay, seen, "second request", "again", "again").await;
    assert_no_voice_bust(&replay, seen);
}

/// VM-103, F17: a model switch with voice on. The live order: turns, the first spoken message with its note, turns, a
/// large turn, the switch, turns. The switch's warning is for the screen only: nothing is told to the agent, and no request
/// after the switch carries a second copy of the note. The switch is the one bust of the run.
#[tokio::test(flavor = "multi_thread")]
async fn voice_model_switch_no_notice() {
    let mut replay = Replay::start().await;
    let mut seen = replay
        .prompt("plain turn", user("hello"), vec![thinking(1, "hi")], false, 0)
        .await;
    let first = spoken(&replay, "listening");
    seen = replay
        .prompt(
            "voice on (one note)",
            user(&first),
            vec![thinking(2, "listening")],
            false,
            seen,
        )
        .await;
    seen = replay
        .prompt(
            "plain turn with voice on",
            user("how are you"),
            vec![thinking(3, "fine")],
            false,
            seen,
        )
        .await;
    seen = replay
        .prompt(
            "large turn with voice on",
            user(&large()),
            vec![thinking(4, "ok")],
            false,
            seen,
        )
        .await;
    let before = replay.mock.requests().len();
    replay.mock.expect_bust("model switch");
    replay.model_id = other_model(replay.model_id);
    replay
        .agent
        .set_model(native_model(replay.model_id, &replay.mock.base_url()));
    let after = spoken(&replay, "still there?");
    assert_eq!(after, "[voice] still there?", "a model switch sends no note");
    seen = replay
        .prompt(
            "first turn after the switch",
            user(&after),
            vec![thinking(5, "yes")],
            true,
            seen,
        )
        .await;
    replay
        .prompt(
            "plain turn after the switch",
            user("and now?"),
            vec![Reply::Text("fine".into())],
            false,
            seen,
        )
        .await;
    assert_eq!(replay.mock.exhausted(), 0, "the script covered every request");
    let bodies = replay.mock.requests();
    for (i, body) in bodies[before..].iter().enumerate() {
        let copies = body.to_string().matches(VOICE_NOTE).count();
        assert_eq!(
            copies,
            1,
            "request {} after the switch carries {copies} copies of the note (one, from voice on)",
            before + i
        );
    }
    let violations = replay.mock.cache_violations();
    assert!(
        violations.is_empty(),
        "the request prefix moved:\n{}",
        violations.join("\n")
    );
}

/// A speed change and a voice change, made the way the Settings tab saves them: the `voice.*` keys are read by the core
/// (`VoiceConfig::from_map`) and the helper's speaker takes the speed and the voice. Neither reaches the agent, so the
/// request prefix and the model stay (VM-37, VM-100). The asserts check the change took effect in the helper, so the test
/// fails if the change were lost.
#[tokio::test(flavor = "multi_thread")]
async fn voice_speed_saved_in_settings_changes_the_speaker() {
    let mut replay = Replay::start().await;
    let mut seen = 0;
    seen = voice_turn(&mut replay, seen, "plain turn", "hello", "hi").await;
    let before = replay.agent.config().model.id.clone();
    let saved = serde_json::json!({"voice.speed": 1.25, "voice.voice": "af_bella"});
    let config = spidair_voice::VoiceConfig::from_map(saved.as_object().expect("an object")).expect("both accepted");
    let mut speaker = spidair_voice::tts::Speaker::new();
    // Speeds are 0.5 to 2.0 in steps of 0.05: exact enough in f32.
    #[expect(clippy::cast_possible_truncation, reason = "a speed in 0.5..=2.0")]
    let speed = config.speed.get() as f32;
    speaker.set_speed(speed);
    assert!(
        (speaker.speed() - 1.25).abs() < f32::EPSILON,
        "the helper speaks at 1.25 from the next request"
    );
    assert_eq!(
        spidair_voice::tts::voice_for(Some(&config.voice)),
        "af_bella",
        "the helper's voice changed"
    );
    assert_eq!(
        replay.agent.config().model.id,
        before,
        "a speed or voice change does not touch the model"
    );
    seen = voice_turn(&mut replay, seen, "plain turn", "again", "again").await;
    seen = voice_turn(&mut replay, seen, "plain turn", "three", "three").await;
    assert_no_voice_bust(&replay, seen);
}
