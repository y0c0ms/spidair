//! Models and thinking levels: `set_model`, `get_available_models`, and the three thinking-level commands.
//!
//! The thinking-level rules are Pi's (`@earendil-works/pi-ai` `getSupportedThinkingLevels` and `clampThinkingLevel`):
//! a non-reasoning model has only `off`; `xhigh` and `max` are offered only when the model's `thinkingLevelMap`
//! names them; a level mapped to `null` is unsupported; a requested level the model lacks is clamped upwards,
//! then downwards.

use serde_json::json;
use spidair_types::{Model, ThinkingLevel};

use spidair_agent::Agent;

use super::{Context, Host, to_json};

/// `set_model`: switches to a model of the host's catalogue, with the provider that serves it (Pi's `setModel`).
///
/// Pi's order (`core/agent-session.js`, `setModel`): the provider must be buildable (else the failure is answered and
/// nothing changes); the switch is recorded in the session (`model_change`, and `thinking_level_change` when the
/// clamped level differs); then the provider and the model are set together and the thinking level is clamped to the
/// new model (Pi's `setThinkingLevel`). A failed record also leaves the agent as it was.
pub(crate) async fn set_model(cx: &Context, id: Option<&str>, provider: &str, model_id: &str) {
    let found = cx
        .host
        .available_models()
        .into_iter()
        .find(|m| m.provider == provider && m.id == model_id);
    let Some(model) = found else {
        return cx.fail(id, "set_model", &format!("Model not found: {provider}/{model_id}"));
    };
    let built = match cx.host.provider_for(&model) {
        Ok(built) => built,
        Err(message) => return cx.fail(id, "set_model", &message),
    };
    let before = cx.agent.config().thinking;
    let thinking = clamp(&model, before);
    let changed = (thinking != before).then_some(thinking);
    if let Err(message) = cx.host.record_model(&model.provider, &model.id, changed).await {
        return cx.fail(id, "set_model", &message);
    }
    cx.agent.set_selection(built, model.clone());
    cx.agent.set_thinking(thinking);
    cx.ok(id, "set_model", Some(to_json(&model)));
}

/// Switches `agent` to the model `provider/model_id` of the host's catalogue, as `set_model` does, for the RPC protocol
/// and the interactive mode alike. Returns the model, or the message the failure is reported with.
///
/// The provider comes first: if the host cannot build it (no credentials), the failure is returned and the agent keeps
/// its model and provider. Otherwise the agent gets the provider and the model together (`set_selection`), so a request
/// never sees the new provider with the old model id, or the reverse.
pub fn switch_model(agent: &Agent, host: &dyn Host, provider: &str, model_id: &str) -> Result<Model, String> {
    let found = host
        .available_models()
        .into_iter()
        .find(|m| m.provider == provider && m.id == model_id);
    let Some(model) = found else {
        return Err(format!("Model not found: {provider}/{model_id}"));
    };
    let built = host.provider_for(&model)?;
    agent.set_selection(built, model.clone());
    Ok(model)
}

/// `get_available_models`: the host's catalogue.
pub(crate) fn available_models(cx: &Context, id: Option<&str>) {
    let models = cx.host.available_models();
    cx.ok(id, "get_available_models", Some(json!({"models": to_json(&models)})));
}

/// `set_thinking_level`: the level is clamped to what the current model supports (Pi's `setThinkingLevel`).
pub(crate) async fn set_thinking_level(cx: &Context, id: Option<&str>, level: ThinkingLevel) {
    let level = clamp(&cx.agent.config().model, level);
    match apply_thinking(cx, level).await {
        Ok(()) => cx.ok(id, "set_thinking_level", None),
        Err(message) => cx.fail(id, "set_thinking_level", &message),
    }
}

/// Sets the thinking level, recording the change in the session when the level differs (Pi appends the entry only on
/// a change). A failed record leaves the level as it was.
async fn apply_thinking(cx: &Context, level: ThinkingLevel) -> Result<(), String> {
    if level != cx.agent.config().thinking {
        cx.host.record_thinking(level).await?;
    }
    cx.agent.set_thinking(level);
    Ok(())
}

/// Sets `agent`'s thinking level, clamped to what its model supports (Pi's `setThinkingLevel`). Returns the level set.
/// Shared by the RPC protocol and the interactive mode.
pub fn set_thinking(agent: &Agent, level: ThinkingLevel) -> ThinkingLevel {
    let level = clamp(&agent.config().model, level);
    agent.set_thinking(level);
    level
}

/// `get_available_thinking_levels`: the levels of the current model, lowest first.
pub(crate) fn available_thinking_levels(cx: &Context, id: Option<&str>) {
    let levels: Vec<&str> = supported_thinking_levels(&cx.agent.config().model)
        .iter()
        .map(|l| l.as_str())
        .collect();
    cx.ok(id, "get_available_thinking_levels", Some(json!({"levels": levels})));
}

/// `cycle_thinking_level`: the next supported level, wrapping around. `null` when the model has no choice to make.
pub(crate) async fn cycle_thinking_level(cx: &Context, id: Option<&str>) {
    let cfg = cx.agent.config();
    let levels = supported_thinking_levels(&cfg.model);
    if levels.len() <= 1 {
        return cx.ok(id, "cycle_thinking_level", Some(serde_json::Value::Null));
    }
    let current = levels.iter().position(|l| *l == cfg.thinking);
    let next = levels[current.map_or(0, |i| (i + 1) % levels.len())];
    match apply_thinking(cx, next).await {
        Ok(()) => cx.ok(id, "cycle_thinking_level", Some(json!({"level": next.as_str()}))),
        Err(message) => cx.fail(id, "cycle_thinking_level", &message),
    }
}

pub use spidair_types::supported_thinking_levels;

/// `level` if `model` supports it; else the nearest supported level above it, then below it (Pi's
/// `clampThinkingLevel`).
pub(crate) fn clamp(model: &Model, level: ThinkingLevel) -> ThinkingLevel {
    let available = supported_thinking_levels(model);
    if available.contains(&level) {
        return level;
    }
    let all = ThinkingLevel::ALL;
    let Some(index) = all.iter().position(|l| *l == level) else {
        return available.first().copied().unwrap_or(ThinkingLevel::Off);
    };
    all[index..]
        .iter()
        .chain(all[..index].iter().rev())
        .find(|l| available.contains(l))
        .copied()
        .unwrap_or(ThinkingLevel::Off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn reasoner(map: &[(&str, Option<&str>)]) -> Model {
        let map: BTreeMap<String, Option<String>> = map
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned)))
            .collect();
        Model {
            reasoning: true,
            thinking_level_map: Some(map),
            ..Model::default()
        }
    }

    #[test]
    fn non_reasoning_models_only_have_off() {
        assert_eq!(supported_thinking_levels(&Model::default()), vec![ThinkingLevel::Off]);
        assert_eq!(clamp(&Model::default(), ThinkingLevel::High), ThinkingLevel::Off);
    }

    #[test]
    fn xhigh_and_max_need_an_explicit_map_entry() {
        let plain = Model {
            reasoning: true,
            ..Model::default()
        };
        assert_eq!(supported_thinking_levels(&plain).len(), 5);
        let mapped = reasoner(&[("xhigh", Some("x"))]);
        let levels = supported_thinking_levels(&mapped);
        assert!(levels.contains(&ThinkingLevel::Xhigh));
        assert!(!levels.contains(&ThinkingLevel::Max));
    }

    #[test]
    fn null_mapping_removes_a_level_and_clamp_moves_to_the_nearest() {
        let model = reasoner(&[("high", None)]);
        assert!(!supported_thinking_levels(&model).contains(&ThinkingLevel::High));
        assert_eq!(clamp(&model, ThinkingLevel::High), ThinkingLevel::Medium);
        assert_eq!(clamp(&model, ThinkingLevel::Max), ThinkingLevel::Medium);
    }
}
