//! A fake dormant tool for the behaviour tests: records its arguments and answers with its name and arguments.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

/// A fake tool: its definition and the arguments of its calls.
pub(crate) struct Fake {
    /// Tool name.
    pub(crate) name: &'static str,
    /// Tool description.
    pub(crate) description: &'static str,
    /// JSON Schema of the arguments.
    pub(crate) schema: Value,
    /// Arguments of the calls so far.
    pub(crate) calls: Arc<Mutex<Vec<Value>>>,
    /// The reason the tool reports itself unavailable with, if it does.
    pub(crate) unavailable: Option<&'static str>,
}

impl Fake {
    /// A fake tool `name` with `description` and a schema that requires a string `query`.
    pub(crate) fn arc(name: &'static str, description: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self::named(name, description))
    }

    /// A fake tool that cannot run here (`reason` is what it reports).
    pub(crate) fn unavailable(name: &'static str, description: &'static str, reason: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self {
            unavailable: Some(reason),
            ..Self::named(name, description)
        })
    }

    /// The fields of a fake tool, without the call log.
    fn named(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            schema: json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"],
                "additionalProperties": false,
            }),
            calls: Arc::new(Mutex::new(Vec::new())),
            unavailable: None,
        }
    }
}

impl Tool for Fake {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.name.into(),
            description: self.description.into(),
            parameters: self.schema.clone(),
            ..Default::default()
        }
    }

    fn unavailable(&self) -> Option<String> {
        self.unavailable.map(str::to_owned)
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let answer = format!("{} ran with {args}", self.name);
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(args);
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(ToolOutput::text(answer)))))
    }
}

/// The names of `tools`, in order.
pub(crate) fn names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|tool| tool.definition().name).collect()
}

/// Runs the tool named `name` from `tools` with `args`, and returns its text.
pub(crate) async fn call(tools: &[Arc<dyn Tool>], name: &str, args: Value) -> (bool, String) {
    let tool = tools
        .iter()
        .find(|tool| tool.definition().name == name)
        .unwrap_or_else(|| panic!("{name} is not declared"));
    match tool.execute("call-1".into(), args, ToolContext::default()).await {
        Ok(ToolOutcome::Done(output)) => {
            let text = output
                .content
                .iter()
                .filter_map(|b| b.as_text().map(str::to_owned))
                .collect();
            (output.is_error, text)
        }
        other => panic!("unexpected outcome {other:?}"),
    }
}
