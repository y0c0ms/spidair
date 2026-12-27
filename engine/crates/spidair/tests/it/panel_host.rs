//! The interactive host's side panel wiring (`spidair::panel_host`): the `panel` block of settings.json reaches
//! `PanelSettings`, a bad value is a startup error naming its key, the browser feed follows the daemon file, and the
//! system prompt carries the Mermaid hint. The prompt is checked end to end: the binary in print mode, against the mock.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use serde_json::json;
use spidair::config::Settings;
use spidair::panel_host::{browser_feed, panel_settings};
use spidair_tui::panel::diagram::PROMPT_HINT;
use spidair_tui::panel::image::ImageMode;
use spidair_tui::panel::settings::PanelSettings;

use crate::support::Env;
use crate::support::mock::Reply;

/// Writes `settings` as the agent dir's settings.json of a fresh temp dir and loads it the way the binary does.
fn load(settings: &serde_json::Value) -> (tempfile::TempDir, spidair_types::Result<Settings>) {
    let dir = tempfile::Builder::new().prefix("panel-host").tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, settings.to_string()).unwrap();
    let loaded = Settings::load(&path);
    (dir, loaded)
}

#[test]
fn panel_block_in_settings_reaches_panel_settings() {
    let (_dir, loaded) = load(&json!({
        "panel": {"maxWidthPct": 45, "images": "off", "autoOpenBrowser": false}
    }));
    let panel = panel_settings(&loaded.unwrap()).unwrap();
    assert_eq!(panel.max_width_pct, 45);
    assert_eq!(panel.images, ImageMode::Off);
    assert!(!panel.auto_open_browser);
}

#[test]
fn absent_panel_block_gives_the_defaults() {
    let (_dir, loaded) = load(&json!({"defaultModel": "m"}));
    let panel = panel_settings(&loaded.unwrap()).unwrap();
    assert_eq!(panel, PanelSettings::default());
    assert_eq!(panel.max_width_pct, 60);
    assert!(panel.auto_open_browser);
}

#[test]
fn invalid_panel_value_is_an_error_naming_the_key() {
    for (block, key) in [
        (json!({"maxWidthPct": 0}), "panel.maxWidthPct"),
        (json!({"maxWidthPct": 101}), "panel.maxWidthPct"),
        (json!({"images": "sometimes"}), "panel.images"),
        (json!({"autoOpenBrowser": "yes"}), "panel.autoOpenBrowser"),
    ] {
        let (_dir, loaded) = load(&json!({ "panel": block }));
        let err = panel_settings(&loaded.unwrap()).unwrap_err().to_string();
        assert!(err.contains(key), "{key} missing from {err:?}");
    }
}

#[test]
fn panel_block_that_is_not_an_object_is_an_error() {
    let (_dir, loaded) = load(&json!({"panel": 3}));
    let err = panel_settings(&loaded.unwrap()).unwrap_err().to_string();
    assert!(err.contains("panel"), "{err:?}");
}

/// The panel settings with the Browser tab on.
fn with_tab() -> PanelSettings {
    PanelSettings::default().with_browser_tab(true)
}

#[test]
fn absent_daemon_file_gives_no_browser_feed() {
    let home = tempfile::Builder::new().prefix("panel-home").tempdir().unwrap();
    assert!(browser_feed(home.path(), &with_tab()).is_none());
}

#[cfg(unix)]
#[test]
fn unreadable_daemon_file_gives_no_browser_feed() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::Builder::new().prefix("panel-home").tempdir().unwrap();
    let dir = home.path().join(".browsermcp");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("daemon.json");
    std::fs::write(&file, json!({"port": 1, "viewToken": "t"}).to_string()).unwrap();
    // Group- and world-readable: refused, so no feed.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(browser_feed(home.path(), &with_tab()).is_none());
}

#[cfg(unix)]
#[test]
fn private_daemon_file_gives_a_browser_feed() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::Builder::new().prefix("panel-home").tempdir().unwrap();
    let dir = home.path().join(".browsermcp");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("daemon.json");
    // Nothing listens on port 1: the feed's thread fails to connect and the feed just ends.
    std::fs::write(&file, json!({"port": 1, "viewToken": "t"}).to_string()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(browser_feed(home.path(), &with_tab()).is_some());
    // Without the Browser tab nothing shows it: no connection is made.
    assert!(browser_feed(home.path(), &PanelSettings::default()).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_prompt_carries_the_mermaid_hint() {
    let mock_route = |_: &serde_json::Value| Reply::Text("ok".into());
    let env = Env::new(mock_route, &json!({})).await;
    // The mermaid hint is in the interactive prompt (the headless prompt is the lean one).
    let out = env.spidair_with(&["-p", "draw the flow"], &[("SPIDAIR_PROFILE", "interactive")]);
    assert!(out.success, "{}", out.stderr);
    let requests = env.mock.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].to_string().contains(PROMPT_HINT),
        "the request has no PROMPT_HINT"
    );
}
