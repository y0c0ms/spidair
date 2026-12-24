//! The helpers the prompt-cache gates share (`cache_gate`, `cache_replay`): a dormant tool and its bundle, the user and notice
//! messages a scripted session sends, and the scripted tool call.

use std::sync::Arc;

use serde_json::{Value, json};
use spidair_lazy::Bundle;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{
    BoxFuture, CustomMessage, Extra, Message, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserContent,
    UserMessage, ids,
};

struct Dormant(&'static str);

impl Tool for Dormant {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.0.into(),
            description: format!("dormant {}", self.0),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let answer = format!("ran {}", self.0);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(answer))) })
    }
}

pub(crate) fn bundle(id: &str, tool: &'static str) -> Bundle {
    Bundle::new(id, &[], vec![Arc::new(Dormant(tool)) as Arc<dyn Tool>])
}

pub(crate) fn user(text: &str) -> Message {
    UserMessage::new(text).into()
}

pub(crate) fn notice(text: &str) -> Message {
    Message::Custom(CustomMessage {
        custom_type: "notice".into(),
        content: UserContent::Text(text.to_owned()),
        display: false,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    })
}

pub(crate) fn tool_use(id: &str, name: &str, input: Value, then: &str) -> Reply {
    Reply::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        then_text: then.into(),
    }
}
