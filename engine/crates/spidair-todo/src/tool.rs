//! The `todo` tool: the model's schema and the result text (Node `index.ts`, the `execute` of the tool).

use serde::Serialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::list::{Action, TodoParams, TodoState};
use crate::store::TodoStore;

/// The name the model calls.
pub const TOOL_NAME: &str = "todo";

const DESCRIPTION: &str = "Keep a visible task list for multi-step work. Call set once with every step when you start, \
mark one item in_progress while you work on it, and done as soon as it is finished. The user sees the list above the \
prompt.";

const STATUSES: [&str; 4] = ["pending", "in_progress", "done", "blocked"];

/// The tool, holding the list it edits.
#[derive(Debug, Clone, Default)]
pub struct TodoTool {
    store: TodoStore,
}

/// The `details` of a result: the list after the call, the action and the error (Node's `details`).
#[derive(Serialize)]
struct Details<'a> {
    state: &'a TodoState,
    action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

impl TodoTool {
    /// A tool editing `store`.
    pub fn new(store: TodoStore) -> Self {
        Self { store }
    }

    /// The list this tool edits (the widget and the session share it).
    pub fn store(&self) -> &TodoStore {
        &self.store
    }

    /// Runs one call: bad arguments and failed actions are error results the model reads, not engine errors.
    fn run(&self, args: Value) -> ToolOutput {
        let params: TodoParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(format!("Error: invalid todo arguments: {e}")),
        };
        let action = params.action;
        let applied = self.store.apply(&params);
        // A change reports the item that changed and the progress, not the whole list again: the model wrote the list
        // and every call that echoed it re-sent the same items. `list` is how the list is asked for.
        let text = if applied.error.is_some() || action == Action::List {
            applied.message.clone()
        } else {
            let changed = changed_item(&applied.state, &params);
            match (changed, applied.state.progress()) {
                (Some(item), Some(progress)) => format!("{}\n{item}\n{progress}.", applied.message),
                (None, Some(progress)) => format!("{}\n{progress}.", applied.message),
                (_, None) => format!("{}\nThe list is empty.", applied.message),
            }
        };
        let details = Details {
            state: &applied.state,
            action,
            error: applied.error.as_deref(),
        };
        let details = serde_json::to_value(details).unwrap_or(Value::Null);
        let out = if applied.error.is_some() {
            ToolOutput::error(text)
        } else {
            ToolOutput::text(text)
        };
        out.with_details(details)
    }
}

impl Tool for TodoTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: schema(),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(self.run(args)))))
    }
}

/// The JSON Schema of the arguments (Node's `TypeBox` `Params`).
fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["set", "add", "update", "remove", "clear", "list"],
                "description": "set: replace the whole list (use first, with every step). add/update/remove: one item by id. clear: empty it."
            },
            "items": {
                "type": "array",
                "description": "For set: the full ordered list.",
                "items": {
                    "type": "object",
                    "properties": {
                        "text": {"type": "string"},
                        "status": {"type": "string", "enum": STATUSES}
                    },
                    "required": ["text"]
                }
            },
            "id": {"type": "number", "description": "Item id for update/remove (1-based, as numbered in the list)."},
            "text": {"type": "string", "description": "Item text for add, or new text for update."},
            "status": {"type": "string", "enum": STATUSES, "description": "New status for add/update."}
        },
        "required": ["action"]
    })
}

/// The line of the item `params` changed: the one `update` names, or the one `add` appended. A `set`, `remove` or
/// `clear` changes no single item (the item a `remove` dropped is gone from the state).
fn changed_item(state: &TodoState, params: &TodoParams) -> Option<String> {
    let item = match params.action {
        Action::Add => state.items.last(),
        Action::Update => state.items.iter().find(|item| Some(item.id) == params.id),
        _ => None,
    }?;
    Some(item.line())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_types::ContentBlock;

    use super::*;
    use crate::list::{TodoState, TodoStatus};
    use crate::store::rebuild;

    async fn call(tool: &TodoTool, args: Value) -> ToolOutput {
        match tool.execute("c".into(), args, ToolContext::default()).await {
            Ok(ToolOutcome::Done(out)) => out,
            other => panic!("expected a done result, got {other:?}"),
        }
    }

    fn text_of(out: &ToolOutput) -> String {
        match out.content.first() {
            Some(ContentBlock::Text(t)) => t.text.clone(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn definition_names_the_tool_and_its_actions() {
        let def = TodoTool::default().definition();
        assert_eq!(def.name, "todo");
        assert!(def.description.starts_with("Keep a visible task list"));
        assert_eq!(def.parameters["required"], json!(["action"]));
        assert_eq!(
            def.parameters["properties"]["action"]["enum"],
            json!(["set", "add", "update", "remove", "clear", "list"])
        );
        assert_eq!(
            def.parameters["properties"]["items"]["items"]["required"],
            json!(["text"])
        );
    }

    #[tokio::test]
    async fn set_then_progress_returns_the_list() {
        let tool = TodoTool::default();
        let out = call(
            &tool,
            json!({"action": "set", "items": [{"text": "ship it", "status": "in_progress"}, {"text": "rest"}]}),
        )
        .await;
        assert!(!out.is_error);
        assert_eq!(text_of(&out), "Set 2 todos.\n0/2 done.");
        let out = call(&tool, json!({"action": "update", "id": 1, "status": "done"})).await;
        assert_eq!(text_of(&out), "#1 done.\n[x] #1 ship it\n1/2 done.");
        let details = out.details.unwrap_or_default();
        assert_eq!(details["action"], "update");
        assert_eq!(details["state"]["nextId"], 3);
        assert!(details.get("error").is_none());
        assert_eq!(tool.store().snapshot().items[0].status, TodoStatus::Done);
    }

    #[tokio::test]
    async fn list_text_is_the_message_only() {
        let tool = TodoTool::default();
        assert_eq!(text_of(&call(&tool, json!({"action": "list"})).await), "No todos.");
        call(&tool, json!({"action": "add", "text": "a"})).await;
        assert_eq!(
            text_of(&call(&tool, json!({"action": "list"})).await),
            "[ ] #1 a",
            "`list` still shows the whole list"
        );
        // A change reports the progress only, not the list again.
        assert_eq!(
            text_of(&call(&tool, json!({"action": "add", "text": "b"})).await),
            "Added #2.\n[ ] #2 b\n0/2 done."
        );
    }

    #[tokio::test]
    async fn failures_are_error_results_with_the_unchanged_state() {
        let tool = TodoTool::default();
        call(&tool, json!({"action": "add", "text": "a"})).await;
        let out = call(&tool, json!({"action": "remove", "id": 9})).await;
        assert!(out.is_error);
        assert_eq!(text_of(&out), "Error: #9 not found");
        let details = out.details.unwrap_or_default();
        assert_eq!(details["error"], "#9 not found");
        assert_eq!(details["state"]["items"].as_array().map(Vec::len), Some(1));
        let bad = call(&tool, json!({"action": "explode"})).await;
        assert!(bad.is_error);
        assert!(text_of(&bad).starts_with("Error: invalid todo arguments"));
    }

    #[tokio::test]
    async fn clear_empties_the_shared_list() {
        let tool = TodoTool::default();
        call(&tool, json!({"action": "add", "text": "a"})).await;
        let out = call(&tool, json!({"action": "clear"})).await;
        assert_eq!(text_of(&out), "Cleared the list.\nThe list is empty.");
        assert_eq!(tool.store().snapshot(), TodoState::default());
    }

    #[tokio::test]
    async fn a_restored_store_continues_the_numbering() {
        let saved = {
            let tool = TodoTool::default();
            call(&tool, json!({"action": "add", "text": "a"})).await;
            json!({"state": tool.store().snapshot()})
        };
        let tool = TodoTool::new(TodoStore::new(rebuild([&saved])));
        assert_eq!(
            text_of(&call(&tool, json!({"action": "add", "text": "b"})).await),
            "Added #2.\n[ ] #2 b\n0/2 done."
        );
    }
}
