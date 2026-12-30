//! models.dev entries merged into a catalogue: what a new model inherits, price tiers, and which entries are no chat
//! models.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]

use std::collections::BTreeSet;

use serde_json::{Value, json};
use spidair_models::models_dev::{merge, parse};
use spidair_types::{CostTier, Model};

fn catalog() -> Vec<Model> {
    vec![Model {
        id: "longcat-2.5".into(),
        provider: "opencode-go".into(),
        api: "openai-responses".into(),
        base_url: "https://opencode.ai/inference/go/openai/v1".into(),
        compat: Some(json!({"levelChangeKeepsCache": true, "supportsStrictTools": true})),
        ..Model::default()
    }]
}

fn merged(body: &Value) -> Vec<Model> {
    let remote = parse("https://models.dev/api.json", body, 1).unwrap();
    let mut models = catalog();
    merge(&mut models, &remote, &BTreeSet::new());
    models
}

fn found<'a>(models: &'a [Model], id: &str) -> &'a Model {
    models
        .iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("{id} is in the catalogue"))
}

/// `levelChangeKeepsCache` was measured on one model, not a property of its family: a new model of that provider does
/// not inherit it, while the switches that are a family property (strict tools, effort) are.
#[test]
fn a_new_model_does_not_inherit_a_measured_cache_switch() {
    let body = json!({"opencode-go": {"models": {
        "longcat-3": {"id": "longcat-3", "provider": {"npm": "@ai-sdk/openai",
                     "api": "https://opencode.ai/inference/go/openai/v1"}}
    }}});
    let models = merged(&body);
    let new = found(&models, "longcat-3");
    let compat = new
        .compat
        .as_ref()
        .and_then(Value::as_object)
        .expect("the template's compat");
    assert_eq!(compat.get("levelChangeKeepsCache"), None, "not inherited: {compat:?}");
    assert_eq!(
        compat.get("supportsStrictTools"),
        Some(&json!(true)),
        "a family property is kept"
    );
}

/// The price tiers models.dev lists (`cost.tiers`, a `context` tier with its size) reach the model: large requests are
/// counted at the higher price.
#[test]
fn price_tiers_of_a_new_model_are_read() {
    let body = json!({"opencode-go": {"models": {
        "gpt-6-luna": {"id": "gpt-6-luna", "provider": {"npm": "@ai-sdk/openai",
                     "api": "https://opencode.ai/inference/go/openai/v1"},
                     "cost": {"input": 0.1, "output": 0.5, "cache_read": 0.03,
                              "tiers": [
                                  {"input": 0.2, "output": 0.75, "tier": {"type": "context", "size": 272_000}},
                                  {"input": 9.0, "output": 9.0, "tier": {"type": "time", "size": 1}}
                              ]}}
    }}});
    let models = merged(&body);
    let tiers = found(&models, "gpt-6-luna")
        .cost
        .tiers
        .clone()
        .expect("the tiers are read");
    assert_eq!(
        tiers,
        [CostTier {
            input: 0.2,
            output: 0.75,
            cache_read: 0.03,
            cache_write: 0.0,
            input_tokens_above: 272_000,
        }],
        "one context tier; a price the tier does not name (a cache_read above it) is the base's; another kind is left out"
    );
}

/// An entry that is not a chat model, or cannot call tools, is no model to run the agent on.
#[test]
fn only_chat_models_with_tools_are_added() {
    let body = json!({"opencode-go": {"models": {
        "embed": {"id": "embed", "type": "embedding",
                  "provider": {"npm": "@ai-sdk/openai", "api": "https://opencode.ai/inference/go/openai/v1"}},
        "speech": {"id": "speech", "type": "speech",
                   "provider": {"npm": "@ai-sdk/openai", "api": "https://opencode.ai/inference/go/openai/v1"}},
        "no-tools": {"id": "no-tools", "tool_call": false,
                     "provider": {"npm": "@ai-sdk/openai", "api": "https://opencode.ai/inference/go/openai/v1"}},
        "chat": {"id": "chat", "type": "chat", "tool_call": true,
                 "provider": {"npm": "@ai-sdk/openai", "api": "https://opencode.ai/inference/go/openai/v1"}}
    }}});
    let models = merged(&body);
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert!(ids.contains(&"chat"), "{ids:?}");
    for skipped in ["embed", "speech", "no-tools"] {
        assert!(!ids.contains(&skipped), "{skipped} was added: {ids:?}");
    }
}
