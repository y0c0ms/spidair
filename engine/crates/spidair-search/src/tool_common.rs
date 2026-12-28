//! What the three search tools share: argument parsing, the `<tool>: ...` error text, tool definitions, the mode
//! names in the search log, and the immediate `execute` of the tools that answer without waiting.

use std::fmt::{Debug, Display};

use serde::de::DeserializeOwned;
use serde_json::Value;
use spidair_types::{BoxFuture, Result, ToolDef, ToolOutcome, ToolOutput};

/// Parses a tool's arguments; bad ones are an error result that names the tool.
pub(crate) fn parse_args<T: DeserializeOwned>(tool: &str, args: Value) -> std::result::Result<T, ToolOutput> {
    serde_json::from_value(args).map_err(|e| error(tool, format!("bad arguments: {e}")))
}

/// An error result whose text starts with `<tool>: `.
pub(crate) fn error(tool: &str, text: impl Display) -> ToolOutput {
    ToolOutput::error(format!("{tool}: {text}"))
}

/// The definition the model sees: a name, a description and the JSON Schema of the arguments.
pub(crate) fn def(name: &str, description: &str, parameters: Value) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        parameters,
        ..Default::default()
    }
}

/// A mode as the log names it (`web`, `answer`, `readable`, ...).
pub(crate) fn mode_name(mode: impl Debug) -> String {
    format!("{mode:?}").to_lowercase()
}

/// The `execute` of a tool that has its outcome at once.
pub(crate) fn ready(outcome: ToolOutcome) -> BoxFuture<'static, Result<ToolOutcome>> {
    Box::pin(std::future::ready(Ok(outcome)))
}
