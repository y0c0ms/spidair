//! The `set_swarm_mode` tool: the model switches this session between Simple (three layers) and Leads (four layers), as
//! Node's `subagents-tree` extension registers it. The tool does not store the mode: it hands `leadsMode` to the host
//! over a channel, and the host switches the session the way `/swarm` does (the TUI state, the stored mode, the notice).

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::mpsc::UnboundedSender;

/// The tool name the model calls (Node's `set_swarm_mode`).
pub const TOOL_NAME: &str = "set_swarm_mode";

/// Node's tool description, verbatim.
pub const DESCRIPTION: &str = "Switch subagent hierarchy mode for the current session: leadsMode=true enables 4-layer \
    Me->Manager->Leads->Devs; leadsMode=false switches to Simple 3-layer Me->Manager->Devs.";

/// Node's description of the `leadsMode` parameter, verbatim.
pub const LEADS_MODE_DESCRIPTION: &str = "True to enable Leads mode (4 layers), false for Simple mode (3 layers)";

/// The label of the Leads mode in the result text (Node's wording).
pub const LEADS_LABEL: &str = "Leads mode ON (4 layers: Me → Manager → Leads → Devs)";

/// The label of the Simple mode in the result text (Node's wording).
pub const SIMPLE_LABEL: &str = "Simple mode ON (3 layers: Me → Manager → Devs)";

/// The tool's result text for `leads` (Node's `Swarm mode set for this session: ${label}.`).
pub fn result_text(leads: bool) -> String {
    let label = if leads { LEADS_LABEL } else { SIMPLE_LABEL };
    format!("Swarm mode set for this session: {label}.")
}

/// Node's `SWARM_MODE_HINT` (`subagents-tree/index.ts`), verbatim: the prompt section that tells the model the mode
/// can be switched and that a switch the user did not ask for is confirmed first. Without it the tool is offered but
/// nothing says when to use it, so a model asked to "work with leads" does not know it can turn leads on.
pub const SWARM_MODE_HINT: &str = "Subagent topology for this session is configurable via set_swarm_mode (leadsMode: \
    false = Simple 3-layer Me->Manager->Devs; true = Leads 4-layer Me->Manager->Leads->Devs). If the user asks to work \
    with leads while leadsMode is off, ask to confirm enabling Leads mode for this session via ask_user_question before \
    calling set_swarm_mode; when leads are no longer needed and the user wants to simplify, switch leadsMode back to \
    false.";

/// The `swarm` prompt section: [`SWARM_MODE_HINT`] and the mode the session started with, as Node's
/// `options.sections.swarm` (`SWARM_MODE_HINT` then `Current session swarm mode: ...`).
pub fn prompt_section(leads: bool) -> String {
    let mode = if leads {
        "Leads ON (4 layers)"
    } else {
        "Simple (3 layers, no leads)"
    };
    format!("{SWARM_MODE_HINT}\nCurrent session swarm mode: {mode}.")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwarmArgs {
    leads_mode: bool,
}

/// `set_swarm_mode`: sends the requested `leadsMode` to `switch`, the host's side of the switch.
pub struct SetSwarmModeTool {
    switch: UnboundedSender<bool>,
}

impl SetSwarmModeTool {
    /// The tool, switching the session through `switch` (`true` for Leads).
    pub fn new(switch: UnboundedSender<bool>) -> Self {
        Self { switch }
    }
}

impl Tool for SetSwarmModeTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "leadsMode": {"type": "boolean", "description": LEADS_MODE_DESCRIPTION}
                },
                "required": ["leadsMode"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let out = match serde_json::from_value::<SwarmArgs>(args) {
            Err(e) => ToolOutput::error(format!("bad arguments: {e}")),
            Ok(a) => match self.switch.send(a.leads_mode) {
                Ok(()) => ToolOutput::text(result_text(a.leads_mode)).with_details(json!({"leadsMode": a.leads_mode})),
                Err(_) => ToolOutput::error("Swarm mode not changed: this session is closed."),
            },
        };
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(out))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::blocks_text;
    use tokio::sync::mpsc::unbounded_channel;

    /// The finished result of a call.
    fn done(outcome: ToolOutcome) -> ToolOutput {
        let ToolOutcome::Done(out) = outcome else {
            panic!("a finished result")
        };
        out
    }

    /// The text of a result.
    fn text(out: &ToolOutput) -> String {
        blocks_text(&out.content)
    }

    /// Node's registered schema, as JSON: a `TypeBox` object with one boolean property.
    fn node_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "leadsMode": {
                    "type": "boolean",
                    "description": "True to enable Leads mode (4 layers), false for Simple mode (3 layers)"
                }
            },
            "required": ["leadsMode"]
        })
    }

    #[test]
    fn definition_is_node_s_name_description_and_schema() {
        let (tx, _rx) = unbounded_channel();
        let def = SetSwarmModeTool::new(tx).definition();
        assert_eq!(def.name, "set_swarm_mode");
        assert_eq!(
            def.description,
            "Switch subagent hierarchy mode for the current session: leadsMode=true enables 4-layer \
             Me->Manager->Leads->Devs; leadsMode=false switches to Simple 3-layer Me->Manager->Devs."
        );
        assert_eq!(def.parameters, node_schema());
    }

    #[tokio::test]
    async fn sends_the_mode_and_answers_with_node_s_result_text() {
        let (tx, mut rx) = unbounded_channel();
        let tool = SetSwarmModeTool::new(tx);
        let ctx = ToolContext::default();
        let out = tool
            .execute("c1".into(), json!({"leadsMode": true}), ctx.clone())
            .await
            .unwrap();
        assert_eq!(rx.try_recv(), Ok(true));
        let ToolOutcome::Done(out) = out else {
            panic!("a finished result")
        };
        assert!(!out.is_error);
        assert_eq!(
            text(&out),
            "Swarm mode set for this session: Leads mode ON (4 layers: Me → Manager → Leads → Devs)."
        );

        let out = tool
            .execute("c2".into(), json!({"leadsMode": false}), ctx)
            .await
            .unwrap();
        assert_eq!(rx.try_recv(), Ok(false));
        let ToolOutcome::Done(out) = out else {
            panic!("a finished result")
        };
        assert_eq!(
            text(&out),
            "Swarm mode set for this session: Simple mode ON (3 layers: Me → Manager → Devs)."
        );
    }

    #[tokio::test]
    async fn a_missing_or_non_boolean_mode_is_an_error_and_switches_nothing() {
        let (tx, mut rx) = unbounded_channel();
        let tool = SetSwarmModeTool::new(tx);
        let ctx = ToolContext::default();
        for args in [json!({}), json!({"leadsMode": "yes"}), json!({"leads": true})] {
            let out = done(tool.execute("c".into(), args, ctx.clone()).await.unwrap());
            assert!(out.is_error, "an error result");
            assert!(text(&out).starts_with("bad arguments: "), "{}", text(&out));
        }
        assert!(rx.try_recv().is_err(), "nothing was sent");
    }

    /// Node's `SWARM_MODE_HINT` is the text in `subagents-tree/index.ts`, character for character (a dropped word
    /// here is a model that no longer knows it must confirm a leads switch before making it).
    #[test]
    fn the_prompt_section_is_node_s_hint_and_the_current_mode() {
        assert_eq!(
            SWARM_MODE_HINT,
            "Subagent topology for this session is configurable via set_swarm_mode (leadsMode: false = Simple \
             3-layer Me->Manager->Devs; true = Leads 4-layer Me->Manager->Leads->Devs). If the user asks to work with \
             leads while leadsMode is off, ask to confirm enabling Leads mode for this session via \
             ask_user_question before calling set_swarm_mode; when leads are no longer needed and the user wants to \
             simplify, switch leadsMode back to false."
        );
        assert_eq!(
            prompt_section(false),
            format!("{SWARM_MODE_HINT}\nCurrent session swarm mode: Simple (3 layers, no leads).")
        );
        assert_eq!(
            prompt_section(true),
            format!("{SWARM_MODE_HINT}\nCurrent session swarm mode: Leads ON (4 layers).")
        );
    }

    #[tokio::test]
    async fn a_closed_session_says_the_mode_did_not_change() {
        let (tx, rx) = unbounded_channel();
        drop(rx);
        let tool = SetSwarmModeTool::new(tx);
        let ctx = ToolContext::default();
        let ToolOutcome::Done(out) = tool.execute("c".into(), json!({"leadsMode": true}), ctx).await.unwrap() else {
            panic!("a finished result")
        };
        assert!(out.is_error);
        assert_eq!(text(&out), "Swarm mode not changed: this session is closed.");
    }
}
