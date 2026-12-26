//! Dispatcher texts and checks: the announcement of loaded tools, the `arguments` of `use_tool`, and the JSON Schema
//! check of a call (Node `extensions/lazy-tools/dispatch.ts`).

use std::fmt::Write as _;

use serde_json::{Value, json};
use spidair_types::ToolDef;

/// The tool a model without native mid-conversation tool changes calls to run a loaded tool.
pub const USE_TOOL: &str = "use_tool";
/// The built-in tool that loads a bundle by id.
pub const ENABLE_TOOL: &str = "enable_tools";
/// The built-in tool that searches the dormant tools.
pub const TOOL_SEARCH: &str = "tool_search";

/// The announcement of loaded tools: which bundles were loaded, which tools are new, which were already loaded, then
/// per new tool its name, description and JSON Schema, and how to call them.
///
/// `bundles` are the ids of the newly loaded bundles, in table order; the sentence is left out when nothing came from
/// a bundle (`tool_search` loads single tools). `new` are the tools this call loaded, `already` the names of the ones
/// the same bundle (or the same search) matched but that were loaded earlier: saying which is which keeps a load from
/// reading as if it had brought in tools the model already had. `via_use_tool` is true in dispatcher mode (the tools
/// are called through `use_tool`); otherwise the tools are declared from the next request and called by name.
pub(crate) fn announcement(bundles: &[&str], new: &[ToolDef], already: &[String], via_use_tool: bool) -> String {
    let names = new.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>().join(", ");
    let how = if via_use_tool {
        "Call each one through use_tool: \"name\" is the tool's name and \"arguments\" is an object that matches its \
         JSON Schema."
    } else {
        // A native model has the tools in its tool list, with their schemas: repeating them here only doubled them.
        "They are in your tool list now: call each one by name."
    };
    let mut line = String::new();
    if !bundles.is_empty() {
        let _ = write!(line, "Bundles loaded: {}. ", bundles.join(", "));
    }
    if !new.is_empty() {
        let _ = write!(line, "Tools loaded: {names}. ");
    }
    if !already.is_empty() {
        let _ = write!(line, "Already loaded: {}. ", already.join(", "));
    }
    if !via_use_tool {
        return format!("[spidair] {line}{how}");
    }
    let blocks = new
        .iter()
        .map(|tool| {
            format!(
                "{}\nDescription: {}\nArguments (JSON Schema): {}",
                tool.name, tool.description, tool.parameters
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if blocks.is_empty() {
        // Nothing new: no empty schema section after the sentence.
        return format!("[spidair] {line}{how}");
    }
    format!("[spidair] {line}{how}\n\n{blocks}")
}

/// The bundles and the new tools an [`announcement`] names, read back from its text: a session's file holds the notice of each
/// load a prompt made. Empty lists for a text that is none.
pub fn announced(text: &str) -> (Vec<&str>, Vec<&str>) {
    let after = |lead: &str| -> Vec<&str> {
        // The names end with the sentence: neither an id nor a tool's name holds ". ".
        text.lines()
            .next()
            .and_then(|line| line.strip_prefix("[spidair] ")?.split_once(lead))
            .map(|(_, rest)| {
                rest.split_once(". ")
                    .map_or(rest, |(names, _)| names)
                    .split(", ")
                    .collect()
            })
            .unwrap_or_default()
    };
    (after("Bundles loaded: "), after("Tools loaded: "))
}

/// The `arguments` of a `use_tool` call: an object, a JSON object string, or nothing (an empty object).
pub(crate) fn tool_arguments(raw: Option<&Value>) -> Result<Value, String> {
    let value = match raw {
        None => return Ok(json!({})),
        Some(Value::String(text)) => {
            serde_json::from_str(text).map_err(|e| format!("\"arguments\" is not valid JSON: {e}"))?
        }
        Some(value) => value.clone(),
    };
    if value.is_object() {
        Ok(value)
    } else {
        Err("\"arguments\" must be a JSON object".to_owned())
    }
}

/// Why `args` do not match `schema`, one entry per problem (`path: message`; `arguments` for the root). This is the
/// check `use_tool` runs on a loaded tool's arguments, and the one a test proves a tool's schema against.
pub fn argument_problems(schema: &Value, args: &Value) -> Result<Vec<String>, String> {
    let validator = jsonschema::validator_for(schema).map_err(|e| format!("the tool's schema is invalid: {e}"))?;
    Ok(validator
        .iter_errors(args)
        .map(|error| {
            let path = error.instance_path().to_string();
            let path = path.trim_start_matches('/');
            let path = if path.is_empty() { "arguments" } else { path };
            format!("{path}: {error}")
        })
        .collect())
}

/// The error text of a call with bad arguments: the problems and the tool's schema.
pub(crate) fn invalid_arguments(tool: &ToolDef, problems: &[String]) -> String {
    format!(
        "Invalid arguments for \"{}\": {}. Its arguments must match this JSON Schema: {}",
        tool.name,
        problems.join("; "),
        tool.parameters
    )
}

/// The error text of a `use_tool` call for a tool that is not loaded, listing the loaded tools.
pub(crate) fn unknown_tool(name: &str, loaded: &[String]) -> String {
    if loaded.is_empty() {
        return format!(
            "\"{name}\" is not a loaded tool, and no tool is loaded. {ENABLE_TOOL} and {TOOL_SEARCH} load tools; a \
             prompt that names a bundle loads it too."
        );
    }
    format!("\"{name}\" is not a loaded tool. Loaded tools: {}.", loaded.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_take_an_object_a_json_string_or_nothing() {
        assert_eq!(tool_arguments(Some(&json!({"q": "a"}))).ok(), Some(json!({"q": "a"})));
        assert_eq!(
            tool_arguments(Some(&json!("{\"q\":\"a\"}"))).ok(),
            Some(json!({"q": "a"}))
        );
        assert_eq!(tool_arguments(None).ok(), Some(json!({})));
        assert!(tool_arguments(Some(&json!("{bad"))).is_err_and(|e| e.starts_with("\"arguments\" is not valid JSON")));
        assert_eq!(
            tool_arguments(Some(&json!([1]))).err().as_deref(),
            Some("\"arguments\" must be a JSON object")
        );
        assert!(tool_arguments(Some(&json!(7))).is_err());
    }

    #[test]
    fn problems_name_each_wrong_field_and_the_root() {
        let schema = json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]});
        assert!(argument_problems(&schema, &json!({"query": "a"})).is_ok_and(|p| p.is_empty()));
        let wrong = argument_problems(&schema, &json!({"query": 5})).unwrap_or_default();
        assert_eq!(wrong.len(), 1);
        assert!(wrong[0].starts_with("query: "), "{wrong:?}");
        let missing = argument_problems(&schema, &json!({})).unwrap_or_default();
        assert!(missing.iter().any(|p| p.starts_with("arguments: ")), "{missing:?}");
        assert!(argument_problems(&json!({"type": 5}), &json!({})).is_err());
    }

    #[test]
    fn invalid_arguments_names_the_tool_and_its_schema() {
        let def = ToolDef {
            name: "t".into(),
            description: String::new(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        };
        let text = invalid_arguments(&def, &["query: must be string".into()]);
        assert!(text.starts_with("Invalid arguments for \"t\": query: must be string. "));
        assert!(text.ends_with(r#"JSON Schema: {"type":"object"}"#));
    }

    #[test]
    fn announcement_names_the_bundles_then_the_tools() {
        let web = ToolDef {
            name: "web_search".into(),
            description: "Search.".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        };
        let fetch = ToolDef {
            name: "fetch_content".into(),
            description: "Fetch.".into(),
            ..Default::default()
        };
        let text = announcement(&["web"], &[web.clone(), fetch], &[], true);
        assert!(
            text.starts_with("[spidair] Bundles loaded: web. Tools loaded: web_search, fetch_content. "),
            "{text}"
        );
        assert!(text.contains("through use_tool"), "{text}");
        assert!(
            text.contains("web_search\nDescription: Search.\nArguments (JSON Schema): {\"type\":\"object\"}"),
            "{text}"
        );
        let native = announcement(&["web"], std::slice::from_ref(&web), &[], false);
        assert!(native.starts_with("[spidair] Bundles loaded: web. "), "{native}");
        assert!(!native.contains("use_tool"), "{native}");
        assert!(
            !native.contains("JSON Schema") && !native.contains("Search."),
            "a native model has the schemas in its tool list; the notice does not repeat them: {native}"
        );
        assert!(native.contains("in your tool list now"), "{native}");
    }

    #[test]
    fn announcement_leaves_the_bundle_sentence_out_for_single_tools() {
        let def = ToolDef {
            name: "web_search".into(),
            description: "Search.".into(),
            ..Default::default()
        };
        let text = announcement(&[], std::slice::from_ref(&def), &[], true);
        assert!(text.starts_with("[spidair] Tools loaded: web_search. "), "{text}");
        assert!(!text.contains("Bundles loaded"), "{text}");
    }

    #[test]
    fn announcement_separates_the_new_tools_from_the_already_loaded_ones() {
        let web = ToolDef {
            name: "web_search".into(),
            description: "Search.".into(),
            ..Default::default()
        };
        let text = announcement(&["web"], &[web], &["fetch_content".into(), "codex_answer".into()], true);
        assert!(
            text.starts_with(
                "[spidair] Bundles loaded: web. Tools loaded: web_search. Already loaded: fetch_content, \
                 codex_answer. "
            ),
            "{text}"
        );
        assert!(
            text.contains("web_search\nDescription: Search."),
            "only the new tool gets its schema: {text}"
        );
        assert!(!text.contains("fetch_content\nDescription"), "{text}");
        // Nothing new, only tools that were loaded earlier: no "Tools loaded" sentence.
        let text = announcement(&["mcp"], &[], &["mcp__server__one".into()], false);
        assert_eq!(
            text,
            "[spidair] Bundles loaded: mcp. Already loaded: mcp__server__one. They are in your tool list now: call \
             each one by name."
        );
    }

    #[test]
    fn an_announcement_names_its_load_to_a_later_process() {
        let def = |name: &str| ToolDef {
            name: name.into(),
            description: "Loads. Tools loaded: none. ".into(),
            ..Default::default()
        };
        for via_use_tool in [true, false] {
            let text = announcement(
                &["web", "mcp"],
                &[def("web_search"), def("mcp__a__b")],
                &["old".into()],
                via_use_tool,
            );
            assert_eq!(announced(&text), (vec!["web", "mcp"], vec!["web_search", "mcp__a__b"]));
        }
        let single = announcement(&[], &[def("web_search")], &[], true);
        assert_eq!(announced(&single), (vec![], vec!["web_search"]));
        let none_runs = "[spidair] Bundles loaded: web. No tool of them can run on this machine.";
        assert_eq!(announced(none_runs), (vec!["web"], vec![]));
        assert_eq!(announced("Bundles loaded: web. "), (vec![], vec![]), "not a notice");
    }

    #[test]
    fn unknown_tool_lists_what_is_loaded() {
        assert!(unknown_tool("x", &[]).contains("no tool is loaded"));
        assert_eq!(
            unknown_tool("x", &["a".into(), "b".into()]),
            "\"x\" is not a loaded tool. Loaded tools: a, b."
        );
    }
}
