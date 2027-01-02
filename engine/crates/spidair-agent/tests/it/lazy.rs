//! Dormant tool bundles in the agent: declared tools per request, the announcement at a prompt, calls to loaded
//! and unloaded dormant tools, compaction, and the unchanged behaviour without a registry.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Mock, call, calls, model, result_of, result_text, text};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction, LAZY_TOOLS_TYPE, declares_mid_conversation};
use spidair_lazy::{Bundle, Registry};
use spidair_types::{
    BoxFuture, CancelToken, Message, Model, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserMessage,
};

/// A dormant tool that counts its runs and answers `ran <name>`.
struct Dormant {
    name: &'static str,
    runs: Arc<AtomicUsize>,
}

impl Dormant {
    fn arc(name: &'static str, runs: &Arc<AtomicUsize>) -> Arc<dyn Tool> {
        Arc::new(Self {
            name,
            runs: runs.clone(),
        })
    }
}

impl Tool for Dormant {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.name.into(),
            description: format!("dormant {}", self.name),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let answer = format!("ran {}", self.name);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(answer))) })
    }
}

/// A dormant tool with one required and two optional arguments, as the real ones have, answering its arguments.
struct Optional {
    runs: Arc<AtomicUsize>,
}

impl Tool for Optional {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "search_web".into(),
            description: "Search the web.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "limit": {"type": "number"},
                    "fresh": {"type": "boolean"},
                },
                "required": ["query"],
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(args.to_string()))) })
    }
}

/// The `subagent` bundle (loaded by a prompt that says "subagent") and the `web` bundle (never named here).
fn registry(runs: &Arc<AtomicUsize>) -> Registry {
    Registry::new(
        Vec::new(),
        vec![
            Bundle::new(
                "subagent",
                &[],
                vec![
                    Dormant::arc("subagent_launch", runs),
                    Dormant::arc("subagent_status", runs),
                ],
            ),
            Bundle::new("web", &["search the web"], vec![Dormant::arc("web_search", runs)]),
        ],
        None,
    )
}

fn native_model() -> Model {
    let mut model = model();
    model.api = "anthropic-messages".into();
    model.compat = Some(json!({"supportsMidConvoSystemMessages": true, "supportsMidConvoToolChanges": true}));
    model
}

/// An agent with the core tool `echo` and `registry`.
fn agent(mock: &Arc<Mock>, model: Model, registry: Option<Registry>) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), model);
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(common::Echo)];
    cfg.lazy_tools = registry;
    Agent::new(cfg)
}

/// Tool names declared in request `i`.
fn declared(mock: &Mock, i: usize) -> Vec<String> {
    mock.request(i).tools.into_iter().map(|t| t.name).collect()
}

fn prompt(text: &str) -> Message {
    UserMessage::new(text).into()
}

#[tokio::test]
async fn dormant_tools_stay_out_without_a_prompt_that_names_them() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent(&mock, model(), Some(registry(&runs)));
    agent.prompt(prompt("hello there")).await;
    assert_eq!(
        declared(&mock, 0),
        ["echo", "job", "tool_search", "enable_tools", "use_tool"]
    );
    assert!(
        !agent
            .messages()
            .iter()
            .any(|m| matches!(m, Message::Custom(c) if c.custom_type == LAZY_TOOLS_TYPE)),
        "no announcement without a loaded bundle"
    );
}

#[tokio::test]
async fn native_model_declares_the_loaded_tools_at_once_in_stable_order() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![text("first"), text("second")]);
    let agent = agent(&mock, native_model(), Some(registry(&runs)));
    agent.prompt(prompt("use subagent for this")).await;
    agent.prompt(prompt("and again")).await;
    let first = declared(&mock, 0);
    assert_eq!(
        first,
        [
            "echo",
            "job",
            "tool_search",
            "enable_tools",
            "subagent_launch",
            "subagent_status"
        ]
    );
    assert_eq!(
        declared(&mock, 1),
        first,
        "the declared list keeps its order across turns"
    );
    let announced = agent.messages().into_iter().find_map(|m| match m {
        Message::Custom(c) if c.custom_type == LAZY_TOOLS_TYPE => Some(c),
        _ => None,
    });
    let announced = announced.expect("the announcement is in the conversation");
    assert!(!announced.display, "the announcement is hidden");
    assert!(
        announced
            .content
            .text()
            .contains("Tools loaded: subagent_launch, subagent_status")
    );
}

/// Where the announcement of a load is in `messages`, with the text of the message before it.
fn announced_after(messages: &[Message]) -> Vec<String> {
    let before = |at: usize| match &messages[at - 1] {
        Message::User(user) => user.content.text(),
        other => format!("{other:?}"),
    };
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::Custom(c) if c.custom_type == LAZY_TOOLS_TYPE))
        .map(|(at, _)| before(at))
        .collect()
}

/// A message typed while the agent works names a bundle: it loaded nothing, so the model had no tool for it, and a resume of the
/// session loaded it and moved the cached prompt. It loads with the request that carries the message.
#[tokio::test]
async fn a_steer_loads_the_bundle_it_names_in_the_request_that_carries_it() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "echo", json!({"text": "x"}))]),
        text("done"),
    ]);
    let agent = agent(&mock, native_model(), Some(registry(&runs)));
    agent.start(prompt("start"));
    agent.steer(prompt("use subagent for this"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2);
    assert!(!declared(&mock, 0).contains(&"subagent_launch".to_owned()));
    assert!(declared(&mock, 1).contains(&"subagent_launch".to_owned()));
    assert_eq!(announced_after(&agent.messages()), ["use subagent for this"]);
}

/// A follow-up waits for the end of the run: its tools were declared, and announced, before the message that asks for them.
#[tokio::test]
async fn a_follow_up_loads_its_bundle_when_it_is_delivered() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "echo", json!({"text": "x"}))]),
        text("one"),
        text("two"),
    ]);
    let agent = agent(&mock, native_model(), Some(registry(&runs)));
    agent.start(prompt("start"));
    agent.start(prompt("use subagent for this"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3);
    assert!(!declared(&mock, 1).contains(&"subagent_launch".to_owned()));
    assert!(declared(&mock, 2).contains(&"subagent_launch".to_owned()));
    assert_eq!(announced_after(&agent.messages()), ["use subagent for this"]);
}

/// Taken back before it was sent, a message loads nothing.
#[tokio::test]
async fn a_message_taken_back_loads_nothing() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![text("one"), text("two")]);
    let agent = agent(&mock, native_model(), Some(registry(&runs)));
    agent.start(prompt("start"));
    agent.start(prompt("use subagent for this"));
    agent.clear_queues();
    agent.wait_idle().await;
    agent.prompt(prompt("hello there")).await;
    assert!(!declared(&mock, 1).contains(&"subagent_launch".to_owned()));
}

#[tokio::test]
async fn one_mid_conversation_flag_alone_keeps_the_dispatcher_mode() {
    for compat in [
        json!({"supportsMidConvoToolChanges": true}),
        json!({"supportsMidConvoSystemMessages": true}),
    ] {
        let runs = Arc::new(AtomicUsize::new(0));
        let mut model = native_model();
        model.compat = Some(compat.clone());
        let mock = Mock::new(vec![text("loaded")]);
        let agent = agent(&mock, model, Some(registry(&runs)));
        agent.prompt(prompt("use subagent for this")).await;
        assert!(
            !declared(&mock, 0).contains(&"subagent_launch".to_owned()),
            "{compat}: a model needs both flags to declare loaded tools at once"
        );
    }
}

/// A resumed session's tool changes are read from its file only for such a model (the host asks this).
#[test]
fn only_a_model_with_both_flags_on_the_anthropic_api_declares_tools_mid_conversation() {
    assert!(declares_mid_conversation(&native_model()));
    assert!(!declares_mid_conversation(&model()));
    let mut other_api = native_model();
    other_api.api = "openai-completions".into();
    assert!(!declares_mid_conversation(&other_api));
}

#[tokio::test]
async fn dispatcher_model_calls_a_loaded_tool_through_use_tool() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        text("loaded"),
        calls(vec![call(
            "c1",
            "use_tool",
            json!({"name": "subagent_launch", "arguments": {}}),
        )]),
        text("done"),
    ]);
    let agent = agent(&mock, model(), Some(registry(&runs)));
    agent.prompt(prompt("use subagent")).await;
    let before = declared(&mock, 0);
    assert!(
        !before.contains(&"subagent_launch".to_owned()),
        "dispatcher mode declares loaded tools after compaction"
    );
    assert!(before.contains(&"use_tool".to_owned()));
    agent.prompt(prompt("go")).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1, "use_tool ran the loaded tool once");
    assert_eq!(result_text(&result_of(&agent, "c1")), "ran subagent_launch");
}

#[tokio::test]
async fn dispatcher_accepts_a_null_for_an_optional_argument() {
    // `use_tool` checks the arguments against the tool's JSON Schema, and the model fills the optional properties of
    // a strict schema with null. That is absence, not a wrong type: the loaded tool runs with the nulls gone.
    let runs = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new(
        Vec::new(),
        vec![Bundle::new(
            "web",
            &["search the web"],
            vec![Arc::new(Optional { runs: runs.clone() }) as Arc<dyn Tool>],
        )],
        None,
    );
    let mock = Mock::new(vec![
        text("loaded"),
        calls(vec![call(
            "c1",
            "use_tool",
            json!({"name": "search_web", "arguments": {"query": "rust", "limit": null, "fresh": null}}),
        )]),
        text("done"),
    ]);
    let agent = agent(&mock, model(), Some(registry));
    agent.prompt(prompt("search the web")).await;
    agent.prompt(prompt("go")).await;
    let result = result_of(&agent, "c1");
    assert!(!result.is_error, "{}", result_text(&result));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the loaded tool ran");
    let seen: Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(seen, json!({"query": "rust"}));
}

#[tokio::test]
async fn native_model_calls_a_loaded_tool_by_name_and_refuses_an_unloaded_one() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        text("loaded"),
        calls(vec![
            call("ok", "subagent_launch", json!({})),
            call("no", "web_search", json!({})),
        ]),
        text("done"),
    ]);
    let agent = agent(&mock, native_model(), Some(registry(&runs)));
    agent.prompt(prompt("use subagent")).await;
    agent.prompt(prompt("go")).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1, "only the loaded tool ran");
    assert_eq!(result_text(&result_of(&agent, "ok")), "ran subagent_launch");
    let refused = result_of(&agent, "no");
    assert!(refused.is_error);
    assert_eq!(result_text(&refused), "Tool web_search not found");
}

/// The recall bundle: `recall` is the engine's tool, which Node's pi-vcc summary calls `vcc_recall`.
fn recall_registry(runs: &Arc<AtomicUsize>) -> Registry {
    let Some(recall) = Bundle::standard("vcc_recall", vec![Dormant::arc("recall", runs)]) else {
        panic!("vcc_recall is a standard bundle")
    };
    Registry::new(Vec::new(), vec![recall], None)
}

#[tokio::test]
async fn a_call_by_node_s_recall_name_runs_the_engine_s_recall_tool() {
    // A session compacted by Node's pi-vcc is resumed here: the model follows the summary ("Use `vcc_recall` …") and
    // calls a name no request declares. The alias runs `recall`, and the result keeps the name the model used.
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        text("loaded"),
        calls(vec![call("c1", "vcc_recall", json!({"query": "heron"}))]),
        text("done"),
    ]);
    let agent = agent(&mock, native_model(), Some(recall_registry(&runs)));
    agent.prompt(prompt("what we decided about the codename")).await;
    let declared = declared(&mock, 0);
    assert!(declared.contains(&"recall".to_owned()), "{declared:?}");
    assert!(!declared.contains(&"vcc_recall".to_owned()), "{declared:?}");
    agent.prompt(prompt("go")).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the aliased call ran recall");
    let answered = result_of(&agent, "c1");
    assert!(!answered.is_error, "{}", result_text(&answered));
    assert_eq!(result_text(&answered), "ran recall");
    assert_eq!(answered.tool_name, "vcc_recall");
}

/// Compacts by replacing the conversation with one summary message.
struct Summary;

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, _messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async {
            Ok(CompactOutcome {
                messages: vec![prompt("summary")],
                summary: "summary".into(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

#[tokio::test]
async fn compaction_declares_the_loaded_tools_in_dispatcher_mode() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![text("loaded"), text("after")]);
    let mut cfg = AgentConfig::new(mock.clone(), model());
    cfg.tools = vec![Arc::new(common::Echo)];
    cfg.lazy_tools = Some(registry(&runs));
    cfg.compaction = Some(Arc::new(Summary));
    let agent = Agent::new(cfg);
    agent.prompt(prompt("use subagent")).await;
    assert!(!declared(&mock, 0).contains(&"subagent_launch".to_owned()));
    agent.compact().await.expect("compacts");
    agent.prompt(prompt("go")).await;
    assert!(
        declared(&mock, 1).contains(&"subagent_launch".to_owned()),
        "declared after compaction"
    );
}

#[tokio::test]
async fn without_a_registry_the_request_has_only_the_config_tools() {
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent(&mock, native_model(), None);
    agent.prompt(prompt("use subagent")).await;
    assert_eq!(declared(&mock, 0), ["echo", "job"]);
    assert!(
        !agent.messages().iter().any(|m| matches!(m, Message::Custom(_))),
        "no announcement without a registry"
    );
}
