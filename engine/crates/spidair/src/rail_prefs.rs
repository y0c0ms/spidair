//! The run panel's width, kept in `ui-prefs.json` of the agent directory under `subagents-tree.railWidthPct` (the
//! key the Node side panel reads and writes). Other keys of the file, and other keys of the namespace, are kept.

use std::io;
use std::path::Path;

use serde_json::{Map, Value};
use spidair_tui::panel::clamp_rail_width_pct;
use spidair_types::settings_file::{self, ChangeError, FileKind};

/// The prefs file under the agent directory.
const FILE: &str = "ui-prefs.json";
/// The namespace the side panel keeps its prefs under.
const NAMESPACE: &str = "subagents-tree";
/// The key of the rail's width, percent of the screen.
const KEY: &str = "railWidthPct";

/// The key of the collapsed state (a bool).
const COLLAPSED_KEY: &str = "sidePanelCollapsed";
/// The key of the last tab (a view id string).
const TAB_KEY: &str = "sidePanelTab";

/// The side panel's saved layout: collapsed or expanded, and the last tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct SideLayout {
    /// The user collapsed the panel to its rail.
    pub(crate) collapsed: bool,
    /// The view id of the last tab, when one was saved.
    pub(crate) tab: Option<String>,
}

/// The namespace object of the prefs file under `agent_dir`, when it is there and readable.
fn read_namespace(agent_dir: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(agent_dir.join(FILE)).ok()?;
    let mut prefs: Value = serde_json::from_str(&text).ok()?;
    match prefs.get_mut(NAMESPACE)?.take() {
        Value::Object(ns) => Some(ns),
        _ => None,
    }
}

/// The saved layout under `agent_dir`. A missing file reads as a first launch, and so does a collapsed state that is
/// missing or not a bool, the saved tab included.
pub(crate) fn read_layout(agent_dir: &Path) -> SideLayout {
    // Start on the icon rail. The rail shows which tabs exist and takes one click (or Alt+4/5/6) to open; an expanded
    // column on an empty Agents view drew nothing at all, which read as "the panel is broken".
    let first_launch = SideLayout {
        collapsed: true,
        tab: None,
    };
    let Some(ns) = read_namespace(agent_dir) else {
        return first_launch;
    };
    // A missing or bad collapsed state is a first launch, not a column that may draw nothing.
    let Some(collapsed) = ns.get(COLLAPSED_KEY).and_then(Value::as_bool) else {
        return first_launch;
    };
    SideLayout {
        collapsed,
        tab: ns.get(TAB_KEY).and_then(Value::as_str).map(str::to_owned),
    }
}

/// The saved rail width under `agent_dir`, held to the range. `None` when there is no file, no such key, or the key
/// is not a whole number.
pub(crate) fn read(agent_dir: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(agent_dir.join(FILE)).ok()?;
    let prefs: Value = serde_json::from_str(&text).ok()?;
    let pct = prefs.get(NAMESPACE)?.get(KEY)?.as_u64()?;
    Some(clamp_rail_width_pct(u16::try_from(pct).unwrap_or(u16::MAX)))
}

/// Saves `pct` as the rail width under `agent_dir`, keeping the rest of the file. A file that is not a JSON object
/// is replaced, as the side panel does.
pub(crate) fn write(agent_dir: &Path, pct: u16) -> io::Result<()> {
    update(agent_dir, |ns| {
        ns.insert(KEY.into(), Value::from(clamp_rail_width_pct(pct)));
    })
}

/// Saves the collapsed state and the last tab under `agent_dir`, keeping the rest of the file.
pub(crate) fn write_layout(agent_dir: &Path, collapsed: bool, tab: &str) -> io::Result<()> {
    update(agent_dir, |ns| {
        ns.insert(COLLAPSED_KEY.into(), Value::from(collapsed));
        ns.insert(TAB_KEY.into(), Value::from(tab));
    })
}

/// Lets `set` change the namespace the prefs file has now.
fn update(agent_dir: &Path, set: impl FnOnce(&mut Map<String, Value>)) -> io::Result<()> {
    settings_file::change_text(&agent_dir.join(FILE), FileKind::Settings, |text| {
        let mut prefs = text
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(text).ok())
            .unwrap_or_default();
        set(settings_file::object_at(&mut prefs, NAMESPACE));
        Ok((Some(format!("{:#}\n", Value::Object(prefs))), ()))
    })
    .map_err(|e: ChangeError| io::Error::other(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_saved_width_is_read_at_the_next_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(read(dir.path()), None, "no file, no width");
        write(dir.path(), 40).expect("write");
        assert_eq!(read(dir.path()), Some(40));
    }

    #[test]
    fn prefs_write_keeps_the_other_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let before = r#"{"theme":"dark","subagents-tree":{"treeSplitPct":50,"railWidthPct":30},"other":{"a":1}}"#;
        std::fs::write(dir.path().join(FILE), before).expect("seed");
        write(dir.path(), 35).expect("write");
        let text = std::fs::read_to_string(dir.path().join(FILE)).expect("read");
        let prefs: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(prefs["theme"], "dark");
        assert_eq!(prefs["other"]["a"], 1);
        assert_eq!(prefs["subagents-tree"]["treeSplitPct"], 50);
        assert_eq!(prefs["subagents-tree"]["railWidthPct"], 35);
        assert_eq!(read(dir.path()), Some(35));
    }

    #[test]
    fn prefs_read_clamps_and_ignores_bad_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(FILE);
        std::fs::write(&path, r#"{"subagents-tree":{"railWidthPct":5}}"#).expect("seed");
        assert_eq!(read(dir.path()), Some(20));
        std::fs::write(&path, r#"{"subagents-tree":{"railWidthPct":"wide"}}"#).expect("seed");
        assert_eq!(read(dir.path()), None);
        std::fs::write(&path, "not json").expect("seed");
        assert_eq!(read(dir.path()), None);
        write(dir.path(), 90).expect("write");
        // Read from the file: `read` holds the value to the range itself.
        let prefs: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(
            prefs["subagents-tree"]["railWidthPct"], 65,
            "a write is held to the range too"
        );
    }

    #[test]
    fn prefs_layout_is_saved_and_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            read_layout(dir.path()),
            SideLayout {
                collapsed: true,
                tab: None
            },
            "a first launch starts on the rail"
        );
        write_layout(dir.path(), true, "diagrams").expect("write");
        let want = SideLayout {
            collapsed: true,
            tab: Some("diagrams".into()),
        };
        assert_eq!(read_layout(dir.path()), want);
        // The expanded state too: collapsed is also what a first launch reads.
        write_layout(dir.path(), false, "files").expect("write");
        let want = SideLayout {
            collapsed: false,
            tab: Some("files".into()),
        };
        assert_eq!(read_layout(dir.path()), want);
    }

    #[test]
    fn prefs_layout_write_keeps_the_width_and_the_other_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let before = r#"{"theme":"dark","subagents-tree":{"railWidthPct":30,"treeSplitPct":50}}"#;
        std::fs::write(dir.path().join(FILE), before).expect("seed");
        write_layout(dir.path(), false, "files").expect("write");
        let prefs: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(FILE)).expect("read")).expect("json");
        assert_eq!(prefs["theme"], "dark");
        assert_eq!(prefs["subagents-tree"]["treeSplitPct"], 50);
        assert_eq!(prefs["subagents-tree"]["railWidthPct"], 30);
        assert_eq!(prefs["subagents-tree"]["sidePanelCollapsed"], false);
        assert_eq!(prefs["subagents-tree"]["sidePanelTab"], "files");
        write(dir.path(), 40).expect("width");
        assert_eq!(
            read_layout(dir.path()).tab.as_deref(),
            Some("files"),
            "a width save keeps the layout"
        );
        assert_eq!(read(dir.path()), Some(40));
    }

    #[test]
    fn prefs_layout_with_a_bad_collapsed_value_drops_the_saved_tab() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(FILE),
            r#"{"subagents-tree":{"sidePanelCollapsed":"yes","sidePanelTab":"git"}}"#,
        )
        .expect("seed");
        assert_eq!(
            read_layout(dir.path()),
            SideLayout {
                collapsed: true,
                tab: None
            },
            "a non-boolean collapsed state behaves like a first launch, tab included"
        );
    }

    #[test]
    fn prefs_layout_ignores_bad_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"subagents-tree":{"sidePanelCollapsed":"yes","sidePanelTab":7}}"#,
        )
        .expect("seed");
        assert_eq!(
            read_layout(dir.path()),
            SideLayout {
                collapsed: true,
                tab: None
            },
            "bad values fall back to the first-launch layout (the rail)"
        );
        std::fs::write(&path, "not json").expect("seed");
        assert_eq!(
            read_layout(dir.path()),
            SideLayout {
                collapsed: true,
                tab: None
            }
        );
    }

    /// One of the writers of `racing_width_writes`: 200 rounds, each after the barrier. Returns its failed writes.
    fn racing_width_writer(
        write: fn(&Path, u16, &std::sync::Barrier) -> io::Result<()>,
        path: &Path,
        i: u16,
        barrier: &std::sync::Barrier,
        seam: &std::sync::Barrier,
    ) -> Vec<String> {
        (0..200u16)
            .filter_map(|round| {
                barrier.wait();
                write(path, 20 + i * 10 + round % 5, seam).err().map(|e| e.to_string())
            })
            .collect()
    }

    /// Four threads write the rail width of one agent directory, 200 rounds each, all four in step (a barrier per round). The
    /// writes share a `seam` barrier, which a write may wait on between its temp write and its rename. Returns the writes that failed.
    fn racing_width_writes(write: fn(&Path, u16, &std::sync::Barrier) -> io::Result<()>) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let seam = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut writers = Vec::new();
        for i in 0..4u16 {
            let (path, barrier, seam) = (dir.path().to_path_buf(), barrier.clone(), seam.clone());
            writers.push(std::thread::spawn(move || {
                racing_width_writer(write, &path, i, &barrier, &seam)
            }));
        }
        writers.into_iter().flat_map(|w| w.join().expect("writer")).collect()
    }

    /// `write` for `racing_width_writes`: the real code has no pause, so the seam is not waited on.
    fn write_without_seam(agent_dir: &Path, pct: u16, _seam: &std::sync::Barrier) -> io::Result<()> {
        write(agent_dir, pct)
    }

    /// The rail width written by several threads at once: every write succeeds.
    #[test]
    fn concurrent_rail_width_writes_all_succeed() {
        let errors = racing_width_writes(write_without_seam);
        assert!(errors.is_empty(), "rail width writes failed: {errors:?}");
    }

    /// The fixed temp name of the prefs file is found by the same race: a write fails when another thread renamed the
    /// temp file it was about to rename. The write pauses at the seam between its temp write and its rename, so all four
    /// write before any renames.
    // The naive shape fails by ENOENT on the second rename, a Unix behaviour; Windows renames differently, so the proof runs on Unix only (the real-code race test runs everywhere).
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "the race found the fixed temp name")]
    fn the_fixed_temp_name_of_the_prefs_is_found_by_the_race() {
        fn fixed_name_write(agent_dir: &Path, pct: u16, seam: &std::sync::Barrier) -> io::Result<()> {
            let tmp = agent_dir.join(format!("{FILE}.tmp"));
            let written = std::fs::write(&tmp, format!("{{\"{KEY}\": {pct}}}"));
            seam.wait();
            written?;
            std::fs::rename(tmp, agent_dir.join(FILE))
        }
        let errors = racing_width_writes(fixed_name_write);
        assert!(errors.is_empty(), "the race found the fixed temp name: {errors:?}");
    }

    #[test]
    fn prefs_saved_at_the_same_time_by_two_sessions_all_stay() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        for round in 0..40_u16 {
            std::fs::write(dir.join(FILE), "{}").expect("seed");
            let pct = 20 + round % 40;
            std::thread::scope(|scope| {
                scope.spawn(|| write(dir, pct).expect("the width"));
                scope.spawn(|| write_layout(dir, false, "files").expect("the layout"));
            });
            assert_eq!(read(dir), Some(pct), "round {round}");
            assert_eq!(read_layout(dir).tab.as_deref(), Some("files"), "round {round}");
        }
    }
}
