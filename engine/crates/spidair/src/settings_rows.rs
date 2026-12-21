//! The rows of the Settings tab: the Session rows (the model, the thinking level and the cache lifetime of this session,
//! kept on the session file, and the Restart and Update actions) first, then the Harness rows: the appearance (theme and
//! glyph tier), one source per owner of settings.json keys, the web search providers of `web-search.json`, and the rows
//! the enabled extensions declare (see `spidair_extmgr::declared_rows`). The rows are built on the page model of
//! [`spidair_tui::settings`]. Each source reads its keys the way the engine reads them, shows the value the engine uses
//! when a key is absent (or invalid), and names where a change is saved. The tab lists the rows; the host saves a change
//! with [`crate::cmd_io::save_setting`], [`spidair_search::set_provider_enabled`] or the session.
//!
//! The web search providers are the one group read from `web-search.json`, the file both engines route through, so a
//! change is saved there and not in settings.json. The subagent limits and the skill injection are read from other
//! files, and the secret guard and the status line's other keys are not wired: none of them has a row.

use std::path::Path;

use serde_json::{Value, json};
use spidair_approve::Mode;
use spidair_brief::brief_enabled;
use spidair_extmgr::{
    DeclaredKind, DeclaredRow, ExtConfig, ExtState, builtin_manifests, declared_rows, discover_user, resolve,
};
use spidair_search::{PARALLEL_WARNING, Provider, WebSearchSettings};
use spidair_tui::panel::side::jobs::shell_detect::{SystemHost, detected};
use spidair_tui::paste_file::DEFAULT_MIN_LINES;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::settings::{
    Button, Registry, RowKind, SaveKey, Section, SessionKey, SettingRow, Tone, number_value, pins,
};
use spidair_types::ThinkingLevel;

use crate::cmd_io;
use crate::ext_cli::{host_version, scanned_id};

/// The values of the session the Session rows show: the model in use, the thinking level in use with the levels its
/// model supports, and the session's own prompt-cache choice (`None`: the harness value applies).
pub(crate) struct SessionValues {
    /// The model in use, as `provider/id`.
    pub(crate) model: String,
    /// The thinking level in use.
    pub(crate) thinking: ThinkingLevel,
    /// The levels the model supports, lowest first.
    pub(crate) levels: Vec<ThinkingLevel>,
    /// The session's cache lifetime: `Some(true)` for 1 h, `Some(false)` for 5 min, `None` when it has none.
    pub(crate) cache_long: Option<bool>,
}

/// The owners, in the panel's order: each group is listed where its first owner is.
pub(crate) fn registry() -> Registry {
    let mut registry = Registry::default();
    registry.register("tui", view);
    registry.register("brief", prompt);
    registry.register("panel", side_panel);
    registry.register("paste-file", paste_file);
    registry.register("approval", approval);
    registry.register("cache-control", cache);
    registry
}

/// The rows of the Settings tab for the agent dir and `session`: the Session rows, then the appearance rows (theme and
/// glyph tier), then those of settings.json (a missing or unreadable file gives the defaults), then the web search
/// providers of `web-search.json`, then the rows of the enabled extensions, each put after the last row of its group.
pub(crate) fn for_agent_dir(
    agent_dir: &Path,
    extensions: &Path,
    session: &SessionValues,
    icons: IconMode,
) -> Vec<SettingRow> {
    let settings = cmd_io::read_settings(&agent_dir.join("settings.json")).unwrap_or_else(|_| json!({}));
    let mut rows = session_rows(&settings, session);
    rows.extend(appearance_rows(&settings, agent_dir, icons));
    rows.extend(registry().rows(&settings));
    rows.extend(pins::with_pins(&[], &pins::pins_of(&settings)));
    rows.push(crate::jobs_shell::row(
        &SystemHost,
        &settings,
        detected(),
        std::env::var("SPIDAIR_SHELL").ok().as_deref(),
    ));
    rows.extend(search_providers(&WebSearchSettings::load(agent_dir)));
    for row in extension_rows(&settings, extensions) {
        insert_in_group(&mut rows, row);
    }
    rows
}

/// Puts a Harness row after the last Harness row of its group, or at the end when the group is new.
fn insert_in_group(rows: &mut Vec<SettingRow>, row: SettingRow) {
    let last = rows
        .iter()
        .rposition(|other| other.section == row.section && other.group == row.group);
    match last {
        Some(at) => rows.insert(at + 1, row),
        None => rows.push(row),
    }
}

/// The Session rows: the model of this session (a button opens the model picker, as `/model` does), the thinking level
/// (`/thinking` records it), the session's cache lifetime (the cache row shows the harness value until the session
/// chooses its own), and the action bar: Restart (`/restart`) and Update (`/update`).
fn session_rows(settings: &Value, session: &SessionValues) -> Vec<SettingRow> {
    let model = SettingRow {
        id: "session.model".into(),
        section: Section::Session,
        owner: None,
        group: "Model".into(),
        label: "Model".into(),
        kind: RowKind::Buttons(vec![Button {
            label: "Change…".into(),
            tone: Tone::Accent,
            command: "model".into(),
        }]),
        value: json!(session.model),
        help: "The model of this session. Change… opens the model picker (/model).".into(),
        warn: None,
        save: None,
    };
    let levels: Vec<String> = session.levels.iter().map(|level| level.as_str().to_owned()).collect();
    let thinking = SettingRow {
        id: "session.thinking".into(),
        section: Section::Session,
        owner: None,
        group: "Model".into(),
        label: "Thinking level (this session)".into(),
        kind: RowKind::Choice(levels),
        value: json!(session.thinking.as_str()),
        help:
            "The thinking level of this session, from the levels its model supports. Takes effect at the next message."
                .into(),
        warn: None,
        save: Some(SaveKey::Session {
            key: SessionKey::Thinking,
        }),
    };
    let (harness, _) = cache_choice(settings);
    let shown = match session.cache_long {
        Some(true) => "long",
        Some(false) => "short",
        None => harness,
    };
    let cache = SettingRow {
        id: "session.cacheRetention".into(),
        section: Section::Session,
        owner: None,
        group: "Prompt cache".into(),
        label: "Cache lifetime (this session)".into(),
        kind: RowKind::Choice(vec!["long".into(), "short".into()]),
        value: json!(shown),
        help:
            "long: 1 hour, short: 5 minutes, for this session only. Until it is changed here, the new-sessions value \
               applies. Subagents always use 5 minutes. Takes effect at the next request."
                .into(),
        warn: None,
        save: Some(SaveKey::Session {
            key: SessionKey::CacheRetention,
        }),
    };
    vec![model, thinking, cache, action_bar()]
}

/// The action bar of the Session section: Restart and Update, each a slash command the host runs (`/restart`, `/update`).
fn action_bar() -> SettingRow {
    SettingRow {
        id: "session.actions".into(),
        section: Section::Session,
        owner: None,
        group: String::new(),
        label: String::new(),
        kind: RowKind::Buttons(vec![
            Button {
                label: "Restart".into(),
                tone: Tone::Accent,
                command: "restart".into(),
            },
            Button {
                label: format!("Update · {}", env!("CARGO_PKG_VERSION")),
                tone: Tone::Ok,
                command: "update".into(),
            },
        ]),
        value: Value::Null,
        help: "Restart: restarts into the installed spidair and reopens this session (/restart); running jobs and subagents \
               are listed first, with a confirm. Update: installs the newest signed release, then offers the restart \
               (/update). The label is the version running now: /update check looks for a newer one."
            .into(),
        warn: None,
        save: None,
    }
}

/// The appearance rows, in the View group: the theme (the built-in ones and the user's `themes/*.json`, saved as the
/// top-level `theme`; the screen previews a theme as the cursor moves, and Enter saves it), and the glyph tier (the tier
/// in use, saved to the user's settings file, where the tier is read from).
fn appearance_rows(settings: &Value, agent_dir: &Path, icons: IconMode) -> Vec<SettingRow> {
    let themes = spidair_tui::theme::choices(&agent_dir.join(spidair_tui::theme::USER_THEMES_DIR));
    // The launcher writes its own name for the default (`spidair-minimal`), the same theme as `dark`.
    let mut allowed: Vec<&str> = themes.iter().map(String::as_str).collect();
    allowed.push("spidair-minimal");
    let (value, warn) = choice(settings, &["theme"], &allowed, "dark");
    let value = if value == json!("spidair-minimal") {
        json!("dark")
    } else {
        value
    };
    let mut theme = row(
        "View",
        &["theme"],
        "Theme",
        RowKind::Choice(themes),
        value,
        "The colours of the whole screen. Moving through the choices shows each at once; Enter keeps the theme and saves \
         it to settings.json, Esc goes back to the saved one. Your own themes are the *.json files of the agent's themes \
         folder.",
    );
    theme.warn = warn;
    let mut glyphs = row(
        "View",
        &["status-line", "icons"],
        "Glyphs",
        RowKind::Choice(
            ["auto", "nerd", "unicode", "ascii"]
                .iter()
                .map(|tier| (*tier).to_owned())
                .collect(),
        ),
        json!(icons.as_str()),
        "The icon set in use: nerd needs a Nerd Font, unicode works in most fonts, ascii works in any terminal. auto picks \
         nerd in WezTerm, Ghostty and herdr and unicode elsewhere. Saved to your user settings file and applied at once; \
         SPIDAIR_GLYPHS overrides it.",
    );
    glyphs.save = Some(SaveKey::UserSetting {
        path: vec!["status-line".into(), "icons".into()],
    });
    vec![theme, glyphs]
}

/// The rows the enabled extensions declare (`x-row` in their `settings.schema.json`, see `spidair_extmgr::declared_rows`),
/// of the active and validated extensions only: the built-ins and the user extensions of `extensions`. A row is saved at
/// `nativeExtensions.settings.<extension>.<key>`, where the extension reads its settings; its value is the saved one (the
/// schema has checked it: a value it refuses refuses the extension), else the declared default.
fn extension_rows(settings: &Value, extensions: &Path) -> Vec<SettingRow> {
    let builtin = builtin_manifests();
    let user = discover_user(extensions).unwrap_or_default();
    let config = ExtConfig::from_settings_value(settings).unwrap_or_default();
    let compiled: Vec<&str> = builtin.iter().map(scanned_id).collect();
    let mut rows = Vec::new();
    for entry in resolve(&builtin, &user, &config, &host_version(), &compiled)
        .iter()
        .filter(|entry| matches!(entry.state, ExtState::Active | ExtState::Validated))
    {
        let schema = builtin
            .iter()
            .chain(user.iter())
            .find(|scanned| scanned_id(scanned) == entry.id)
            .and_then(|scanned| scanned.loaded.as_ref().ok())
            .and_then(|loaded| loaded.schema.as_ref());
        if let Some(schema) = schema {
            rows.extend(
                declared_rows(schema)
                    .iter()
                    .map(|declared| extension_row(&entry.id, declared, settings)),
            );
        }
    }
    rows
}

/// The Settings row of one row `declared` by extension `extension`, with the extension as its owner (the plug).
fn extension_row(extension: &str, declared: &DeclaredRow, settings: &Value) -> SettingRow {
    let path = ["nativeExtensions", "settings", extension, declared.key.as_str()];
    let saved = lookup(settings, &path);
    let kind = match &declared.kind {
        DeclaredKind::Toggle => RowKind::Toggle,
        DeclaredKind::Choice(list) => RowKind::Choice(list.clone()),
        DeclaredKind::Number { min, max, step } => RowKind::Number {
            min: *min,
            max: *max,
            step: *step,
        },
    };
    SettingRow {
        id: path.join("."),
        section: Section::Harness,
        owner: Some(extension.to_owned()),
        group: declared.group.clone(),
        label: declared.label.clone(),
        kind,
        value: saved.cloned().unwrap_or_else(|| declared.default.clone()),
        help: declared.help.clone(),
        warn: None,
        save: Some(SaveKey::Setting {
            path: path.iter().map(|key| (*key).to_owned()).collect(),
        }),
    }
}

/// The notice after a change to `value` at `save`: where it was saved, and when it takes effect.
pub(crate) fn saved_notice(save: &SaveKey, value: &Value) -> String {
    let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
    match save {
        SaveKey::Setting { path } if path.as_slice() == ["theme"] => format!("Theme {text} saved."),
        SaveKey::Setting { path } if path.as_slice() == ["jobs", "shell"] => {
            format!("Shell saved: {text}. Takes effect at the next shell start.")
        }
        SaveKey::Setting { path } => {
            let key = path.join(".");
            format!("Saved {key}: {text}. Takes effect at the next start.")
        }
        SaveKey::UserSetting { path } => {
            format!("Saved {} in your settings: {text}. Takes effect now.", path.join("."))
        }
        SaveKey::SearchProvider { id } => {
            let state = if value.as_bool() == Some(true) { "on" } else { "off" };
            format!("Saved web-search.json {id}: {state}. Takes effect at the next start.")
        }
        SaveKey::Session { key } => match key {
            SessionKey::Thinking => {
                format!("Thinking level of this session: {text}. Takes effect at the next message.")
            }
            SessionKey::CacheRetention => {
                format!("Cache lifetime of this session: {text}. Takes effect at the next request.")
            }
        },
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
        section: Section::Harness,
        owner: None,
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
                section: Section::Harness,
                owner: None,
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

/// Whether the workspace brief is sent. Unset, `spidair_brief::brief_enabled` turns it on for interactive (and subagent
/// and rpc) runs and off for headless ones, which is what Node's print run does on the wire. The row shows the value
/// an interactive run uses, so a first toggle saves the opposite of what the row shows.
fn prompt(settings: &Value) -> Vec<SettingRow> {
    let saved = lookup(settings, &["workspaceBrief", "enabled"]).and_then(Value::as_bool);
    vec![row(
        "Prompt",
        &["workspaceBrief", "enabled"],
        "Workspace brief",
        RowKind::Toggle,
        json!(brief_enabled(Some(crate::profile::INTERACTIVE), saved)),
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
    // The browser-agent integration owns this row: the engine has no declaration path for it (it is not an engine
    // extension with a settings schema), so the row stays and carries the extension's plug.
    let mut browser = row(
        "Side panel",
        &["panel", "autoOpenBrowser"],
        "Browser opens by itself",
        RowKind::Toggle,
        toggle(settings, &["panel", "autoOpenBrowser"], true),
        "Opens a browser view in the side panel by itself. From the browser-agent extension. Takes effect at the next start.",
    );
    browser.owner = Some("browser-agent".into());
    vec![width_row, images_row, browser]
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

/// The harness's prompt-cache lifetime (`cache-control.retention`, Node's key) and its warning: `long` or `short`,
/// absent is long.
fn cache_choice(settings: &Value) -> (&'static str, Option<String>) {
    let path = ["cache-control", "retention"];
    let (value, warn) = choice(settings, &path, &["long", "short"], "long");
    let text = if value == json!("short") { "short" } else { "long" };
    (
        text,
        warn.map(|_| {
            format!(
                "{} is not long or short: long is used",
                lookup(settings, &path).unwrap_or(&Value::Null)
            )
        }),
    )
}

/// The new-sessions prompt-cache lifetime (`cache-control.retention`, Node's key): `long` asks for 1 h, `short` for
/// 5 min. A session's own choice (the Session row) wins for that session; the subagents always use 5 min.
fn cache(settings: &Value) -> Vec<SettingRow> {
    let choices = ["long", "short"];
    let path = ["cache-control", "retention"];
    let (value, warn) = cache_choice(settings);
    let mut row = row(
        "Prompt cache",
        &path,
        "Cache lifetime of new sessions",
        RowKind::Choice(choices.iter().map(|c| (*c).to_owned()).collect()),
        json!(value),
        "long: 1 hour, pauses up to an hour stay cached, cache writes cost 2x input. short: 5 minutes, writes cost \
         1.25x. A session's own choice (Session section) wins for that session. Subagents always use 5 minutes. Absent: \
         long. Takes effect at the next start.",
    );
    row.warn = warn;
    vec![row]
}

#[cfg(test)]
mod tests {
    use spidair_tui::settings::{Dir, next_value};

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
        assert_eq!(
            find(&rows, "workspaceBrief.enabled").value,
            json!(true),
            "unset: the brief is sent to an interactive run, so the row shows on"
        );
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
        let session = session_values(None);
        let rows = for_agent_dir(
            dir.path(),
            &dir.path().join("no-extensions"),
            &session,
            IconMode::Unicode,
        );
        let groups: Vec<&str> = rows.iter().map(|row| row.group.as_str()).collect();
        assert_eq!(groups.last(), Some(&"Web search"));
        assert_eq!(find(&rows, "panel.images").value, json!("off"));
        assert_eq!(find(&rows, "web-search.duckduckgo").value, json!(true));
        assert_eq!(find(&rows, "web-search.searxng").value, json!(false));
    }

    #[test]
    fn the_workspace_brief_row_shows_the_value_an_interactive_run_uses() {
        let brief = |settings: &Value| {
            let rows = rows_of(settings);
            let row = find(&rows, "workspaceBrief.enabled").clone();
            (row.value.clone(), row)
        };
        let (unset, row) = brief(&json!({}));
        assert_eq!(unset, json!(true), "the brief is sent for an unset key");
        let (off, _) = brief(&json!({"workspaceBrief": {"enabled": false}}));
        assert_eq!(off, json!(false));
        let (on, _) = brief(&json!({"workspaceBrief": {"enabled": true}}));
        assert_eq!(on, json!(true));
        assert_eq!(
            next_value(&row, &unset, Dir::Enter),
            json!(false),
            "the first toggle of an unset key saves false, what the row showed is turned off"
        );
    }

    #[test]
    fn the_saved_values_show() {
        let settings = json!({
            "tui": {"bootAnimation": false},
            "workspaceBrief": {"enabled": true},
            "panel": {"maxWidthPct": 40, "images": "off", "autoOpenBrowser": false},
            "paste-file": {"enabled": false, "ask": false, "minLines": 10},
            "approval": {"mode": "cached"},
            "cache-control": {"retention": "short"},
        });
        let rows = rows_of(&settings);
        assert_eq!(find(&rows, "tui.bootAnimation").value, json!(false));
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
            "approval": {"mode": "always-ask"},
            "paste-file": {"minLines": 0},
        }));
        let width = find(&rows, "panel.maxWidthPct");
        assert_eq!(width.value, json!(60));
        assert!(width.warn.as_deref().unwrap_or_default().contains("500"));
        assert!(find(&rows, "panel.images").warn.is_some());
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

    fn session_values(cache_long: Option<bool>) -> SessionValues {
        SessionValues {
            model: "anthropic/claude-opus-5-5".into(),
            thinking: ThinkingLevel::Medium,
            levels: vec![ThinkingLevel::Off, ThinkingLevel::Medium, ThinkingLevel::High],
            cache_long,
        }
    }

    #[test]
    fn the_session_rows_come_first_and_are_saved_on_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let rows = for_agent_dir(
            dir.path(),
            &dir.path().join("none"),
            &session_values(None),
            IconMode::Unicode,
        );
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            &ids[..4],
            [
                "session.model",
                "session.thinking",
                "session.cacheRetention",
                "session.actions"
            ]
        );
        assert!(rows[..4].iter().all(|row| row.section == Section::Session));
        assert!(rows[4..].iter().all(|row| row.section == Section::Harness));
        assert!(
            rows[1..3]
                .iter()
                .all(|row| matches!(row.save, Some(SaveKey::Session { .. })))
        );
        assert_eq!(
            find(&rows, "session.model").save,
            None,
            "the model button saves nothing"
        );
        let levels = match &find(&rows, "session.thinking").kind {
            RowKind::Choice(list) => list.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(levels, ["off", "medium", "high"], "the model's levels, lowest first");
    }

    #[test]
    fn the_session_cache_row_shows_the_harness_value_until_the_session_chooses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"cache-control":{"retention":"short"}}"#,
        )
        .unwrap();
        let none = dir.path().join("none");
        let inherited = for_agent_dir(dir.path(), &none, &session_values(None), IconMode::Unicode);
        assert_eq!(find(&inherited, "session.cacheRetention").value, json!("short"));
        let chosen = for_agent_dir(dir.path(), &none, &session_values(Some(true)), IconMode::Unicode);
        assert_eq!(find(&chosen, "session.cacheRetention").value, json!("long"));
        let harness = find(&chosen, "cache-control.retention");
        assert_eq!(
            harness.label, "Cache lifetime of new sessions",
            "the new-sessions row says what it sets"
        );
        assert_eq!(harness.value, json!("short"), "the file's value is the harness row's");
    }

    #[test]
    fn the_session_notices_say_what_changed_and_when_it_takes_effect() {
        assert_eq!(
            saved_notice(
                &SaveKey::Session {
                    key: SessionKey::CacheRetention
                },
                &json!("short")
            ),
            "Cache lifetime of this session: short. Takes effect at the next request."
        );
        assert_eq!(
            saved_notice(
                &SaveKey::Session {
                    key: SessionKey::Thinking
                },
                &json!("high")
            ),
            "Thinking level of this session: high. Takes effect at the next message."
        );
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
        assert_eq!(saved_notice(&key(&["theme"]), &json!("light")), "Theme light saved.");
        assert_eq!(
            saved_notice(
                &SaveKey::UserSetting {
                    path: vec!["status-line".into(), "icons".into()]
                },
                &json!("ascii")
            ),
            "Saved status-line.icons in your settings: ascii. Takes effect now."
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

    /// A user extension in `extensions`: its manifest and a schema with one declared row (`x-row`) and one undeclared key.
    fn write_extension(extensions: &Path, id: &str) {
        let dir = extensions.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "id = \"{id}\"\nname = \"Test\"\nversion = \"0.1.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("settings.schema.json"),
            r#"{"type":"object","properties":{
                "every":{"type":"integer","minimum":1,"default":3,"x-row":{"label":"Every","group":"Web search","step":2}},
                "hidden":{"type":"boolean"}}}"#,
        )
        .unwrap();
    }

    #[test]
    fn an_enabled_extension_adds_its_declared_rows_to_the_group_it_names_and_its_plug() {
        let dir = tempfile::tempdir().unwrap();
        let extensions = dir.path().join("extensions");
        write_extension(&extensions, "test-ext");
        let rows = extension_rows(
            &json!({"nativeExtensions": {"settings": {"test-ext": {"every": 7}}}}),
            &extensions,
        );
        assert_eq!(rows.len(), 1, "the undeclared key is not a row: {rows:?}");
        let row = &rows[0];
        assert_eq!(row.id, "nativeExtensions.settings.test-ext.every");
        assert_eq!(row.owner.as_deref(), Some("test-ext"));
        assert_eq!(row.section, Section::Harness);
        assert_eq!(row.value, json!(7), "the saved value is the one the row shows");
        assert_eq!(
            row.kind,
            RowKind::Number {
                min: Some(1.0),
                max: None,
                step: 2.0,
            }
        );
        assert_eq!(
            row.save,
            Some(SaveKey::Setting {
                path: ["nativeExtensions", "settings", "test-ext", "every"]
                    .map(str::to_owned)
                    .to_vec(),
            })
        );
        let session = session_values(None);
        let merged = for_agent_dir(dir.path(), &extensions, &session, IconMode::Unicode);
        let at = merged.iter().position(|r| r.id == row.id).unwrap_or_default();
        assert_eq!(merged[at - 1].group, "Web search", "listed inside the group it names");
    }

    #[test]
    fn a_disabled_or_refused_extension_adds_no_rows() {
        let dir = tempfile::tempdir().unwrap();
        let extensions = dir.path().join("extensions");
        write_extension(&extensions, "test-ext");
        let off = json!({"nativeExtensions": {"disabled": ["test-ext"]}});
        assert!(extension_rows(&off, &extensions).is_empty(), "switched off: no rows");
        // A saved value the schema refuses refuses the extension (`spidair_extmgr::resolve`), so it has no rows either.
        let wrong = json!({"nativeExtensions": {"settings": {"test-ext": {"every": "soon"}}}});
        assert!(extension_rows(&wrong, &extensions).is_empty(), "refused: no rows");
    }

    #[test]
    fn the_theme_row_lists_the_built_ins_and_the_saved_theme_with_a_warning_when_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let rows = for_agent_dir(
            dir.path(),
            &dir.path().join("none"),
            &session_values(None),
            IconMode::Unicode,
        );
        let theme = find(&rows, "theme");
        assert_eq!(theme.value, json!("dark"));
        assert_eq!(
            theme.kind,
            RowKind::Choice(["dark", "light", "high-contrast"].map(str::to_owned).to_vec())
        );
        std::fs::write(dir.path().join("settings.json"), r#"{"theme":"spidair-minimal"}"#).unwrap();
        let launcher = for_agent_dir(
            dir.path(),
            &dir.path().join("none"),
            &session_values(None),
            IconMode::Unicode,
        );
        assert_eq!(
            find(&launcher, "theme").value,
            json!("dark"),
            "the launcher's name is dark"
        );
        std::fs::write(dir.path().join("settings.json"), r#"{"theme":"neon"}"#).unwrap();
        let unknown = for_agent_dir(
            dir.path(),
            &dir.path().join("none"),
            &session_values(None),
            IconMode::Unicode,
        );
        assert_eq!(find(&unknown, "theme").value, json!("dark"));
        assert!(find(&unknown, "theme").warn.is_some());
    }

    #[test]
    fn the_glyph_row_shows_the_tier_in_use_and_saves_to_the_user_file() {
        let dir = tempfile::tempdir().unwrap();
        let rows = for_agent_dir(
            dir.path(),
            &dir.path().join("none"),
            &session_values(None),
            IconMode::Ascii,
        );
        let glyphs = find(&rows, "status-line.icons");
        assert_eq!(glyphs.value, json!("ascii"));
        assert_eq!(
            glyphs.save,
            Some(SaveKey::UserSetting {
                path: vec!["status-line".into(), "icons".into()],
            })
        );
    }
}
