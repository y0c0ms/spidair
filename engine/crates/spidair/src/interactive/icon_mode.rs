//! The icon mode of the interactive host, from `status-line.icons` of the spidair config file. Node reads the same key
//! (`extensions/status-line/icons.ts` `parseIconMode`). One difference on purpose: `nerd` is Rust-only (Node has no Nerd
//! glyphs and maps it to unicode).
//!
//! Values: `nerd` (the default), `unicode`, `ascii`. Unset, unreadable, unknown or not a string: nerd. One exception:
//! when neither layer sets the key, on a Windows legacy console (no `WT_SESSION`, `TERM_PROGRAM`, `WEZTERM_PANE` or
//! `WEZTERM_EXECUTABLE`) the default is ascii, as Node's `defaultIconMode`. The repo config does not set the key on
//! purpose: Node reads it too, and setting it would change Node's own default on a legacy Windows console. A font
//! without Nerd glyphs cannot be detected from a terminal app (no portable query for glyph coverage); set `ascii` or
//! `unicode` then.

use std::path::{Path, PathBuf};

use serde_json::Value;
use spidair_subagents::discovery;
use spidair_tui::prompt_frame::icons::{IconMode, parse_icon_mode};

use crate::cmd_auto_compact::user_settings_path;
use crate::config::Env;
use crate::skills::config_path;

/// The config file that holds the repo layer of `status-line.icons`: the file the subagent settings come from. That is
/// `SPIDAIR_CONFIG`, else `config/spidair.config.json` in the repo above the binary (`discovery::locate`), else the
/// user's `~/.config/spidair/config.json` (the same rule as `subagents::subagent_settings_found`).
pub(crate) fn config_file(env: &Env, exe: Option<&Path>) -> PathBuf {
    discovery::locate(env.get("SPIDAIR_CONFIG").as_deref(), exe).unwrap_or_else(|| config_path(env))
}

/// The icon mode the two layers ask for, as Node's `loadConfig` merges them: the repo config, then the user settings
/// file (`SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json`). The user layer wins per key, so a
/// `status-line.icons` there overrides the repo value. When neither layer sets the key (missing or unreadable files
/// too) the mode is [`default_mode`]: nerd, or ascii in a Windows legacy console.
pub(crate) fn load(env: &Env, exe: Option<&Path>) -> IconMode {
    let user = icons_in_file(&user_settings_path(env));
    let repo = icons_in_file(&config_file(env, exe));
    user.or(repo)
        .map_or_else(|| default_mode(env, cfg!(windows)), |value| mode_of(&value))
}

/// The mode when no layer names one: nerd, except in a Windows legacy console (Windows, and none of `WT_SESSION`,
/// `TERM_PROGRAM`, `WEZTERM_PANE`, `WEZTERM_EXECUTABLE` set), where it is ascii. Node's `defaultIconMode` has the
/// same rule.
fn default_mode(env: &Env, windows: bool) -> IconMode {
    let modern = ["WT_SESSION", "TERM_PROGRAM", "WEZTERM_PANE", "WEZTERM_EXECUTABLE"]
        .iter()
        .any(|name| env.get(name).is_some());
    if windows && !modern {
        IconMode::Ascii
    } else {
        IconMode::Nerd
    }
}

/// The raw `status-line.icons` value of the file, when the file names one.
fn icons_in_file(path: &Path) -> Option<Value> {
    icons_in(&std::fs::read_to_string(path).ok()?)
}

/// The raw `status-line.icons` value in the config text. Invalid JSON, a `status-line` that is not an object, or a
/// missing key: None. Node's `namespaceIn` gives the same empty namespace for those.
fn icons_in(text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    value.get("status-line")?.as_object()?.get("icons").cloned()
}

/// The mode a raw value names. Only a string can name one; anything else is nerd.
fn mode_of(value: &Value) -> IconMode {
    value.as_str().map_or(IconMode::Nerd, parse_icon_mode)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_subagents::{RunNode, RunStatus};
    use spidair_tui::Theme;
    use spidair_tui::app::{App, UiRequest};
    use spidair_tui::panel::settings::PanelSettings;
    use spidair_tui::panel::side::icons::{self, ViewIcon};

    use super::*;

    /// The env of a child with `HOME` at `home`. The user settings file is `home`'s own unless `user` names one.
    /// `WT_SESSION` is set so the terminal counts as a modern one: without it a Windows test process is a legacy console
    /// and the default mode is ascii there, while the same env on another OS gives nerd (see
    /// [`a_legacy_windows_console_defaults_to_ascii_else_nerd`]).
    fn env_with_user(config: Option<&Path>, user: Option<&Path>, home: &Path) -> Env {
        let mut vars = vec![
            ("HOME".to_owned(), home.display().to_string()),
            ("WT_SESSION".to_owned(), "test".to_owned()),
        ];
        if let Some(path) = config {
            vars.push(("SPIDAIR_CONFIG".to_owned(), path.display().to_string()));
        }
        let user = user.map_or_else(|| home.join("no-user-settings.json"), Path::to_path_buf);
        vars.push(("SPIDAIR_USER_SETTINGS".to_owned(), user.display().to_string()));
        Env::fixed(vars)
    }

    fn env_with(config: Option<&Path>, home: &Path) -> Env {
        env_with_user(config, None, home)
    }

    /// The mode the config text names, nerd when it names none.
    fn mode_of_text(text: &str) -> IconMode {
        icons_in(text).as_ref().map_or(IconMode::Nerd, mode_of)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn config_with_icons(value: &str) -> String {
        serde_json::json!({ "status-line": { "icons": value } }).to_string()
    }

    #[test]
    fn the_value_names_the_mode() {
        assert_eq!(mode_of_text(&config_with_icons("ascii")), IconMode::Ascii);
        assert_eq!(mode_of_text(&config_with_icons("nerd")), IconMode::Nerd);
        assert_eq!(mode_of_text(&config_with_icons("unicode")), IconMode::Unicode);
    }

    #[test]
    fn unknown_missing_or_non_string_values_are_nerd() {
        assert_eq!(mode_of_text(&config_with_icons("emoji")), IconMode::Nerd);
        assert_eq!(mode_of_text(&config_with_icons("ASCII")), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"status-line": {"icons": 3}}"#), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"status-line": {"icons": null}}"#), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"status-line": {"icons": ["ascii"]}}"#), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"status-line": {}}"#), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"status-line": "ascii"}"#), IconMode::Nerd);
        assert_eq!(mode_of_text(r#"{"other": {"icons": "ascii"}}"#), IconMode::Nerd);
        assert_eq!(mode_of_text("not json"), IconMode::Nerd);
    }

    #[test]
    fn missing_file_is_nerd() {
        let home = tempfile::tempdir().unwrap();
        let env = env_with(Some(&home.path().join("nope.json")), home.path());
        assert_eq!(load(&env, None), IconMode::Nerd);
    }

    #[test]
    fn a_legacy_windows_console_defaults_to_ascii_else_nerd() {
        let none = Env::fixed(Vec::<(String, String)>::new());
        assert_eq!(default_mode(&none, true), IconMode::Ascii);
        assert_eq!(default_mode(&none, false), IconMode::Nerd);
        for var in ["WT_SESSION", "TERM_PROGRAM", "WEZTERM_PANE", "WEZTERM_EXECUTABLE"] {
            let env = Env::fixed([(var, "x")]);
            assert_eq!(
                default_mode(&env, true),
                IconMode::Nerd,
                "{var} marks a modern terminal"
            );
        }
    }

    #[test]
    fn an_explicit_value_wins_over_the_legacy_console_default() {
        let none = Env::fixed(Vec::<(String, String)>::new());
        assert_eq!(default_mode(&none, true), IconMode::Ascii);
        // `load` only asks `default_mode` when no layer names a mode; a named one is returned as is.
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        write(&repo, &config_with_icons("unicode"));
        let env = env_with(Some(&repo), root.path());
        assert_eq!(load(&env, None), IconMode::Unicode);
        write(&repo, r#"{"status-line": {"icons": 3}}"#);
        assert_eq!(load(&env, None), IconMode::Nerd, "a non-string value is a value: nerd");
    }

    #[test]
    fn spidair_config_names_the_file_and_wins_over_the_repo_file() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        write(&repo.join("config/spidair.config.json"), &config_with_icons("unicode"));
        let exe = repo.join("bin/spidair");
        write(&root.path().join("override.json"), &config_with_icons("ascii"));
        let home = root.path().join("home");

        let env = env_with(Some(&root.path().join("override.json")), &home);
        assert_eq!(load(&env, Some(&exe)), IconMode::Ascii, "SPIDAIR_CONFIG is read");

        write(&repo.join("config/spidair.config.json"), &config_with_icons("ascii"));
        let env = env_with(None, &home);
        assert_eq!(
            load(&env, Some(&exe)),
            IconMode::Ascii,
            "else the repo config above the binary"
        );
    }

    #[test]
    fn nerd_is_read_from_the_bundled_config() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("repo/bin/spidair");
        write(
            &root.path().join("repo/config/spidair.config.json"),
            &config_with_icons("nerd"),
        );
        let env = env_with(None, &root.path().join("home"));
        assert_eq!(load(&env, Some(&exe)), IconMode::Nerd);
    }

    #[test]
    fn no_config_anywhere_falls_back_to_the_user_file() {
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".config/spidair/config.json"),
            &config_with_icons("ascii"),
        );
        let env = env_with(None, home.path());
        assert_eq!(load(&env, None), IconMode::Ascii);
    }

    #[test]
    fn the_user_settings_value_wins_over_the_repo_value() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        let user = root.path().join("user-settings.json");
        write(&repo, &config_with_icons("unicode"));
        write(&user, &config_with_icons("ascii"));
        let env = env_with_user(Some(&repo), Some(&user), root.path());
        assert_eq!(load(&env, None), IconMode::Ascii);
    }

    #[test]
    fn the_user_file_missing_gives_the_repo_value() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        write(&repo, &config_with_icons("ascii"));
        let env = env_with_user(Some(&repo), Some(&root.path().join("nope.json")), root.path());
        assert_eq!(load(&env, None), IconMode::Ascii);
    }

    #[test]
    fn both_files_missing_is_nerd() {
        let root = tempfile::tempdir().unwrap();
        let env = env_with_user(
            Some(&root.path().join("no-repo.json")),
            Some(&root.path().join("no-user.json")),
            root.path(),
        );
        assert_eq!(load(&env, None), IconMode::Nerd);
    }

    #[test]
    fn a_broken_user_file_gives_the_repo_value() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        let user = root.path().join("user-settings.json");
        write(&repo, &config_with_icons("ascii"));
        write(&user, "{ not json");
        let env = env_with_user(Some(&repo), Some(&user), root.path());
        assert_eq!(load(&env, None), IconMode::Ascii);
    }

    #[test]
    fn the_user_key_wins_per_key_and_a_user_file_without_the_key_keeps_the_repo_value() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        let user = root.path().join("user-settings.json");
        write(&repo, &config_with_icons("nerd"));
        write(&user, r#"{"status-line": {"other": true}}"#);
        let env = env_with_user(Some(&repo), Some(&user), root.path());
        assert_eq!(load(&env, None), IconMode::Nerd);
        write(&user, r#"{"status-line": "ascii"}"#);
        assert_eq!(
            load(&env, None),
            IconMode::Nerd,
            "a status-line that is not an object is no namespace"
        );
    }

    #[test]
    fn the_user_default_path_is_the_home_user_settings_file() {
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".config/spidair/user-settings.json"),
            &config_with_icons("ascii"),
        );
        let env = Env::fixed([("HOME", home.path().display().to_string())]);
        assert_eq!(load(&env, None), IconMode::Ascii);
    }

    /// The screen text of an App built with the mode `load` gives for the config text (None: a config without the key),
    /// one run in the side panel.
    fn screen_for(config: &str) -> String {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("repo/bin/spidair");
        write(&root.path().join("repo/config/spidair.config.json"), config);
        let env = env_with(None, &root.path().join("home"));

        let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
        app.set_icon_mode(load(&env, Some(&exe)));
        let run = RunNode {
            pid: None,
            id: "r1".into(),
            parent: None,
            agent: "runner".into(),
            model: None,
            thinking: None,
            task: "task".into(),
            status: RunStatus::Running,
            depth: 0,
            cwd: "/w".into(),
            worktree: None,
            output: "/w/out.md".into(),
            started_ms: 1_700_000_000_000,
            ended_ms: None,
            turns: 1,
            tool_calls: 1,
            tokens: 1,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "reading".into(),
            question: None,
            children: vec![],
        };
        app.handle_ui(UiRequest::SetRuns(vec![run]), Instant::now());
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        (0..30)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_owned())
            .collect()
    }

    /// An App built with `status-line.icons: "ascii"` draws the side strip with the ASCII glyph of its view, not the
    /// unicode one.
    #[test]
    fn an_ascii_config_draws_the_side_strip_in_ascii() {
        let screen = screen_for(&config_with_icons("ascii"));
        let ascii = icons::glyph(ViewIcon::Agents, IconMode::Ascii);
        let unicode = icons::glyph(ViewIcon::Agents, IconMode::Unicode);
        assert!(screen.contains(ascii), "the ascii glyph {ascii:?} is drawn");
        assert!(!screen.contains(unicode), "the unicode glyph {unicode:?} is not drawn");
    }

    /// A config without the key gives nerd: the side strip draws the Nerd glyph, and the prompt frame (same mode, via
    /// `App::set_icon_mode`) still draws its unicode border. The header rows with Nerd glyphs are the snapshots
    /// `header_nerd_60` and `header_nerd_36` in `spidair-tui/src/panel/side/header.rs`.
    #[test]
    fn a_config_without_the_key_draws_nerd_glyphs_and_the_unicode_frame() {
        let screen = screen_for(r#"{"status-line": {}}"#);
        let nerd = icons::glyph(ViewIcon::Agents, IconMode::Nerd);
        let unicode = icons::glyph(ViewIcon::Agents, IconMode::Unicode);
        assert!(screen.contains(nerd), "the nerd glyph {nerd:?} is drawn");
        assert!(!screen.contains(unicode), "the unicode glyph {unicode:?} is not drawn");
        assert!(screen.contains("╭─"), "the prompt frame keeps its unicode border");
    }
}
