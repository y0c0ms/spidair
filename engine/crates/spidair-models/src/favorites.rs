//! Favourite models (Node's model panel: `lib/favorites/favorites.mjs`). Alt+S in `/model` stars a model. The agent dir
//! keeps `favorite-models.json`: `ids` (the starred `provider/id`, in the order they were starred) and `recent` (the
//! models switched to, most recent first; read and kept here, written by the `/switch` port when it lands). The host
//! (`spidair/src/interactive/favorites.rs`) also writes the starred ids to `enabledModels` in `settings.json`, the Ctrl+P
//! list (Node `cycle.mjs`).

use std::path::Path;

use serde_json::{Map, Value, json};
use spidair_types::settings_file::{self, FileKind};

/// The file the favourites are kept in, in the agent dir (Node `FAVORITES_FILE`).
pub const FILE: &str = "favorite-models.json";
/// The most recent switches kept (Node `RECENT_MAX`).
const RECENT_MAX: usize = 20;

/// The favourites as the file keeps them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Favorites {
    /// `provider/id`, each once, in the order they were starred.
    pub ids: Vec<String>,
    /// `provider/id`, most recent first.
    pub recent: Vec<String>,
}

/// A missing file means no favourites. A file that is not a JSON object is an error, and is left as it is.
pub fn load(dir: &Path) -> Result<Favorites, String> {
    Ok(of_object(&settings_file::read_object(&dir.join(FILE))?))
}

fn of_object(map: &Map<String, Value>) -> Favorites {
    let strings = |key: &str| -> Vec<String> {
        map.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let mut ids: Vec<String> = Vec::new();
    for id in strings("ids") {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Favorites {
        ids,
        recent: strings("recent"),
    }
}

/// Lets `change` change the favourites the file has now, and writes them back: the recent list is cut to [`RECENT_MAX`]
/// (Node `saveFavorites`). Another session's stars stay.
pub fn update(dir: &Path, change: impl FnOnce(&mut Favorites)) -> Result<(), String> {
    settings_file::change_object(&dir.join(FILE), FileKind::Secret, |map| {
        let mut favorites = of_object(map);
        change(&mut favorites);
        favorites.recent.truncate(RECENT_MAX);
        map.insert("ids".to_owned(), json!(favorites.ids));
        map.insert("recent".to_owned(), json!(favorites.recent));
        Ok(())
    })
}

/// Stars (`favorite`) or unstars `key` in `ids`, keeping the order of the others (Node `toggle` in `panels.ts`).
pub fn set_in(ids: &mut Vec<String>, key: &str, favorite: bool) {
    ids.retain(|id| id != key);
    if favorite {
        ids.push(key.to_owned());
    }
}

/// The Ctrl+P list Node writes: the favourites, sorted; `None` (the key is removed) when there are none.
pub fn cycle_list(ids: &[String]) -> Option<Vec<String>> {
    let mut list = ids.to_vec();
    list.sort();
    (!list.is_empty()).then_some(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_missing_file_means_no_favourites_and_saved_ones_load_back() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), Favorites::default());
        let saved = Favorites {
            ids: strs(&["b/y", "a/x"]),
            recent: strs(&["b/y"]),
        };
        update(dir.path(), |f| f.clone_from(&saved)).unwrap();
        assert_eq!(
            load(dir.path()).unwrap(),
            saved,
            "the starring order and the recent list are kept"
        );
    }

    #[test]
    fn the_file_is_the_node_format() {
        let dir = tempfile::tempdir().unwrap();
        update(dir.path(), |f| f.ids = strs(&["a/x"])).unwrap();
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(text, "{\n  \"ids\": [\n    \"a/x\"\n  ],\n  \"recent\": []\n}\n");
    }

    #[test]
    fn recent_is_cut_to_twenty_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let recent: Vec<String> = (0..25).map(|i| format!("p/m{i}")).collect();
        update(dir.path(), |f| f.recent = recent).unwrap();
        let back = load(dir.path()).unwrap();
        assert_eq!(back.recent.len(), 20);
        assert_eq!(back.recent[0], "p/m0");
    }

    #[test]
    fn a_file_that_is_not_an_object_is_an_error_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), "[1]").unwrap();
        assert!(load(dir.path()).unwrap_err().contains("is not a JSON object"));
        assert_eq!(std::fs::read_to_string(dir.path().join(FILE)).unwrap(), "[1]");
    }

    #[test]
    fn a_byte_order_mark_and_non_string_entries_are_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FILE),
            "\u{feff}{\"ids\": [\"a/x\", 3, \"a/x\"], \"recent\": \"no\"}",
        )
        .unwrap();
        let fav = load(dir.path()).unwrap();
        assert_eq!(fav.ids, strs(&["a/x"]), "each id once, non-strings dropped");
        assert_eq!(fav.recent, Vec::<String>::new());
    }

    #[test]
    fn starring_and_unstarring_keep_the_other_order() {
        let mut list = strs(&["a/x", "b/y"]);
        set_in(&mut list, "c/z", true);
        assert_eq!(list, strs(&["a/x", "b/y", "c/z"]));
        set_in(&mut list, "a/x", false);
        assert_eq!(list, strs(&["b/y", "c/z"]));
        set_in(&mut list, "b/y", true);
        assert_eq!(list, strs(&["c/z", "b/y"]), "starring again moves it to the end");
    }

    #[test]
    fn the_ctrl_p_list_is_the_favourites_sorted_and_absent_when_there_are_none() {
        assert_eq!(cycle_list(&strs(&["z/1", "a/2"])), Some(strs(&["a/2", "z/1"])));
        assert_eq!(cycle_list(&[]), None);
    }
}

#[cfg(test)]
mod unreadable_tests {
    use super::*;

    #[test]
    fn a_favorites_path_that_is_not_a_file_is_an_error_not_no_favourites() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(
            load(dir.path()).is_err(),
            "an unreadable file is reported, not taken as empty"
        );
    }

    /// The text of `path` as a reader sees it while writers replace the file: a rename that another writer's rename
    /// refuses on Windows is retried, a read that gets a whole file is returned.
    fn read_whole(path: &Path) -> String {
        for _ in 0..1000 {
            if let Ok(text) = spidair_types::open_shared(path).and_then(std::io::read_to_string) {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("{} never read back", path.display());
    }

    /// Several sessions star models at once while one reads: every star stays, and no read sees half a file.
    #[test]
    fn stars_set_at_the_same_time_all_stay() {
        const SESSIONS: usize = 8;
        const STARS: usize = 20;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        update(dir, |_| {}).unwrap();
        let read = || drop(serde_json::from_str::<Value>(&read_whole(&dir.join(FILE))).expect("a whole file"));
        let star = |session: usize, star: usize| {
            update(dir, |f| set_in(&mut f.ids, &format!("{session}/{star}"), true)).expect("a star");
        };
        std::thread::scope(|s| {
            s.spawn(move || (0..200).for_each(|_| read()));
            for session in 0..SESSIONS {
                s.spawn(move || (0..STARS).for_each(|n| star(session, n)));
            }
        });
        assert_eq!(load(dir).unwrap().ids.len(), SESSIONS * STARS);
    }
}
