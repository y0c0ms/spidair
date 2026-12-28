//! The `panel` block of `settings.json` (camelCase keys, like the other settings): how the side panel is sized, when
//! images are drawn and whether a browser opens by itself.
//!
//! `panel.maxWidthPct` (1 to 100, default 60) caps the diagram viewer's column at that share of the terminal width;
//! `panel.images` (`auto`, `on`, `off`, default `auto`) is the [`ImageMode`] of image views; `panel.autoOpenBrowser`
//! (default `true`) opens a browser view by itself; `panel.widthPct` (20 to 65, default 28) is the side panel's share
//! of the terminal width; `panel.lowMotion` (default `false`) turns every side-panel animation off;
//! `panel.wheelLines` and `panel.wheelRows` (1 to 10, default 1) are how far one wheel event scrolls a text view and a
//! list (see [`Wheel`]); `panel.linkHover` (default `false`) lights a link of the conversation under the pointer, for which the
//! terminal has to report every move of the mouse; `panel.gitGraph` (`image` or `text`, default `image`) is the [`GitGraph`] of the Git tab's commit
//! column, where `image` falls back to the text lanes on a terminal without kitty or sixel pictures. Unknown keys are ignored. An invalid value is an error that names its key, so the caller can
//! tell the user what to fix.

use std::fmt;

use serde_json::Value;

use super::image::ImageMode;
use super::wheel::{DEFAULT_STEP, MAX_STEP, Wheel};

/// The commit column of the Git tab: the picture (kitty or sixel, where the terminal has them) or the text lanes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitGraph {
    /// The picture; the text lanes stay on a terminal without pictures and with `panel.images` off.
    #[default]
    Image,
    /// The text lanes.
    Text,
}

impl GitGraph {
    /// `image` or `text`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "image" => Some(Self::Image),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// The panel settings (defaults when the block or a key is absent).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent switches of the settings file")]
pub struct PanelSettings {
    /// Viewer column cap in percent of the terminal width; 1 to 100.
    pub max_width_pct: u16,
    /// Image mode of image views (`panel.images`).
    pub images: ImageMode,
    /// Open a browser view by itself (`panel.autoOpenBrowser`).
    pub auto_open_browser: bool,
    /// Show the Browser side tab (`panel.browserTab`): the operator's own Chromium, live in the side column. Off by default;
    /// it comes after the built-in tabs.
    pub browser_tab: bool,
    /// Side panel width in percent of the terminal width; 20 to 65 (`panel.widthPct`).
    pub width_pct: u16,
    /// Turn every side-panel animation off (`panel.lowMotion`).
    pub low_motion: bool,
    /// The wheel steps: text lines (`panel.wheelLines`) and list rows (`panel.wheelRows`) per wheel event.
    pub wheel: Wheel,
    /// The Git tab's commit column (`panel.gitGraph`).
    pub git_graph: GitGraph,
    /// Light a link of the conversation under the pointer (`panel.linkHover`). Off by default: the terminal then reports every
    /// move of the mouse while a link is on the screen, and each wakes the app.
    pub link_hover: bool,
}

impl Default for PanelSettings {
    fn default() -> Self {
        Self {
            max_width_pct: 60,
            images: ImageMode::Auto,
            auto_open_browser: true,
            browser_tab: false,
            width_pct: 28,
            low_motion: false,
            wheel: Wheel::default(),
            git_graph: GitGraph::default(),
            link_hover: false,
        }
    }
}

/// A `panel` setting with a value outside its range or of the wrong type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSetting {
    /// The settings key, as written in `settings.json` (for example `panel.maxWidthPct`).
    pub key: &'static str,
    /// What was wrong, for the message.
    pub reason: String,
}

impl fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid setting {}: {}", self.key, self.reason)
    }
}

impl std::error::Error for InvalidSetting {}

impl PanelSettings {
    /// Settings with `max_width_pct` checked: 1 to 100.
    pub fn new(max_width_pct: u16, images: ImageMode, auto_open_browser: bool) -> Result<Self, InvalidSetting> {
        if !(1..=100).contains(&max_width_pct) {
            return Err(InvalidSetting {
                key: "panel.maxWidthPct",
                reason: format!("must be between 1 and 100, got {max_width_pct}"),
            });
        }
        Ok(Self {
            max_width_pct,
            images,
            auto_open_browser,
            ..Self::default()
        })
    }

    /// These settings with the side panel width checked: 20 to 65 percent.
    pub fn with_width_pct(self, pct: u16) -> Result<Self, InvalidSetting> {
        if !(20..=65).contains(&pct) {
            return Err(InvalidSetting {
                key: "panel.widthPct",
                reason: format!("must be between 20 and 65, got {pct}"),
            });
        }
        Ok(Self { width_pct: pct, ..self })
    }

    /// These settings with the Browser side tab shown or not (`panel.browserTab`).
    #[must_use]
    pub fn with_browser_tab(self, on: bool) -> Self {
        Self {
            browser_tab: on,
            ..self
        }
    }

    /// These settings with every side-panel animation switched on or off (`panel.lowMotion`).
    #[must_use]
    pub fn with_low_motion(self, on: bool) -> Self {
        Self { low_motion: on, ..self }
    }

    /// Reads the `panel` object of a parsed `settings.json`. A missing or non-object block gives the defaults; unknown
    /// keys are ignored; a present key with a bad value is an error naming it.
    pub fn from_json(settings: &Value) -> Result<Self, InvalidSetting> {
        let defaults = Self::default();
        let Some(block) = settings.get("panel").and_then(Value::as_object) else {
            return Ok(defaults);
        };
        let max_width_pct = match block.get("maxWidthPct") {
            None => defaults.max_width_pct,
            Some(v) => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| InvalidSetting {
                    key: "panel.maxWidthPct",
                    reason: format!("must be a whole number from 1 to 100, got {v}"),
                })?,
        };
        let images = match block.get("images") {
            None => defaults.images,
            Some(v) => v.as_str().and_then(ImageMode::parse).ok_or_else(|| InvalidSetting {
                key: "panel.images",
                reason: format!("must be \"auto\", \"on\" or \"off\", got {v}"),
            })?,
        };
        let auto_open_browser = match block.get("autoOpenBrowser") {
            None => defaults.auto_open_browser,
            Some(v) => v.as_bool().ok_or_else(|| InvalidSetting {
                key: "panel.autoOpenBrowser",
                reason: format!("must be true or false, got {v}"),
            })?,
        };
        let browser_tab = match block.get("browserTab") {
            None => defaults.browser_tab,
            Some(v) => v.as_bool().ok_or_else(|| InvalidSetting {
                key: "panel.browserTab",
                reason: format!("must be true or false, got {v}"),
            })?,
        };
        let width_pct = match block.get("widthPct") {
            None => defaults.width_pct,
            Some(v) => v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (20..=65).contains(n))
                .ok_or_else(|| InvalidSetting {
                    key: "panel.widthPct",
                    reason: format!("must be a whole number from 20 to 65, got {v}"),
                })?,
        };
        let low_motion = match block.get("lowMotion") {
            None => defaults.low_motion,
            Some(v) => v.as_bool().ok_or_else(|| InvalidSetting {
                key: "panel.lowMotion",
                reason: format!("must be true or false, got {v}"),
            })?,
        };
        let wheel = Wheel {
            lines: wheel_step(block, "panel.wheelLines", "wheelLines")?,
            rows: wheel_step(block, "panel.wheelRows", "wheelRows")?,
        };
        let git_graph = match block.get("gitGraph") {
            None => defaults.git_graph,
            Some(v) => v.as_str().and_then(GitGraph::parse).ok_or_else(|| InvalidSetting {
                key: "panel.gitGraph",
                reason: format!("must be \"image\" or \"text\", got {v}"),
            })?,
        };
        let link_hover = match block.get("linkHover") {
            None => defaults.link_hover,
            Some(v) => v.as_bool().ok_or_else(|| InvalidSetting {
                key: "panel.linkHover",
                reason: format!("must be true or false, got {v}"),
            })?,
        };
        Ok(Self {
            browser_tab,
            width_pct,
            low_motion,
            wheel,
            git_graph,
            link_hover,
            ..Self::new(max_width_pct, images, auto_open_browser)?
        })
    }
}

/// One wheel step key of the `panel` block (`key` is its name in `settings.json`, `name` the one in the error): a whole
/// number from 1 to [`MAX_STEP`], [`DEFAULT_STEP`] when absent.
fn wheel_step(block: &serde_json::Map<String, Value>, key: &'static str, name: &str) -> Result<u8, InvalidSetting> {
    let Some(v) = block.get(name) else {
        return Ok(DEFAULT_STEP);
    };
    v.as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .filter(|n| (DEFAULT_STEP..=MAX_STEP).contains(n))
        .ok_or_else(|| InvalidSetting {
            key,
            reason: format!("must be a whole number from 1 to 10, got {v}"),
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn wheel_steps_default_to_one_and_read_their_keys() {
        assert_eq!(PanelSettings::from_json(&json!({})).unwrap().wheel, Wheel::default());
        let set = PanelSettings::from_json(&json!({ "panel": { "wheelLines": 4, "wheelRows": 2 } })).unwrap();
        assert_eq!(set.wheel, Wheel { lines: 4, rows: 2 });
    }

    #[test]
    fn a_wheel_step_outside_one_to_ten_names_its_key() {
        for (key, bad) in [
            ("wheelLines", json!(0)),
            ("wheelRows", json!(11)),
            ("wheelRows", json!("3")),
        ] {
            let err = PanelSettings::from_json(&json!({ "panel": { key: bad } })).unwrap_err();
            assert_eq!(err.key, format!("panel.{key}").as_str());
        }
        let top = PanelSettings::from_json(&json!({ "panel": { "wheelLines": 10 } })).unwrap();
        assert_eq!(top.wheel.lines, 10);
    }

    #[test]
    fn the_git_graph_is_the_picture_unless_the_setting_says_text() {
        assert_eq!(PanelSettings::from_json(&json!({})).unwrap().git_graph, GitGraph::Image);
        let text = PanelSettings::from_json(&json!({ "panel": { "gitGraph": "text" } })).unwrap();
        assert_eq!(text.git_graph, GitGraph::Text);
        let err = PanelSettings::from_json(&json!({ "panel": { "gitGraph": "dots" } })).unwrap_err();
        assert_eq!(err.key, "panel.gitGraph");
    }

    #[test]
    fn links_light_up_under_the_pointer_only_when_the_setting_says_so() {
        let read = |hover: Value| PanelSettings::from_json(&json!({ "panel": { "linkHover": hover } }));
        assert!(!PanelSettings::from_json(&json!({})).unwrap().link_hover);
        assert!(read(json!(true)).unwrap().link_hover);
        assert!(!read(json!(false)).unwrap().link_hover);
        assert_eq!(read(json!("yes")).unwrap_err().key, "panel.linkHover");
    }

    #[test]
    fn the_browser_tab_is_off_unless_its_setting_is_true() {
        assert!(!PanelSettings::from_json(&json!({})).unwrap().browser_tab);
        assert!(
            PanelSettings::from_json(&json!({ "panel": { "browserTab": true } }))
                .unwrap()
                .browser_tab
        );
        let err = PanelSettings::from_json(&json!({ "panel": { "browserTab": "yes" } })).unwrap_err();
        assert_eq!(err.key, "panel.browserTab");
    }
}
