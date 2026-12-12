//! Prompt-cache gate (docs/CACHE-BUSTS.md, the Rust section): drives the real agent through the real Anthropic
//! provider against the scripted capture server and requires ZERO prompt-prefix busts across everything a session
//! does besides a model switch or a compaction — a bundle load (`enable_tools`), `tool_search`, an MCP server that
//! registers its tools late, a background job result arriving as a message, and a hidden notice injected between
//! turns. Runs for a model with native mid-conversation tool changes (Claude 5.x) and for a dispatcher model.
//!
//! A bust is what the provider itself reports (spidair-provider's [`CacheOptions::notify`], the same detector that
//! warns in a live session), not a re-implementation here. The capture server accounts for its cache the way the API
//! does, so the reported `cacheRead` / `cacheWrite` numbers are the ones the provider received.

#![expect(clippy::expect_used, clippy::unwrap_used, reason = "tests fail loudly")]

use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction};
use spidair_lazy::{Bundle, Registry};
use spidair_provider::{Auth, CacheOptions, provider_with_cache};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{
    BoxFuture, CancelToken, CustomMessage, Extra, Job, JobCompleter, Message, Model, Result, Secret, Tool, ToolContext,
    ToolDef, ToolOutcome, ToolOutput, UserContent, UserMessage, ids,
};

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

/// A tool that starts a background job; the job completes when the gate says so.
struct Background {
    completer: Arc<Mutex<Option<JobCompleter>>>,
    runs: Arc<AtomicUsize>,
}

impl Tool for Background {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "bg".into(),
            description: "Start a background job".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let (job, done) = Job::new(format!("started {call_id}"));
        *self.completer.lock().unwrap() = Some(done);
        Box::pin(async move { Ok(ToolOutcome::Pending(job)) })
    }
}

/// A dormant tool of a bundle: it answers `ran <name>`.
struct Dormant(&'static str);

impl Tool for Dormant {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.0.into(),
            description: format!("dormant {}", self.0),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let answer = format!("ran {}", self.0);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(answer))) })
    }
}

fn bundle(id: &str, tool: &'static str) -> Bundle {
    Bundle::new(id, &[], vec![Arc::new(Dormant(tool)) as Arc<dyn Tool>])
}

/// A Claude 5.x model: native mid-conversation tool changes and mid-conversation system messages.
fn native_model(base_url: &str) -> Model {
    Model {
        id: "claude-opus-5-5".into(),
        name: "Claude Opus 5.5".into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: base_url.to_owned(),
        context_window: 200_000,
        max_tokens: 8192,
        // A model switch is warned about only for a model whose input is billed; both models of a switch carry a price.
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

/// The same API without native tool changes: the dispatcher (`use_tool`, a fixed tool list).
fn dispatcher_model(base_url: &str) -> Model {
    let mut model = native_model(base_url);
    model.id = "claude-haiku-4".into();
    model.compat = None;
    model
}

/// The model of `kind` (`native` or `dispatcher`) on the capture server at `base_url`.
fn model_of(kind: &str, base_url: &str) -> Model {
    if kind == "native" {
        native_model(base_url)
    } else {
        dispatcher_model(base_url)
    }
}

/// One step of the scenario, with the replies the capture server gives to the requests it causes.
enum Step {
    /// A prompt, answered from `replies` (one per request it causes).
    Prompt {
        label: &'static str,
        prompt: Box<Message>,
        replies: Vec<Reply>,
    },
    /// A compaction: the history is rewritten (the one allowed bust besides a model switch).
    Compact { replies: Vec<Reply> },
    /// A model switch (an allowed bust): the agent continues on a model of the other kind.
    Switch,
    /// The provider is built again for the same model with the same cache stats, as the app does after `/login` or a
    /// settings change. NOT an allowed bust: the session's loaded tools must stay where they were declared.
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

    fn label(&self) -> &'static str {
        match self {
            Self::Prompt { label, .. } => label,
            Self::Compact { .. } => "compact (allowed bust)",
            Self::Switch => "model switch (allowed bust)",
            Self::Rebuild => "provider rebuilt (a sign-in)",
        }
    }

    /// True for the steps whose busts the detector may report.
    fn allowed(&self) -> bool {
        matches!(self, Self::Compact { .. } | Self::Switch)
    }
}

fn user(text: &str) -> Message {
    UserMessage::new(text).into()
}

/// A hidden custom message, as a notice (skills, todo feed, a job result) arrives.
fn notice(text: &str) -> Message {
    Message::Custom(CustomMessage {
        custom_type: "notice".into(),
        content: UserContent::Text(text.to_owned()),
        display: false,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    })
}

fn tool_use(id: &str, name: &str, input: Value, then: &str) -> Reply {
    Reply::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        then_text: then.into(),
    }
}

/// The scenario: every kind of mid-session change except a model switch and a compaction, which are the only allowed
/// busts. Each request is answered from the step's reply list, in order.
fn scenario(with_allowed: bool) -> Vec<Step> {
    let mut steps = vec![
        Step::prompt("plain turn", user("hello"), vec![Reply::Text("hi".into())]),
        Step::prompt(
            "tool call (echo)",
            user("echo this"),
            vec![tool_use("t1", "echo", json!({"text": "a"}), "echoed")],
        ),
        Step::prompt(
            "load a bundle (enable_tools web)",
            user("enable the web tools"),
            vec![tool_use(
                "t2",
                "enable_tools",
                json!({"bundle": "web"}),
                "web tools are loaded",
            )],
        ),
        Step::prompt(
            "tool_search",
            user("find the subagent tool"),
            vec![tool_use("t3", "tool_search", json!({"query": "subagent"}), "found it")],
        ),
        Step::prompt("turn after tool_search", user("thanks"), vec![Reply::Text("ok".into())]),
        // A sign-in rebuilds the provider: the tools loaded so far (web, tool_search's finds) must not move into the
        // `tools` array (2026-12-09: a /login busted ~686k tokens this way).
        Step::Rebuild,
        Step::prompt(
            "turn after the provider rebuild",
            user("still cached?"),
            vec![Reply::Text("yes".into())],
        ),
        Step::prompt(
            "load subagent (enable_tools subagent)",
            user("enable the subagent tools"),
            vec![tool_use(
                "t9",
                "enable_tools",
                json!({"bundle": "subagent"}),
                "subagent loaded",
            )],
        ),
        Step::prompt(
            "turn after subagent",
            user("plain again"),
            vec![Reply::Text("ok".into())],
        ),
        Step::prompt(
            "an MCP server registers late (enable_tools github)",
            user("enable the github tools"),
            vec![tool_use(
                "t4",
                "enable_tools",
                json!({"bundle": "github"}),
                "github tools are loaded",
            )],
        ),
        Step::prompt(
            "job start (bg)",
            user("start a background job"),
            vec![tool_use("t5", "bg", json!({}), "started")],
        ),
        Step::prompt(
            "hidden notice (todo feed)",
            notice("Todo list: 1. a (pending)"),
            vec![Reply::Text("noted".into())],
        ),
    ];
    if with_allowed {
        steps.extend(allowed_busts());
    }
    steps
}

/// The steps whose busts are allowed: a compaction and two model switches, each after a history large enough that the
/// detector reports it.
fn allowed_busts() -> Vec<Step> {
    let mut steps = Vec::new();
    // A compaction of a small history costs less than the detector's tail tolerance, so the history gets a large
    // turn first (about 7000 tokens), as the Node gate does.
    let large = "lorem ipsum dolor sit amet ".repeat(1000);
    steps.push(Step::prompt(
        "large turn (fills the history)",
        user(&large),
        vec![Reply::Text("ok".into())],
    ));
    steps.push(Step::Compact {
        replies: vec![Reply::Text("a summary of the session".into())],
    });
    steps.push(Step::prompt(
        "turn after the compaction",
        user("after compact"),
        vec![Reply::Text("ok".into())],
    ));
    // A model switch is reported only when the previous request was larger than the detector's tail tolerance
    // (a small history has little to reprocess). After the compaction the history is a short summary again, so the
    // history is filled once more before the switches: otherwise the detector sees neither of them.
    let again = "lorem ipsum dolor sit amet ".repeat(1000);
    steps.push(Step::prompt(
        "large turn after the compaction (fills the history again)",
        user(&again),
        vec![Reply::Text("ok".into())],
    ));
    steps.push(Step::Switch);
    steps.push(Step::prompt(
        "turn after the model switch",
        user("still there?"),
        vec![Reply::Text("yes".into())],
    ));
    let once_more = "lorem ipsum dolor sit amet ".repeat(1000);
    steps.push(Step::prompt(
        "large turn after the first switch (fills the history again)",
        user(&once_more),
        vec![Reply::Text("ok".into())],
    ));
    steps.push(Step::Switch);
    steps.push(Step::prompt(
        "turn after switching back",
        user("and now?"),
        vec![Reply::Text("fine".into())],
    ));
    steps
}

/// The compaction of the gate: it always answers with one summary message.
struct Summary;

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            // A summary of a real session is long: short enough here, but well over the detector's tail tolerance,
            // so the rewrite is reported as the one allowed bust.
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

/// What one gate run measured.
struct GateReport {
    model: String,
    requests: usize,
    /// The bust warnings the provider emitted in steps that must not bust.
    busts: Vec<String>,
    /// The busts of the allowed steps (a compaction), for the report.
    allowed: Vec<String>,
    cache: Vec<(u64, u64)>,
}

impl GateReport {
    fn read(&self) -> u64 {
        self.cache.iter().map(|(r, _)| r).sum()
    }

    fn written(&self) -> u64 {
        self.cache.iter().map(|(_, w)| w).sum()
    }
}

/// Runs the scenario for `kind` and returns the report: the `github` bundle is registered mid-run, as an MCP server
/// that connects late does.
/// One gate run: the capture server, the agent on the real provider and the built-in tools, and the busts the
/// provider reported.
struct Gate {
    mock: MockAnthropic,
    agent: Agent,
    registry: Registry,
    completer: Arc<Mutex<Option<JobCompleter>>>,
    /// The bust warnings the provider emitted, in order.
    busts: Arc<Mutex<Vec<String>>>,
    /// The model kind the agent runs on now (a model switch changes it).
    kind: &'static str,
    /// The cache options every provider of this run is built with (a rebuild reuses them, stats included).
    cache: CacheOptions,
}

impl Gate {
    /// A gate on a fresh capture server for a model of `kind` (`native` or `dispatcher`).
    async fn start(kind: &'static str, with_allowed: bool) -> Self {
        let mock = MockAnthropic::start(Vec::new()).await;
        let model = model_of(kind, &mock.base_url());
        let busts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&busts);
        let notify = Arc::new(move |text: &str| collected.lock().unwrap().push(text.to_owned()));
        let cache = CacheOptions {
            notify: Some(notify),
            long_retention: Some(false),
            ..CacheOptions::default()
        };
        let provider =
            provider_with_cache(&model, Auth::ApiKey(Secret("test-key".into())), cache.clone()).expect("provider");
        let registry = Registry::new(
            Vec::new(),
            vec![bundle("web", "web_search"), bundle("subagent", "subagent_launch")],
            None,
        );
        let completer: Arc<Mutex<Option<JobCompleter>>> = Arc::new(Mutex::new(None));
        let background = Background {
            completer: Arc::clone(&completer),
            runs: Arc::new(AtomicUsize::new(0)),
        };
        let mut cfg = AgentConfig::new(provider, model);
        // A system prompt of the size a real run has (about 3000 tokens), so a change in it or in `tools` is larger
        // than the detector's tail tolerance and is reported.
        cfg.system_prompt = "You are a coding assistant running inside spidair.\n".repeat(200);
        cfg.session_id = Some(format!("cache-gate-{kind}"));
        cfg.tools = vec![Arc::new(Echo), Arc::new(background)];
        cfg.lazy_tools = Some(registry.clone());
        if with_allowed {
            cfg.compaction = Some(Arc::new(Summary));
        }
        Self {
            mock,
            agent: Agent::new(cfg),
            registry,
            completer,
            busts,
            kind,
            cache,
        }
    }

    /// Runs one step and returns whether its busts are allowed ones.
    async fn step(&mut self, step: Step) -> bool {
        let allowed = step.allowed();
        match step {
            Step::Prompt { prompt, replies, .. } => {
                self.mock.push_replies(replies);
                self.agent.prompt(*prompt).await;
            }
            Step::Compact { replies } => {
                self.mock.push_replies(replies);
                self.mock.expect_bust("compaction");
                self.agent.compact().await.expect("compacts");
            }
            Step::Switch => {
                self.mock.expect_bust("model switch");
                self.kind = if self.kind == "native" { "dispatcher" } else { "native" };
                self.agent.set_model(model_of(self.kind, &self.mock.base_url()));
            }
            Step::Rebuild => {
                let model = model_of(self.kind, &self.mock.base_url());
                let provider = provider_with_cache(&model, Auth::ApiKey(Secret("test-key".into())), self.cache.clone())
                    .expect("provider");
                self.agent.set_selection(provider, model);
            }
        }
        allowed
    }

    /// Delivers the result of the job the `bg` tool started: it arrives as its own message and starts its own run.
    async fn deliver_job_result(&mut self) {
        // Both are set before the job completes: its result starts a run on the agent's own task, which can send its
        // request before this function goes on (under load it did, and the wait for the count then never ended).
        let expected = self.mock.requests().len() + 1;
        self.mock.push_replies(vec![Reply::Text("job done".into())]);
        self.completer
            .lock()
            .unwrap()
            .take()
            .expect("the bg tool started a job")
            .complete(ToolOutput::text("job output"));
        wait_for_requests(&self.mock, expected).await;
        self.agent.wait_idle().await;
    }

    /// Runs the whole scenario; returns the busts of the steps that must not bust, and the allowed ones.
    async fn run(&mut self, with_allowed: bool) -> (Vec<String>, Vec<String>) {
        let mut requests_before = 0;
        let mut busts_seen = 0;
        let mut failures = Vec::new();
        let mut allowed = Vec::new();
        // A compaction rewrites the history and a model switch changes the settings: the request after either is the
        // one allowed bust.
        let mut allowed_pending = false;
        for step in scenario(with_allowed) {
            let is_allowed = step.allowed();
            let label = step.label();
            // Only a prompt sends a request right away: a compaction is answered by the host, and a model switch
            // shows in the request after it.
            let sends_now = matches!(step, Step::Prompt { .. });
            self.step(step).await;
            if sends_now {
                assert!(
                    self.mock.requests().len() > requests_before,
                    "step {label:?} sent no request"
                );
            }
            requests_before = self.mock.requests().len();
            // The busts since the previous step belong to this one: those of an allowed step (and of the request
            // right after it) may be reported, every other step's may not.
            let new: Vec<String> = self.busts.lock().unwrap()[busts_seen..].to_vec();
            busts_seen += new.len();
            if is_allowed || allowed_pending {
                allowed.extend(new);
            } else {
                assert!(new.is_empty(), "step {label:?} bust the cache: {new:#?}");
                failures.extend(new);
            }
            allowed_pending = is_allowed;
            if label == "job start (bg)" {
                self.deliver_job_result().await;
            }
            if label == "turn after tool_search" {
                // The MCP server connects (and registers its bundle) mid-session.
                self.registry.add_bundle(bundle("github", "github_issue"));
            }
        }
        (failures, allowed)
    }
}

async fn run_gate(kind: &'static str, with_allowed: bool) -> GateReport {
    let mut gate = Gate::start(kind, with_allowed).await;
    let model = gate.agent.config().model;
    let (busts, allowed) = gate.run(with_allowed).await;
    let requests = gate.mock.requests();
    let cache = gate.mock.cache_usage();
    if std::env::var("CACHE_GATE_VERBOSE").is_ok() {
        eprintln!("per request (read, write): {cache:?}");
    }
    assert_eq!(gate.mock.exhausted(), 0, "the script covered every request");
    assert_eq!(cache.len(), requests.len());
    GateReport {
        model: format!("{}/{}", model.provider, model.id),
        requests: requests.len(),
        busts,
        allowed,
        cache,
    }
}

/// Waits until the capture server has answered `count` requests. The bound is on silence, not on the total: the wait
/// fails only when no new request has arrived for 60 s (a hang), so a slow run under load (the merge gate's coverage
/// build, 2026-12-06) still passes. On failure the message says how many requests arrived and what the last one was;
/// with `CACHE_GATE_VERBOSE` set, the whole request timeline is printed too.
async fn wait_for_requests(mock: &MockAnthropic, count: usize) {
    const SILENCE: Duration = Duration::from_mins(1);
    let mut seen = mock.requests().len();
    let mut last_arrival = Instant::now();
    while seen < count {
        if last_arrival.elapsed() >= SILENCE {
            if std::env::var("CACHE_GATE_VERBOSE").is_ok() {
                eprintln!("{}", request_timeline(mock));
            }
            panic!(
                "timed out waiting for request {count}: no new request for {SILENCE:?}; {seen} arrived, last: {}",
                request_summary(mock, seen)
            );
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        let now = mock.requests().len();
        if now > seen {
            seen = now;
            last_arrival = Instant::now();
        }
    }
}

/// One line per request the capture server received: its number, message count, and the last message's role and text.
fn request_timeline(mock: &MockAnthropic) -> String {
    let mut out = String::from("request timeline:\n");
    for index in 1..=mock.requests().len() {
        let _ = writeln!(out, "  {index}: {}", request_summary(mock, index));
    }
    out
}

/// The summary of request `index` (1-based; `none` when it did not arrive).
fn request_summary(mock: &MockAnthropic, index: usize) -> String {
    let requests = mock.requests();
    let Some(body) = index.checked_sub(1).and_then(|i| requests.get(i)) else {
        return "none".to_owned();
    };
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let Some(last) = messages.last() else {
        return format!("{} messages, no last message", messages.len());
    };
    let role = last.get("role").and_then(Value::as_str).unwrap_or("?");
    let text = match last.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| block.get("type").and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join(" | "),
        _ => String::new(),
    };
    let text: String = text.chars().take(60).collect();
    format!("{} messages, last {role}: {text:?}", messages.len())
}

/// Prints the measured run: requests, busts, and the tokens the capture server reported as read from its cache and
/// as written.
fn report_line(report: &GateReport) {
    eprintln!(
        "== {}: {} requests, {} busts ({} allowed), cacheRead {} cacheWrite {}",
        report.model,
        report.requests,
        report.busts.len(),
        report.allowed.len(),
        report.read(),
        report.written()
    );
    for bust in &report.allowed {
        eprintln!("   allowed: {bust}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_model_session_never_busts_the_prompt_cache() {
    let report = run_gate("native", false).await;
    report_line(&report);
    assert!(
        report.busts.is_empty(),
        "prompt cache busts with a native model: {:#?}",
        report.busts
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dispatcher_model_session_never_busts_the_prompt_cache() {
    let report = run_gate("dispatcher", false).await;
    report_line(&report);
    assert!(
        report.busts.is_empty(),
        "prompt cache busts with a dispatcher model: {:#?}",
        report.busts
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_compaction_and_a_model_switch_are_the_only_allowed_busts() {
    for kind in ["native", "dispatcher"] {
        let report = run_gate(kind, true).await;
        report_line(&report);
        assert!(
            report.busts.is_empty(),
            "prompt cache busts outside the allowed ones with {kind}: {:#?}",
            report.busts
        );
        assert!(
            report.allowed.len() >= 3,
            "the compaction and both model switches rewrote the prefix: the detector must see them with {kind}: {:#?}",
            report.allowed
        );
    }
}
