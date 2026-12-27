//! The side panel's host wiring: the `panel` block of `settings.json` and the browser view feed. The interactive
//! host applies both to its [`App`].

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use spidair_browser_view::read_daemon_info;
use spidair_tui::app::App;
use spidair_tui::panel::browser_feed::BrowserFeed;
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::SideView;

use spidair_types::{Error, Result};

use crate::config::Settings;
use crate::rail_prefs;

/// The daemon file of the `BrowserMCP` daemon, under the home directory.
const DAEMON_FILE: &str = ".browsermcp/daemon.json";

/// The panel settings of `settings`. A missing block gives the defaults. A block that is not an object, or a key
/// with a bad value, is a startup error that names the key (for example `panel.maxWidthPct`).
pub fn panel_settings(settings: &Settings) -> Result<PanelSettings> {
    match &settings.panel {
        Value::Null => Ok(PanelSettings::default()),
        block @ Value::Object(_) => {
            PanelSettings::from_json(&json!({ "panel": block })).map_err(|e| Error::Config(e.to_string()))
        }
        _ => Err(Error::Config("invalid setting panel: must be an object".into())),
    }
}

/// Applies the side panel's wiring to the interactive `app`: the `panel` settings, the extension's side `views` (see
/// [`crate::SideViewsFn`]), the side panel's width (the width saved under `agent_dir`, else `panel.widthPct`; each width
/// the user sets is saved there, with the side panel's collapsed state and tab), and the browser view `feed`, if any.
pub fn mount(
    app: App,
    panel: PanelSettings,
    feed: Option<BrowserFeed>,
    agent_dir: PathBuf,
    views: Vec<Box<dyn SideView>>,
) -> App {
    let rail_pct = rail_prefs::read(&agent_dir).unwrap_or(panel.width_pct);
    let layout = rail_prefs::read_layout(&agent_dir);
    let layout_dir = agent_dir.clone();
    let save = Box::new(move |pct| {
        // A failed save only loses the width for the next start; the panel keeps the new one.
        let _ = rail_prefs::write(&agent_dir, pct);
    });
    let save_layout = Box::new(move |collapsed: bool, tab: &str| {
        // Likewise for the collapsed state and the tab.
        let _ = rail_prefs::write_layout(&layout_dir, collapsed, tab);
    });
    let app = app
        .with_panel_settings(panel)
        .with_rail_width(rail_pct, save)
        .with_side_layout(layout.collapsed, layout.tab, save_layout)
        .with_side_views(views);
    match feed {
        Some(feed) => app.with_browser_feed(feed),
        None => app,
    }
}

/// The daemon file of the `BrowserMCP` daemon under `home`.
pub fn daemon_file(home: &Path) -> PathBuf {
    home.join(DAEMON_FILE)
}

/// The browser view feed for the daemon file under `home`, when it is there and readable (0600, with a port and a
/// token) and `panel` has the Browser tab, the only thing that shows it. Otherwise `None`, silently: the panel starts without a
/// browser feed. The token is never shown or logged.
pub fn browser_feed(home: &Path, panel: &PanelSettings) -> Option<BrowserFeed> {
    if !panel.browser_tab {
        return None;
    }
    read_daemon_info(daemon_file(home)).ok().map(BrowserFeed::connect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_tui::Theme;

    /// The side panel's width once `mount` has applied `panel` over an agent directory whose `ui-prefs.json` is `prefs`
    /// (None: no file).
    fn mounted_width(panel: PanelSettings, prefs: Option<&str>) -> u16 {
        let dir = tempfile::tempdir().expect("temp dir");
        if let Some(text) = prefs {
            std::fs::write(dir.path().join("ui-prefs.json"), text).expect("ui-prefs.json");
        }
        let app = mount(
            App::new(Theme::default()),
            panel,
            None,
            dir.path().to_path_buf(),
            Vec::new(),
        );
        app.rail_width_pct()
    }

    #[test]
    fn panel_width_setting_is_the_start_width_unless_a_width_is_saved() {
        let panel = PanelSettings {
            width_pct: 40,
            ..PanelSettings::default()
        };
        assert_eq!(mounted_width(panel.clone(), None), 40, "no saved width: the setting");
        assert_eq!(
            mounted_width(panel, Some(r#"{"subagents-tree":{"railWidthPct":35}}"#)),
            35,
            "a saved width wins over the setting"
        );
    }
}
