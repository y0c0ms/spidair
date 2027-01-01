//! The built-in tools every registry declares: `enable_tools` (load a bundle), `tool_search` (find dormant tools)
//! and `use_tool` (run a loaded dormant tool). Loading never changes the declared list by itself.

use std::sync::Arc;

use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, without_nulls};

use crate::dispatch::{
    ENABLE_TOOL, TOOL_SEARCH, USE_TOOL, announcement, argument_problems, invalid_arguments, tool_arguments,
    unknown_tool,
};
use crate::registry::Shared;

/// `enable_tools`: loads a bundle by id. A repeat call changes nothing and announces the bundle again.
pub(crate) struct EnableTools(pub(crate) Arc<Shared>);

impl EnableTools {
    fn run(&self, args: &Value) -> ToolOutput {
        let shared = &self.0;
        let Some(id) = args.get("bundle").and_then(Value::as_str) else {
            return ToolOutput::error("\"bundle\" must be the id of a bundle");
        };
        let Some(index) = shared.bundle_index(id) else {
            // A tool that is always declared (`todo`) has no bundle: saying only "unknown bundle" left the model
            // retrying the call forever, so name the reason and how to use it instead.
            if crate::ALWAYS_TOOLS.contains(&id) || crate::CORE_TOOLS.contains(&id) {
                return ToolOutput::error(format!(
                    "{id} is a built-in tool, always available: call it directly as `{id}`, do not load it as a \
                     bundle. The bundles are: {}",
                    shared.bundle_ids().join(", ")
                ));
            }
            return ToolOutput::error(format!(
                "unknown bundle \"{id}\"; the bundles are: {}",
                shared.bundle_ids().join(", ")
            ));
        };
        // Which of the bundle's tools `tool_search` (or an earlier load) already brought in, before this load: the
        // result names them apart from the new ones, so a load of `mcp` after two of its tools were found does not
        // read as if it had loaded them again.
        let (already, fresh) = {
            let mut inner = shared.lock();
            (inner.already_loaded(index), inner.state.loaded_bundles.insert(index))
        };
        let (defs, skipped) = shared.load_defs(index);
        // A bundle none of whose tools can run here is refused, not loaded: the reason completes "<bundle> is ...", as in
        // "ask_user is not available in print mode" (the mode's tools are left out, see `Tool::unavailable`).
        if defs.is_empty() && !skipped.is_empty() {
            let reasons: Vec<&str> = skipped.iter().map(|(_, reason)| reason.as_str()).collect();
            return ToolOutput::error(format!("{id} is {}", reasons.join("; ")));
        }
        // The tools this load brought in: the ones that were not already loaded, by `tool_search` or an earlier load.
        let new: Vec<ToolDef> = defs.iter().filter(|d| !already.contains(&d.name)).cloned().collect();
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        let details = json!({ "bundle": id, "tools": names });
        if defs.is_empty() && skipped.is_empty() {
            return ToolOutput::text(format!("No tool of the {id} bundle is installed.")).with_details(details);
        }
        let native = shared.lock().state.native;
        // Which bundles this session has loaded belongs in the result: the description cannot say it without changing
        // mid-session, which would move the cached tool list.
        let so_far = match shared.loaded_bundle_ids().as_slice() {
            [] => "Loaded so far: none.".to_owned(),
            ids => format!("Loaded so far: {}.", ids.join(", ")),
        };
        if !fresh {
            // A repeat call said "Tools loaded" again as if it had done something, and with the full notice after
            // "nothing changed" it still said "Bundles loaded", which read as a contradiction.
            return ToolOutput::text(format!(
                "{id} was already loaded; nothing changed. Its tools: {}.\n\n{so_far}",
                names.join(", ")
            ))
            .with_details(details);
        }
        let mut text = announcement(&[id], &new, &already, !native);
        if !skipped.is_empty() {
            let _ = std::fmt::Write::write_fmt(
                &mut text,
                format_args!(
                    "\n\nNot loaded, its tools cannot run on this machine: {}.",
                    skipped
                        .iter()
                        .map(|(name, reason)| format!("{name}: {reason}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            );
        }
        let _ = std::fmt::Write::write_fmt(&mut text, format_args!("\n\n{so_far}"));
        ToolOutput::text(text).with_details(details)
    }
}

impl Tool for EnableTools {
    /// The menu of the first request, kept: a bundle registered later must not change this declaration (see
    /// [`crate::registry::Shared::enable_tools`]).
    fn definition(&self) -> ToolDef {
        self.0.enable_tools.get_or_init(|| menu(&self.0)).clone()
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(self.run(&args)))))
    }
}

/// `enable_tools`' definition: the bundle ids as the `bundle` enum, and one line per bundle in the description.
fn menu(shared: &Shared) -> ToolDef {
    let (ids, lines) = shared.bundle_menu();
    ToolDef {
        name: ENABLE_TOOL.into(),
        description: format!(
            "Load a dormant tool bundle for this session; each line is a bundle, the tools it adds and what they \
             are for. Its tools are announced in the result.\n{}",
            lines.join("\n")
        ),
        parameters: json!({
            "type": "object",
            "properties": { "bundle": { "type": "string", "enum": ids, "description": "Bundle to load" } },
            "required": ["bundle"],
        }),
        ..Default::default()
    }
}

/// `tool_search`: finds the dormant tools that are not loaded yet. The matches are loaded and announced.
pub(crate) struct ToolSearch(pub(crate) Arc<Shared>);

impl ToolSearch {
    fn run(&self, args: &Value) -> ToolOutput {
        let shared = &self.0;
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return ToolOutput::error("\"query\" must be the words to search the dormant tools for");
        };
        // Every dormant tool that can run here is a candidate, loaded or not: a query that names a loaded tool gets
        // told it is already loaded, instead of the tool being dropped from the answer without a word.
        let candidates = shared.dormant_defs();
        // The registry's index does the ranking (BM25 by default), so another backend needs no change here. `rank`
        // leaves out the weak matches: a tool that shares one word with the query is not a tool the query named.
        let (loaded, matches): (Vec<ToolDef>, Vec<ToolDef>) = shared
            .index
            .rank(query, &candidates)
            .into_iter()
            .filter_map(|index| candidates.get(index).cloned())
            .partition(|def| shared.is_loaded(&def.name));
        let already: Vec<String> = loaded.into_iter().map(|def| def.name).collect();
        if matches.is_empty() && !already.is_empty() {
            return ToolOutput::text(format!(
                "[spidair] No new tool for \"{query}\": already loaded: {}. They are loaded; call them through \
                 use_tool with their announced arguments, or by name when they are in your tool list.",
                already.join(", ")
            ))
            .with_details(json!({ "loaded": [] }));
        }
        if matches.is_empty() {
            // Nothing worth loading. The closest names go in the answer instead: the model can say what it meant in
            // other words, or load a whole bundle, rather than call the search again with no information back.
            let near: Vec<String> = shared
                .index
                .nearest(query, &candidates)
                .into_iter()
                .filter_map(|index| candidates.get(index).map(|def| def.name.clone()))
                .collect();
            if near.is_empty() {
                return ToolOutput::text(format!("No dormant tool matches \"{query}\"."));
            }
            return ToolOutput::text(format!(
                "No good match for \"{query}\": nothing was loaded. The nearest dormant tools are {}. Use other \
                 words, or load a whole bundle with {ENABLE_TOOL} ({}).",
                near.join(", "),
                shared.bundle_ids().join(", ")
            ));
        }
        let names: Vec<String> = matches.iter().map(|d| d.name.clone()).collect();
        shared.lock().state.searched.extend(names.iter().cloned());
        let native = shared.lock().state.native;
        // `tool_search` loads single tools, not a bundle: the announcement names no bundle.
        ToolOutput::text(announcement(&[], &matches, &already, !native)).with_details(json!({ "loaded": names }))
    }
}

impl Tool for ToolSearch {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_SEARCH.into(),
            description: "Search the dormant tools (not loaded yet) by words in their names and descriptions. The \
                          matches are loaded for this session and announced in the result; a query that names no \
                          tool well enough loads nothing and names the closest tools instead."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": { "query": { "type": "string", "description": "Words to search for" } },
                "required": ["query"],
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(self.run(&args)))))
    }
}

/// `use_tool`: runs a loaded dormant tool with its arguments, checked against its schema and the registry's gate.
pub(crate) struct UseTool(pub(crate) Arc<Shared>);

impl Tool for UseTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: USE_TOOL.into(),
            description:
                "Call a tool that was loaded during this session. Loaded tools, their rules and their argument \
                          schemas are announced in the conversation. Pass the tool's name and its arguments object \
                          exactly as its schema requires."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Name of the loaded tool" },
                    "arguments": { "type": "object", "description": "The tool's arguments, matching its JSON Schema" },
                },
                "required": ["name", "arguments"],
            }),
            ..Default::default()
        }
    }

    /// The queue of the loaded tool the call is for.
    fn queue(&self, args: &Value) -> Option<&'static str> {
        let loaded = self.0.runnable(args.get("name")?.as_str()?)?;
        loaded.tool.queue(args.get("arguments").unwrap_or(&Value::Null))
    }

    fn execute(&self, call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let shared = self.0.clone();
        Box::pin(async move { run_loaded(&shared, call_id, &args, ctx).await })
    }
}

fn failed(text: impl Into<String>) -> ToolOutcome {
    ToolOutcome::Done(ToolOutput::error(text))
}

/// Checks a `use_tool` call and runs the loaded tool. Its problems come back as `use_tool` errors.
async fn run_loaded(shared: &Shared, call_id: String, args: &Value, ctx: ToolContext) -> Result<ToolOutcome> {
    let Some(name) = args.get("name").and_then(Value::as_str) else {
        return Ok(failed("\"name\" must be the name of a loaded tool"));
    };
    // Node's name for a loaded tool is answered as that tool: a resumed session's summary says `vcc_recall`.
    let loaded = || {
        shared
            .runnable(name)
            .or_else(|| crate::engine_tool(name).and_then(|engine| shared.runnable(engine)))
    };
    let Some(dormant) = loaded() else {
        return Ok(failed(unknown_tool(name, &shared.loaded_names())));
    };
    let arguments = match tool_arguments(args.get("arguments")) {
        Ok(arguments) => without_nulls(arguments, &dormant.def.parameters),
        Err(text) => return Ok(failed(text)),
    };
    match argument_problems(&dormant.def.parameters, &arguments) {
        Ok(problems) if problems.is_empty() => {}
        Ok(problems) => return Ok(failed(invalid_arguments(&dormant.def, &problems))),
        Err(text) => return Ok(failed(text)),
    }
    if let Some(gate) = &shared.gate
        && let Err(text) = gate.before_call(&call_id, &dormant.def.name, &arguments).await
    {
        return Ok(failed(text));
    }
    Ok(match dormant.tool.execute(call_id, arguments, ctx).await {
        Ok(outcome) => outcome,
        Err(error) => failed(error.to_string()),
    })
}
