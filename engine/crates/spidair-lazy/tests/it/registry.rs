//! Behaviour of the registry: trigger activation, the declared list and its stable order, late loads, restore.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use std::sync::Arc;

use crate::support::{Fake, call, names};
use serde_json::json;
use spidair_lazy::{Bundle, CORE_TOOLS, Registry, STANDARD_BUNDLES, Settings};
use spidair_types::Tool;

fn web_bundle() -> Bundle {
    Bundle::standard(
        "web",
        vec![
            Fake::arc("web_search", "Search the web."),
            Fake::arc("fetch_content", "Fetch a page."),
        ],
    )
    .expect("web is a standard bundle")
}

fn subagent_bundle() -> Bundle {
    Bundle::standard("subagent", vec![Fake::arc("subagent", "Run a subagent.")]).expect("standard")
}

/// A bundle named `todo`, built as a custom one: `todo` is NOT a standard bundle any more (Node keeps it out of the
/// bundles so it is declared on every request), and this fixture still needs a dormant bundle to load by phrase.
fn todo_bundle() -> Bundle {
    Bundle::new("todo", &["todo list"], vec![Fake::arc("todo", "Keep the task list.")])
}

/// The core tools, in [`CORE_TOOLS`] order: the four every session declares.
fn core() -> Vec<Arc<dyn Tool>> {
    CORE_TOOLS.iter().map(|name| Fake::arc(name, "A core tool.")).collect()
}

fn registry() -> Registry {
    // Table order: subagent first, then web.
    Registry::new(core(), vec![subagent_bundle(), web_bundle()], None)
}

const BUILTINS: [&str; 3] = ["tool_search", "enable_tools", "use_tool"];

#[test]
fn a_prompt_that_is_a_standard_bundle_id_loads_that_bundle() {
    // The id is the `enable_tools` argument and a name the model or the user may say: every standard bundle loads
    // when the prompt is just its id.
    for standard in STANDARD_BUNDLES {
        let stub = Fake::arc(standard.tools[0], "A standard bundle's tool.");
        let bundle = Bundle::standard(standard.id, vec![stub]).expect("a standard bundle");
        let reg = Registry::new(core(), vec![bundle], None);
        let notice = reg
            .on_prompt(standard.id)
            .unwrap_or_else(|| panic!("a prompt that is {} loads it", standard.id));
        assert!(
            notice.starts_with(&format!("[spidair] Bundles loaded: {}. ", standard.id)),
            "{}: {notice}",
            standard.id
        );
        assert_eq!(reg.loaded_bundles(), [standard.id], "{} did not load", standard.id);
    }
}

#[test]
fn the_rename_of_the_ask_bundle_keeps_its_phrases_and_its_id_loads_it() {
    let ask = Bundle::standard("ask_user", vec![Fake::arc("ask_user_question", "Ask the user.")]).expect("standard");
    assert_eq!(ask.id(), "ask_user");
    let reg = Registry::new(core(), vec![ask], None);
    let notice = reg
        .on_prompt("ask the user which branch to use")
        .expect("a phrase loads it");
    assert!(
        notice.starts_with("[spidair] Bundles loaded: ask_user. Tools loaded: ask_user_question. "),
        "{notice}"
    );
    assert_eq!(reg.loaded_bundles(), ["ask_user"]);
    assert!(
        Bundle::standard("ask", Vec::new()).is_none(),
        "the bare id `ask` is gone"
    );
}

#[test]
fn enable_tools_describes_every_standard_bundle_with_its_tools_and_summary() {
    let bundles: Vec<Bundle> = STANDARD_BUNDLES
        .iter()
        .map(|standard| {
            Bundle::standard(
                standard.id,
                vec![Fake::arc(standard.tools[0], "One tool of the bundle.")],
            )
            .expect("a standard bundle")
        })
        .collect();
    let reg = Registry::new(core(), bundles, None);
    let declared = reg.declared_tools(false);
    let definition = declared
        .iter()
        .find(|tool| tool.definition().name == "enable_tools")
        .map_or_else(|| panic!("enable_tools is declared"), |tool| tool.definition());
    for standard in STANDARD_BUNDLES {
        assert!(
            definition.description.contains(&format!("- {}", standard.id)),
            "{} is not described: {}",
            standard.id,
            definition.description
        );
        assert!(
            definition.description.contains(standard.summary),
            "{}'s summary is missing: {}",
            standard.id,
            definition.description
        );
    }
    assert!(
        definition
            .description
            .contains("- web (web_search): search the web, read pages;"),
        "the tools a bundle adds are named: {}",
        definition.description
    );
}

#[test]
fn before_any_load_only_core_and_the_built_ins_are_declared() {
    let reg = registry();
    assert_eq!(
        names(&reg.declared_tools(false)),
        [
            "read",
            "bash",
            "edit",
            "write",
            "tool_search",
            "enable_tools",
            "use_tool"
        ]
    );
    assert_eq!(
        names(&reg.declared_tools(true)),
        ["read", "bash", "edit", "write", "tool_search", "enable_tools"]
    );
    // `ls`, `grep` and `find` are folded into `bash`; `job` rides its own bundle.
    for name in ["ls", "grep", "find", "job"] {
        assert!(!CORE_TOOLS.contains(&name), "{name} is not core");
    }
    assert_eq!(reg.loaded_bundles(), Vec::<String>::new());
}

#[test]
fn a_prompt_that_names_a_bundle_loads_it_as_a_whole() {
    let reg = registry();
    let notice = reg
        .on_prompt("Please search the web for the LTS version.")
        .expect("web named");
    assert!(
        notice.starts_with("[spidair] Bundles loaded: web. Tools loaded: web_search, fetch_content. "),
        "{notice}"
    );
    assert_eq!(reg.loaded_bundles(), ["web"]);
    assert_eq!(reg.loaded_tools(), ["web_search", "fetch_content"]);
    // A second prompt with the same phrase loads nothing new and announces nothing.
    assert_eq!(reg.on_prompt("search the web again"), None);
}

#[test]
fn the_announcement_of_a_prompt_names_the_bundles_it_loaded() {
    let reg = registry();
    let notice = reg
        .on_prompt("search the web for the release notes, and spawn a subagent to read them")
        .expect("two bundles named");
    // Table order (subagent, web), not the order of the prompt.
    assert!(
        notice.starts_with(
            "[spidair] Bundles loaded: subagent, web. Tools loaded: subagent, web_search, fetch_content. "
        ),
        "{notice}"
    );
    assert_eq!(reg.loaded_bundles(), ["subagent", "web"]);
    // A prompt that names a loaded bundle again adds it to no announcement.
    let again = reg.on_prompt("spawn another subagent").unwrap_or_default();
    assert!(!again.contains("Bundles loaded"), "{again}");
}

#[test]
fn a_prompt_that_names_the_todo_bundle_loads_it() {
    let reg = Registry::new(core(), vec![todo_bundle()], None);
    let notice = reg.on_prompt("add this to my todo list").expect("todo named");
    assert!(
        notice.starts_with("[spidair] Bundles loaded: todo. Tools loaded: todo. "),
        "{notice}"
    );
    assert_eq!(reg.loaded_bundles(), ["todo"]);
    assert_eq!(reg.loaded_tools(), ["todo"]);
    reg.on_compaction();
    assert_eq!(
        names(&reg.declared_tools(false)),
        [
            "read",
            "bash",
            "edit",
            "write",
            "tool_search",
            "enable_tools",
            "use_tool",
            "todo"
        ]
    );
}

#[test]
fn trigger_phrases_match_on_word_boundaries_and_case_insensitively() {
    let reg = registry();
    assert_eq!(reg.on_prompt("Webpages are long"), None, "webpages is not webpage");
    let notice = reg.on_prompt("Give me a SUBAGENTS list");
    assert!(
        notice.is_some_and(|n| n.contains("subagent")),
        "subagents is a whole word of the subagent bundle"
    );
    assert_eq!(reg.loaded_bundles(), ["subagent"]);
}

#[test]
fn text_after_the_workspace_marker_names_nothing() {
    let reg = registry();
    assert_eq!(reg.on_prompt("Fix the typo.\n<workspace>\nfiles: web_page.md"), None);
    assert_eq!(reg.loaded_bundles(), Vec::<String>::new());
}

#[test]
fn a_loaded_tool_is_declared_at_the_next_compaction_in_dispatcher_mode() {
    let reg = registry();
    reg.on_prompt("search the web");
    // Not declared until a compaction; still runnable through use_tool (see the dispatch tests).
    assert_eq!(
        names(&reg.declared_tools(false)),
        [
            "read",
            "bash",
            "edit",
            "write",
            "tool_search",
            "enable_tools",
            "use_tool"
        ]
    );
    reg.on_compaction();
    assert_eq!(
        names(&reg.declared_tools(false)),
        [
            "read",
            "bash",
            "edit",
            "write",
            "tool_search",
            "enable_tools",
            "use_tool",
            "web_search",
            "fetch_content"
        ]
    );
}

#[test]
fn a_compaction_declares_recall_without_a_prompt_naming_it() {
    // The summary tells the model to call `recall`; a model that never loads the bundle itself must still have it.
    let recall = Bundle::standard("vcc_recall", vec![Fake::arc("recall", "Search the session.")]).expect("standard");
    let reg = Registry::new(core(), vec![subagent_bundle(), recall], None);
    assert!(
        !names(&reg.declared_tools(false)).contains(&"recall".to_owned()),
        "dormant before a compaction"
    );
    reg.on_compaction();
    let declared = names(&reg.declared_tools(false));
    assert!(declared.contains(&"recall".to_owned()), "{declared:?}");
    assert!(
        !declared.contains(&"subagent".to_owned()),
        "only the compaction bundles load: {declared:?}"
    );
    assert_eq!(reg.loaded_bundles(), ["vcc_recall"]);
}

#[test]
fn a_native_model_gets_loaded_tools_at_once_and_no_use_tool() {
    let reg = registry();
    reg.on_prompt("search the web");
    assert_eq!(
        names(&reg.declared_tools(true)),
        [
            "read",
            "bash",
            "edit",
            "write",
            "tool_search",
            "enable_tools",
            "web_search",
            "fetch_content"
        ]
    );
}

#[test]
fn late_loads_append_and_never_reorder_what_is_declared() {
    let reg = registry();
    // web (table index 1) is declared first.
    reg.on_prompt("search the web");
    let before = names(&reg.declared_tools(true));
    // subagent (table index 0) loads later: it is appended, after web, so the prefix stays the same.
    reg.on_prompt("spawn a subagent");
    let after = names(&reg.declared_tools(true));
    assert_eq!(&after[..before.len()], before.as_slice(), "prefix changed: {after:?}");
    assert_eq!(after.last().map(String::as_str), Some("subagent"));
}

#[test]
fn a_declared_tool_is_not_duplicated_on_repeated_syncs() {
    let reg = registry();
    reg.on_prompt("search the web");
    for _ in 0..3 {
        reg.on_compaction();
        let _ = reg.declared_tools(true);
    }
    let declared = names(&reg.declared_tools(true));
    let web_count = declared.iter().filter(|n| *n == "web_search").count();
    assert_eq!(web_count, 1, "{declared:?}");
}

#[test]
fn restore_loads_bundles_and_tools_of_a_resumed_session() {
    let reg = registry();
    reg.restore(&["web", "subagent", "no_such_tool", "fetch_content"]);
    assert_eq!(reg.loaded_bundles(), ["subagent", "web"]);
    assert_eq!(reg.loaded_tools(), ["subagent", "web_search", "fetch_content"]);
    reg.on_compaction();
    assert!(names(&reg.declared_tools(false)).contains(&"web_search".to_owned()));
}

/// A bundle can hold more tools than when the session loaded it: only the ones it had then come back.
#[test]
fn a_restored_bundle_loads_what_it_brought_in_then() {
    let same = registry();
    same.restore_bundle("web", &["web_search", "fetch_content", "one_that_is_gone"]);
    assert_eq!(same.loaded_bundles(), ["web"]);
    assert_eq!(same.loaded_tools(), ["web_search", "fetch_content"]);
    let grown = registry();
    grown.restore_bundle("web", &["web_search"]);
    assert_eq!(grown.loaded_bundles(), Vec::<String>::new());
    assert_eq!(grown.loaded_tools(), ["web_search"]);
    let gone = registry();
    gone.restore_bundle("no_such_bundle", &["web_search"]);
    assert_eq!(
        gone.loaded_tools(),
        ["web_search"],
        "its tools can be in another bundle now"
    );
}

#[test]
fn tools_are_restored_by_the_start_of_their_name() {
    let reg = registry();
    reg.restore_prefixed("web_");
    assert_eq!(reg.loaded_tools(), ["web_search"]);
}

#[test]
fn built_in_names_and_core_names_are_not_dormant_duplicates() {
    let dup = Fake::arc("read", "Another read.");
    let builtin = Fake::arc("use_tool", "Fake use_tool.");
    let reg = Registry::new(
        core(),
        vec![Bundle::new(
            "x",
            &["xylo"],
            vec![dup, builtin, Fake::arc("xylo_tool", "Xylo.")],
        )],
        None,
    );
    reg.on_prompt("xylo");
    reg.on_compaction();
    let declared = names(&reg.declared_tools(false));
    assert_eq!(declared.iter().filter(|n| *n == "read").count(), 1);
    assert_eq!(declared.iter().filter(|n| *n == "use_tool").count(), 1);
    assert_eq!(reg.loaded_tools(), ["xylo_tool"]);
    assert!(BUILTINS.iter().all(|b| declared.contains(&(*b).to_owned())));
}

#[test]
fn settings_switch_bundles_off_and_are_on_by_default() {
    let settings = Settings::default();
    let kept = settings.dormant_bundles(vec![subagent_bundle(), web_bundle()]);
    assert_eq!(kept.len(), 2);
    let off = Settings {
        bundles: [("web".to_owned(), false)].into_iter().collect(),
        ..Settings::default()
    };
    let kept = off.dormant_bundles(vec![subagent_bundle(), web_bundle()]);
    assert_eq!(kept.iter().map(Bundle::id).collect::<Vec<_>>(), ["subagent"]);
}

#[tokio::test]
async fn a_bundle_added_at_runtime_is_declared_after_load_and_listed_by_enable_tools() {
    let reg = registry();
    reg.on_prompt("search the web");
    reg.on_compaction();
    let before = names(&reg.declared_tools(false));
    reg.add_bundle(Bundle::new(
        "github",
        &[],
        vec![Fake::arc("github_issues", "List issues.")],
    ));
    // Not loaded yet: not declared.
    assert_eq!(names(&reg.declared_tools(false)), before);
    let tools = reg.declared_tools(false);
    let (is_error, text) = call(&tools, "enable_tools", json!({ "bundle": "github" })).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("github_issues"), "{text}");
    assert_eq!(reg.loaded_bundles(), ["web", "github"]);
    reg.on_compaction();
    // Appended after the tools declared before it: the earlier order is kept.
    let mut expected = before;
    expected.push("github_issues".to_owned());
    assert_eq!(names(&reg.declared_tools(false)), expected);
}

#[tokio::test]
async fn a_bundle_without_phrases_loads_only_by_its_id_in_a_prompt_or_by_enable_tools() {
    let reg = Registry::new(core(), Vec::new(), None);
    reg.add_bundle(Bundle::new(
        "github",
        &[],
        vec![Fake::arc("github_issues", "List issues.")],
    ));
    assert_eq!(
        reg.on_prompt("list the open issues"),
        None,
        "no phrase, no id: nothing loads"
    );
    assert_eq!(reg.loaded_bundles(), Vec::<String>::new());
    let notice = reg.on_prompt("use the GitHub bundle for this");
    assert!(
        notice.is_some_and(|n| n.contains("github_issues")),
        "the id is a mention"
    );
    assert_eq!(reg.loaded_tools(), ["github_issues"]);

    let fresh = Registry::new(core(), Vec::new(), None);
    fresh.add_bundle(Bundle::new(
        "docs",
        &[],
        vec![Fake::arc("docs_lookup", "Look up docs.")],
    ));
    let tools = fresh.declared_tools(false);
    let (is_error, _) = call(&tools, "enable_tools", json!({ "bundle": "docs" })).await;
    assert!(!is_error);
    assert_eq!(fresh.loaded_tools(), ["docs_lookup"]);
}

#[test]
fn a_bundle_whose_id_is_taken_is_ignored_at_runtime() {
    let reg = registry();
    reg.add_bundle(Bundle::new("web", &[], vec![Fake::arc("other", "Other.")]));
    assert_eq!(reg.loaded_bundles(), Vec::<String>::new());
    reg.on_prompt("search the web");
    assert_eq!(reg.loaded_tools(), ["web_search", "fetch_content"]);
}

#[test]
fn the_first_prompt_s_notice_follows_the_mode_set_before_it() {
    // A native model (Claude 5.x) learned its mode only from declared_tools, which runs after the prompt: a first prompt
    // that loaded a bundle told it to call the tools through use_tool, a tool it does not have.
    let reg = registry();
    reg.set_native(true);
    let notice = reg.on_prompt("search the web").expect("web named");
    assert!(!notice.contains("use_tool"), "{notice}");
    assert!(
        !notice.contains("JSON Schema"),
        "no schema copies for a native model: {notice}"
    );
    let dispatcher = registry();
    dispatcher.set_native(false);
    let notice = dispatcher.on_prompt("search the web").expect("web named");
    assert!(
        notice.contains("through use_tool") && notice.contains("JSON Schema"),
        "{notice}"
    );
}

#[tokio::test]
async fn enabling_a_loaded_bundle_again_says_nothing_changed() {
    let reg = registry();
    let tools = reg.declared_tools(false);
    let (is_error, first) = call(&tools, "enable_tools", json!({ "bundle": "web" })).await;
    assert!(!is_error, "{first}");
    assert!(first.contains("Bundles loaded: web"), "{first}");
    let (is_error, again) = call(&tools, "enable_tools", json!({ "bundle": "web" })).await;
    assert!(!is_error, "{again}");
    assert!(
        again.starts_with("web was already loaded; nothing changed. Its tools: web_search"),
        "{again}"
    );
    assert!(
        !again.contains("Bundles loaded"),
        "no load notice after 'nothing changed': {again}"
    );
}

#[test]
fn the_menu_summarises_the_engine_tools_with_a_bundle_of_their_own() {
    // `set_swarm_mode`, `browser_view` and `job` are not standard bundles: the engine builds one bundle per leftover
    // tool, named after it. Their line in the menu used to be just the name.
    let reg = Registry::new(
        core(),
        vec![
            Bundle::new("job", &[], vec![Fake::arc("job", "Wait for a job.")]),
            Bundle::new("browser_view", &[], vec![Fake::arc("browser_view", "Show the view.")]),
            Bundle::new(
                "set_swarm_mode",
                &[],
                vec![Fake::arc("set_swarm_mode", "Switch the mode.")],
            ),
            Bundle::new("github", &[], vec![Fake::arc("github_issues", "List issues.")]),
        ],
        None,
    );
    let declared = reg.declared_tools(false);
    let description = declared
        .iter()
        .find(|tool| tool.definition().name == "enable_tools")
        .map_or_else(|| panic!("enable_tools is declared"), |tool| tool.definition())
        .description;
    assert!(
        description.contains("- job: wait for, check or cancel a background job"),
        "{description}"
    );
    assert!(
        description.contains("- browser_view: open, close or check the live browser view"),
        "a bundle whose tool has the bundle's name says it once, then its summary: {description}"
    );
    assert!(
        description.contains("- set_swarm_mode: switch the subagent hierarchy between Simple (3 layers) and Leads (4"),
        "{description}"
    );
    // An MCP server's tools are its summary: no invented line.
    assert!(description.ends_with("- github (github_issues)"), "{description}");
}

#[test]
fn the_menu_does_not_move_when_a_bundle_is_loaded() {
    // The description is part of the tool list, which sits in the cached prefix: it must read the same before and
    // after a load. "Loaded" belongs in the result (see the enable_tools test below).
    let reg = registry();
    let description = |reg: &Registry| {
        let declared = reg.declared_tools(false);
        declared
            .iter()
            .find(|tool| tool.definition().name == "enable_tools")
            .map(|tool| tool.definition().description)
            .unwrap_or_default()
    };
    let before = description(&reg);
    reg.on_prompt("search the web");
    reg.on_compaction();
    assert_eq!(
        description(&reg),
        before,
        "the enable_tools description changed mid-session"
    );
    assert!(!before.contains("(loaded)"), "{before}");
}

#[test]
fn a_tool_that_cannot_run_is_never_offered() {
    // A dormant tool that reports itself unavailable (no login, no browser) is dropped when the registry is built:
    // it is not in the menu, not searched, not declared and not announced.
    let reg = Registry::new(
        core(),
        vec![
            Bundle::standard(
                "web",
                vec![
                    Fake::arc("web_search", "Search the web."),
                    Fake::unavailable(
                        "codex_answer",
                        "Ask OpenAI Codex a web question.",
                        "not configured on this machine (no OpenAI Codex login)",
                    ),
                ],
            )
            .expect("standard"),
        ],
        None,
    );
    let description = reg
        .declared_tools(false)
        .iter()
        .find(|tool| tool.definition().name == "enable_tools")
        .map(|tool| tool.definition().description)
        .unwrap_or_default();
    assert!(description.contains("- web (web_search): "), "{description}");
    assert!(!description.contains("codex_answer"), "{description}");
    let notice = reg.on_prompt("search the web").expect("web is named");
    assert!(notice.contains("web_search"), "{notice}");
    assert!(
        !notice.contains("codex_answer"),
        "a tool absent from the start is not named again: {notice}"
    );
    assert_eq!(reg.loaded_tools(), ["web_search"]);
    reg.on_compaction();
    assert!(
        !names(&reg.declared_tools(true)).contains(&"codex_answer".to_owned()),
        "an unavailable tool is never declared"
    );
}

#[tokio::test]
async fn tool_search_does_not_load_a_tool_that_cannot_run() {
    let reg = Registry::new(
        core(),
        vec![Bundle::new(
            "search",
            &["search"],
            vec![
                Fake::unavailable(
                    "codex_answer",
                    "Search tool: codex_answer answers questions.",
                    "not configured on this machine",
                ),
                Fake::unavailable(
                    "gemini_answer",
                    "Search tool: gemini_answer answers questions.",
                    "no Chrome or Chromium found",
                ),
            ],
        )],
        None,
    );
    let tools = reg.declared_tools(false);
    let (is_error, text) = call(&tools, "tool_search", json!({ "query": "codex_answer search" })).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("No dormant tool matches"), "{text}");
    assert_eq!(reg.loaded_tools(), Vec::<String>::new());
}

#[tokio::test]
async fn enabling_a_bundle_skips_a_tool_that_cannot_run_now_and_says_why() {
    // The check runs again when the bundle loads: a login that went away since session start leaves the tool out of
    // the announcement, and the result says which tool was left out and why.
    /// Offered when the registry is built, gone when its bundle loads: the first check says yes, so the drop comes
    /// from the load-time re-check.
    struct GoesAway {
        checks: std::sync::atomic::AtomicUsize,
    }
    impl Tool for GoesAway {
        fn definition(&self) -> spidair_types::ToolDef {
            spidair_types::ToolDef {
                name: "codex_answer".into(),
                description: "Ask OpenAI Codex a web question.".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            }
        }

        fn unavailable(&self) -> Option<String> {
            (self.checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0)
                .then(|| "not configured on this machine (no OpenAI Codex login)".to_owned())
        }

        fn execute(
            &self,
            _call_id: String,
            _args: serde_json::Value,
            _ctx: spidair_types::ToolContext,
        ) -> spidair_types::BoxFuture<'_, spidair_types::Result<spidair_types::ToolOutcome>> {
            Box::pin(std::future::ready(Ok(spidair_types::ToolOutcome::Done(
                spidair_types::ToolOutput::text("answered"),
            ))))
        }
    }
    let tool: Arc<dyn Tool> = Arc::new(GoesAway {
        checks: std::sync::atomic::AtomicUsize::new(0),
    });
    let reg = Registry::new(
        core(),
        vec![Bundle::standard("web", vec![Fake::arc("web_search", "Search the web."), tool]).expect("standard")],
        None,
    );
    // The login is gone between the build and the load.
    let tools = reg.declared_tools(false);
    let (is_error, text) = call(&tools, "enable_tools", json!({ "bundle": "web" })).await;
    assert!(!is_error, "{text}");
    assert!(text.contains("Tools loaded: web_search. "), "{text}");
    assert!(
        !text.contains("codex_answer\nDescription"),
        "no schema for a tool that cannot run: {text}"
    );
    assert!(
        text.contains("Not loaded, its tools cannot run on this machine: codex_answer: not configured on this machine"),
        "{text}"
    );
    assert_eq!(reg.loaded_tools(), ["web_search"]);
    reg.on_compaction();
    assert!(!names(&reg.declared_tools(true)).contains(&"codex_answer".to_owned()));
}

#[test]
fn restore_loads_only_the_bundle_it_names() {
    let reg = registry();
    reg.restore(&["web"]);
    assert_eq!(reg.loaded_bundles(), ["web"]);
}

#[test]
fn a_notice_with_every_tool_runnable_names_no_skipped_tool() {
    let reg = registry();
    let notice = reg.on_prompt("web").expect("a standard bundle id loads it");
    assert!(!notice.contains("Not loaded"), "{notice}");
}

#[test]
fn tool_search_and_use_tool_are_declared_with_their_descriptions_and_schemas() {
    let reg = registry();
    let declared = reg.declared_tools(false);
    let definition = |name: &str| {
        declared
            .iter()
            .find(|tool| tool.definition().name == name)
            .map_or_else(|| panic!("{name} is declared"), |tool| tool.definition())
    };
    let search = definition("tool_search");
    assert!(
        search.description.contains("Search the dormant tools"),
        "{}",
        search.description
    );
    assert_eq!(search.parameters["required"], json!(["query"]));
    let use_tool = definition("use_tool");
    assert!(
        use_tool.description.contains("Call a tool that was loaded"),
        "{}",
        use_tool.description
    );
    assert_eq!(use_tool.parameters["required"], json!(["name", "arguments"]));
}

/// `declare_while`: the bundle's tools count as loaded while the predicate holds. A native model declares them at the next
/// request, a dispatcher calls them through `use_tool`; once declared they stay declared (declarations are append-only).
#[tokio::test]
async fn a_bundle_declared_while_a_predicate_holds_is_declared_at_the_next_request() {
    let reg = Registry::new(core(), vec![web_bundle()], None);
    let on = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&on);
    reg.declare_while("web", Arc::new(move || flag.load(std::sync::atomic::Ordering::Acquire)));
    let search = |tools: &[Arc<dyn Tool>]| names(tools).contains(&"web_search".to_owned());
    assert!(!search(&reg.declared_tools(true)), "off: not declared");
    let (is_error, _) = call(
        &reg.declared_tools(false),
        "use_tool",
        json!({"name": "web_search", "arguments": {"query": "lts"}}),
    )
    .await;
    assert!(is_error, "off: the dispatcher cannot call it either");
    // Declared from the first request on while it holds, natively and through the dispatcher.
    on.store(true, std::sync::atomic::Ordering::Release);
    assert!(search(&reg.declared_tools(true)), "on: declared at the next request");
    let (is_error, text) = call(
        &reg.declared_tools(false),
        "use_tool",
        json!({"name": "web_search", "arguments": {"query": "lts"}}),
    )
    .await;
    assert!(!is_error, "{text}");
    // A prompt that names the bundle announces nothing: it is already loaded.
    assert_eq!(reg.on_prompt("search the web"), None);
    // Turned off: still declared (no tool is withdrawn mid-session), and the bundle is no longer loaded.
    on.store(false, std::sync::atomic::Ordering::Release);
    assert!(search(&reg.declared_tools(true)), "declared stays declared");
    assert!(!reg.loaded_bundles().contains(&"web".to_owned()));
}

#[test]
fn declare_while_an_unknown_bundle_changes_nothing() {
    let reg = Registry::new(core(), vec![web_bundle()], None);
    reg.declare_while("nope", Arc::new(|| true));
    assert!(!names(&reg.declared_tools(true)).contains(&"web_search".to_owned()));
}

/// Tools that came after the start leave no trace of it: the menu, the search and the order are those of a registry that had
/// them from the beginning. A menu that is part of a request already does not change any more.
#[test]
fn tools_that_come_after_the_start_are_as_if_they_had_been_there() {
    let echo = || Fake::arc("mcp__a__echo", "Echo of a.");
    let login = || Fake::arc("mcp__spidair__login", "Sign in.");
    let mcp = |tools| Bundle::standard("mcp", tools).expect("standard");
    let at_once = Registry::new(
        core(),
        vec![subagent_bundle(), mcp(vec![echo(), login()]), web_bundle()],
        None,
    );

    let reserved = Bundle::reserved("mcp").expect("standard");
    let late = Registry::new(core(), vec![subagent_bundle(), reserved, web_bundle()], None);
    late.restore(&["mcp"]);
    late.declared_names(true);
    assert!(late.set_tools("mcp", vec![login()]), "the first server");
    assert!(late.set_tools("mcp", vec![echo(), login()]), "one more, in its place");
    assert!(!late.set_tools("gone", vec![echo()]), "no such bundle");
    at_once.restore(&["mcp"]);
    let menu = |reg: &Registry| {
        let tools = reg.declared_tools(true);
        let defs: Vec<_> = tools.iter().map(|tool| tool.definition()).collect();
        serde_json::to_string(&defs).expect("definitions")
    };
    assert_eq!(menu(&late), menu(&at_once));
    assert_eq!(
        late.declared_names(true),
        names(&late.declared_tools(true)),
        "the names of that list"
    );
    assert!(!late.set_tools("mcp", vec![login()]), "a request has the menu");
    assert_eq!(menu(&late), menu(&at_once));
}

#[test]
fn a_place_whose_tools_never_came_is_not_on_the_menu() {
    let reserved = Bundle::reserved("mcp").expect("standard");
    let reg = Registry::new(core(), vec![subagent_bundle(), reserved, web_bundle()], None);
    assert_eq!(
        reg.on_prompt("which mcp servers are there?"),
        None,
        "nothing to announce"
    );
    let menu = reg.declared_tools(true)[CORE_TOOLS.len() + 1].definition();
    assert_eq!(menu.name, "enable_tools");
    assert!(!menu.description.contains("mcp"), "{}", menu.description);
    assert_eq!(
        menu.parameters["properties"]["bundle"]["enum"],
        json!(["subagent", "web"])
    );
}

#[test]
fn an_unlisted_bundle_is_on_no_menu_and_still_loads_by_its_words() {
    let quiet = Bundle::unlisted(
        "reminders",
        &["remind me"],
        vec![Fake::arc("reminders", "The reminders.")],
    );
    let reg = Registry::new(core(), vec![web_bundle(), quiet], None);
    let menu = reg
        .declared_tools(false)
        .iter()
        .map(|tool| tool.definition())
        .find(|def| def.name == "enable_tools")
        .expect("enable_tools");
    let menu = serde_json::to_string(&menu).expect("json");
    assert!(menu.contains("web") && !menu.contains("remind"), "{menu}");
    reg.on_prompt("remind me to call").expect("a load");
    assert_eq!(reg.loaded_bundles(), ["reminders"]);
}
