//! The rows of the Settings tab: the Session rows (the model, the thinking level and the cache lifetime of this session,
//! kept on the session file, and the Restart and update-check actions) first, then the Harness rows: the appearance (theme and
//! glyph tier), one source per owner of settings.json keys, the web search providers of `web-search.json`, and the rows
//! the enabled extensions declare (see `spidair_extmgr::declared_rows`). The rows are built on the page model of
//! [`spidair_tui::settings`]. Each source reads its keys the way the engine reads them, shows the value the engine uses
//! when a key is absent (or invalid), and names where a change is saved. The tab lists the rows; the host saves a change
//! with [`crate::cmd_io::save_setting`], [`spidair_search::set_provider_enabled`] or the session.
//!
//! The web search providers are the one group read from `web-search.json`, the file both engines route through, so a
//! change is saved there and not in settings.json. The subagent limits and the skill injection are read from other
//! files, and the status line's other keys are not wired: none of them has a row. The secret guard's row is added by the
//! host (`guard_settings::row`), which knows the folder it is judged in.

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
use spidair_types::{LONGEST_WAIT_HOURS, ThinkingLevel};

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
    registry.register("retry", usage_limits);
    registry.register("panel", side_panel);
    registry.register("paste-file", paste_file);
    registry.register("approval", approval);
    registry.register("cache-control", cache);
    registry.register("voice", crate::settings_voice::rows);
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
/// chooses its own), and the actions: the action bar with Restart (`/restart`), then the update check (`/update check`).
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
    vec![model, thinking, cache, action_bar(), update_row()]
}

/// The action bar of the Session section: Manage skills and Restart, each a slash command the host runs.
fn action_bar() -> SettingRow {
    SettingRow {
        id: "session.actions".into(),
        section: Section::Session,
        owner: None,
        group: String::new(),
        label: String::new(),
        kind: RowKind::Buttons(vec![
            Button {
                label: "Manage skills".into(),
                tone: Tone::Accent,
                command: "skills".into(),
            },
            Button {
                label: "Restart".into(),
                tone: Tone::Accent,
                command: "restart".into(),
            },
        ]),
        value: Value::Null,
        help: "Manage skills: the skills this session sees, each on or off for this session or by default, and the \
               skill shop (/skills). Restart: restarts into the installed spidair and reopens this session (/restart); \
               running jobs and subagents are listed first, with a confirm."
            .into(),
        warn: None,
        save: None,
    }
}

/// The update row, on a line of its own so it fits a narrow panel. Its button only checks: the screen swaps in the
/// install button when a check finds a newer release for this platform (`UiRequest::SetUpdate`). The help is one line
/// and names the running version.
fn update_row() -> SettingRow {
    SettingRow {
        id: "session.update".into(),
        section: Section::Session,
        owner: None,
        group: String::new(),
        label: String::new(),
        kind: RowKind::Buttons(vec![Button {
            label: "Check for new version".into(),
            tone: Tone::Ok,
            command: "update check".into(),
        }]),
        value: Value::Null,
        help: format!(
            "Running {}{}",
            env!("CARGO_PKG_VERSION"),
            if crate::build_identity::is_dev_build() {
                " (dev)"
            } else {
                ""
            }
        ),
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
        DeclaredKind::Number { min, max, step, whole } => RowKind::Number {
            min: *min,
            max: *max,
            step: *step,
            whole: *whole,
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
        SaveKey::Pins { .. } => "Pinned folders saved.".to_owned(),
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
        "Sends the workspace brief with the first prompt of a conversation. Unset: on in interactive, off in headless (print/benchmark) runs.",
    )]
}

/// What a model request does when a usage window is used up (`retry`, read at start by `Settings::longest_wait`).
fn usage_limits(settings: &Value) -> Vec<SettingRow> {
    let most = f64::from(LONGEST_WAIT_HOURS);
    let (hours, warn) = number(settings, &["retry", "maxWaitHours"], most, 1.0, most);
    let wait = row(
        "Usage limits",
        &["retry", "waitForUsageReset"],
        "Wait for the reset",
        RowKind::Toggle,
        toggle(settings, &["retry", "waitForUsageReset"], true),
        "When a usage window (5-hour, weekly) is used up, or the provider refuses a request (403), the turn waits and then \
         continues by itself. Esc stops waiting. Off: the turn fails at once. Takes effect at the next start.",
    );
    let mut longest = row(
        "Usage limits",
        &["retry", "maxWaitHours"],
        "Longest wait, hours",
        RowKind::Number {
            min: Some(1.0),
            max: Some(most),
            step: 1.0,
            whole: true,
        },
        hours,
        "A turn waits this long at most, from 1 to 167 hours (6 days 23 hours). A reset later than that fails the turn at \
         once. Takes effect at the next start.",
    );
    longest.warn = warn;
    vec![wait, longest]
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
            whole: true,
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
            whole: true,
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
mod tests;
