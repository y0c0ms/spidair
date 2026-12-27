//! The `usage` tool: the provider usage report (the same text `/usage` shows) handed to the model, so it can see
//! the quota windows and reset times before planning work or scheduled agents. The `/usage` view itself stays the
//! user's: the tool never opens a dialog or changes the view.

use std::sync::Arc;
use std::time::SystemTime;

use serde_json::Value;
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use spidair_usage::{UsageService, format_report};

/// Name of the built-in tool.
pub(crate) const TOOL_NAME: &str = "usage";

const DESCRIPTION: &str = "Show the connected providers' usage quotas and balances — the same report as the user's \
    /usage view (5h/7d windows, utilisation, reset times). Call it before planning or scheduling long work or \
    agents, to avoid starting on an exhausted window. Relay the report to the user: say the windows, percentages \
    and reset times it gives. The /usage view itself is shown to the user only; this tool does not open it.";

/// The `usage` tool over the session's usage service.
pub(crate) struct UsageTool {
    service: Arc<UsageService>,
}

impl UsageTool {
    pub(crate) fn new(service: Arc<UsageService>) -> Self {
        Self { service }
    }
}

impl Tool for UsageTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {}
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let results = self.service.report().await;
            let report = format_report(&results, SystemTime::now());
            let out = ToolOutput::text(format!(
                "{report}\n\n(Tell the user this report as /usage shows it — percentages and reset times. \
                 The /usage view remains the user's.)"
            ));
            Ok(ToolOutcome::Done(out))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::blocks_text;

    #[test]
    fn definition_names_the_tool_and_tells_the_model_to_relay_the_report() {
        let dir = tempfile::tempdir().expect("temp dir");
        let service = Arc::new(UsageService::new(
            reqwest::Client::new(),
            dir.path().join("auth.json"),
            None,
        ));
        let tool = UsageTool::new(service);
        let def = tool.definition();
        assert_eq!(def.name, TOOL_NAME);
        assert!(def.description.contains("/usage"));
        assert!(def.description.contains("Relay the report to the user"));
    }

    #[tokio::test]
    async fn reports_no_providers_without_network_and_keeps_the_user_instruction() {
        let dir = tempfile::tempdir().expect("temp dir");
        let service = Arc::new(UsageService::new(
            reqwest::Client::new(),
            dir.path().join("auth.json"),
            None,
        ));
        let tool = UsageTool::new(service);
        let outcome = tool
            .execute("c".into(), Value::Null, ToolContext::default())
            .await
            .expect("engine ok");
        let ToolOutcome::Done(out) = outcome else {
            panic!("finished result");
        };
        let text = blocks_text(&out.content);
        assert!(text.contains("no connected providers"), "{text}");
        assert!(text.contains("Tell the user this report"), "{text}");
    }
}
