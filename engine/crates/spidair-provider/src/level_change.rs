//! What a change of the thinking level in the middle of a session does to the prompt cache: one table, [`TABLE`], which
//! every place that asks, refuses or applies a change reads (operator rule #53, `docs/engine/THINKING-LEVELS.md`).
//!
//! A change that keeps the cache is applied without a question. One that re-reads the cached prompt is put to the operator
//! first, with its cost; where nobody can be asked (print and RPC mode, a start) it is refused. A model nobody has measured
//! counts as one that re-reads.

use spidair_types::{Model, ThinkingLevel};

use crate::convert::compat_bool;

/// What the next request reads after a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheEffect {
    /// The whole cached prompt: nothing before the new turn changed for the provider.
    Keeps,
    /// The conversation is written to the cache again.
    Rereads,
}

use CacheEffect::{Keeps, Rereads};

/// How the models of one kind take a change.
struct Row {
    /// Whether the row is about `model`; the first one that is counts.
    of: fn(&Model) -> bool,
    /// Between two levels above off.
    between: CacheEffect,
    /// To off, or from off.
    off: CacheEffect,
}

/// The kinds of models. A model is put into one by its API and its flags in the catalogue (`compat`), which `models.json`
/// can set for any model.
const TABLE: [Row; 4] = [
    // Anthropic, the effort in the conversation. Off and on was measured on claude-haiku-5-5 (27 Dec 2026): of 13.5k cached
    // tokens the next request read the 5k of the tools and the system prompt, in every shape that was tried.
    Row {
        of: |model| model.api == "anthropic-messages" && flag(model, "supportsMidConvoEffort"),
        between: Keeps,
        off: Rereads,
    },
    // OpenAI Responses, the effort in `configuration_update` items. Off and on is not measured.
    Row {
        of: |model| model.api == "openai-responses" && flag(model, "supportsMidConvoEffort"),
        between: Keeps,
        off: Rereads,
    },
    // The effort is a request setting outside the cached prefix (measured, issue #47).
    Row {
        of: |model| flag(model, "levelChangeKeepsCache"),
        between: Keeps,
        off: Rereads,
    },
    // Every other model and every external provider.
    Row {
        of: |_| true,
        between: Rereads,
        off: Rereads,
    },
];

fn flag(model: &Model, name: &str) -> bool {
    compat_bool(model, name) == Some(true)
}

/// Whether a change between the two levels turns thinking on or off.
#[must_use]
pub fn crosses_off(from: ThinkingLevel, to: ThinkingLevel) -> bool {
    (from == ThinkingLevel::Off) != (to == ThinkingLevel::Off)
}

/// Whether the level `level` makes the next request of a session on `model` re-read its cached prompt. `effort`: what the
/// session's requests are sent at (`None`: nothing is cached, before the first request and after a compaction). `before`: the
/// level in force.
#[must_use]
pub fn rereads_the_cache(
    model: &Model,
    effort: Option<ThinkingLevel>,
    before: ThinkingLevel,
    level: ThinkingLevel,
) -> bool {
    effort.is_some_and(|effort| {
        // The level in force counts between two levels only (a hook can have mapped it to another effort).
        let on_or_off = crosses_off(effort, level) || crosses_off(before, level);
        let from = if on_or_off { effort } else { before };
        level_change(model, from, level) == Rereads
    })
}

/// What a change from the level `from` to `to` does to the prompt cache of a session on `model`.
#[must_use]
pub fn level_change(model: &Model, from: ThinkingLevel, to: ThinkingLevel) -> CacheEffect {
    let row = TABLE.iter().find(|row| (row.of)(model));
    if from == to {
        return Keeps;
    }
    if !crosses_off(from, to) {
        return row.map_or(Rereads, |row| row.between);
    }
    // The catalogue has it from a measurement of that model.
    if flag(model, "offKeepsCache") {
        return Keeps;
    }
    row.map_or(Rereads, |row| row.off)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThinkingLevel::{High, Low, Medium, Off};

    /// The models every install knows.
    fn catalogue(provider: &str) -> Vec<Model> {
        let all: Vec<Model> =
            serde_json::from_str(include_str!("../../spidair-config/src/config_builtin_models.json")).expect("models");
        let of: Vec<Model> = all.into_iter().filter(|m| m.provider == provider).collect();
        assert!(!of.is_empty(), "{provider} has models");
        of
    }

    /// The models of `provider` that switch without a question: between two levels, and to and from off.
    fn free(provider: &str) -> (Vec<String>, Vec<String>) {
        let of = |changes: &[(ThinkingLevel, ThinkingLevel)]| {
            let keeps = |m: &&Model| changes.iter().all(|&(from, to)| level_change(m, from, to) == Keeps);
            let models = catalogue(provider);
            let mut ids: Vec<String> = models.iter().filter(keeps).map(|m| m.id.clone()).collect();
            ids.sort();
            ids
        };
        (of(&[(Low, High), (High, Low)]), of(&[(Off, High), (High, Off)]))
    }

    const NONE: [&str; 0] = [];

    #[test]
    fn anthropic_switches_between_levels_on_the_marker_models_and_asks_about_off() {
        let (between, off) = free("anthropic");
        assert_eq!(
            between,
            [
                "claude-fable-5-1",
                "claude-fable-5-2",
                "claude-haiku-5-5",
                "claude-opus-5",
                "claude-opus-5-5",
                "claude-opus-5-6",
                "claude-sonnet-5-5",
                "claude-sonnet-5-6",
            ]
        );
        assert_eq!(off, NONE, "measured on 27 Dec 2026: the conversation is written again");
    }

    #[test]
    fn opencode_switches_on_the_marker_models_and_the_measured_free_one() {
        let (between, off) = free("opencode");
        assert_eq!(
            between,
            [
                "claude-fable-5-1",
                "claude-fable-5-2",
                "claude-haiku-5-5",
                "claude-opus-5",
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "hy4-flash-free",
            ]
        );
        assert_eq!(off, NONE);
    }

    #[test]
    fn opencode_go_switches_on_the_marker_model_and_the_measured_ones() {
        let (between, off) = free("opencode-go");
        assert_eq!(between, ["claude-haiku-5-5", "hy4-flash-free", "longcat-2.5"]);
        assert_eq!(off, NONE);
    }

    #[test]
    fn google_asks_about_every_change() {
        for provider in ["google", "google-antigravity"] {
            assert_eq!(free(provider), (Vec::new(), Vec::new()), "{provider}");
        }
    }

    fn model(api: &str, compat: serde_json::Value) -> Model {
        Model {
            api: api.into(),
            reasoning: true,
            compat: Some(compat),
            ..Model::default()
        }
    }

    /// The providers whose models are not in the built-in catalogue (`OpenAI`, a local server, an external program), and the
    /// flags that `models.json` can set.
    #[test]
    fn a_level_change_takes_one_of_three_paths_markers_a_plain_change_or_the_question() {
        let mid = || serde_json::json!({"supportsMidConvoEffort": true});
        let keeps = || serde_json::json!({"levelChangeKeepsCache": true});
        let off_too = || serde_json::json!({"offKeepsCache": true});
        for (api, compat, between, off) in [
            ("anthropic-messages", mid(), Keeps, Rereads),
            ("openai-responses", mid(), Keeps, Rereads),
            // The markers are known to these two wires only.
            ("openai-completions", mid(), Rereads, Rereads),
            ("openai-completions", keeps(), Keeps, Rereads),
            ("openai-completions", off_too(), Rereads, Keeps),
            (
                "openai-completions",
                serde_json::json!({"levelChangeKeepsCache": false}),
                Rereads,
                Rereads,
            ),
            ("openai-responses", serde_json::json!({}), Rereads, Rereads),
            ("openai-completions", serde_json::json!({}), Rereads, Rereads),
            (crate::external::EXTERNAL_API, serde_json::json!({}), Rereads, Rereads),
        ] {
            let model = model(api, compat);
            let says = format!("{api} {:?}", model.compat);
            assert_eq!(level_change(&model, Medium, High), between, "{says}");
            assert_eq!(level_change(&model, Medium, Off), off, "{says}");
            assert_eq!(level_change(&model, Off, Low), off, "{says}");
            assert_eq!(level_change(&model, Low, Low), Keeps, "{says}: no change");
        }
    }

    /// The question is about what the requests were sent at, not about the level shown.
    #[test]
    fn nothing_is_re_read_before_a_request_fixed_the_effort() {
        let markers = model(
            "anthropic-messages",
            serde_json::json!({"supportsMidConvoEffort": true}),
        );
        let plain = model("anthropic-messages", serde_json::json!({}));
        for (model, effort, before, level, rereads) in [
            (&plain, None, Medium, High, false),
            (&plain, None, Medium, Off, false),
            (&plain, Some(Medium), Medium, High, true),
            (&plain, Some(Medium), High, High, false),
            (&markers, None, Medium, Off, false),
            (&markers, Some(Medium), Medium, High, false),
            (&markers, Some(Medium), High, Off, true),
            (&markers, Some(Off), Off, High, true),
            (&markers, Some(Medium), Off, High, false),
            (&markers, Some(Off), High, Low, true),
        ] {
            let says = format!("{effort:?} {before:?} {level:?}");
            assert_eq!(rereads_the_cache(model, effort, before, level), rereads, "{says}");
        }
    }
}
