//! `/trust`: the project trust decision for this folder, saved to `trust.json` in the agent dir as Node spidair does
//! (Pi's `ProjectTrustStore`: the same file and format, `{ "<folder>": true | false | null }`, and the nearest saved
//! ancestor decides). One thing obeys the decision: the agents in the folder's `.spidair/agents`, which replace an agent
//! of the same name and get MCP servers only in a trusted folder (`spidair_subagents::agents::discover_for`). Other
//! project resources load without it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::settings_file::{self, FileKind};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The store's file name in the agent dir.
const FILE: &str = "trust.json";

/// Whether the saved decision for `cwd` trusts it. No decision, or a store that cannot be read, is no.
pub(crate) fn is_trusted(agent_dir: &Path, cwd: &Path) -> bool {
    matches!(Store::new(agent_dir).entry(cwd), Ok(Some(saved)) if saved.trusted)
}

/// `/trust`: shows the choice in a select dialog and saves it. Runs in a task of its own: the dialog waits for the user.
pub(super) fn show(ui: &UnboundedSender<UiRequest>, agent_dir: &Path, cwd: &Path) {
    let (ui, store, cwd) = (ui.clone(), Store::new(agent_dir), cwd.to_path_buf());
    tokio::spawn(async move { choose(&ui, &store, &cwd).await });
}

async fn choose(ui: &UnboundedSender<UiRequest>, store: &Store, cwd: &Path) {
    let folder = canonical(cwd);
    let saved = match store.entry(&folder) {
        Ok(saved) => saved,
        Err(e) => return notify(ui, e, Level::Error),
    };
    let choices = choices(&folder);
    let items: Vec<String> = choices
        .iter()
        .map(|c| {
            let mark = if is_saved(c, saved.as_ref()) { "✓ " } else { "  " };
            format!("{mark}{}", c.label)
        })
        .collect();
    let title = format!(
        "Project trust · saved decision: {}",
        decision_text(&folder, saved.as_ref())
    );
    let (reply, answer) = oneshot::channel();
    if ui.send(UiRequest::Select { title, items, reply }).is_err() {
        return;
    }
    let Ok(Some(index)) = answer.await else {
        return;
    };
    let Some(choice) = choices.get(index) else {
        return;
    };
    match store.set_many(&choice.updates) {
        Ok(()) => {
            notify(
                ui,
                // Short enough for one line of a narrow screen. The next `/trust` shows the saved decision.
                "Saved. It decides about project agents, at the next start.",
                Level::Info,
            );
        }
        Err(e) => notify(ui, format!("Trust decision not saved: {e}"), Level::Error),
    }
}

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// Pi's `formatDecision`: `none`, `trusted (folder)`, or `trusted (inherited from folder)` for an ancestor's decision.
fn decision_text(folder: &Path, saved: Option<&Saved>) -> String {
    match saved {
        None => "none".into(),
        Some(s) => {
            let word = if s.trusted { "trusted" } else { "untrusted" };
            if s.path == folder {
                format!("{word} ({})", s.path.display())
            } else {
                format!("{word} (inherited from {})", s.path.display())
            }
        }
    }
}

/// A saved decision: the folder it is saved for and whether it trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Saved {
    path: PathBuf,
    trusted: bool,
}

/// One choice of the selector (Pi's `getProjectTrustOptions`): its label, its decision, the updates it writes, and the
/// folder it is shown as saved for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    label: String,
    trusted: bool,
    updates: Vec<(PathBuf, Option<bool>)>,
    saved_path: Option<PathBuf>,
}

/// Pi's `getProjectTrustOptions`: trust this folder, trust the parent folder (when there is one), or do not trust.
fn choices(folder: &Path) -> Vec<Choice> {
    let mut out = vec![Choice {
        label: "Trust".into(),
        trusted: true,
        updates: vec![(folder.to_path_buf(), Some(true))],
        saved_path: Some(folder.to_path_buf()),
    }];
    if let Some(parent) = folder.parent() {
        out.push(Choice {
            label: format!("Trust parent folder ({})", parent.display()),
            trusted: true,
            updates: vec![(parent.to_path_buf(), Some(true)), (folder.to_path_buf(), None)],
            saved_path: Some(parent.to_path_buf()),
        });
    }
    out.push(Choice {
        label: "Do not trust".into(),
        trusted: false,
        updates: vec![(folder.to_path_buf(), Some(false))],
        saved_path: Some(folder.to_path_buf()),
    });
    out
}

/// Pi's `isSavedOption`: the choice's decision is the saved one for its folder.
fn is_saved(choice: &Choice, saved: Option<&Saved>) -> bool {
    match (&choice.saved_path, saved) {
        (Some(path), Some(s)) => s.trusted == choice.trusted && &s.path == path,
        _ => false,
    }
}

/// The folder as the store keys it (Pi's `canonicalizePath`: the real path, or the path as given when it has none).
/// The verbatim `\\?\` prefix stays out of the key (Node's `realpathSync` does not add it).
fn canonical(path: &Path) -> PathBuf {
    spidair_types::canonical_path(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The store: `trust.json` in the agent dir.
struct Store {
    path: PathBuf,
}

impl Store {
    fn new(agent_dir: &Path) -> Self {
        Self {
            path: agent_dir.join(FILE),
        }
    }

    /// Every key with its decision (`None` for a null entry). A missing file is empty.
    fn read(&self) -> Result<BTreeMap<String, Option<bool>>, String> {
        let shown = self.path.display();
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(format!("Failed to read trust store {shown}: {e}")),
        };
        let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("Failed to read trust store {shown}: {e}"))?;
        let Value::Object(entries) = value else {
            return Err(format!("Invalid trust store {shown}: expected an object"));
        };
        self.decisions(entries)
    }

    /// The entries of the store, each checked to be a decision.
    fn decisions(&self, entries: Map<String, Value>) -> Result<BTreeMap<String, Option<bool>>, String> {
        let shown = self.path.display();
        let mut data = BTreeMap::new();
        for (key, value) in entries {
            let decision = match value {
                Value::Bool(b) => Some(b),
                Value::Null => None,
                _ => {
                    return Err(format!(
                        "Invalid trust store {shown}: value for \"{key}\" must be true, false, or null"
                    ));
                }
            };
            data.insert(key, decision);
        }
        Ok(data)
    }

    /// The nearest saved decision for `folder` or one of its ancestors (Pi's `findNearestTrustEntry`).
    fn entry(&self, folder: &Path) -> Result<Option<Saved>, String> {
        let data = self.read()?;
        let mut dir = Some(canonical(folder));
        while let Some(current) = dir {
            if let Some(Some(trusted)) = data.get(&*current.to_string_lossy()) {
                return Ok(Some(Saved {
                    path: current,
                    trusted: *trusted,
                }));
            }
            dir = current.parent().map(Path::to_path_buf);
        }
        Ok(None)
    }

    /// Writes the updates in order into the store as the file is now: each folder's old key is replaced, a `None` decision
    /// removes it (Pi's `setMany`).
    fn set_many(&self, updates: &[(PathBuf, Option<bool>)]) -> Result<(), String> {
        settings_file::change_object(&self.path, FileKind::Settings, |data| {
            self.decisions(data.clone())?;
            for (path, decision) in updates {
                let key = canonical(path).to_string_lossy().into_owned();
                match decision {
                    Some(trusted) => data.insert(key, Value::Bool(*trusted)),
                    None => data.remove(&key),
                };
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(root: &Path, rel: &str) -> PathBuf {
        let dir = root.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        canonical(&dir)
    }

    #[test]
    fn a_folder_is_trusted_only_by_a_saved_yes_for_it_or_an_ancestor() {
        let root = tempfile::tempdir().unwrap();
        let (agent, work) = (folder(root.path(), "agent"), folder(root.path(), "work/app"));
        assert!(!is_trusted(&agent, &work), "no decision");
        let store = Store::new(&agent);
        store.set_many(&[(folder(root.path(), "work"), Some(true))]).unwrap();
        assert!(is_trusted(&agent, &work), "an ancestor");
        store.set_many(&[(work.clone(), Some(false))]).unwrap();
        assert!(!is_trusted(&agent, &work), "the nearer no");
        std::fs::write(agent.join(FILE), "broken").unwrap();
        assert!(!is_trusted(&agent, &work), "unreadable");
    }

    #[test]
    fn choices_are_pi_s_options_with_the_parent_when_there_is_one() {
        let labels: Vec<String> = choices(Path::new("/work/app")).into_iter().map(|c| c.label).collect();
        assert_eq!(
            labels,
            ["Trust", "Trust parent folder (/work)", "Do not trust"],
            "the parent option sits between the two"
        );
        let root: Vec<String> = choices(Path::new("/")).into_iter().map(|c| c.label).collect();
        assert_eq!(root, ["Trust", "Do not trust"], "the root has no parent");
        let parent = &choices(Path::new("/work/app"))[1];
        assert_eq!(
            parent.updates,
            [(PathBuf::from("/work"), Some(true)), (PathBuf::from("/work/app"), None)],
            "trusting the parent drops the folder's own decision"
        );
    }

    #[test]
    fn saved_choice_is_the_one_with_the_saved_decision_and_folder() {
        let saved = Saved {
            path: PathBuf::from("/work"),
            trusted: true,
        };
        let options = choices(Path::new("/work/app"));
        assert!(
            !is_saved(&options[0], Some(&saved)),
            "trust of the folder is not the parent's"
        );
        assert!(is_saved(&options[1], Some(&saved)));
        assert!(!is_saved(&options[2], Some(&saved)));
        assert!(!is_saved(&options[1], None));
    }

    #[test]
    fn writes_pi_s_format_with_sorted_keys_and_a_newline() {
        let dir = tempfile::tempdir().unwrap();
        let app = folder(dir.path(), "work/app");
        let store = Store::new(dir.path());
        store.set_many(&[(app.clone(), Some(true))]).unwrap();
        let text = std::fs::read_to_string(dir.path().join("trust.json")).unwrap();
        // The key is JSON-escaped in the file: a Windows path's backslashes are written as `\\`.
        let key = serde_json::to_string(&app.to_string_lossy()).unwrap();
        let expected = format!("{{\n  {key}: true\n}}\n");
        assert_eq!(text, expected);
        let other = folder(dir.path(), "work/alpha");
        store.set_many(&[(other.clone(), Some(false))]).unwrap();
        let text = std::fs::read_to_string(dir.path().join("trust.json")).unwrap();
        let other_key = serde_json::to_string(&other.to_string_lossy()).unwrap();
        assert_eq!(text, format!("{{\n  {other_key}: false,\n  {key}: true\n}}\n"));
        let keys: Vec<String> = store.read().unwrap().into_keys().collect();
        assert_eq!(keys, [other.display().to_string(), app.display().to_string()]);
    }

    #[test]
    fn the_stored_key_never_has_the_verbatim_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let app = folder(dir.path(), "work/app");
        assert!(!app.to_string_lossy().starts_with(r"\\?\"), "{}", app.display());
        let store = Store::new(dir.path());
        store.set_many(&[(app.clone(), Some(true))]).unwrap();
        let keys: Vec<String> = store.read().unwrap().into_keys().collect();
        assert_eq!(keys, [app.to_string_lossy().into_owned()]);
        assert!(keys.iter().all(|k| !k.starts_with(r"\\?\")), "{keys:?}");
        assert_eq!(store.entry(&app).unwrap().unwrap().path, app);
    }

    #[test]
    fn the_nearest_saved_ancestor_decides_and_a_null_entry_is_no_decision() {
        let dir = tempfile::tempdir().unwrap();
        let work = folder(dir.path(), "work");
        let app = folder(dir.path(), "work/app/src");
        let store = Store::new(dir.path());
        assert_eq!(store.entry(&app).unwrap(), None);
        store.set_many(&[(work.clone(), Some(true))]).unwrap();
        assert_eq!(
            store.entry(&app).unwrap(),
            Some(Saved {
                path: work.clone(),
                trusted: true
            })
        );
        store
            .set_many(&[(app.parent().unwrap().to_path_buf(), Some(false))])
            .unwrap();
        let inherited = store.entry(&app).unwrap().unwrap();
        assert!(!inherited.trusted, "the nearer decision wins");
        assert_eq!(
            decision_text(&app, Some(&inherited)),
            format!("untrusted (inherited from {})", inherited.path.display())
        );
        store.set_many(&[(app.parent().unwrap().to_path_buf(), None)]).unwrap();
        assert_eq!(store.entry(&app).unwrap().unwrap().path, work);
        // A null entry, which `set_many` never writes but Pi's format allows, leaves the ancestor to decide.
        let data = serde_json::json!({ (app.to_string_lossy()): null, (work.to_string_lossy()): true });
        std::fs::write(dir.path().join("trust.json"), data.to_string()).unwrap();
        assert_eq!(
            store.entry(&app).unwrap(),
            Some(Saved {
                path: work,
                trusted: true
            })
        );
    }

    #[test]
    fn a_trust_store_that_is_not_pi_s_format_is_an_error_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::write(dir.path().join("trust.json"), "[]").unwrap();
        assert_eq!(
            store.entry(dir.path()).unwrap_err(),
            format!("Invalid trust store {}: expected an object", store.path.display())
        );
        std::fs::write(dir.path().join("trust.json"), "{\"/x\": \"yes\"}").unwrap();
        let err = store.set_many(&[(PathBuf::from("/y"), Some(true))]).unwrap_err();
        assert!(err.contains("value for \"/x\" must be true, false, or null"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("trust.json")).unwrap(),
            "{\"/x\": \"yes\"}",
            "nothing was written"
        );
    }

    #[test]
    fn the_title_says_none_or_the_saved_decision() {
        let folder = PathBuf::from("/work/app");
        assert_eq!(decision_text(&folder, None), "none");
        let own = Saved {
            path: folder.clone(),
            trusted: false,
        };
        assert_eq!(decision_text(&folder, Some(&own)), "untrusted (/work/app)");
    }
}
