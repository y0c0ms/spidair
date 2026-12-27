//! The glyph set of the interactive host: `status-line.icons` of the config files, and `SPIDAIR_GLYPHS`. Node reads the
//! same key (`extensions/status-line/icons.ts`).
//!
//! Values: `auto` (the default), `nerd`, `unicode`, `ascii`. `auto` is the set the terminal draws
//! ([`detect_mode`]): nerd in `WezTerm`, `Ghostty` and `herdr`, unicode
//! elsewhere, ascii never. `SPIDAIR_GLYPHS` overrides the files; there `sextant` and `quadrant` name the nerd set and its
//! art style. An unknown value, or one that is not a string, is `auto`. The user settings file wins over the repo config.
//! A terminal that bundles no Nerd Font symbols (`Windows Terminal`, a Windows console) gets unicode by `auto`; a `kitty` user
//! sets `nerd` by hand.

use std::path::{Path, PathBuf};

use serde_json::Value;
use spidair_subagents::discovery;
use spidair_tui::prompt_frame::icons::{GlyphSetting, IconMode, detect_mode, parse_glyph_setting, resolve};

use crate::cmd_auto_compact::user_settings_path;
use crate::config::Env;
use crate::skills::config_path;

/// The config file that holds the repo layer of `status-line.icons`: the file the subagent settings come from. That is
/// `SPIDAIR_CONFIG`, else `config/spidair.config.json` in the repo above the binary (`discovery::locate`), else the
/// user's `~/.config/spidair/config.json` (the same rule as `subagents::subagent_settings_found`).
pub(crate) fn config_file(env: &Env, exe: Option<&Path>) -> PathBuf {
    discovery::locate(env.get("SPIDAIR_CONFIG").as_deref(), exe).unwrap_or_else(|| config_path(env))
}

/// The mode in force: `SPIDAIR_GLYPHS` when it names a setting, else `status-line.icons` of the user settings file (or,
/// when the user file does not name one, of the repo config), else `auto`. `auto` is [`detect_mode`] for this env.
pub(crate) fn load(env: &Env, exe: Option<&Path>) -> IconMode {
    explain(env, exe).0
}

/// The mode in force and why: the source that named it (`SPIDAIR_GLYPHS`, the config file that holds the value, or
/// `auto` with what the terminal says). `status-line.icons` of the user file wins over the repo file, as in [`load`].
pub(crate) fn explain(env: &Env, exe: Option<&Path>) -> (IconMode, String) {
    let detect = detect_mode(&|name: &str| env.get(name));
    let env_raw = env.get("SPIDAIR_GLYPHS");
    let env_setting = env_raw.as_deref().and_then(parse_glyph_setting);
    let user_path = user_settings_path(env);
    let repo_path = config_file(env, exe);
    let file = icons_in_file(&user_path)
        .map(|value| (value, user_path))
        .or_else(|| icons_in_file(&repo_path).map(|value| (value, repo_path)));
    let file_setting = file.as_ref().map_or(GlyphSetting::Auto, |(value, _)| setting_of(value));
    let mode = resolve(env_setting, file_setting, detect);
    let why = match (env_setting, file, file_setting) {
        (Some(GlyphSetting::Set(_)), _, _) => format!("SPIDAIR_GLYPHS={}", env_raw.unwrap_or_default()),
        (_, Some((value, path)), GlyphSetting::Set(_)) => format!("status-line.icons={value} in {}", path.display()),
        _ => format!("auto: {}", terminal_reason(env)),
    };
    (mode, why)
}

/// What `auto` saw in the environment, in the words of the doctor line.
fn terminal_reason(env: &Env) -> &'static str {
    let set = |name: &str| env.get(name).is_some_and(|v| !v.is_empty());
    let prog = env.get("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
    if set("WEZTERM_PANE") || set("WEZTERM_EXECUTABLE") || prog == "wezterm" {
        "WezTerm bundles Nerd Font symbols"
    } else if set("GHOSTTY_RESOURCES_DIR") || prog == "ghostty" {
        "Ghostty bundles Nerd Font symbols"
    } else if set("HERDR_ENV") || prog == "herdr" {
        "herdr counts as nerd in any host terminal"
    } else if set("WT_SESSION") {
        "Windows Terminal bundles no Nerd Font"
    } else {
        "no terminal known to bundle a Nerd Font"
    }
}

/// The `glyphs` row of `spidair ext doctor`: the tier in force, why, and in Windows Terminal (which bundles no Nerd Font)
/// the hint to install one and choose `nerd`.
pub(crate) fn glyphs_row(env: &Env, exe: Option<&Path>) -> String {
    let (mode, why) = explain(env, exe);
    let name = match mode {
        IconMode::Nerd => "nerd",
        IconMode::Unicode => "unicode",
        IconMode::Ascii => "ascii",
    };
    let windows_terminal = env.get("WT_SESSION").is_some_and(|v| !v.is_empty());
    if windows_terminal && mode != IconMode::Nerd {
        format!("ok: glyphs: {name} ({why}); hint: install a Nerd Font and choose nerd")
    } else {
        format!("ok: glyphs: {name} ({why})")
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

/// The setting a raw value names: `auto` for anything that is not one.
fn setting_of(value: &Value) -> GlyphSetting {
    value
        .as_str()
        .and_then(parse_glyph_setting)
        .unwrap_or(GlyphSetting::Auto)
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

    /// The env of a child with `HOME` at `home`, a `Windows Terminal` (`WT_SESSION`, which `auto` reads as unicode) and the
    /// config and user settings files at `config` and `user` (the home's own user file when `user` is None).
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

    /// The mode of an env with no config file and no user file, with the given variables.
    fn mode_in(vars: &[(&str, &str)]) -> IconMode {
        let root = tempfile::tempdir().unwrap();
        let mut all: Vec<(String, String)> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        all.push(("HOME".to_owned(), root.path().display().to_string()));
        all.push((
            "SPIDAIR_USER_SETTINGS".to_owned(),
            root.path().join("no-user.json").display().to_string(),
        ));
        all.push((
            "SPIDAIR_CONFIG".to_owned(),
            root.path().join("no-repo.json").display().to_string(),
        ));
        load(&Env::fixed(all), None)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn config_with_icons(value: &str) -> String {
        serde_json::json!({ "status-line": { "icons": value } }).to_string()
    }

    /// The setting the config text names (`auto` when it names none).
    fn setting_of_text(text: &str) -> GlyphSetting {
        icons_in(text).as_ref().map_or(GlyphSetting::Auto, setting_of)
    }

    #[test]
    fn the_value_names_the_setting() {
        assert_eq!(
            setting_of_text(&config_with_icons("ascii")),
            GlyphSetting::Set(IconMode::Ascii)
        );
        assert_eq!(
            setting_of_text(&config_with_icons("nerd")),
            GlyphSetting::Set(IconMode::Nerd)
        );
        assert_eq!(
            setting_of_text(&config_with_icons("unicode")),
            GlyphSetting::Set(IconMode::Unicode)
        );
        assert_eq!(setting_of_text(&config_with_icons("auto")), GlyphSetting::Auto);
    }

    #[test]
    fn unknown_missing_or_non_string_values_are_auto() {
        assert_eq!(setting_of_text(&config_with_icons("emoji")), GlyphSetting::Auto);
        assert_eq!(
            setting_of_text(&config_with_icons("ASCII")),
            GlyphSetting::Set(IconMode::Ascii)
        );
        assert_eq!(setting_of_text(r#"{"status-line": {"icons": 3}}"#), GlyphSetting::Auto);
        assert_eq!(
            setting_of_text(r#"{"status-line": {"icons": null}}"#),
            GlyphSetting::Auto
        );
        assert_eq!(
            setting_of_text(r#"{"status-line": {"icons": ["ascii"]}}"#),
            GlyphSetting::Auto
        );
        assert_eq!(setting_of_text(r#"{"status-line": {}}"#), GlyphSetting::Auto);
        assert_eq!(setting_of_text(r#"{"status-line": "ascii"}"#), GlyphSetting::Auto);
        assert_eq!(setting_of_text(r#"{"other": {"icons": "ascii"}}"#), GlyphSetting::Auto);
        assert_eq!(setting_of_text("not json"), GlyphSetting::Auto);
    }

    #[test]
    fn auto_follows_the_terminal_and_a_windows_console_is_unicode() {
        assert_eq!(
            mode_in(&[]),
            IconMode::Unicode,
            "a Windows console or an unknown terminal"
        );
        assert_eq!(
            mode_in(&[("WT_SESSION", "1")]),
            IconMode::Unicode,
            "Windows Terminal bundles no Nerd Font"
        );
        assert_eq!(
            mode_in(&[("WEZTERM_PANE", "3")]),
            IconMode::Nerd,
            "WezTerm bundles Nerd Font symbols"
        );
        assert_eq!(
            mode_in(&[("TERM_PROGRAM", "ghostty")]),
            IconMode::Nerd,
            "Ghostty bundles them too"
        );
        assert_eq!(
            mode_in(&[("HERDR_ENV", "1")]),
            IconMode::Nerd,
            "herdr, in any host terminal"
        );
        assert_eq!(mode_in(&[("TERM_PROGRAM", "herdr")]), IconMode::Nerd);
    }

    #[test]
    fn spidair_glyphs_overrides_the_config_and_names_the_sextant_and_quadrant_as_nerd() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        write(&repo, &config_with_icons("ascii"));
        let base = |glyphs: &str| {
            Env::fixed([
                ("HOME", root.path().display().to_string()),
                ("SPIDAIR_CONFIG", repo.display().to_string()),
                (
                    "SPIDAIR_USER_SETTINGS",
                    root.path().join("no-user.json").display().to_string(),
                ),
                ("SPIDAIR_GLYPHS", glyphs.to_owned()),
            ])
        };
        assert_eq!(
            load(&base("unicode"), None),
            IconMode::Unicode,
            "the env wins over the repo's ascii"
        );
        assert_eq!(load(&base("nerd"), None), IconMode::Nerd);
        assert_eq!(load(&base("sextant"), None), IconMode::Nerd);
        assert_eq!(load(&base("quadrant"), None), IconMode::Nerd);
        assert_eq!(load(&base("ascii"), None), IconMode::Ascii);
        assert_eq!(
            load(&base("auto"), None),
            IconMode::Unicode,
            "auto in the env is the detection"
        );
        assert_eq!(
            load(&base("bogus"), None),
            IconMode::Ascii,
            "an unknown env value is no setting"
        );
    }

    #[test]
    fn an_explicit_value_wins_over_auto() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo.json");
        write(&repo, &config_with_icons("unicode"));
        let env = env_with(Some(&repo), root.path());
        assert_eq!(load(&env, None), IconMode::Unicode);
        write(&repo, &config_with_icons("nerd"));
        let wezterm = Env::fixed([
            ("HOME", root.path().display().to_string()),
            ("WEZTERM_PANE", "1".to_owned()),
            ("SPIDAIR_CONFIG", repo.display().to_string()),
            (
                "SPIDAIR_USER_SETTINGS",
                root.path().join("no-user.json").display().to_string(),
            ),
        ]);
        assert_eq!(load(&wezterm, None), IconMode::Nerd);
        // Values that differ from what `auto` detects there.
        write(&repo, &config_with_icons("unicode"));
        assert_eq!(load(&wezterm, None), IconMode::Unicode, "over WezTerm's nerd");
        write(&repo, &config_with_icons("ascii"));
        assert_eq!(load(&env, None), IconMode::Ascii, "over Windows Terminal's unicode");
        write(&repo, r#"{"status-line": {"icons": 3}}"#);
        assert_eq!(
            load(&wezterm, None),
            IconMode::Nerd,
            "a non-string value is auto, which WezTerm reads as nerd"
        );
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
    fn both_files_missing_is_auto() {
        let root = tempfile::tempdir().unwrap();
        let env = env_with_user(
            Some(&root.path().join("no-repo.json")),
            Some(&root.path().join("no-user.json")),
            root.path(),
        );
        assert_eq!(load(&env, None), IconMode::Unicode);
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
    fn the_doctor_row_names_the_tier_and_why_per_environment() {
        let root = tempfile::tempdir().unwrap();
        let row = |vars: &[(&str, &str)]| {
            let mut all: Vec<(String, String)> = vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
            all.push(("HOME".to_owned(), root.path().display().to_string()));
            all.push((
                "SPIDAIR_USER_SETTINGS".to_owned(),
                root.path().join("no-user.json").display().to_string(),
            ));
            all.push((
                "SPIDAIR_CONFIG".to_owned(),
                root.path().join("no-repo.json").display().to_string(),
            ));
            glyphs_row(&Env::fixed(all), None)
        };
        assert_eq!(
            row(&[("WT_SESSION", "1")]),
            "ok: glyphs: unicode (auto: Windows Terminal bundles no Nerd Font); hint: install a Nerd Font and choose nerd"
        );
        assert_eq!(
            row(&[]),
            "ok: glyphs: unicode (auto: no terminal known to bundle a Nerd Font)"
        );
        assert_eq!(
            row(&[("WEZTERM_PANE", "3")]),
            "ok: glyphs: nerd (auto: WezTerm bundles Nerd Font symbols)"
        );
        assert_eq!(
            row(&[("WT_SESSION", "1"), ("SPIDAIR_GLYPHS", "ascii")]),
            "ok: glyphs: ascii (SPIDAIR_GLYPHS=ascii); hint: install a Nerd Font and choose nerd"
        );
        assert_eq!(
            row(&[("SPIDAIR_GLYPHS", "nerd"), ("WT_SESSION", "1")]),
            "ok: glyphs: nerd (SPIDAIR_GLYPHS=nerd)",
            "nerd needs no hint"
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

    /// The screen text of an App built with the mode `load` gives for the config text, one run in the side panel.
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

    /// An App built with `status-line.icons: "ascii"` draws no Nerd glyph, and its prompt frame is ASCII.
    #[test]
    fn an_ascii_config_draws_the_side_strip_in_ascii() {
        let screen = screen_for(&config_with_icons("ascii"));
        let nerd = icons::glyph(ViewIcon::Agents, IconMode::Nerd);
        assert!(!screen.contains(nerd), "the nerd glyph {nerd:?} is not drawn");
        assert!(screen.contains("+-"), "the ascii prompt frame is drawn");
        // The side column's own button: `>>` collapses the panel, `<<` expands the rail.
        assert!(
            screen.contains(">>") || screen.contains("<<"),
            "the ascii side strip is drawn: {screen}"
        );
        assert!(!screen.contains('»') && !screen.contains('«'), "{screen}");
    }

    /// A config that names no mode, in a `Windows Terminal`, is `auto`: unicode, so no Nerd glyph, and the unicode frame.
    #[test]
    fn a_config_without_the_key_is_auto_and_draws_the_unicode_frame() {
        let screen = screen_for(r#"{"status-line": {}}"#);
        let nerd = icons::glyph(ViewIcon::Agents, IconMode::Nerd);
        assert!(!screen.contains(nerd), "the nerd glyph {nerd:?} is not drawn");
        assert!(screen.contains("╭─"), "the prompt frame keeps its unicode border");
    }
}
