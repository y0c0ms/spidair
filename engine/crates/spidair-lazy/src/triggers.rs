//! Trigger phrases of the standard dormant bundles and their matcher.
//!
//! The table is ported from Node `extensions/lazy-tools/triggers.ts` and frozen with its labelled set: change it
//! only with a new labelled set. A phrase matches the lowercased prompt only where neither neighbour is an ASCII
//! letter or digit (the Node rule `(?<![a-z0-9])phrase(?![a-z0-9])`). Written by hand: no regex crate.
//!
//! The tool names track the engine's own tool set (Node has no `gemini_answer`, and the engine has no
//! `web_enable`-style toggles), while the phrases are Node's frozen list. `todo` is deliberately NOT bundled: Node keeps it out
//! of its bundles, so it is always declared there and the agent uses it without being asked — as a bundle it stayed
//! dormant until a prompt happened to say "todo", and the Todo tab then showed an empty list beside an agent that never
//! had the tool. The engine bundles `plan` and
//! `ask_user` carry the tools the engine used to declare eagerly. A bundle's id is a trigger too (`Bundle::standard`
//! appends it), so a prompt that names a bundle loads it.

/// The tools every session declares: `read`, `bash`, `edit` and `write`, the four file, shell and edit tools the
/// model starts with.
///
/// `ls`, `grep` and `find` are not core: they are folded into `bash`, as in Node, whose tool list offers no such
/// tools (its bash snippet reads "Execute bash commands (ls, grep, find, etc.)"). `job` is not core either: it and
/// every other engine tool ride a dormant bundle.
///
/// The four are in no bundle, so they are never dormant and never announced.
pub const CORE_TOOLS: &[&str] = &["read", "bash", "edit", "write"];

/// Tools outside [`CORE_TOOLS`] that are still declared on every request, because Node declares them: `todo`, and the
/// two tools of the default-on extensions, `afk` (away mode) and `feedback`. In Node only the bundles' tools go
/// dormant, so these are always in the request; bundling `todo` here made it dormant until a prompt happened to say
/// "todo", and the Todo tab then sat empty beside an agent that had no way to record anything. `afk` and `feedback`
/// are the same story from the other side: a model that knows `afk` from the Node harness calls it without loading a
/// bundle first, and a dormant tool answers "Tool afk not found". Both are one short schema in every request, which is
/// what Node pays for them too ("always loaded", `extensions/feedback/index.ts`). The inbox tools `answer`, `ask` and
/// `progress` are the same: the model reports to the operator at once, with no bundle to load first.
pub const ALWAYS_TOOLS: &[&str] = &["todo", "afk", "feedback", "answer", "ask", "progress"];

/// The bundles a compaction loads: the summary it writes tells the model to call `recall`, so the tool must be in the
/// request that follows (see `Registry::on_compaction`).
pub(crate) const COMPACTION_BUNDLES: &[&str] = &["vcc_recall"];

/// True when `name` is always declared — a core tool or one of [`ALWAYS_TOOLS`] — so it is never dormant.
pub fn is_core(name: &str) -> bool {
    CORE_TOOLS.contains(&name) || ALWAYS_TOOLS.contains(&name)
}

/// A standard bundle: its id, the tool names it owns (Node `BUNDLES[].tools`), its trigger phrases, and what it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardBundle {
    /// Bundle id, the argument of `enable_tools`.
    pub id: &'static str,
    /// Names of the bundle's tools, in bundle order.
    pub tools: &'static [&'static str],
    /// Trigger phrases, lowercase.
    pub triggers: &'static [&'static str],
    /// One line on what the bundle adds, for the `enable_tools` description: the model picks a bundle by it, and the
    /// ids alone (`vcc_recall`, `ask_user`) say little about what loading them brings.
    pub summary: &'static str,
}

/// The standard bundles, in table order (the order the declared tools follow).
pub const STANDARD_BUNDLES: &[StandardBundle] = &[
    StandardBundle {
        id: "subagent",
        summary: "delegate work to subagents, wait for background jobs, contact the supervisor",
        tools: &[
            "subagent",
            "bg_wait",
            "subagent_supervisor",
            "contact_supervisor",
            "subagents_enable",
        ],
        triggers: &[
            "subagent",
            "subagents",
            "specialist agent",
            "independent review",
            "fork a run",
            "child run",
            "child runs",
            "supervisor",
            "background job",
            "background task",
            "delegate this",
            "delegate the task",
            "delegate the review",
        ],
    },
    // The tool names track the engine's tool set: `gemini_answer` and `codex_answer` are the engine's grounded web
    // answers (a local browser and OpenAI's server-side search), which Node does not have. The phrases are Node's
    // frozen list, unchanged.
    StandardBundle {
        id: "web",
        summary: "search the web, read pages; before you design something larger yourself, check with reuse_scout whether it exists",
        tools: &[
            "web_search",
            "gemini_answer",
            "codex_answer",
            "fetch_content",
            "get_search_content",
            "source_check",
            "reuse_scout",
            "web_enable",
        ],
        triggers: &[
            "search the web",
            "web search",
            "on the web",
            "look online",
            "latest news",
            "search online",
            "fetch this page",
            "fetch the page",
            "fetch this webpage",
            "webpage",
            "web page",
            "download the page",
            "check the source",
            "verify the citation",
            "cite the source",
            "cite a source",
            "saved search",
            "search results",
        ],
    },
    StandardBundle {
        id: "mcp",
        summary: "call the tools of the operator's MCP servers",
        tools: &["mcp"],
        triggers: &["mcp", "model context protocol"],
    },
    StandardBundle {
        id: "plan",
        summary: "propose a plan before doing the work",
        tools: &["propose_plan"],
        triggers: &[
            "propose_plan",
            "propose a plan",
            "write a plan",
            "plan mode",
            "plan the work",
        ],
    },
    // The id is `ask_user`, not `ask`: the id is a trigger (`Bundle::standard` appends it), and the bare word "ask"
    // occurs in nearly every prompt, which would load `ask_user_question` almost always. `ask_user` is rare and still
    // names the bundle. The phrases are unchanged.
    StandardBundle {
        id: "ask_user",
        summary: "ask the operator a question and wait for the answer",
        tools: &["ask_user_question"],
        triggers: &[
            "ask_user_question",
            "ask the user",
            "ask me a question",
            "question for the user",
        ],
    },
    StandardBundle {
        id: "vcc_recall",
        summary: "search this session's whole history, including what compaction dropped",
        // Node's name, then the engine's own `recall` tool (spidair-compact): both stay dormant.
        tools: &["vcc_recall", "recall"],
        triggers: &[
            "recall",
            "earlier session",
            "previous session",
            "what we decided",
            "dropped by compaction",
            "before compaction",
            "remember what",
        ],
    },
    StandardBundle {
        id: "describe_image",
        summary: "describe an image file with the vision model",
        tools: &["describe_image"],
        triggers: &[
            "screenshot",
            "screenshots",
            "photo",
            "photos",
            "picture of",
            "describe the image",
            "this image",
            "image file",
            "vision model",
            "jpg",
            "jpeg",
            "png",
        ],
    },
    // The engine's own: only the interactive TUI registers the tool, so a print or rpc process has no bundle to
    // load. The phrases are the operator's (and the model's) ways of asking for a restart.
    StandardBundle {
        id: "restart_engine",
        summary: "restart the engine into a rebuilt binary; every running job and subagent stops",
        tools: &["restart_engine"],
        triggers: &[
            "restart the engine",
            "restart yourself",
            "reload the engine",
            "restart spidair",
            "restart into the new build",
        ],
    },
    // The engine's own navigation tool (VM-66, `open_view`): only the interactive TUI registers it, so a print or rpc
    // process has no bundle to load. Loaded once with `enable_tools`, and its load is anchored to its turn.
    StandardBundle {
        id: "ui-navigation",
        summary: "open or switch to a side view by name",
        tools: &["open_view"],
        triggers: &["open a view", "switch view", "side view"],
    },
];

/// The standard bundle `id`, or `None` when there is no such bundle.
pub fn standard_bundle(id: &str) -> Option<&'static StandardBundle> {
    STANDARD_BUNDLES.iter().find(|bundle| bundle.id == id)
}

/// One line on what each engine tool outside the standard bundles adds, for the `enable_tools` menu.
///
/// Those tools get a bundle of their own, named after the tool (see the engine's `split_dormant`), so their line in
/// the menu has no summary from [`STANDARD_BUNDLES`]: `- job` says nothing about what loading it brings. A bundle the
/// engine adds later (an MCP server, a tool of a user extension) has no summary here, and its tools are its summary.
const TOOL_BUNDLE_SUMMARIES: &[(&str, &str)] = &[
    (
        "set_swarm_mode",
        "switch the subagent hierarchy between Simple (3 layers) and Leads (4 layers)",
    ),
    (
        "browser_view",
        "open, close or check the live browser view in the side panel",
    ),
    ("job", "wait for, check or cancel a background job"),
];

/// The summary of the single-tool bundle `id`, or `None` when there is no such bundle here.
pub fn tool_bundle_summary(id: &str) -> Option<&'static str> {
    TOOL_BUNDLE_SUMMARIES
        .iter()
        .find(|(name, _)| *name == id)
        .map(|(_, summary)| *summary)
}

/// True when `phrase` occurs in `text` with no ASCII letter or digit right before or right after it.
///
/// Both arguments must already be lowercase. Every occurrence is tried, overlapping ones included.
pub(crate) fn phrase_in(text: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_ascii_alphanumeric();
    let mut from = 0;
    while let Some(offset) = text[from..].find(phrase) {
        let start = from + offset;
        let end = start + phrase.len();
        let before_ok = text[..start].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = text[end..].chars().next().is_none_or(|c| !is_word(c));
        if before_ok && after_ok {
            return true;
        }
        // Step one character on, so an occurrence that starts inside this one is still tried.
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_match_only_on_word_boundaries() {
        assert!(phrase_in("check the mcp server", "mcp"));
        assert!(!phrase_in("the mcpx server", "mcp"));
        assert!(!phrase_in("xmcp", "mcp"));
        assert!(phrase_in("mcp", "mcp"));
        assert!(!phrase_in("webpages", "webpage"));
        assert!(phrase_in("a webpage.", "webpage"));
        assert!(phrase_in("the jpg, the png", "jpg"));
        assert!(!phrase_in("jpgs", "jpg"));
    }

    #[test]
    fn a_later_occurrence_counts_when_an_earlier_one_is_inside_a_word() {
        assert!(phrase_in("recallx and recall", "recall"));
        assert!(phrase_in("xaba aba", "aba"));
        assert!(!phrase_in("ababa", "aba"));
    }

    #[test]
    fn non_ascii_letters_and_underscore_are_boundaries_as_in_node() {
        assert!(phrase_in("éjpg", "jpg"));
        assert!(phrase_in("recall_notes", "recall"));
    }

    #[test]
    fn empty_phrase_matches_nothing() {
        assert!(!phrase_in("anything", ""));
    }

    #[test]
    fn the_trigger_counts_are_the_frozen_node_counts() {
        let frozen: Vec<(&str, usize)> = ["subagent", "web", "mcp", "vcc_recall", "describe_image"]
            .into_iter()
            .map(|id| (id, standard_bundle(id).map_or(0, |b| b.triggers.len())))
            .collect();
        assert_eq!(
            frozen,
            [
                ("subagent", 13),
                ("web", 18),
                ("mcp", 2),
                ("vcc_recall", 7),
                ("describe_image", 12),
            ]
        );
        // The engine bundles come after `mcp` and before `vcc_recall`, so the rest of the order is unchanged.
        let ids: Vec<&str> = STANDARD_BUNDLES.iter().map(|b| b.id).collect();
        assert_eq!(
            ids,
            [
                "subagent",
                "web",
                "mcp",
                "plan",
                "ask_user",
                "vcc_recall",
                "describe_image",
                "restart_engine",
                "ui-navigation"
            ]
        );
        assert_eq!(
            STANDARD_BUNDLES.len(),
            9,
            "five Node bundles and four engine ones (todo is core, as in Node)"
        );
        assert!(standard_bundle("nope").is_none());
    }

    #[test]
    fn vm66_ui_navigation_is_a_standard_lazy_bundle_with_open_view() {
        // spec: VM-66 (the navigation tool is a lazy bundle loaded once); design 4.4 and V14
        let bundle = standard_bundle("ui-navigation").expect("ui-navigation is a standard bundle");
        assert_eq!(bundle.tools, ["open_view"]);
        assert!(!is_core("open_view"), "the tool is dormant until the bundle loads");
        assert!(
            bundle
                .triggers
                .iter()
                .any(|phrase| phrase_in("switch view to git", phrase))
        );
    }

    #[test]
    fn the_tool_lists_are_the_engines() {
        let tools = |id: &str| -> Vec<&str> { standard_bundle(id).map(|b| b.tools.to_vec()).unwrap_or_default() };
        assert_eq!(
            tools("web"),
            [
                "web_search",
                "gemini_answer",
                "codex_answer",
                "fetch_content",
                "get_search_content",
                "source_check",
                "reuse_scout",
                "web_enable"
            ]
        );
        assert!(
            standard_bundle("todo").is_none(),
            "todo is declared on every request, not bundled"
        );
        assert_eq!(tools("plan"), ["propose_plan"]);
        assert_eq!(tools("ask_user"), ["ask_user_question"]);
        // The engine's recall tool is `recall`, so the bundle carries both names and both stay dormant.
        assert_eq!(tools("vcc_recall"), ["vcc_recall", "recall"]);
        assert_eq!(tools("restart_engine"), ["restart_engine"]);
        assert_eq!(tools("nope"), Vec::<&str>::new());
        // The rename moved the id only: the phrases of the `ask_user` bundle are unchanged.
        assert_eq!(
            standard_bundle("ask_user").map(|b| b.triggers.to_vec()),
            Some(vec![
                "ask_user_question",
                "ask the user",
                "ask me a question",
                "question for the user",
            ])
        );
        assert!(standard_bundle("ask").is_none(), "the bare id `ask` is gone");
    }

    #[test]
    fn no_core_tool_is_dormant_and_every_bundle_matches_its_own_id() {
        for bundle in STANDARD_BUNDLES {
            for name in bundle.tools {
                assert!(!is_core(name), "{name} is a core tool and may not be dormant");
            }
        }
        // The frozen phrase lists spell four ids and do not spell the other four ("web" against "web search" and
        // "web page", "plan" against "plan mode" and "plan the work", "ask_user" against "ask the user",
        // "describe_image" against "describe the image"). The lists stay frozen: `Bundle::standard` appends the id
        // itself, so every bundle loads on a prompt that names it. `ask_user` is the id of the ask bundle for that
        // reason; a bare `ask` would load `ask_user_question` on nearly every prompt.
        let named: Vec<&str> = STANDARD_BUNDLES
            .iter()
            .filter(|bundle| bundle.triggers.iter().any(|phrase| phrase_in(bundle.id, phrase)))
            .map(|bundle| bundle.id)
            .collect();
        assert_eq!(named, ["subagent", "mcp", "vcc_recall"]);
        // Every bundle is reachable by at least one of its own phrases, on word boundaries.
        for bundle in STANDARD_BUNDLES {
            assert!(
                bundle
                    .triggers
                    .iter()
                    .any(|phrase| phrase_in(&format!("please {phrase} now"), phrase)),
                "no phrase of the {} bundle matches a prompt that carries it",
                bundle.id
            );
        }
        assert!(CORE_TOOLS.iter().all(|name| is_core(name)));
        assert!(!is_core("job") && !is_core("web_search") && !is_core("reuse_scout"));
    }

    #[test]
    fn every_bundle_says_in_one_line_what_it_adds() {
        for bundle in STANDARD_BUNDLES {
            assert!(!bundle.summary.is_empty(), "{} has no summary", bundle.id);
            assert!(
                !bundle.summary.ends_with('.'),
                "{}: the summary is a phrase in a list, not a sentence",
                bundle.id
            );
        }
    }

    #[test]
    fn the_core_tools_are_the_four_and_the_folded_ones_are_not() {
        assert_eq!(CORE_TOOLS, ["read", "bash", "edit", "write"]);
        // `ls`, `grep` and `find` are folded into `bash` (Node offers no such tools); `job` rides its own bundle.
        for name in ["ls", "grep", "find", "job"] {
            assert!(!is_core(name), "{name} is not a core tool");
        }
    }
}
