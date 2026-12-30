//! The host side of the `/model` favourites (Alt+S): the storage is `spidair_models::favorites`. Starring also writes
//! the Ctrl+P list (`enabledModels` in settings.json, Node `lib/favorites/cycle.mjs`) and sets the session's scope to
//! it, so Ctrl+P walks the favourites at once (Node waits for the next start; see FEATURE-MAP).

use std::path::Path;

use spidair_models::favorites::{self, Favorites};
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
    let saved = favorites::load(dir).and_then(|mut fav: Favorites| {
        favorites::set_in(&mut fav.ids, key, favorite);
        favorites::save(dir, &fav)?;
        let list = favorites::cycle_list(&fav.ids);
        scope::save_settings(&dir.join("settings.json"), list.as_deref())?;
        Ok(list)
    });
    match saved {
        Ok(list) => {
            let available: Vec<String> = controls.host.available_models().iter().map(scope::full_id).collect();
            lock_state(&controls.state).scope = scope::session_scope(list.as_deref(), &available);
            controls.refresh_commands();
        }
        Err(e) => controls.notify(format!("Could not save favourites: {e}"), Level::Error),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::scope;

    #[test]
    fn the_settings_keep_their_other_keys_when_the_list_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "{\"theme\": \"x\"}").unwrap();
        let list = spidair_models::favorites::cycle_list(&["b/y".to_owned(), "a/x".to_owned()]);
        scope::save_settings(&file, list.as_deref()).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, json!({"theme": "x", "enabledModels": ["a/x", "b/y"]}));
        scope::save_settings(&file, spidair_models::favorites::cycle_list(&[]).as_deref()).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"theme": "x"}),
            "no favourites: the key is removed, so Ctrl+P walks every model"
        );
    }

    #[test]
    fn ctrl_p_walks_the_favourites_in_their_sorted_order() {
        // The scope the favourites give (what `set` puts in the session) and the cycle order Ctrl+P uses.
        let model = |id: &str| spidair_types::Model {
            id: id.into(),
            provider: "p".into(),
            ..spidair_types::Model::default()
        };
        let all = [model("a"), model("b"), model("c"), model("d")];
        let available: Vec<String> = all.iter().map(scope::full_id).collect();
        let list = spidair_models::favorites::cycle_list(&["p/d".to_owned(), "p/b".to_owned()]);
        let session = scope::session_scope(list.as_deref(), &available);
        let order: Vec<String> = scope::in_scope(all.to_vec(), session.as_deref())
            .iter()
            .map(scope::full_id)
            .collect();
        assert_eq!(order, ["p/b", "p/d"]);
    }
}
