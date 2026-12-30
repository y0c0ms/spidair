//! The tests of the Settings tab rows (see `settings_rows`): the rows of each owner, their defaults, their saves and
//! the extension and search-provider rows. Kept in their own file so `settings_rows.rs` stays under its line budget.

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
#[expect(
    clippy::too_many_lines,
    reason = "a voice worker: the shape follows the protocol steps and the event loop"
)]
fn every_row_has_its_key_and_its_group() {
    let rows = rows_of(&json!({}));
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "tui.bootAnimation",
            "workspaceBrief.enabled",
            "retry.waitForUsageReset",
            "retry.maxWaitHours",
            "panel.maxWidthPct",
            "panel.images",
            "panel.autoOpenBrowser",
            "paste-file.enabled",
            "paste-file.ask",
            "paste-file.minLines",
            "approval.mode",
            "cache-control.retention",
            "voice.startWithVoice",
            "voice.mode",
            "voice.silenceMs",
            "voice.bargeIn",
            "voice.bargeInWithoutCanceller",
            "voice.ignoreOtherAudio",
            "voice.speed",
            "voice.acknowledge",
            "voice.spokenProgressSec",
            "voice.sttUrl",
            "voice.sttModel",
            "voice.ttsUrl",
            "voice.voice",
            "voice.allowRemoteEndpoints",
            "voice.inputDevice",
            "voice.outputDevice",
            "voice.echoCanceller",
            "voice.lastCheck",
            "voice.wakeWord",
            "voice.wakePhrase",
            "voice.enrol",
            "voice.debugClips",
            "voice.privacy.logged",
            "voice.privacy.transcripts",
            "voice.privacy.delete",
        ]
    );
    let groups: Vec<&str> = rows.iter().map(|row| row.group.as_str()).collect();
    assert_eq!(
        groups,
        [
            "View",
            "Prompt",
            "Usage limits",
            "Usage limits",
            "Side panel",
            "Side panel",
            "Side panel",
            "Paste file",
            "Paste file",
            "Paste file",
            "Approval",
            "Prompt cache",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
            "Voice",
        ]
    );
}

#[test]
fn every_row_shows_its_default_when_absent() {
    let rows = rows_of(&json!({}));
    assert_eq!(find(&rows, "tui.bootAnimation").value, json!(true));
    assert_eq!(
        find(&rows, "workspaceBrief.enabled").value,
        json!(true),
        "unset: the brief is sent to an interactive run, so the row shows on"
    );
    assert_eq!(find(&rows, "panel.maxWidthPct").value, json!(60));
    assert_eq!(find(&rows, "panel.images").value, json!("auto"));
    assert_eq!(find(&rows, "panel.autoOpenBrowser").value, json!(true));
    assert_eq!(find(&rows, "paste-file.enabled").value, json!(true));
    assert_eq!(find(&rows, "paste-file.ask").value, json!(true));
    assert_eq!(find(&rows, "paste-file.minLines").value, json!(25));
    assert_eq!(find(&rows, "approval.mode").value, json!("yolo"));
    assert_eq!(find(&rows, "cache-control.retention").value, json!("long"));
    assert!(rows.iter().all(|row| row.warn.is_none()));
    // A row with no save key is a read-only value or an action (the voice statements and buttons): it has no setting to
    // save, so only the rows that save are checked for their id.
    rows.iter()
        .filter(|row| row.save.is_some())
        .for_each(assert_saved_at_its_id);
    assert!(
        rows.iter()
            .filter(|row| row.save.is_none())
            .all(|row| matches!(row.kind, RowKind::Buttons(_))),
        "a row with no save key is a value or an action"
    );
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
fn the_usage_limit_rows_show_what_a_request_does() {
    let shown = |settings: &Value| {
        let rows = rows_of(settings);
        let hours = find(&rows, "retry.maxWaitHours");
        (
            find(&rows, "retry.waitForUsageReset").value.clone(),
            hours.value.clone(),
            hours.warn.is_some(),
        )
    };
    assert_eq!(shown(&json!({})), (json!(true), json!(167), false));
    let set = json!({"retry": {"waitForUsageReset": false, "maxWaitHours": 12}});
    assert_eq!(shown(&set), (json!(false), json!(12), false));
    let past = json!({"retry": {"maxWaitHours": 500}});
    assert_eq!(
        shown(&past),
        (json!(true), json!(167), true),
        "the value used, and a warning"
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
    assert_eq!(mode.value, json!("yolo"));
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
        let mut settings = serde_json::Map::new();
        spidair_types::settings_file::set_path(&mut settings, path, value);
        Value::Object(settings)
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
        &ids[..5],
        [
            "session.model",
            "session.thinking",
            "session.cacheRetention",
            "session.actions",
            "session.update"
        ]
    );
    assert!(rows[..5].iter().all(|row| row.section == Section::Session));
    assert!(rows[5..].iter().all(|row| row.section == Section::Harness));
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
    // The update button only checks: an install is offered by the screen after a check found a newer release.
    let RowKind::Buttons(buttons) = &find(&rows, "session.update").kind else {
        panic!("a button")
    };
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0].label, "Check for new version");
    assert_eq!(buttons[0].command, "update check");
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
        saved_notice(&SaveKey::Pins { before: Vec::new() }, &json!(["/work"])),
        "Pinned folders saved."
    );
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
            "every":{"type":"integer","minimum":1,"default":3,"x-row":{"label":"Every","group":"Approval","step":2}},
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
            whole: true,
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
    // The group is not the last of the tab, so a row put at the end would not have these neighbours.
    assert_eq!(merged[at - 1].id, "approval.mode", "listed inside the group it names");
    assert_eq!(merged[at + 1].id, "cache-control.retention", "before the next group");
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
    assert!(find(&launcher, "theme").warn.is_none(), "the launcher's name is known");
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
