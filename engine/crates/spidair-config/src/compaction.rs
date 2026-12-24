//! The `compaction` block of `settings.json`, as Node spidair writes it (`lib/auto-compact.mjs`).
//!
//! `compaction.spidairAutoCompact` = `{ tokens, models: ["provider/id", ...] }` is our record: the models whose
//! `compaction.modelOverrides[key].reserveTokens` was set to `contextWindow - tokens`. Pi compacts a model when its
//! context exceeds `contextWindow - reserveTokens`, so the threshold of a listed model is `tokens` (or the window
//! minus the stored reserve, when one is there). Malformed parts are ignored: a bad block never stops startup.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;
use spidair_types::Model;

/// Largest integer JavaScript holds exactly (`Number.isSafeInteger`), the bound Node applies to sizes.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Pi's `DEFAULT_COMPACTION_SETTINGS.reserveTokens` (`compaction.js`): the room kept free when no setting says otherwise.
pub const PI_RESERVE_TOKENS: u64 = 16_384;

/// The auto-compaction settings of `settings.json` (defaults when absent or malformed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionSettings {
    /// Pi's `compaction.enabled` (default true). False turns off the headless guard's threshold.
    pub enabled: bool,
    /// Pi's global `compaction.reserveTokens` (whole number), when set. Absent = Pi's default (16384).
    pub reserve_tokens: Option<u64>,
    /// Harness-wide threshold in tokens (`spidairAutoCompact.tokens`), when auto-compaction is on.
    pub auto_tokens: Option<u64>,
    /// `provider/id` keys of the models auto-compaction wrote an override for (`spidairAutoCompact.models`).
    pub auto_models: Vec<String>,
    /// `reserveTokens` of each `modelOverrides` entry that has one, by `provider/id` key.
    pub reserve_overrides: BTreeMap<String, u64>,
    /// `provider/id` keys whose `modelOverrides` entry says `overflowRetry: false`: a request that overflows the context
    /// ends the run at once for them, with no compact-and-retry.
    pub overflow_retry_off: BTreeSet<String>,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: None,
            auto_tokens: None,
            auto_models: Vec::new(),
            reserve_overrides: BTreeMap::new(),
            overflow_retry_off: BTreeSet::new(),
        }
    }
}

/// A non-negative JSON integer no larger than `Number.MAX_SAFE_INTEGER`. Node writes integers only; floats are malformed.
fn whole(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&n| n <= MAX_SAFE_INTEGER)
}

/// Parses the `compaction` object of settings.json. A missing or non-object block gives the defaults; a bad entry
/// (a non-number size, a non-string model, a non-object override) is skipped and the rest is kept.
pub fn parse_compaction(v: Option<&Value>) -> CompactionSettings {
    let Some(block) = v.and_then(Value::as_object) else {
        return CompactionSettings::default();
    };
    let marker = block.get("spidairAutoCompact").and_then(Value::as_object);
    let auto_tokens = marker.and_then(|m| m.get("tokens")).and_then(whole).filter(|&t| t > 0);
    let auto_models = marker
        .and_then(|m| m.get("models"))
        .and_then(Value::as_array)
        .map(|models| models.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let reserve_overrides = block
        .get("modelOverrides")
        .and_then(Value::as_object)
        .map(|overrides| {
            overrides
                .iter()
                .filter_map(|(key, entry)| {
                    let reserve = entry.as_object()?.get("reserveTokens").and_then(whole)?;
                    Some((key.clone(), reserve))
                })
                .collect()
        })
        .unwrap_or_default();
    let overflow_retry_off = block
        .get("modelOverrides")
        .and_then(Value::as_object)
        .map(|overrides| {
            overrides
                .iter()
                .filter(|(_, entry)| entry.get("overflowRetry").and_then(Value::as_bool) == Some(false))
                .map(|(key, _)| key.clone())
                .collect()
        })
        .unwrap_or_default();
    CompactionSettings {
        enabled: block.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        reserve_tokens: block.get("reserveTokens").and_then(whole),
        auto_tokens,
        auto_models,
        reserve_overrides,
        overflow_retry_off,
    }
}

/// Whether a request that overflowed the context window of `model` is compacted and retried once: false when its
/// `modelOverrides` entry sets `overflowRetry: false`.
pub fn overflow_retry_allowed(s: &CompactionSettings, model: &Model) -> bool {
    !s.overflow_retry_off
        .contains(&format!("{}/{}", model.provider, model.id))
}

/// The auto-compaction threshold in tokens for `model`, or `None` when it is not auto-compacted.
///
/// The model must be listed in `auto_models` (key `provider/id`), the harness size must be set, and the window must be
/// larger than that size (Node writes no override otherwise). The threshold is `contextWindow - reserveTokens` when an
/// override is stored for the model, else the harness size.
pub fn auto_threshold(s: &CompactionSettings, model: &Model) -> Option<u64> {
    let tokens = s.auto_tokens?;
    let key = format!("{}/{}", model.provider, model.id);
    if !s.auto_models.contains(&key) || model.context_window <= tokens {
        return None;
    }
    Some(match s.reserve_overrides.get(&key) {
        Some(reserve) => model.context_window.saturating_sub(*reserve),
        None => tokens,
    })
}

/// The headless guard's threshold in tokens for `model`, or `None` when it never compacts on its own.
///
/// None when Pi's `compaction.enabled` is false or the window is 0. A model listed for `/auto-compact` keeps that
/// threshold ([`auto_threshold`]). Otherwise it is Pi's rule: `contextWindow - reserveTokens`, the reserve being the
/// model's `modelOverrides` value, else the global `reserveTokens`, else [`PI_RESERVE_TOKENS`]. Saturates at 0.
pub fn headless_threshold(s: &CompactionSettings, model: &Model) -> Option<u64> {
    if !s.enabled || model.context_window == 0 {
        return None;
    }
    if let Some(tokens) = auto_threshold(s, model) {
        return Some(tokens);
    }
    let key = format!("{}/{}", model.provider, model.id);
    let reserve = s
        .reserve_overrides
        .get(&key)
        .or(s.reserve_tokens.as_ref())
        .copied()
        .unwrap_or(PI_RESERVE_TOKENS);
    Some(model.context_window.saturating_sub(reserve))
}

/// Serde hook for [`crate::Settings::compaction`]: the field is always read through [`parse_compaction`].
pub(super) fn deserialize<'de, D>(d: D) -> Result<CompactionSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = Option::<Value>::deserialize(d)?;
    Ok(parse_compaction(v.as_ref()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Settings;

    fn model(provider: &str, id: &str, window: u64) -> Model {
        Model {
            id: id.into(),
            provider: provider.into(),
            context_window: window,
            ..Model::default()
        }
    }

    fn settings_with(tokens: u64, models: &[&str], reserves: &[(&str, u64)]) -> CompactionSettings {
        CompactionSettings {
            auto_tokens: Some(tokens),
            auto_models: models.iter().map(ToString::to_string).collect(),
            reserve_overrides: reserves.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            ..CompactionSettings::default()
        }
    }

    fn sample() -> Value {
        json!({
            "modelOverrides": {
                "acme/model-big": { "reserveTokens": 200_000 },
                "acme/model-own": { "contextWindow": 1 }
            },
            "spidairAutoCompact": {
                "tokens": 800_000,
                "models": ["acme/model-big", "acme/model-small"]
            }
        })
    }

    #[test]
    fn parses_the_node_shape() {
        let s = parse_compaction(Some(&sample()));
        assert_eq!(s.auto_tokens, Some(800_000));
        assert_eq!(s.auto_models, vec!["acme/model-big", "acme/model-small"]);
        assert_eq!(
            s.reserve_overrides,
            BTreeMap::from([("acme/model-big".to_string(), 200_000)])
        );
    }

    #[test]
    fn missing_or_non_object_block_gives_defaults() {
        assert_eq!(parse_compaction(None), CompactionSettings::default());
        assert_eq!(parse_compaction(Some(&json!(null))), CompactionSettings::default());
        assert_eq!(parse_compaction(Some(&json!("compact"))), CompactionSettings::default());
        assert_eq!(parse_compaction(Some(&json!({}))), CompactionSettings::default());
    }

    #[test]
    fn malformed_numbers_and_entries_are_ignored() {
        let v = json!({
            "modelOverrides": {
                "a/neg": { "reserveTokens": -5 },
                "a/float": { "reserveTokens": 1.5 },
                "a/str": { "reserveTokens": "200000" },
                "a/float-int": { "reserveTokens": 300_000.0 },
                "a/ok": { "reserveTokens": 300_000 },
                "a/not-object": 7,
                "a/huge": { "reserveTokens": 9_007_199_254_740_993u64 }
            },
            "spidairAutoCompact": { "tokens": "800000", "models": ["a/neg", 3, null, "a/str"] }
        });
        let s = parse_compaction(Some(&v));
        assert_eq!(s.auto_tokens, None);
        assert_eq!(s.auto_models, vec!["a/neg", "a/str"]);
        assert_eq!(s.reserve_overrides, BTreeMap::from([("a/ok".to_string(), 300_000)]));
    }

    #[test]
    fn size_must_be_positive_and_safe() {
        let zero = json!({ "spidairAutoCompact": { "tokens": 0 } });
        assert_eq!(parse_compaction(Some(&zero)).auto_tokens, None);
        let unsafe_size = json!({ "spidairAutoCompact": { "tokens": 9_007_199_254_740_993u64 } });
        assert_eq!(parse_compaction(Some(&unsafe_size)).auto_tokens, None);
        let float = json!({ "spidairAutoCompact": { "tokens": 800_000.5 } });
        assert_eq!(parse_compaction(Some(&float)).auto_tokens, None);
        let models_not_array = json!({ "spidairAutoCompact": { "tokens": 5, "models": "a/b" } });
        let s = parse_compaction(Some(&models_not_array));
        assert_eq!((s.auto_tokens, s.auto_models.len()), (Some(5), 0));
    }

    #[test]
    fn listed_without_override_uses_the_size() {
        let s = settings_with(800_000, &["acme/model-big"], &[]);
        assert_eq!(
            auto_threshold(&s, &model("acme", "model-big", 1_000_000)),
            Some(800_000)
        );
    }

    #[test]
    fn listed_with_override_uses_window_minus_reserve() {
        let s = settings_with(800_000, &["acme/model-big"], &[("acme/model-big", 200_000)]);
        assert_eq!(
            auto_threshold(&s, &model("acme", "model-big", 1_000_000)),
            Some(800_000)
        );
        let s = settings_with(100, &["acme/m"], &[("acme/m", 500)]);
        assert_eq!(auto_threshold(&s, &model("acme", "m", 1_000)), Some(500));
    }

    #[test]
    fn override_larger_than_window_saturates_to_zero() {
        let s = settings_with(100, &["acme/m"], &[("acme/m", 5_000)]);
        assert_eq!(auto_threshold(&s, &model("acme", "m", 1_000)), Some(0));
    }

    #[test]
    fn unlisted_model_has_no_threshold() {
        let s = settings_with(800_000, &["acme/model-big"], &[("acme/model-other", 1)]);
        assert_eq!(auto_threshold(&s, &model("acme", "model-other", 1_000_000)), None);
        assert_eq!(auto_threshold(&s, &model("other", "model-big", 1_000_000)), None);
    }

    #[test]
    fn window_at_or_below_size_has_no_threshold() {
        let s = settings_with(800_000, &["acme/m"], &[]);
        assert_eq!(auto_threshold(&s, &model("acme", "m", 800_000)), None);
        assert_eq!(auto_threshold(&s, &model("acme", "m", 128_000)), None);
    }

    #[test]
    fn no_size_means_no_threshold() {
        let s = CompactionSettings {
            auto_models: vec!["acme/m".into()],
            ..CompactionSettings::default()
        };
        assert_eq!(auto_threshold(&s, &model("acme", "m", 1_000_000)), None);
    }

    #[test]
    fn defaults_are_enabled_with_no_reserve() {
        let d = CompactionSettings::default();
        assert!(d.enabled);
        assert_eq!(d.reserve_tokens, None);
        assert_eq!(parse_compaction(None), d);
        assert_eq!(parse_compaction(Some(&json!({}))), d);
        assert!(parse_compaction(Some(&json!({"enabled": true}))).enabled);
    }

    #[test]
    fn enabled_false_is_read_and_a_malformed_value_is_ignored() {
        let off = parse_compaction(Some(&json!({"enabled": false})));
        assert!(!off.enabled);
        for bad in [json!("no"), json!(0), json!(null)] {
            let s = parse_compaction(Some(&json!({ "enabled": bad })));
            assert!(s.enabled, "{bad}");
        }
    }

    #[test]
    fn malformed_reserve_is_ignored() {
        assert_eq!(
            parse_compaction(Some(&json!({"reserveTokens": 20000}))).reserve_tokens,
            Some(20000)
        );
        assert_eq!(
            parse_compaction(Some(&json!({"reserveTokens": 20000.5}))).reserve_tokens,
            None
        );
        assert_eq!(
            parse_compaction(Some(&json!({"reserveTokens": "20000"}))).reserve_tokens,
            None
        );
        assert_eq!(
            parse_compaction(Some(&json!({"reserveTokens": -1}))).reserve_tokens,
            None
        );
    }

    #[test]
    fn headless_threshold_is_pi_default_reserve_when_nothing_is_set() {
        let m = model("acme", "m", 200_000);
        assert_eq!(
            headless_threshold(&CompactionSettings::default(), &m),
            Some(200_000 - 16_384)
        );
    }

    #[test]
    fn headless_threshold_is_none_when_disabled_or_window_is_zero() {
        let off = CompactionSettings {
            enabled: false,
            ..CompactionSettings::default()
        };
        assert_eq!(headless_threshold(&off, &model("acme", "m", 200_000)), None);
        let listed = settings_with(1000, &["acme/m"], &[]);
        let off_listed = CompactionSettings {
            enabled: false,
            ..listed
        };
        assert_eq!(headless_threshold(&off_listed, &model("acme", "m", 200_000)), None);
        assert_eq!(
            headless_threshold(&CompactionSettings::default(), &model("acme", "m", 0)),
            None
        );
    }

    #[test]
    fn headless_threshold_global_reserve_applies_to_every_model() {
        let s = CompactionSettings {
            reserve_tokens: Some(50_000),
            ..CompactionSettings::default()
        };
        assert_eq!(headless_threshold(&s, &model("acme", "m", 200_000)), Some(150_000));
        assert_eq!(headless_threshold(&s, &model("other", "x", 100_000)), Some(50_000));
    }

    #[test]
    fn headless_threshold_per_model_override_beats_the_global_reserve() {
        let s = CompactionSettings {
            reserve_tokens: Some(50_000),
            reserve_overrides: BTreeMap::from([("acme/m".to_string(), 1_000)]),
            ..CompactionSettings::default()
        };
        assert_eq!(headless_threshold(&s, &model("acme", "m", 200_000)), Some(199_000));
        assert_eq!(headless_threshold(&s, &model("acme", "n", 200_000)), Some(150_000));
    }

    #[test]
    fn headless_threshold_keeps_the_auto_compact_threshold_of_a_listed_model() {
        let s = settings_with(800_000, &["acme/m"], &[]);
        assert_eq!(headless_threshold(&s, &model("acme", "m", 1_000_000)), Some(800_000));
        let with_reserve = settings_with(800_000, &["acme/m"], &[("acme/m", 200_000)]);
        assert_eq!(
            headless_threshold(&with_reserve, &model("acme", "m", 1_000_000)),
            Some(800_000)
        );
    }

    #[test]
    fn headless_threshold_window_below_reserve_saturates_to_zero() {
        let s = CompactionSettings {
            reserve_tokens: Some(50_000),
            ..CompactionSettings::default()
        };
        assert_eq!(headless_threshold(&s, &model("acme", "m", 10_000)), Some(0));
        assert_eq!(
            headless_threshold(&CompactionSettings::default(), &model("acme", "m", 1_000)),
            Some(0)
        );
    }

    #[test]
    fn settings_parse_the_compaction_block_and_ignore_the_rest() {
        let text = json!({
            "defaultProvider": "acme",
            "someUnknownKey": [1, 2, 3],
            "compaction": sample()
        })
        .to_string();
        let s: Settings = serde_json::from_str(&text).expect("settings parse");
        assert_eq!(s.default_provider.as_deref(), Some("acme"));
        assert_eq!(s.compaction, parse_compaction(Some(&sample())));
    }

    #[test]
    fn a_request_waits_a_week_less_an_hour_unless_the_settings_say_otherwise() {
        let hours = |text: &str| {
            let s: Settings = serde_json::from_str(text).expect("settings parse");
            s.longest_wait().map(|d| d.as_secs() / 3600)
        };
        assert_eq!(hours("{}"), Some(167), "on by default: 6 days 23 hours");
        assert_eq!(
            hours(r#"{"retry":{"maxRetries":3}}"#),
            Some(167),
            "Pi's keys are not ours"
        );
        assert_eq!(hours(r#"{"retry":{"waitForUsageReset":false,"maxWaitHours":5}}"#), None);
        assert_eq!(hours(r#"{"retry":{"maxWaitHours":5}}"#), Some(5));
        for bad in ["0", "168", "-1", "\"soon\"", "1.5"] {
            assert_eq!(
                hours(&format!(r#"{{"retry":{{"maxWaitHours":{bad}}}}}"#)),
                Some(167),
                "{bad}"
            );
        }
        assert_eq!(hours(r#"{"retry":"no"}"#), Some(167), "a malformed block is ignored");
    }

    #[test]
    fn settings_without_or_with_bad_compaction_still_load() {
        let plain: Settings = serde_json::from_str("{}").expect("empty settings");
        assert_eq!(plain.compaction, CompactionSettings::default());
        let bad: Settings = serde_json::from_str(r#"{"compaction": 12}"#).expect("bad block");
        assert_eq!(bad.compaction, CompactionSettings::default());
        let null: Settings = serde_json::from_str(r#"{"compaction": null}"#).expect("null block");
        assert_eq!(null.compaction, CompactionSettings::default());
    }

    #[test]
    fn an_overflow_retry_override_turns_the_retry_off_for_its_model_only() {
        let block = json!({
            "modelOverrides": {
                "llama/qwen": { "overflowRetry": false },
                "a/b": { "reserveTokens": 5, "overflowRetry": true },
                "c/d": { "overflowRetry": "no" }
            }
        });
        let s = parse_compaction(Some(&block));
        let model = |provider: &str, id: &str| Model {
            provider: provider.into(),
            id: id.into(),
            ..Model::default()
        };
        assert!(!overflow_retry_allowed(&s, &model("llama", "qwen")));
        assert!(
            overflow_retry_allowed(&s, &model("a", "b")),
            "an explicit true keeps the retry"
        );
        assert!(
            overflow_retry_allowed(&s, &model("c", "d")),
            "a non-boolean is not an opt-out"
        );
        assert!(overflow_retry_allowed(&s, &model("llama", "other")));
    }
}
