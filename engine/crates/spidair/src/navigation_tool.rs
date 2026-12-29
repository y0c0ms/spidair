//! The `open_view` tool (VM-66, VM-67): the model opens or switches to a side view by its name. It rides the lazy
//! `ui-navigation` bundle, and only the interactive TUI registers it (as `restart_engine` does), so a print or rpc process
//! has no bundle to load. The app resolves the name (`spidair_tui::app::view_names`); an unknown name changes nothing
//! and the answer lists the names.

use serde_json::{Value, json};
use spidair_tui::app::UiRequest;
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The tool name the model calls.
pub(crate) const TOOL_NAME: &str = "open_view";

/// The tool: its requests go to the app over `ui`, and its answer is the app's reply.
pub(crate) struct OpenViewTool {
    ui: UnboundedSender<UiRequest>,
}

impl OpenViewTool {
    /// The tool, sending its requests to the app over `ui`.
    pub(crate) fn new(ui: UnboundedSender<UiRequest>) -> Self {
        Self { ui }
    }
}

impl Tool for OpenViewTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: "Open or switch to a side view by name. The views are Agents, Diagrams, Files, Git, Notes, Todo, \
                Jobs, Board and Settings, and Browser when its tab is on. An unknown name returns the list of names and \
                changes nothing."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {"view": {"type": "string", "description": "the view's name, as the side bar shows it"}},
                "required": ["view"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let ui = self.ui.clone();
        Box::pin(async move {
            let name = args["view"].as_str().unwrap_or_default().to_owned();
            let (reply, answer) = oneshot::channel();
            if ui
                .send(UiRequest::OpenView {
                    name,
                    by_operator: false,
                    reply,
                })
                .is_err()
            {
                return Ok(ToolOutcome::Done(ToolOutput::error("the side panel is not on screen")));
            }
            let text = answer
                .await
                .unwrap_or_else(|_| "the side panel did not answer".to_owned());
            Ok(ToolOutcome::Done(ToolOutput::text(text)))
        })
    }
}
