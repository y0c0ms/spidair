//! The models Ctrl+P cycles and `/model` lists (Pi's scoped models). The session's scope starts from the
//! `enabledModels` setting, which the `/model` panel's favourites write ([`save_settings`]); the picker and the cycle
//! read the scope through [`in_scope`] (see `refresh_commands`). The `/scoped-models` selector is gone: favourites
//! choose the cycle.

use std::path::Path;

use serde_json::json;
use spidair_types::Model;
use spidair_types::settings_file::{self, FileKind};

use crate::config::enabled_ids;

/// The settings key Pi reads the scope from.
const KEY: &str = "enabledModels";

/// `provider/id`: the form the scope and the setting use.
pub(super) fn full_id(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// The scope a session starts with: the `enabledModels` patterns, when they leave some available model enabled.
pub(crate) fn initial(patterns: &[String], available: &[&Model]) -> Option<Vec<String>> {
    let ids: Vec<String> = available.iter().map(|m| full_id(m)).collect();
    session_scope(configured(patterns, available).as_deref(), &ids)
}

/// The models of `models` in the scope, in the scope's order (`None`: all of them). Ids that name no available model
/// are skipped.
pub(super) fn in_scope(models: Vec<Model>, scope: Option<&[String]>) -> Vec<Model> {
    let Some(ids) = scope else {
        return models;
    };
    let mut out: Vec<Model> = Vec::new();
    for id in ids {
        if let Some(m) = models.iter().find(|m| full_id(m) == *id)
            && !out.iter().any(|o| full_id(o) == *id)
        {
            out.push(m.clone());
        }
    }
    out
}

/// What `/model` lists: EVERY model the session can use (every signed-in provider), with the scoped ones first in the
/// scope's order. The scope is a shortcut list (Ctrl+P, "enable/disable"), never a filter that hides a model you are
/// signed in to: an account whose credential was fine but whose id was not in `enabledModels` showed as signed in under
/// `/login` and simply absent from `/model`, which read as a bug (operator, 2026-12-01).
pub(crate) fn panel_models(models: Vec<Model>, scope: Option<&[String]>) -> Vec<Model> {
    let Some(ids) = scope else {
        return models;
    };
    let mut out = in_scope(models.clone(), Some(ids));
    for m in models {
        if !out.iter().any(|o| full_id(o) == full_id(&m)) {
            out.push(m);
        }
    }
    out
}

/// The enabled ids the `enabledModels` patterns name (Pi's `configuredEnabledIds`); `None` without patterns.
fn configured(patterns: &[String], available: &[&Model]) -> Option<Vec<String>> {
    (!patterns.is_empty()).then(|| enabled_ids(patterns, available))
}

/// Pi's `updateSessionModels`: the scope the enabled list gives, or none (all models) when no enabled model is
/// available or every available one is enabled.
pub(super) fn session_scope(enabled: Option<&[String]>, ids: &[String]) -> Option<Vec<String>> {
    let list = enabled?;
    let has_available = list.iter().any(|id| ids.contains(id));
    let all_available = ids.iter().all(|id| list.contains(id));
    (has_available && !all_available).then(|| list.to_vec())
}

/// `enabledModels` in the settings file as Pi writes it: `None` removes the key (all models), a list sets it. `patterns` is
/// asked while the file is locked, so of two writers the later one has the later answer. Returns that answer.
pub(super) fn save_settings(
    file: &Path,
    patterns: impl FnOnce() -> Result<Option<Vec<String>>, String>,
) -> Result<Option<Vec<String>>, String> {
    settings_file::change_object(file, FileKind::Settings, |settings| {
        let patterns = patterns()?;
        match &patterns {
            Some(list) => settings.insert(KEY.into(), json!(list)),
            None => settings.remove(KEY),
        };
        Ok(patterns)
    })
}

#[cfg(test)]
mod tests {
    /// `/model` lists every signed-in model: the scope reorders, it never hides. A model missing from `enabledModels`
    /// used to vanish from the panel while `/login` still showed the provider signed in.
    #[test]
    fn panel_models_lists_everything_with_the_scope_first() {
        fn m(provider: &str, id: &str) -> Model {
            Model {
                provider: provider.into(),
                id: id.into(),
                ..Model::default()
            }
        }
        let all = vec![
            m("anthropic", "claude-opus-5-5"),
            m("opencode-go", "deepseek-v4.1-flash"),
            m("llama-swap", "inkling-2-mini"),
        ];
        let scope = vec![
            "llama-swap/inkling-2-mini".to_owned(),
            "anthropic/claude-opus-5-5".to_owned(),
        ];
        let got: Vec<String> = panel_models(all.clone(), Some(&scope)).iter().map(full_id).collect();
        assert_eq!(
            got,
            vec![
                "llama-swap/inkling-2-mini",
                "anthropic/claude-opus-5-5",
                "opencode-go/deepseek-v4.1-flash",
            ],
            "scoped first in scope order, then every other available model"
        );
        assert_eq!(panel_models(all, None).len(), 3, "no scope: everything");
    }

    use serde_json::Value;

    use super::*;

    fn model(provider: &str, id: &str) -> Model {
        Model {
            id: id.into(),
            name: format!("{id} name"),
            provider: provider.into(),
            ..Model::default()
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_scope_is_the_enabled_models_in_their_order_and_all_when_unset() {
        let models = vec![model("p", "a"), model("p", "b"), model("q", "c")];
        assert_eq!(in_scope(models.clone(), None).len(), 3);
        let scope = ids(&["q/c", "gone/x", "p/a"]);
        let got: Vec<String> = in_scope(models, Some(&scope)).iter().map(full_id).collect();
        assert_eq!(
            got,
            ["q/c", "p/a"],
            "the scope's order, and the unavailable id is skipped"
        );
    }

    #[test]
    fn a_session_scope_needs_an_available_enabled_model_and_some_model_left_out() {
        let all = ids(&["p/a", "p/b"]);
        assert_eq!(session_scope(None, &all), None, "no list: all");
        assert_eq!(
            session_scope(Some(&ids(&["p/a", "p/b"])), &all),
            None,
            "every model: all"
        );
        assert_eq!(
            session_scope(Some(&ids(&["x/y"])), &all),
            None,
            "nothing available: all"
        );
        assert_eq!(session_scope(Some(&[]), &all), None, "empty: all");
        assert_eq!(
            session_scope(Some(&ids(&["p/b", "x/y"])), &all),
            Some(ids(&["p/b", "x/y"]))
        );
    }

    #[test]
    fn the_initial_scope_comes_from_the_patterns() {
        let a = model("p", "a");
        let b = model("p", "b");
        let refs = [&a, &b];
        assert_eq!(initial(&[], &refs), None);
        assert_eq!(initial(&["p/b".into()], &refs), Some(ids(&["p/b"])));
        assert_eq!(
            initial(&["p/b".into(), "nope".into()], &refs),
            Some(ids(&["p/b", "nope"])),
            "a pattern that names nothing is kept for the saved list"
        );
    }

    #[test]
    fn save_writes_the_list_keeps_other_keys_and_removes_the_key_for_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "{\"defaultProvider\": \"p\"}").unwrap();
        save_settings(&file, || Ok(Some(ids(&["p/a"])))).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            "{\n  \"defaultProvider\": \"p\",\n  \"enabledModels\": [\n    \"p/a\"\n  ]\n}\n"
        );
        save_settings(&file, || Ok(None)).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, json!({"defaultProvider": "p"}));
    }

    #[test]
    fn a_settings_file_that_is_not_an_object_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "[1]").unwrap();
        assert_eq!(
            save_settings(&file, || Ok(Some(ids(&["p/a"])))).unwrap_err(),
            format!("{} is not a JSON object; nothing was changed", file.display())
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[1]");
    }
}
