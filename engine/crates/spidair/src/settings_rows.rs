//! The rows of `/settings`: one source per owner of settings.json keys, built on the page model of
//! [`spidair_tui::settings`]. Each source reads its keys the way the engine reads them, shows the value the engine uses
//! when a key is absent (or invalid), and names where a change is saved. The panel lists the rows; the host saves a
//! change with [`crate::cmd_io::save_setting`] or [`spidair_search::set_provider_enabled`].
//!
//! The web search providers are the one group read from `web-search.json`, the file both engines route through, so a
//! change is saved there and not in settings.json. The subagent limits and the skill injection are read from other
//! files, and the secret guard and the status line are not wired: none of them has a row.

use std::path::Path;

use serde_json::{Value, json};
use spidair::config::DEFAULT_THINKING_LEVEL;
use spidair_approve::Mode;
use spidair_search::{PARALLEL_WARNING, Provider, WebSearchSettings};
use spidair_tui::paste_file::DEFAULT_MIN_LINES;
use spidair_tui::settings::{Registry, RowKind, SaveKey, SettingRow, number_value};
use spidair_types::ThinkingLevel;

use crate::cmd_io;

/// The owners, in the panel's order: each group is listed where its first owner is.
pub(crate) fn registry() -> Registry {
    let mut registry = Registry::default();
    registry.register("tui", view);
    registry.register("thinking", model);
    registry.register("brief", prompt);
    registry.register("panel", side_panel);
    registry.register("paste-file", paste_file);
    registry.register("approval", approval);
    registry.register("cache-control", cache);
    registry
}

/// The rows for the agent dir: those of settings.json (a missing or unreadable file gives the defaults), then the web
/// search providers of `web-search.json`.
pub(crate) fn for_agent_dir(agent_dir: &Path) -> Vec<SettingRow> {
    let settings = cmd_io::read_settings(&agent_dir.join("settings.json")).unwrap_or_else(|_| json!({}));
    let mut rows = registry().rows(&settings);
    rows.extend(search_providers(&WebSearchSettings::load(agent_dir)));
    rows
}

/// The notice after a change to `value` at `save`: where it was saved, and when it takes effect.
pub(crate) fn saved_notice(save: &SaveKey, value: &Value) -> String {
    let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
    match save {
        SaveKey::Setting { path } => {
            let key = path.join(".");
            let when = if key == "defaultThinkingLevel" {
                "Takes effect at the next session."
            } else {
                "Takes effect at the next start."
            };
            format!("Saved {key}: {text}. {when}")
        }
        SaveKey::SearchProvider { id } => {
            let state = if value.as_bool() == Some(true) { "on" } else { "off" };
            format!("Saved web-search.json {id}: {state}. Takes effect at the next start.")
        }
    }
}

/// The value at `path` of settings.json, if present.
fn lookup<'a>(settings: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(settings, |at, key| at.get(*key))
}

/// One row: its id is its save path (`tui.bootAnimation`), its group the panel's heading.
fn row(group: &str, path: &[&str], label: &str, kind: RowKind, value: Value, help: &str) -> SettingRow {
    SettingRow {
        id: path.join("."),
        group: group.into(),
        label: label.into(),
        kind,
        value,
        help: help.into(),
        warn: None,
        save: Some(SaveKey::Setting {
            path: path.iter().map(|key| (*key).to_owned()).collect(),
        }),
    }
}

/// One toggle per web search provider, in the engine's own order: on when `web-search.json`'s
/// `searchRouting.providers` names it, and saved there, in that one list both engines route through. Parallel carries
/// its privacy warning while it is on.
fn search_providers(settings: &WebSearchSettings) -> Vec<SettingRow> {
    Provider::ALL
        .into_iter()
        .map(|provider| {
            let on = settings.providers.contains(&provider);
            SettingRow {
                id: format!("web-search.{}", provider.id()),
                group: "Web search".into(),
                label: provider.label().into(),
                kind: RowKind::Toggle,
                value: json!(on),
                help: provider.help().into(),
                warn: (provider == Provider::Parallel && on).then(|| PARALLEL_WARNING.to_owned()),
                save: Some(SaveKey::SearchProvider {
                    id: provider.id().into(),
                }),
            }
        })
        .collect()
}

/// A toggle's value: the saved boolean, else `default`.
fn toggle(settings: &Value, path: &[&str], default: bool) -> Value {
    json!(lookup(settings, path).and_then(Value::as_bool).unwrap_or(default))
}

/// A choice's value and its warning: the saved string when it is one of `allowed`, else `default` with a warning
/// that names the saved value.
fn choice(settings: &Value, path: &[&str], allowed: &[&str], default: &str) -> (Value, Option<String>) {
    match lookup(settings, path) {
        None | Some(Value::Null) => (json!(default), None),
        Some(Value::String(text)) if allowed.contains(&text.as_str()) => (json!(text), None),
        Some(other) => (
            json!(default),
            Some(format!(
                "{other} is not one of {}: {default} is used",
                allowed.join(", ")
            )),
        ),
    }
}

/// A number's value and its warning: the saved whole number when it is in `min..=max`, else `default` with a warning.
fn number(settings: &Value, path: &[&str], default: f64, min: f64, max: f64) -> (Value, Option<String>) {
    match lookup(settings, path) {
        None | Some(Value::Null) => (number_value(default), None),
        Some(saved) => match saved.as_f64() {
            Some(n) if n.fract() == 0.0 && (min..=max).contains(&n) => (number_value(n), None),
            _ => (
                number_value(default),
                Some(format!(
                    "{saved} is not a whole number from {min} to {max}: {default} is used"
                )),
            ),
        },
    }
}

/// The settings the engine reads at start from `tui`: the boot animation.
fn view(settings: &Value) -> Vec<SettingRow> {
    vec![row(
        "View",
        &["tui", "bootAnimation"],
        "Boot animation",
        RowKind::Toggle,
        toggle(settings, &["tui", "bootAnimation"], true),
        "The start-up animation. SPIDAIR_BOOT, when set, overrides it. Takes effect at the next start.",
    )]
}

/// The default thinking level of a new session.
fn model(settings: &Value) -> Vec<SettingRow> {
    let levels: Vec<&str> = ThinkingLevel::ALL.iter().map(|level| level.as_str()).collect();
    let path = ["defaultThinkingLevel"];
    let (value, warn) = choice(settings, &path, &levels, DEFAULT_THINKING_LEVEL.as_str());
    let mut row = row(
        "Model",
        &path,
        "Thinking level of new sessions",
        RowKind::Choice(levels.iter().map(|level| (*level).to_owned()).collect()),
        value,
        "The thinking level a new session starts with. Takes effect at the next session.",
    );
    row.warn = warn;
    vec![row]
}

/// Whether the workspace brief is sent. Unset, `spidair_brief::brief_enabled` turns it on for interactive (and subagent
/// and rpc) runs and off for headless ones, which is what Node's print run does on the wire.
fn prompt(settings: &Value) -> Vec<SettingRow> {
    vec![row(
        "Prompt",
        &["workspaceBrief", "enabled"],
        "Workspace brief",
        RowKind::Toggle,
        toggle(settings, &["workspaceBrief", "enabled"], false),
        "Sends the workspace brief with each prompt. Unset: on in interactive, off in headless (print/benchmark) runs.",
    )]
}

/// The side panel's block (`panel`, read at start by `PanelSettings::from_json`).
fn side_panel(settings: &Value) -> Vec<SettingRow> {
    let (width, width_warn) = number(settings, &["panel", "maxWidthPct"], 60.0, 1.0, 100.0);
    let (images, images_warn) = choice(settings, &["panel", "images"], &["auto", "on", "off"], "auto");
    let mut width_row = row(
        "Side panel",
        &["panel", "maxWidthPct"],
        "Diagram width, % of the terminal",
        RowKind::Number {
            min: Some(1.0),
            max: Some(100.0),
            step: 5.0,
        },
        width,
        "Most of the terminal width the diagram viewer may take, from 1 to 100. Takes effect at the next start.",
    );
    width_row.warn = width_warn;
    let mut images_row = row(
        "Side panel",
        &["panel", "images"],
        "Images",
        RowKind::Choice(vec!["auto".into(), "on".into(), "off".into()]),
        images,
        "Whether image views are drawn: auto (when the terminal can), on or off. Takes effect at the next start.",
    );
    images_row.warn = images_warn;
    vec![
        width_row,
        images_row,
        row(
            "Side panel",
            &["panel", "autoOpenBrowser"],
            "Browser opens by itself",
            RowKind::Toggle,
            toggle(settings, &["panel", "autoOpenBrowser"], true),
            "Opens a browser view in the side panel by itself. Takes effect at the next start.",
        ),
    ]
}

/// The paste-file block (`paste-file`, read at start by `PasteFileConfig::from_json`): a big paste becomes a file.
fn paste_file(settings: &Value) -> Vec<SettingRow> {
    // The default is a small constant; the conversion is exact.
    let default_lines = f64::from(u16::try_from(DEFAULT_MIN_LINES).unwrap_or_default());
    let (lines, lines_warn) = number(settings, &["paste-file", "minLines"], default_lines, 1.0, f64::INFINITY);
    let mut lines_row = row(
        "Paste file",
        &["paste-file", "minLines"],
        "Lines before a paste is a file",
        RowKind::Number {
            min: Some(1.0),
            max: None,
            step: 5.0,
        },
        lines,
        "The smallest paste, in lines, that is saved as a file. Takes effect at the next start.",
    );
    lines_row.warn = lines_warn;
    vec![
        row(
            "Paste file",
            &["paste-file", "enabled"],
            "Paste file",
            RowKind::Toggle,
            toggle(settings, &["paste-file", "enabled"], true),
            "Big pastes in a prompt are saved as files. Takes effect at the next start.",
        ),
        row(
            "Paste file",
            &["paste-file", "ask"],
            "Ask before saving a paste",
            RowKind::Toggle,
            toggle(settings, &["paste-file", "ask"], true),
            "On: ask before a big paste is saved as a file. Off: save it without asking. Takes effect at the next start.",
        ),
        lines_row,
    ]
}

/// The tool approval mode the session starts in (`approval.mode`; `--approve` and the inherited mode override it).
fn approval(settings: &Value) -> Vec<SettingRow> {
    let modes: Vec<&str> = Mode::ALL.iter().map(|mode| mode.as_str()).collect();
    let path = ["approval", "mode"];
    let (value, warn) = choice(settings, &path, &modes, Mode::Yolo.as_str());
    let mut row = row(
        "Approval",
        &path,
        "Tool approval mode",
        RowKind::Choice(modes.iter().map(|mode| (*mode).to_owned()).collect()),
        value,
        "ask, cached, write or yolo. Absent: yolo. --approve and an inherited mode override it. Takes effect at the next start.",
    );
    // The engine stops at start on a mode it does not know, instead of using the default.
    row.warn = warn.map(|_| {
        format!(
            "{} is not a mode: spidair does not start until it is fixed",
            lookup(settings, &path).unwrap_or(&Value::Null)
        )
    });
    vec![row]
}

/// The main conversation's prompt-cache lifetime (`cache-control.retention`, Node's key): `long` asks for 1 h,
/// `short` for 5 min. Subagents always use 5 min; `PI_CACHE_RETENTION` overrides both.
fn cache(settings: &Value) -> Vec<SettingRow> {
    let choices = ["long", "short"];
    let path = ["cache-control", "retention"];
    let (value, warn) = choice(settings, &path, &choices, "long");
    let mut row = row(
        "Prompt cache",
        &path,
        "Cache lifetime (main session)",
        RowKind::Choice(choices.iter().map(|c| (*c).to_owned()).collect()),
        value,
        "long: 1 hour, pauses up to an hour stay cached, cache writes cost 2x input. short: 5 minutes, writes cost \
         1.25x. Subagents always use 5 minutes. Absent: long. Takes effect at the next start.",
    );
    row.warn = warn.map(|_| {
        format!(
            "{} is not long or short: long is used",
            lookup(settings, &path).unwrap_or(&Value::Null)
        )
    });
    vec![row]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(settings: &Value) -> Vec<SettingRow> {
        registry().rows(settings)
    }

    /// The search provider rows as `/settings` shows them, from `web-search.json` alone.
    fn search_rows(json_text: &str) -> Vec<SettingRow> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("web-search.json"), json_text).unwrap();
        search_providers(&WebSearchSettings::load(dir.path()))
    }

    fn find<'a>(rows: &'a [SettingRow], id: &str) -> &'a SettingRow {
        rows.iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("no row {id}"))
    }

    #[test]
    fn every_row_has_its_key_its_group_and_its_default_when_absent() {
        let rows = rows_of(&json!({}));
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "tui.bootAnimation",
                "defaultThinkingLevel",
                "workspaceBrief.enabled",
                "panel.maxWidthPct",
                "panel.images",
                "panel.autoOpenBrowser",
                "paste-file.enabled",
                "paste-file.ask",
                "paste-file.minLines",
                "approval.mode",
                "cache-control.retention",
            ]
        );
        let groups: Vec<&str> = rows.iter().map(|row| row.group.as_str()).collect();
        assert_eq!(
            groups,
            [
                "View",
                "Model",
                "Prompt",
                "Side panel",
                "Side panel",
                "Side panel",
                "Paste file",
                "Paste file",
                "Paste file",
                "Approval",
                "Prompt cache",
            ]
        );
        assert_eq!(find(&rows, "tui.bootAnimation").value, json!(true));
        assert_eq!(find(&rows, "defaultThinkingLevel").value, json!("medium"));
        assert_eq!(find(&rows, "workspaceBrief.enabled").value, json!(false));
        assert_eq!(find(&rows, "panel.maxWidthPct").value, json!(60));
        assert_eq!(find(&rows, "panel.images").value, json!("auto"));
        assert_eq!(find(&rows, "panel.autoOpenBrowser").value, json!(true));
        assert_eq!(find(&rows, "paste-file.minLines").value, json!(25));
        assert_eq!(find(&rows, "approval.mode").value, json!("yolo"));
        assert_eq!(find(&rows, "cache-control.retention").value, json!("long"));
        assert!(rows.iter().all(|row| row.warn.is_none()));
        rows.iter().for_each(assert_saved_at_its_id);
    }

    /// The rows of settings.json save a change at the path their id names.
    fn assert_saved_at_its_id(row: &SettingRow) {
        match row.save.as_ref() {
            Some(SaveKey::Setting { path }) => {
                assert_eq!(path.join("."), row.id, "a change is saved under the row's id");
            }
            other => panic!("{} is saved with {other:?}", row.id),
        }
    }

    #[test]
    fn the_search_providers_are_rows_of_their_own_group() {
        let rows = search_rows("{}");
        let got: Vec<(&str, &str, bool)> = rows
            .iter()
            .map(|row| (row.id.as_str(), row.label.as_str(), row.value == json!(true)))
            .collect();
        assert_eq!(
            got,
            [
                ("web-search.searxng", "SearXNG", true),
                ("web-search.duckduckgo", "DuckDuckGo", true),
                ("web-search.parallel-mcp", "Parallel (free, no key)", false),
            ]
        );
        assert!(rows.iter().all(|row| row.group == "Web search"));
        assert!(rows.iter().all(|row| row.kind == RowKind::Toggle));
        assert!(rows.iter().all(|row| row.warn.is_none()), "Parallel is off");
        let saved: Vec<&SaveKey> = rows.iter().filter_map(|row| row.save.as_ref()).collect();
        assert_eq!(
            saved,
            [
                &SaveKey::SearchProvider { id: "searxng".into() },
                &SaveKey::SearchProvider {
                    id: "duckduckgo".into()
                },
                &SaveKey::SearchProvider {
                    id: "parallel-mcp".into()
                },
            ]
        );
        // Its settings entry carries the warning, as the help does.
        let parallel = search_rows(r#"{"searchRouting":{"providers":["parallel-mcp"]}}"#);
        let row = find(&parallel, "web-search.parallel-mcp");
        assert_eq!(row.value, json!(true));
        assert_eq!(row.warn.as_deref(), Some(PARALLEL_WARNING));
        assert!(row.help.contains("Not private"), "{}", row.help);
        assert_eq!(find(&parallel, "web-search.searxng").value, json!(false));
    }

    #[test]
    fn the_rows_of_the_agent_dir_are_the_settings_then_the_search_providers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"panel":{"images":"off"}}"#).unwrap();
        std::fs::write(
            dir.path().join("web-search.json"),
            r#"{"searchRouting":{"providers":["duckduckgo"]}}"#,
        )
        .unwrap();
        let rows = for_agent_dir(dir.path());
        let groups: Vec<&str> = rows.iter().map(|row| row.group.as_str()).collect();
        assert_eq!(groups.last(), Some(&"Web search"));
        assert_eq!(find(&rows, "panel.images").value, json!("off"));
        assert_eq!(find(&rows, "web-search.duckduckgo").value, json!(true));
        assert_eq!(find(&rows, "web-search.searxng").value, json!(false));
    }

    #[test]
    fn the_saved_values_show() {
        let settings = json!({
            "tui": {"bootAnimation": false},
            "defaultThinkingLevel": "high",
            "workspaceBrief": {"enabled": true},
            "panel": {"maxWidthPct": 40, "images": "off", "autoOpenBrowser": false},
            "paste-file": {"enabled": false, "ask": false, "minLines": 10},
            "approval": {"mode": "cached"},
            "cache-control": {"retention": "short"},
        });
        let rows = rows_of(&settings);
        assert_eq!(find(&rows, "tui.bootAnimation").value, json!(false));
        assert_eq!(find(&rows, "defaultThinkingLevel").value, json!("high"));
        assert_eq!(find(&rows, "workspaceBrief.enabled").value, json!(true));
        assert_eq!(find(&rows, "panel.maxWidthPct").value, json!(40));
        assert_eq!(find(&rows, "panel.images").value, json!("off"));
        assert_eq!(find(&rows, "panel.autoOpenBrowser").value, json!(false));
        assert_eq!(find(&rows, "paste-file.enabled").value, json!(false));
        assert_eq!(find(&rows, "paste-file.ask").value, json!(false));
        assert_eq!(find(&rows, "paste-file.minLines").value, json!(10));
        assert_eq!(find(&rows, "approval.mode").value, json!("cached"));
        assert_eq!(find(&rows, "cache-control.retention").value, json!("short"));
    }

    #[test]
    fn an_invalid_saved_value_shows_the_default_with_a_warning() {
        let rows = rows_of(&json!({
            "panel": {"maxWidthPct": 500, "images": "sometimes"},
            "defaultThinkingLevel": "warp",
            "approval": {"mode": "always-ask"},
            "paste-file": {"minLines": 0},
        }));
        let width = find(&rows, "panel.maxWidthPct");
        assert_eq!(width.value, json!(60));
        assert!(width.warn.as_deref().unwrap_or_default().contains("500"));
        assert!(find(&rows, "panel.images").warn.is_some());
        assert_eq!(find(&rows, "defaultThinkingLevel").value, json!("medium"));
        let mode = find(&rows, "approval.mode");
        assert!(
            mode.warn.as_deref().unwrap_or_default().contains("always-ask"),
            "{mode:?}"
        );
        assert!(find(&rows, "paste-file.minLines").warn.is_some());
    }

    #[test]
    fn the_choices_are_the_engine_values() {
        let rows = rows_of(&json!({}));
        let choices = |id: &str| match &find(&rows, id).kind {
            RowKind::Choice(list) => list.clone(),
            other => panic!("{id} is {other:?}"),
        };
        assert_eq!(choices("approval.mode"), ["ask", "cached", "write", "yolo"]);
        assert_eq!(
            choices("defaultThinkingLevel"),
            ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(choices("panel.images"), ["auto", "on", "off"]);
    }

    #[test]
    fn the_saved_keys_are_the_ones_the_engine_reads() {
        // Each reader is the engine's own: a value saved by a row is what the reader takes.
        let saved = |path: &[&str], value: Value| {
            let mut settings = json!({});
            cmd_io::set_path(&mut settings, path, value);
            settings
        };
        let panel = saved(&["panel", "maxWidthPct"], json!(35));
        assert_eq!(
            spidair_tui::panel::settings::PanelSettings::from_json(&panel)
                .unwrap()
                .max_width_pct,
            35
        );
        let lines = saved(&["paste-file", "minLines"], json!(12));
        assert_eq!(
            spidair_tui::paste_file::PasteFileConfig::from_json(&lines["paste-file"]).min_lines,
            12
        );
        let level = saved(&["defaultThinkingLevel"], json!("low"));
        let config: spidair::config::Settings = serde_json::from_value(level).unwrap();
        assert_eq!(config.thinking_level(), Some(ThinkingLevel::Low));
        let brief = saved(&["workspaceBrief", "enabled"], json!(true));
        let config: spidair::config::Settings = serde_json::from_value(brief).unwrap();
        assert_eq!(config.workspace_brief.enabled, Some(true));
    }

    #[test]
    fn the_notice_says_the_key_the_value_and_when_it_takes_effect() {
        let key = |path: &[&str]| SaveKey::Setting {
            path: path.iter().map(|k| (*k).to_owned()).collect::<Vec<String>>(),
        };
        assert_eq!(
            saved_notice(&key(&["tui", "bootAnimation"]), &json!(false)),
            "Saved tui.bootAnimation: false. Takes effect at the next start."
        );
        assert_eq!(
            saved_notice(&key(&["defaultThinkingLevel"]), &json!("high")),
            "Saved defaultThinkingLevel: high. Takes effect at the next session."
        );
        assert_eq!(
            saved_notice(
                &SaveKey::SearchProvider {
                    id: "parallel-mcp".into()
                },
                &json!(true)
            ),
            "Saved web-search.json parallel-mcp: on. Takes effect at the next start."
        );
    }
}
