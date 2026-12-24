//! Dormant tool bundles in the agent (spidair-lazy, Node `extensions/lazy-tools`): the tools a request declares
//! beyond the config's, the announcement of the tools a prompt loaded, and the declaration reset at compaction.
//!
//! Every function does nothing when [`crate::AgentConfig::lazy_tools`] is `None`, so an agent without a registry
//! behaves as before.
//!
//! Native or dispatcher mode: the registry declares loaded tools at once only for a native model, which is the
//! Node rule `usesNativeToolChanges`: `anthropic-messages` with compat `supportsMidConvoSystemMessages` and
//! `supportsMidConvoToolChanges` both true. Every other model is in dispatcher mode (the safe default): loaded tools
//! are called through `use_tool` and declared from the first compaction on.
//!
//! In native mode the declared list grows but the request on the wire does not: the provider keeps the tool list its
//! first request sent and sends a tool loaded later as a `tool_addition` block of the conversation
//! (`spidair-provider`'s `native_tools`), so a load never reprocesses the cached prompt (docs/CACHE-BUSTS.md H1).

use std::sync::Arc;

use serde_json::Value;
use spidair_types::{CustomMessage, Extra, Message, Model, Tool, UserContent, ids};

use crate::config::AgentConfig;

/// `customType` of the hidden message that tells the model which tools a prompt loaded.
pub const LAZY_TOOLS_TYPE: &str = "lazy_tools";

/// True when `model` declares tools mid-conversation (see the module doc).
pub(crate) fn native(model: &Model) -> bool {
    let flag = |key: &str| model.compat.as_ref().and_then(|c| c.get(key)).and_then(Value::as_bool) == Some(true);
    model.api == "anthropic-messages" && flag("supportsMidConvoSystemMessages") && flag("supportsMidConvoToolChanges")
}

/// True when a model declares tools mid-conversation (see [`native`]): the only models a resumed session's tool changes
/// apply to.
pub fn declares_mid_conversation(model: &Model) -> bool {
    native(model)
}

/// The dormant tools the registry declares for the next request (empty without a registry).
pub(crate) fn declared(cfg: &AgentConfig) -> Vec<Arc<dyn Tool>> {
    cfg.lazy_tools
        .as_ref()
        .map_or_else(Vec::new, |registry| registry.declared_tools(native(&cfg.model)))
}

/// Loads the bundles that `text` names and returns the hidden message announcing the newly loaded tools, if any.
fn on_prompt(cfg: &AgentConfig, text: &str) -> Option<Message> {
    let registry = cfg.lazy_tools.as_ref()?;
    // The notice says how to call the tools, so the registry must know the mode before it writes one: it learned it only
    // from declared_tools, which runs after this, so a first prompt that loaded bundles told a native model to call them
    // through use_tool, a tool it does not have.
    registry.set_native(native(&cfg.model));
    let announcement = registry.on_prompt(text)?;
    Some(Message::Custom(CustomMessage {
        custom_type: LAZY_TOOLS_TYPE.to_owned(),
        content: UserContent::Text(announcement),
        display: false,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    }))
}

/// `messages` as they join the conversation: each prompt that names dormant bundles loads them now and is followed by the
/// announcement. Loaded when it is delivered, not when it is typed: the tools are declared in the request that has the prompt,
/// where a resumed process finds the load in the file, and a queued prompt the user takes back loads nothing.
pub(crate) fn announced(cfg: &AgentConfig, messages: Vec<Message>) -> Vec<Message> {
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let notice = match &message {
            Message::User(user) => on_prompt(cfg, &user.content.text()),
            _ => None,
        };
        out.push(message);
        out.extend(notice);
    }
    out
}

/// The registry's declaration rule after a compaction: loaded tools are declared from the next request.
pub(crate) fn on_compaction(cfg: &AgentConfig) {
    if let Some(registry) = &cfg.lazy_tools {
        registry.on_compaction();
    }
}
