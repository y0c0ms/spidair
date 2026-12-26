//! Maps a `/models` payload to the model fields Pi takes (Node's `lib/discovery/openai-models.mjs`), and applies
//! scope and overrides (Node's `scoped`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use spidair_types::{Extra, InputModality, Model, ModelCost};

use super::catalog::{DiscoveryProvider, Scope};

/// Context window when the gateway reports none.
pub(super) const FALLBACK_CONTEXT: u64 = 128_000;
/// Output limit when the gateway reports none.
pub(super) const FALLBACK_OUTPUT: u64 = 16_384;
/// The wire API of discovered models (Node registers them with `openai-completions`).
pub(super) const API: &str = "openai-completions";

/// One model as the gateway describes it, in the cache's shape (Node's `DiscoveredModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Found {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) reasoning: bool,
    pub(super) input: Vec<InputModality>,
    pub(super) context_window: u64,
    pub(super) max_tokens: u64,
    #[serde(default)]
    pub(super) cost: ModelCost,
    /// The gateway's `capabilities.subagent`: absent means it said nothing, which counts as capable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) subagent: Option<bool>,
}

/// A positive finite number, rounded to a whole token count (Node keeps the fraction; Pi's limits are integers).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rounded and checked to be >= 1 before the cast"
)]
fn positive(value: Option<&Value>) -> Option<u64> {
    let n = value?.as_f64()?;
    let rounded = n.round();
    (n.is_finite() && n > 0.0 && rounded >= 1.0).then_some(rounded as u64)
}

/// One model of a `/models` entry (Node's `toModelConfig`); `None` for an entry without an id.
pub(super) fn to_found(entry: &Value) -> Option<Found> {
    let id = entry.get("id")?.as_str().filter(|s| !s.is_empty())?;
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let flag = |key: &str| entry.get("capabilities").and_then(|c| c.get(key)) == Some(&Value::Bool(true));
    let capability = |key: &str| {
        entry
            .get("capabilities")
            .and_then(|c| c.get(key))
            .and_then(Value::as_bool)
    };
    let image_input = entry
        .get("input_modalities")
        .and_then(Value::as_array)
        .is_some_and(|m| m.iter().any(|x| x.as_str() == Some("image")));
    let input = if flag("vision") || image_input {
        vec![InputModality::Text, InputModality::Image]
    } else {
        vec![InputModality::Text]
    };
    Some(Found {
        id: id.to_owned(),
        name: name.to_owned(),
        reasoning: flag("reasoning") || flag("thinking"),
        input,
        context_window: positive(entry.get("context_length"))
            .or_else(|| positive(entry.get("max_input_tokens")))
            .unwrap_or(FALLBACK_CONTEXT),
        max_tokens: positive(entry.get("max_output_tokens")).unwrap_or(FALLBACK_OUTPUT),
        cost: ModelCost::default(),
        subagent: capability("subagent"),
    })
}

/// All models of a `/models` payload (Node's `parseModels`): the first entry of each id wins. `None` when the
/// payload has no `data` array.
pub(super) fn parse_models(body: &Value) -> Option<Vec<Found>> {
    let data = body.get("data")?.as_array()?;
    let mut seen = HashSet::new();
    Some(
        data.iter()
            .filter_map(to_found)
            .filter(|f| seen.insert(f.id.clone()))
            .collect(),
    )
}

/// `found` with the fields of `over` replacing its own (shallow, as Node's spread). A field whose value does not make
/// a valid model is skipped, so one bad override never drops the others.
fn override_found(found: Found, over: &Map<String, Value>) -> Found {
    let Ok(Value::Object(mut merged)) = serde_json::to_value(&found) else {
        return found;
    };
    for (key, value) in over {
        let prior = merged.insert(key.clone(), value.clone());
        if serde_json::from_value::<Found>(Value::Object(merged.clone())).is_err() {
            match prior {
                Some(p) => merged.insert(key.clone(), p),
                None => merged.remove(key),
            };
        }
    }
    serde_json::from_value(Value::Object(merged)).unwrap_or(found)
}

/// The models of `provider` after scope and overrides, as the registry takes them.
pub(super) fn to_models(provider: &DiscoveryProvider, found: Vec<Found>) -> Vec<Model> {
    found
        .into_iter()
        .filter(|f| provider.scope == Scope::All || !f.id.contains('/') || provider.keep.contains(&f.id))
        .map(|f| {
            let f = match provider.overrides.get(&f.id) {
                Some(over) => override_found(f, over),
                None => f,
            };
            Model {
                id: f.id,
                name: f.name,
                api: API.to_owned(),
                provider: provider.name.clone(),
                base_url: provider.base_url.clone(),
                reasoning: f.reasoning,
                input: f.input,
                context_window: f.context_window,
                max_tokens: f.max_tokens,
                cost: f.cost,
                headers: None,
                thinking_level_map: None,
                compat: None,
                subagent: f.subagent,
                stale: false,
                extra: Extra::default(),
            }
        })
        .collect()
}
