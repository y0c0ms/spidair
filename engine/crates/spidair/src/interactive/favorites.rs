//! The host side of the `/model` favourites (Alt+S): the storage is `spidair_models::favorites`. Starring also writes
//! the Ctrl+P list (`enabledModels` in settings.json, Node `lib/favorites/cycle.mjs`) and sets the session's scope to
//! it, so Ctrl+P walks the favourites at once (Node waits for the next start; see FEATURE-MAP).

use std::path::Path;

use spidair_models::favorites;
use spidair_tui::widgets::Level;

use super::{Controls, lock_state, scope};

/// The starred ids for the `/model` panel's ★ marks; empty when the file cannot be read.
pub(super) fn starred(dir: &Path) -> Vec<String> {
    favorites::load(dir).map(|f| f.ids).unwrap_or_default()
}

/// Alt+S: stars or unstars `key`, saves the favourites and the Ctrl+P list, sets the session's scope to the favourites,
/// and tells the app the new data. A failure is shown as an error; the files it did not reach are left as they were.
pub(super) fn set(controls: &Controls, key: &str, favorite: bool) {
    let dir = controls.agent_dir.as_path();
    let saved =
        favorites::update(dir, |fav| favorites::set_in(&mut fav.ids, key, favorite)).and_then(|()| save_cycle(dir));
    match saved {
        Ok(list) => {
            let available: Vec<String> = controls.host.available_models().iter().map(scope::full_id).collect();
            lock_state(&controls.state).scope = scope::session_scope(list.as_deref(), &available);
            controls.refresh_commands();
        }
        Err(e) => controls.notify(format!("Could not save favourites: {e}"), Level::Error),
    }
}

/// Writes the Ctrl+P list of the favourites the file has now, and returns it. They are read while the settings are locked:
/// of two sessions that star at once, the one that writes last has the stars of both.
fn save_cycle(dir: &Path) -> Result<Option<Vec<String>>, String> {
    scope::save_settings(&dir.join("settings.json"), || {
        Ok(favorites::cycle_list(&favorites::load(dir)?.ids))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use spidair_models::favorites;

    use super::super::scope;
    use super::save_cycle;

    #[test]
    fn the_settings_keep_their_other_keys_when_the_list_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "{\"theme\": \"x\"}").unwrap();
        favorites::update(dir.path(), |f| f.ids = vec!["b/y".to_owned(), "a/x".to_owned()]).unwrap();
        assert_eq!(
            save_cycle(dir.path()).unwrap(),
            Some(vec!["a/x".to_owned(), "b/y".to_owned()])
        );
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, json!({"theme": "x", "enabledModels": ["a/x", "b/y"]}));
        favorites::update(dir.path(), |f| f.ids.clear()).unwrap();
        assert_eq!(save_cycle(dir.path()).unwrap(), None);
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"theme": "x"}),
            "no favourites: the key is removed, so Ctrl+P walks every model"
        );
    }

    #[tokio::test]
    async fn ctrl_p_walks_the_favourites_in_their_sorted_order() {
        // The scope `set` puts in the session and the cycle order Ctrl+P uses.
        let model = |id: &str| spidair_types::Model {
            id: id.into(),
            provider: "p".into(),
            ..spidair_types::Model::default()
        };
        let all = [model("a"), model("b"), model("c"), model("d")];
        let dir = tempfile::tempdir().unwrap();
        let (started, _) = tokio::sync::mpsc::unbounded_channel();
        let provider = std::sync::Arc::new(crate::interactive::tests::Gated {
            gate: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
            started,
        });
        let agent = spidair_agent::Agent::new(spidair_agent::AgentConfig::new(
            provider,
            spidair_types::Model::default(),
        ));
        let (mut controls, _ui) = crate::interactive::tests::controls(agent, all.to_vec());
        controls.agent_dir = dir.path().to_path_buf();
        super::set(&controls, "p/d", true);
        super::set(&controls, "p/b", true);
        let session = super::lock_state(&controls.state).scope.clone();
        assert_eq!(session, Some(vec!["p/b".to_owned(), "p/d".to_owned()]));
        let order: Vec<String> = scope::in_scope(all.to_vec(), session.as_deref())
            .iter()
            .map(scope::full_id)
            .collect();
        assert_eq!(order, ["p/b", "p/d"]);
    }
}
