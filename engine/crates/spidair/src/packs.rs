//! Extension packs: optional tabs and tools that a crate of the engine provides and that stay off until
//! `spidair ext install <pack>` turns them on. The enabled packs are the `packs` list of the agent's `settings.json`.
//! A pack is not an extension manifest: it adds what its crate's `side_views` gives, and nothing else.

use std::path::Path;

use serde_json::{Map, Value};
use spidair_types::settings_file::{self, FileKind};

use crate::config::AgentDir;

/// The settings key that lists the enabled packs.
const KEY: &str = "packs";
/// The packs `spidair ext install` knows, by id.
pub(crate) const KNOWN: &[&str] = &[ext_pdf::PACK];

/// Whether `pack` is in the `packs` list of `root`.
pub(crate) fn enabled_in(root: &Map<String, Value>, pack: &str) -> bool {
    root.get(KEY)
        .and_then(Value::as_array)
        .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(pack)))
}

/// `root` with `pack` added (`on`) or removed, and whether that changed it.
pub(crate) fn with_pack(mut root: Map<String, Value>, pack: &str, on: bool) -> (Map<String, Value>, bool) {
    let mut list: Vec<String> = root
        .get(KEY)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let before = list.clone();
    list.retain(|p| p != pack);
    if on {
        list.push(pack.to_owned());
    }
    let changed = list != before;
    root.insert(KEY.into(), Value::Array(list.into_iter().map(Value::String).collect()));
    (root, changed)
}

/// Whether `pack` is on in the agent's settings. A settings file that cannot be read counts as off.
pub(crate) fn enabled(pack: &str) -> bool {
    let Ok(agent) = AgentDir::locate() else {
        return false;
    };
    settings_file::read_object(&agent.path().join("settings.json")).is_ok_and(|root| enabled_in(&root, pack))
}

/// Turns the known `pack` on or off in the agent's settings and returns the line to print: the state, and for the PDF
/// pack where its helper is.
pub(crate) fn switch(pack: &str, on: bool) -> Result<String, String> {
    let agent = AgentDir::locate().map_err(|e| e.to_string())?;
    let changed = set_in(&agent.path().join("settings.json"), pack, on)?;
    let state = if on { "on" } else { "off" };
    let mut line = format!("{pack}: {state}");
    if !changed {
        line.push_str(" (no change)");
    }
    if on && pack == ext_pdf::PACK {
        let note = match ext_pdf::worker::helper_path() {
            Some(path) => format!("helper: {}", path.display()),
            None => missing_helper(crate::build_identity::is_dev_build()),
        };
        line = format!("{line}\n{note}");
    }
    Ok(line)
}

/// What to do about a PDF helper that is not there: a release has it in its archive (an update made by 0.2.11 leaves it out), a
/// development build builds it.
fn missing_helper(dev_build: bool) -> String {
    let get_it = if dev_build {
        "build it with cargo build -p spidair-pdf".to_owned()
    } else {
        format!("get it with `spidair update --to {}`", env!("CARGO_PKG_VERSION"))
    };
    format!("the PDF helper (spidair-pdf) is not next to spidair: {get_it}")
}

/// Turns `pack` on or off in the settings file at `path`, keeping the other keys. Returns whether the file changed.
pub(crate) fn set_in(path: &Path, pack: &str, on: bool) -> Result<bool, String> {
    settings_file::change_object(path, FileKind::Settings, |root| {
        let (new, changed) = with_pack(root.clone(), pack, on);
        if changed {
            *root = new;
        }
        Ok(changed)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_missing_pdf_helper_names_the_command_that_gets_it() {
        let release = missing_helper(false);
        assert!(
            release.ends_with(&format!(
                "get it with `spidair update --to {}`",
                env!("CARGO_PKG_VERSION")
            )),
            "{release}"
        );
        let built = missing_helper(true);
        assert!(built.ends_with("build it with cargo build -p spidair-pdf"), "{built}");
    }

    #[test]
    fn a_pack_is_off_until_it_is_listed() {
        let root = json!({ "theme": "dark" }).as_object().cloned().unwrap_or_default();
        assert!(!enabled_in(&root, "pdf"));
        let (on, changed) = with_pack(root, "pdf", true);
        assert!(changed);
        assert!(enabled_in(&on, "pdf"));
        assert_eq!(on.get("theme"), Some(&json!("dark")), "other keys stay");
    }

    #[test]
    fn switching_a_pack_on_twice_changes_the_file_once() {
        let root = Map::new();
        let (once, first) = with_pack(root, "pdf", true);
        let (twice, second) = with_pack(once.clone(), "pdf", true);
        assert!(first);
        assert!(!second);
        assert_eq!(once, twice);
        let (off, third) = with_pack(twice, "pdf", false);
        assert!(third);
        assert!(!enabled_in(&off, "pdf"));
    }

    #[test]
    fn set_in_writes_the_pack_into_the_settings_file() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("settings.json");
        assert_eq!(set_in(&path, "pdf", true), Ok(true));
        let root = settings_file::read_object(&path).expect("the file reads back");
        assert!(enabled_in(&root, "pdf"));
        assert_eq!(set_in(&path, "pdf", true), Ok(false), "nothing to do the second time");
    }
}
