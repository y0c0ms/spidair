//! Favourite models (Node's model panel: `lib/favorites/favorites.mjs`). Alt+S in `/model` stars a model. The agent dir
//! keeps `favorite-models.json`: `ids` (the starred `provider/id`, in the order they were starred) and `recent` (the
//! models switched to, most recent first; read and kept here, written by the `/switch` port when it lands). The host
//! (`spidair/src/interactive/favorites.rs`) also writes the starred ids to `enabledModels` in `settings.json`, the Ctrl+P
//! list (Node `cycle.mjs`).

use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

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
    let file = dir.join(FILE);
    let text = match spidair_types::open_shared(&file).and_then(std::io::read_to_string) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Favorites::default()),
        Err(e) => return Err(e.to_string()),
    };
    let Value::Object(map) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("{} is not valid JSON: {e}", file.display()))?
    else {
        return Err(format!("{} is not a JSON object", file.display()));
    };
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
    Ok(Favorites {
        ids,
        recent: strings("recent"),
    })
}

/// Writes the favourites (Node `saveFavorites`): the recent list is cut to [`RECENT_MAX`]. Atomic (temp file, then
/// rename), mode 0600 on unix.
pub fn save(dir: &Path, favorites: &Favorites) -> Result<(), String> {
    let recent: Vec<&String> = favorites.recent.iter().take(RECENT_MAX).collect();
    let mut text =
        serde_json::to_string_pretty(&json!({ "ids": favorites.ids, "recent": recent })).map_err(|e| e.to_string())?;
    text.push('\n');
    write_private(&dir.join(FILE), &text)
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

/// Writes `text` to `path` through a temp file beside it and a rename, mode 0600 on unix.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let _lock = spidair_types::lock_for_write(path).map_err(|e| e.to_string())?;
    let tmp = spidair_types::temp_beside(path);
    let written = create_private(&tmp).and_then(|mut file| file.write_all(text.as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    spidair_types::replace_file(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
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
        save(dir.path(), &saved).unwrap();
        assert_eq!(
            load(dir.path()).unwrap(),
            saved,
            "the starring order and the recent list are kept"
        );
    }

    #[test]
    fn the_file_is_the_node_format() {
        let dir = tempfile::tempdir().unwrap();
        save(
            dir.path(),
            &Favorites {
                ids: strs(&["a/x"]),
                recent: Vec::new(),
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(text, "{\n  \"ids\": [\n    \"a/x\"\n  ],\n  \"recent\": []\n}\n");
    }

    #[test]
    fn recent_is_cut_to_twenty_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let recent: Vec<String> = (0..25).map(|i| format!("p/m{i}")).collect();
        save(
            dir.path(),
            &Favorites {
                ids: Vec::new(),
                recent,
            },
        )
        .unwrap();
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

    #[test]
    fn concurrent_writes_of_one_favorites_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("favorites.json");
        let write = |t: usize, i: usize| {
            write_private(&path, &format!("{t}-{i}")).expect("a concurrent write");
        };
        let read = || {
            let text = read_whole(&path);
            assert!(
                text.split_once('-')
                    .is_some_and(|(t, i)| t.parse::<usize>().is_ok() && i.parse::<usize>().is_ok()),
                "{text:?} is not a whole write"
            );
        };
        std::thread::scope(|s| {
            let write = &write;
            let read = &read;
            s.spawn(move || (0..400).for_each(|_| read()));
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
    }
}
