//! Behaviour of the dispatcher and the built-in tools: `use_tool` routing, argument checks, `enable_tools`, `tool_search`.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use std::sync::Arc;

use crate::support::{Fake, call, names};
use serde_json::{Value, json};
use spidair_lazy::{Bundle, CallGate, Registry};
use spidair_types::{BoxFuture, Tool, ToolContext, ToolDef, ToolOutcome};

fn registry(gate: Option<Arc<dyn CallGate>>) -> Registry {
    Registry::new(
        vec![Fake::arc("read", "Read a file.")],
        vec![
            Bundle::standard(
                "web",
                vec![
                    Fake::arc("web_search", "Search the web for pages and news."),
                    Fake::arc("fetch_content", "Fetch a web page and read it."),
                ],
            )
            .expect("standard"),
            Bundle::standard("mcp", vec![Fake::arc("mcp", "Call an MCP server.")]).expect("standard"),
        ],
        gate,
    )
}

#[tokio::test]
async fn use_tool_runs_a_loaded_tool_with_its_arguments() {
    let reg = registry(None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(
        &declared,
        "use_tool",
        json!({"name": "web_search", "arguments": {"query": "lts"}}),
    )
    .await;
    assert!(!is_error, "{text}");
    assert_eq!(text, r#"web_search ran with {"query":"lts"}"#);
}

#[tokio::test]
async fn use_tool_takes_the_arguments_as_a_json_string() {
    let reg = registry(None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let args = json!({"name": "web_search", "arguments": "{\"query\":\"lts\"}"});
    let (is_error, text) = call(&declared, "use_tool", args).await;
    assert!(!is_error, "{text}");
    assert!(text.ends_with(r#"{"query":"lts"}"#), "{text}");
}

#[tokio::test]
async fn use_tool_reports_invalid_arguments_with_the_problems_and_the_schema() {
    let reg = registry(None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let args = json!({"name": "web_search", "arguments": {"query": 5}});
    let (is_error, text) = call(&declared, "use_tool", args).await;
    assert!(is_error);
    assert!(
        text.starts_with("Invalid arguments for \"web_search\": query: "),
        "{text}"
    );
    assert!(text.contains("Its arguments must match this JSON Schema: {"), "{text}");
}

#[tokio::test]
async fn use_tool_names_the_loaded_tools_when_the_name_is_unknown() {
    let reg = registry(None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "use_tool", json!({"name": "mcp", "arguments": {}})).await;
    assert!(is_error);
    assert_eq!(
        text,
        r#""mcp" is not a loaded tool. Loaded tools: web_search, fetch_content."#
    );
}

#[tokio::test]
async fn use_tool_answers_node_s_name_for_the_recall_tool() {
    // A session compacted by Node's pi-vcc carries the summary "Use `vcc_recall` …", and pi-tuck's rename says
    // `tuck_recall`: the engine's tool is `recall`, and a call by either Node name runs it.
    let recall = Bundle::standard("vcc_recall", vec![Fake::arc("recall", "Search the session.")]).expect("standard");
    let reg = Registry::new(vec![Fake::arc("read", "Read a file.")], vec![recall], None);
    reg.on_compaction();
    let declared = reg.declared_tools(false);
    for name in ["vcc_recall", "tuck_recall"] {
        let (is_error, text) = call(
            &declared,
            "use_tool",
            json!({"name": name, "arguments": {"query": "haiku"}}),
        )
        .await;
        assert!(!is_error, "{name}: {text}");
        assert_eq!(text, r#"recall ran with {"query":"haiku"}"#, "{name}");
    }
    // A name that is no alias of a loaded tool is still unknown.
    let (is_error, text) = call(&declared, "use_tool", json!({"name": "vcc_search", "arguments": {}})).await;
    assert!(is_error);
    assert_eq!(text, r#""vcc_search" is not a loaded tool. Loaded tools: recall."#);
}

#[tokio::test]
async fn use_tool_with_nothing_loaded_says_so() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "use_tool", json!({"name": "web_search", "arguments": {}})).await;
    assert!(is_error);
    assert!(text.contains("no tool is loaded"), "{text}");
}

#[tokio::test]
async fn use_tool_rejects_arguments_that_are_not_an_object() {
    let reg = registry(None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "use_tool", json!({"name": "web_search", "arguments": [1]})).await;
    assert!(is_error);
    assert_eq!(text, "\"arguments\" must be a JSON object");
    let (is_error, text) = call(
        &declared,
        "use_tool",
        json!({"name": "web_search", "arguments": "{bad"}),
    )
    .await;
    assert!(is_error);
    assert!(text.starts_with("\"arguments\" is not valid JSON"), "{text}");
}

struct Refuse;

impl CallGate for Refuse {
    fn before_call<'a>(
        &'a self,
        _call_id: &'a str,
        name: &'a str,
        _args: &'a Value,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { Err(format!("{name} is refused by the hook")) })
    }
}

#[tokio::test]
async fn the_gate_can_refuse_a_call_before_it_runs() {
    let reg = registry(Some(Arc::new(Refuse)));
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(
        &declared,
        "use_tool",
        json!({"name": "web_search", "arguments": {"query": "a"}}),
    )
    .await;
    assert!(is_error);
    assert_eq!(text, "web_search is refused by the hook");
}

/// The gate judged the name the model wrote: a hook that watches `recall` did not see a call made with Node's name for it.
#[tokio::test]
async fn the_gate_gets_the_name_of_the_tool_that_runs() {
    let recall = Bundle::standard("vcc_recall", vec![Fake::arc("recall", "Search this session.")]).expect("standard");
    let reg = Registry::new(Vec::new(), vec![recall], Some(Arc::new(Refuse)));
    reg.restore(&["vcc_recall"]);
    let args = json!({"name": "vcc_recall", "arguments": {"query": "a"}});
    let (_, text) = call(&reg.declared_tools(false), "use_tool", args).await;
    assert_eq!(text, "recall is refused by the hook");
}

#[tokio::test]
async fn enable_tools_loads_a_bundle_and_announces_its_tools() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "enable_tools", json!({"bundle": "web"})).await;
    assert!(!is_error, "{text}");
    assert!(
        text.starts_with("[spidair] Bundles loaded: web. Tools loaded: web_search, fetch_content. "),
        "{text}"
    );
    assert_eq!(reg.loaded_bundles(), ["web"]);
    let (is_error, text) = call(&declared, "enable_tools", json!({"bundle": "nope"})).await;
    assert!(is_error);
    assert!(
        text.starts_with("unknown bundle \"nope\"; the bundles are: web, mcp"),
        "{text}"
    );
    // A tool that is always declared has no bundle: the answer names the tool and says to call it directly, because
    // "unknown bundle" left a real agent retrying the load forever instead of calling it.
    let (is_error, text) = call(&declared, "enable_tools", json!({"bundle": "todo"})).await;
    assert!(is_error);
    assert!(
        text.contains("todo is a built-in tool, always available: call it directly as `todo`"),
        "{text}"
    );
    assert!(!text.contains("unknown bundle"), "{text}");
}

#[tokio::test]
async fn tool_search_finds_dormant_tools_by_name_and_loads_them() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "tool_search", json!({"query": "fetch page"})).await;
    assert!(!is_error);
    assert!(text.starts_with("[spidair] Tools loaded: fetch_content"), "{text}");
    assert!(
        !text.contains("Bundles loaded"),
        "a searched tool comes from no bundle: {text}"
    );
    assert_eq!(reg.loaded_tools(), ["fetch_content"]);
    let (_, none) = call(&declared, "tool_search", json!({"query": "zzzz"})).await;
    assert_eq!(none, "No dormant tool matches \"zzzz\".");
}

/// An MCP server's tool with a long description, shaped like Kitbash's two: a query's words sit deep inside a
/// paragraph, and no name carries them. `tool_search` loaded these for "browser plan ask user" before the score floor.
const KITBASH: &str = "STEP 1 OF 2. Start here when the user describes something they want to build and you need to \
    know which parts already exist as open-source repos, which are worth reading and adapting, and which they should \
    just write themselves. This tool returns a RUBRIC, a set of instructions for you to follow: it does not return an \
    answer and it looks nothing up. MANDATORY: after you produce your slate of components and candidate repos you must \
    call kitbash_verify with it before showing anything to the user, because your recall of GitHub repo names is \
    unreliable and a meaningful fraction of the repos you are about to name do not exist.";

/// The second Kitbash tool, as long as the first.
const KITBASH_VERIFY: &str = "STEP 2 OF 2, AND IT IS NOT OPTIONAL. Fact-checks a slate of components and candidate \
    repos against the live GitHub API, then returns the finished report for the user. It resolves every owner/name you \
    propose, drops the ones that do not exist, flags archived, unlicensed and abandoned repos, warns when a borrow is \
    proposed on a repo nobody has touched in years, ranks the survivors and renders the report the user reads.";

/// A registry whose only dormant bundle is an MCP server (Kitbash), as in the session where `tool_search` on "browser
/// plan ask user" loaded its tools.
fn mcp_only_registry() -> Registry {
    let reg = Registry::new(vec![Fake::arc("read", "Read a file.")], Vec::new(), None);
    reg.add_bundle(Bundle::new(
        "kitbash",
        &[],
        vec![
            Fake::arc("kitbash", KITBASH),
            Fake::arc("kitbash_verify", KITBASH_VERIFY),
        ],
    ));
    reg
}

#[tokio::test]
async fn tool_search_loads_nothing_and_names_the_nearest_when_no_tool_matches_well() {
    let reg = mcp_only_registry();
    let declared = reg.declared_tools(false);
    let (is_error, text) = call(&declared, "tool_search", json!({"query": "browser plan ask user"})).await;
    assert!(!is_error, "{text}");
    assert!(
        text.starts_with("No good match for \"browser plan ask user\": nothing was loaded."),
        "{text}"
    );
    assert!(
        text.contains("kitbash_verify, kitbash") || text.contains("kitbash, kitbash_verify"),
        "{text}"
    );
    assert!(
        text.contains("enable_tools (kitbash)"),
        "the answer names the bundles that could be loaded: {text}"
    );
    assert_eq!(
        reg.loaded_tools(),
        Vec::<String>::new(),
        "the weak matches stay dormant"
    );
}

#[tokio::test]
async fn enable_tools_describes_each_bundle_with_the_tools_it_adds() {
    let reg = mcp_only_registry();
    reg.add_bundle(Bundle::new(
        "web",
        &[],
        vec![Fake::arc("web_search", "Search the web.")],
    ));
    let declared = reg.declared_tools(false);
    let definition = declared
        .iter()
        .find(|tool| tool.definition().name == "enable_tools")
        .map_or_else(|| panic!("enable_tools is declared"), |tool| tool.definition());
    let description = definition.description;
    // A standard bundle: the tools it adds and what they are for.
    assert!(
        description
            .contains("- web (web_search): search the web, answer a web question from Gemini, fetch and read pages"),
        "{description}"
    );
    // A bundle added at runtime (an MCP server): its tools are the summary.
    assert!(
        description.contains("- kitbash (kitbash, kitbash_verify)"),
        "{description}"
    );
    assert_eq!(
        definition.parameters["properties"]["bundle"]["enum"],
        json!(["kitbash", "web"])
    );
}

#[tokio::test]
async fn a_native_model_is_told_to_call_loaded_tools_by_name() {
    let reg = registry(None);
    let declared = reg.declared_tools(true);
    let (_, text) = call(&declared, "enable_tools", json!({"bundle": "mcp"})).await;
    assert!(
        text.starts_with("[spidair] Bundles loaded: mcp. Tools loaded: mcp. "),
        "{text}"
    );
    assert!(text.contains("call each one by name"), "{text}");
    assert!(!text.contains("use_tool"), "{text}");
    assert!(names(&declared).iter().all(|n| n != "use_tool"));
}

#[tokio::test]
async fn tool_search_says_when_a_matched_tool_is_already_loaded() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (_, first) = call(&declared, "tool_search", json!({"query": "web_search"})).await;
    assert!(first.contains("Tools loaded: web_search"), "{first}");
    // The same query again: the tool is loaded, and the result says so instead of dropping it without a word.
    let (is_error, again) = call(&declared, "tool_search", json!({"query": "web_search"})).await;
    assert!(!is_error, "{again}");
    assert_eq!(
        again,
        "[spidair] No new tool for \"web_search\": already loaded: web_search. They are loaded; call them through \
         use_tool with their announced arguments, or by name when they are in your tool list."
    );
    // A query that names one loaded and one new tool loads the new one and names the other.
    let (_, mixed) = call(&declared, "tool_search", json!({"query": "fetch_content web_search"})).await;
    assert!(mixed.contains("Tools loaded: fetch_content"), "{mixed}");
    assert!(mixed.contains("Already loaded: web_search"), "{mixed}");
}

#[tokio::test]
async fn enable_tools_separates_new_tools_from_ones_a_search_already_loaded() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (_, loaded) = call(&declared, "tool_search", json!({"query": "fetch_content"})).await;
    assert!(loaded.contains("Tools loaded: fetch_content"), "{loaded}");
    // The `web` bundle brought that same tool in already: loading the bundle names it as already loaded.
    let (is_error, text) = call(&declared, "enable_tools", json!({"bundle": "web"})).await;
    assert!(!is_error, "{text}");
    assert!(
        text.contains("Bundles loaded: web. Tools loaded: web_search. "),
        "{text}"
    );
    assert!(text.contains("Already loaded: fetch_content. "), "{text}");
    assert_eq!(reg.loaded_tools(), ["web_search", "fetch_content"]);
}

#[tokio::test]
async fn a_tool_load_reports_which_bundles_are_loaded() {
    let reg = registry(None);
    let declared = reg.declared_tools(false);
    let (_, first) = call(&declared, "enable_tools", json!({"bundle": "web"})).await;
    assert!(first.ends_with("Loaded so far: web."), "{first}");
    let (_, second) = call(&declared, "enable_tools", json!({"bundle": "mcp"})).await;
    assert!(second.ends_with("Loaded so far: web, mcp."), "{second}");
    // The description never carries the marker: it is the same on every request.
    let description = declared
        .iter()
        .find(|tool| tool.definition().name == "enable_tools")
        .map(|tool| tool.definition().description)
        .unwrap_or_default();
    assert!(!description.contains("Loaded so far"), "{description}");
}

#[tokio::test]
async fn tool_search_tells_a_native_model_to_call_by_name_and_a_dispatcher_through_use_tool() {
    let native = registry(None).declared_tools(true);
    let (_, by_name) = call(&native, "tool_search", json!({"query": "fetch_content"})).await;
    assert!(by_name.contains("call each one by name"), "{by_name}");
    assert!(!by_name.contains("use_tool"), "{by_name}");
    let dispatcher = registry(None).declared_tools(false);
    let (_, through) = call(&dispatcher, "tool_search", json!({"query": "fetch_content"})).await;
    assert!(through.contains("Call each one through use_tool"), "{through}");
}

/// A tool whose calls wait in a queue of their own.
struct Queued;

impl Tool for Queued {
    fn definition(&self) -> ToolDef {
        Fake::arc("screen", "Show the screen.").definition()
    }

    fn queue(&self, _args: &Value) -> Option<&'static str> {
        Some("screen")
    }

    fn execute(&self, id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(async move { Fake::arc("screen", "").execute(id, args, ctx).await })
    }
}

/// A call through `use_tool` waits in the queue of the tool it is for, so a message's calls keep their order.
#[tokio::test]
async fn use_tool_waits_in_the_queue_of_the_tool_it_runs() {
    let bundle = Bundle::standard("web", vec![Arc::new(Queued)]).expect("standard");
    let reg = Registry::new(vec![], vec![bundle], None);
    reg.on_prompt("search the web");
    let declared = reg.declared_tools(false);
    let use_tool = declared
        .iter()
        .find(|tool| tool.definition().name == "use_tool")
        .expect("declared");
    assert_eq!(use_tool.queue(&json!({"name": "screen"})), Some("screen"));
    assert_eq!(use_tool.queue(&json!({"name": "nothing"})), None);
    assert_eq!(use_tool.queue(&json!({})), None);
}
