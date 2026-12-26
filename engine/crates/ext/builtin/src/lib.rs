//! Default-on native extensions. The engine enables these five unless config lists them in `disabled`; every
//! other extension stays off unless config enables it.
//!
//! This crate sits above `spidair-ext` and the ext crates, because those crates depend on `spidair-ext` and
//! `spidair-ext` cannot depend back on them.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

use serde_json::{Map, Value};
use spidair_ext::registry::Extension;

/// away's one-line prompt snippet for `afk` (`pi.registerTool`'s `promptSnippet`), so the system prompt names the tool
/// the way Node's does.
pub const AFK_PROMPT_SNIPPET: &str = ext_away::AFK_PROMPT_SNIPPET;
pub use ext_away::{AFK_INLINE_COMMAND, AWAY_ACTIVATION_ENTRY};

/// feedback's one-line prompt snippet for its tool, on the same rule.
pub const FEEDBACK_PROMPT_SNIPPET: &str = ext_feedback::PROMPT_SNIPPET;

/// The names of the native extensions that are on by default, in dispatch order.
pub const DEFAULT_ON: [&str; 5] = ["away", "thinking-guard", "loop-guard", "feedback", "herdr"];

/// The embedded manifest of one default-on extension. `id` is the extension's directory name and its `id` in the
/// manifest; `schema` is its `settings.schema.json`, if it has one.
#[derive(Debug, Clone, Copy)]
pub struct Source {
    /// The extension id (also the name [`DEFAULT_ON`] lists and `construct` matches).
    pub id: &'static str,
    /// The text of `extension.toml`.
    pub manifest: &'static str,
    /// The text of `settings.schema.json`, when the extension has user-facing settings.
    pub schema: Option<&'static str>,
}

/// The manifests of the default-on extensions, in [`DEFAULT_ON`] order. The files live beside each crate's
/// `Cargo.toml` (`crates/ext/<id>/extension.toml`).
pub const SOURCES: [Source; 5] = [
    Source {
        id: "away",
        manifest: include_str!("../../away/extension.toml"),
        schema: None,
    },
    Source {
        id: "thinking-guard",
        manifest: include_str!("../../thinking-guard/extension.toml"),
        schema: Some(include_str!("../../thinking-guard/settings.schema.json")),
    },
    Source {
        id: "loop-guard",
        manifest: include_str!("../../loop-guard/extension.toml"),
        schema: Some(include_str!("../../loop-guard/settings.schema.json")),
    },
    Source {
        id: "feedback",
        manifest: include_str!("../../feedback/extension.toml"),
        schema: None,
    },
    Source {
        id: "herdr",
        manifest: include_str!("../../herdr/extension.toml"),
        schema: None,
    },
];

/// Builds every default-on extension whose name is not in `disabled`, with the settings `saved` holds for it by its name, in [`DEFAULT_ON`] order, with each crate's
/// default constructor. Names in `disabled` that are not default-on are ignored here; see [`unknown_names`].
pub fn builtin_extensions(disabled: &[String], saved: &Value) -> Vec<Box<dyn Extension>> {
    DEFAULT_ON
        .iter()
        .filter(|name| !disabled.iter().any(|d| d == *name))
        .filter_map(|name| construct(name, saved.get(name).and_then(Value::as_object)))
        .collect()
}

/// The entries of `disabled` that name no default-on extension, in the order given. A typo in config shows up here
/// instead of silently leaving an extension on.
pub fn unknown_names(disabled: &[String]) -> Vec<String> {
    disabled
        .iter()
        .filter(|d| !DEFAULT_ON.contains(&d.as_str()))
        .cloned()
        .collect()
}

fn construct(name: &str, saved: Option<&Map<String, Value>>) -> Option<Box<dyn Extension>> {
    let none = Map::new();
    let saved = saved.unwrap_or(&none);
    Some(match name {
        "away" => Box::new(ext_away::PortedExt::new()),
        "thinking-guard" => Box::new(ext_thinking_guard::PortedExt::with_settings(saved)),
        "loop-guard" => Box::new(ext_loop_guard::PortedExt::with_settings(saved)),
        "feedback" => Box::new(ext_feedback::PortedExt::new()),
        "herdr" => Box::new(ext_herdr::PortedExt::new(
            |key| std::env::var(key).ok(),
            std::process::id(),
            Box::new(ext_herdr::wall_clock_ms),
        )),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn sources_are_in_default_order() {
        let ids: Vec<&str> = SOURCES.iter().map(|s| s.id).collect();
        assert_eq!(ids, DEFAULT_ON);
    }

    #[test]
    fn default_list_is_the_five() {
        assert_eq!(
            DEFAULT_ON,
            ["away", "thinking-guard", "loop-guard", "feedback", "herdr"]
        );
        let built = builtin_extensions(&[], &Value::Null);
        assert_eq!(built.len(), 5);
    }

    #[test]
    fn each_extension_name_matches_its_entry() {
        let built = builtin_extensions(&[], &Value::Null);
        let got: Vec<&str> = built.iter().map(|e| e.name()).collect();
        assert_eq!(got, DEFAULT_ON);
    }

    #[test]
    fn disabling_one_drops_only_that_one() {
        let built = builtin_extensions(&owned(&["loop-guard"]), &Value::Null);
        let got: Vec<&str> = built.iter().map(|e| e.name()).collect();
        assert_eq!(got, ["away", "thinking-guard", "feedback", "herdr"]);
    }

    #[test]
    fn disabling_all_builds_none() {
        let all = owned(&DEFAULT_ON);
        assert!(builtin_extensions(&all, &Value::Null).is_empty());
        assert_eq!(unknown_names(&all), Vec::<String>::new());
    }

    #[test]
    fn unknown_name_is_reported_not_ignored() {
        let disabled = owned(&["herdrr", "away", "subagents"]);
        assert_eq!(unknown_names(&disabled), ["herdrr", "subagents"]);
        let built = builtin_extensions(&disabled, &Value::Null);
        let got: Vec<&str> = built.iter().map(|e| e.name()).collect();
        assert_eq!(got, ["thinking-guard", "loop-guard", "feedback", "herdr"]);
    }

    /// Each extension is built with the settings saved under its own name.
    #[test]
    fn the_saved_settings_go_to_the_extension_they_name() {
        let handles_calls = |saved: &Value| {
            let built = builtin_extensions(&[], saved);
            let guard = built.iter().find(|ext| ext.name() == "loop-guard").expect("loop-guard");
            guard.handles(spidair_ext::event::EventName::ToolCall)
        };
        assert!(!handles_calls(&serde_json::json!({"loop-guard": {"enabled": false}})));
        assert!(handles_calls(&serde_json::json!({
            "loop-guard": {"enabled": true},
            "thinking-guard": {"enabled": false},
        })));
    }
}
