//! Pi theme files (`themes/*.json`): colors per token, loaded into ratatui colors.
//!
//! A color is a 256-palette index (`12`), hex (`"#5B6EE1"` or `"#abc"`), `""` for the terminal default, or the name
//! of an entry in the theme's `vars`. Pi's `okhsl(...)`/`oklch(...)` colors are not supported (an error names them).
//! Optional tokens fall back like Pi's: `scrollbarTrack` to `muted`, `scrollbarThumb` and `searchMatchText` to
//! `text`, `searchMatchBg` to `selectedBg`, `thinkingMax` to `thinkingXhigh`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

use std::collections::HashMap;
use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;
use spidair_types::{Error, Result};

/// The built-in theme.
const DEFAULT_JSON: &str = include_str!("../assets/spidair-minimal.json");
/// The light built-in theme, with the same tokens as the default (colours from the Settings tab mock-up).
const LIGHT_JSON: &str = include_str!("../assets/spidair-light.json");
/// The high-contrast built-in theme, with the same tokens as the default.
const HIGH_CONTRAST_JSON: &str = include_str!("../assets/spidair-high-contrast.json");

/// The built-in themes by the name `theme` in settings.json chooses them with. `dark` is the default.
pub const BUILTIN: [(&str, &str); 3] = [
    ("dark", DEFAULT_JSON),
    ("light", LIGHT_JSON),
    ("high-contrast", HIGH_CONTRAST_JSON),
];

/// The folder of the user's themes, under the agent dir: `themes/<name>.json`.
pub const USER_THEMES_DIR: &str = "themes";

/// The name the launcher writes for the default theme (its file is `spidair-minimal.json`): the same theme as `dark`.
const DEFAULT_FILE_NAME: &str = "spidair-minimal";

macro_rules! tokens {
    ($($field:ident $variant:ident,)*) => {
        /// Every color of a theme, one field per Pi token. `T` is the raw JSON value while loading, then [`Color`].
        #[derive(Debug, Clone, PartialEq, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Colors<T = Color> {
            $(
                #[doc = concat!("Token [`Token::", stringify!($variant), "`].")]
                #[serde(default)]
                pub $field: T,
            )*
        }

        /// Names one theme color (Pi's token names, `mdHeading` is [`Token::MdHeading`]).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Token {
            $(
                #[doc = concat!("Pi token `", stringify!($field), "`.")]
                $variant,
            )*
        }

        impl Token {
            /// The token with Pi's JSON name (`mdHeading`), `None` for an unknown name.
            pub fn from_name(name: &str) -> Option<Token> {
                $(if camel_eq(stringify!($field), name) {
                    return Some(Token::$variant);
                })*
                None
            }
        }

        impl<T: Copy> Colors<T> {
            /// The color of `token`.
            pub fn get(&self, token: Token) -> T {
                match token {
                    $(Token::$variant => self.$field,)*
                }
            }
        }

        impl<T> Colors<Option<T>> {
            /// Converts every color with `f`, which gets the token and its value (`None` when missing).
            fn resolve(self, mut f: impl FnMut(Token, Option<T>) -> Result<Color>) -> Result<Colors> {
                Ok(Colors { $($field: f(Token::$variant, self.$field)?,)* })
            }
        }
    };
}

tokens! {
    accent Accent, border Border, border_accent BorderAccent, border_muted BorderMuted,
    success Success, error Error, warning Warning, muted Muted, dim Dim, text Text, thinking_text ThinkingText,
    selected_bg SelectedBg, tab_strip_bg TabStripBg, scrollbar_track ScrollbarTrack, scrollbar_thumb ScrollbarThumb,
    search_match_bg SearchMatchBg, search_match_text SearchMatchText,
    user_message_bg UserMessageBg, user_message_text UserMessageText,
    custom_message_bg CustomMessageBg, custom_message_text CustomMessageText, custom_message_label CustomMessageLabel,
    tool_pending_bg ToolPendingBg, tool_success_bg ToolSuccessBg, tool_error_bg ToolErrorBg,
    tool_title ToolTitle, tool_output ToolOutput,
    md_heading MdHeading, md_link MdLink, md_link_url MdLinkUrl, md_code MdCode, md_code_block MdCodeBlock,
    md_code_block_border MdCodeBlockBorder, md_quote MdQuote, md_quote_border MdQuoteBorder, md_hr MdHr,
    md_list_bullet MdListBullet,
    tool_diff_added ToolDiffAdded, tool_diff_removed ToolDiffRemoved, tool_diff_context ToolDiffContext,
    syntax_comment SyntaxComment, syntax_keyword SyntaxKeyword, syntax_function SyntaxFunction,
    syntax_variable SyntaxVariable, syntax_string SyntaxString, syntax_number SyntaxNumber, syntax_type SyntaxType,
    syntax_operator SyntaxOperator, syntax_punctuation SyntaxPunctuation,
    thinking_off ThinkingOff, thinking_minimal ThinkingMinimal, thinking_low ThinkingLow,
    thinking_medium ThinkingMedium, thinking_high ThinkingHigh, thinking_xhigh ThinkingXhigh,
    thinking_max ThinkingMax, bash_mode BashMode,
}

/// A color as written in the JSON: palette index or string (hex, `""`, var name).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum RawColor {
    Index(u8),
    Str(String),
}

#[derive(Deserialize)]
struct ThemeJson {
    name: String,
    /// `dark` or `light`: picks the default of a color the theme leaves out (see [`default_tab_strip_bg`]).
    #[serde(default)]
    appearance: Option<String>,
    #[serde(default)]
    vars: HashMap<String, RawColor>,
    colors: Colors<Option<RawColor>>,
}

/// A loaded theme.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Theme name from the file.
    pub name: String,
    /// The resolved colors.
    pub colors: Colors,
    /// Whether the theme is made for a light terminal: `appearance` says so, else its text color is a dark one. What has
    /// colors of its own (the panel surface, the code colors) picks its light set by it.
    pub light: bool,
}

impl Default for Theme {
    /// The built-in `spidair-minimal` theme.
    fn default() -> Self {
        #[expect(
            clippy::expect_used,
            reason = "the embedded theme is fixed and parsed by a unit test"
        )]
        Self::from_json(DEFAULT_JSON).expect("built-in theme parses")
    }
}

impl Theme {
    /// Parses a Pi theme JSON document.
    pub fn from_json(json: &str) -> Result<Self> {
        let ThemeJson {
            name,
            appearance,
            vars,
            mut colors,
        } = serde_json::from_str(json)?;
        let c = &mut colors;
        c.tab_strip_bg = c
            .tab_strip_bg
            .take()
            .or_else(|| Some(RawColor::Str(default_tab_strip_bg(appearance.as_deref()).to_owned())));
        c.scrollbar_track = c.scrollbar_track.take().or_else(|| c.muted.clone());
        c.scrollbar_thumb = c.scrollbar_thumb.take().or_else(|| c.text.clone());
        c.search_match_bg = c.search_match_bg.take().or_else(|| c.selected_bg.clone());
        c.search_match_text = c.search_match_text.take().or_else(|| c.text.clone());
        c.thinking_max = c.thinking_max.take().or_else(|| c.thinking_xhigh.clone());
        let colors = colors.resolve(|token, raw| {
            let raw = raw.ok_or_else(|| Error::Config(format!("theme {name}: missing color {}", json_name(token))))?;
            resolve(&raw, &vars, 0).map_err(|e| Error::Config(format!("theme {name}: {}: {e}", json_name(token))))
        })?;
        let light = appearance
            .as_deref()
            .map_or_else(|| is_dark(colors.text), |a| a == "light");
        Ok(Self { name, colors, light })
    }

    /// Reads and parses a theme file.
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(&std::fs::read_to_string(path)?)
    }

    /// The color of `token`.
    pub fn color(&self, token: Token) -> Color {
        self.colors.get(token)
    }

    /// A style with `token` as foreground.
    pub fn fg(&self, token: Token) -> Style {
        Style::new().fg(self.color(token))
    }

    /// A block filled with `token`, its text in the terminal's own background: a button or a selected card. Reverse
    /// video, so the text is readable on every theme (`text` on `accent` is not: both are light in the dark theme).
    pub fn filled(&self, token: Token) -> Style {
        self.fg(token).add_modifier(Modifier::REVERSED | Modifier::BOLD)
    }

    /// A style with `token` as background.
    pub fn bg(&self, token: Token) -> Style {
        Style::new().bg(self.color(token))
    }
}

/// The theme `name` names: a built-in (see [`BUILTIN`]), else `<themes_dir>/<name>.json`. `spidair-minimal` is `dark`.
/// The name is one file name, so it cannot step out of `themes_dir`.
pub fn named(name: &str, themes_dir: &Path) -> Result<Theme> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(Error::Config(format!("theme {name:?} is not a theme name")));
    }
    let key = if name == DEFAULT_FILE_NAME { "dark" } else { name };
    match BUILTIN.iter().find(|(builtin, _)| *builtin == key) {
        Some((_, json)) => Theme::from_json(json),
        None => Theme::load(&themes_dir.join(format!("{name}.json"))),
    }
}

/// The names a theme can be chosen by: the built-ins in order, then the `*.json` files of `themes_dir` that load, by
/// their file name, in name order. A user file with a built-in's name is not listed twice; a file that does not load is
/// not listed. A folder that does not exist lists the built-ins only.
pub fn choices(themes_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(name, _)| (*name).to_owned()).collect();
    let mut user: Vec<String> = std::fs::read_dir(themes_dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json") && Theme::load(path).is_ok())
        .filter_map(|path| path.file_stem().and_then(|stem| stem.to_str()).map(str::to_owned))
        .filter(|name| !names.contains(name) && name != DEFAULT_FILE_NAME)
        .collect();
    user.sort();
    names.extend(user);
    names
}

/// Whether `color` is a dark hex color (a palette index or the terminal's default says nothing about it).
fn is_dark(color: Color) -> bool {
    matches!(color, Color::Rgb(r, g, b) if u16::from(r) + u16::from(g) + u16::from(b) < 3 * 128)
}

/// `MdHeading` -> `mdHeading`.
fn json_name(token: Token) -> String {
    let debug = format!("{token:?}");
    let mut chars = debug.chars();
    chars
        .next()
        .map(|c| c.to_ascii_lowercase())
        .into_iter()
        .chain(chars)
        .collect()
}

/// True when `snake` (`md_heading`) written in camel case is `camel` (`mdHeading`).
fn camel_eq(snake: &str, camel: &str) -> bool {
    let mut upper = false;
    let chars = snake.chars().filter_map(|c| {
        let out = (c != '_').then(|| if upper { c.to_ascii_uppercase() } else { c });
        upper = c == '_';
        out
    });
    chars.eq(camel.chars())
}

fn resolve(raw: &RawColor, vars: &HashMap<String, RawColor>, depth: usize) -> Result<Color, String> {
    match raw {
        RawColor::Index(i) => Ok(Color::Indexed(*i)),
        RawColor::Str(s) if s.is_empty() => Ok(Color::Reset),
        RawColor::Str(s) if s.starts_with('#') => hex(s).ok_or_else(|| format!("bad hex color {s:?}")),
        RawColor::Str(s) if s.contains('(') => Err(format!("unsupported color {s:?} (use hex or a palette index)")),
        RawColor::Str(s) if depth > vars.len() => Err(format!("circular variable {s:?}")),
        RawColor::Str(s) => match vars.get(s) {
            Some(v) => resolve(v, vars, depth + 1),
            None => Err(format!("unknown variable {s:?}")),
        },
    }
}

/// The strip's band when a theme does not set `tabStripBg`: a little darker than the terminal's own background, which
/// the main view keeps, so a dark theme gets a dark band and a light theme a light grey one.
fn default_tab_strip_bg(appearance: Option<&str>) -> &'static str {
    if appearance == Some("light") {
        "#dfe2e7"
    } else {
        "#15181d"
    }
}

/// `#RRGGBB` or `#RGB`.
fn hex(s: &str) -> Option<Color> {
    let digits: Vec<u8> = s[1..]
        .chars()
        .map(|c| c.to_digit(16).and_then(|d| u8::try_from(d).ok()))
        .collect::<Option<_>>()?;
    match digits[..] {
        [r, g, b] => Some(Color::Rgb(r * 17, g * 17, b * 17)),
        [r1, r2, g1, g2, b1, b2] => Some(Color::Rgb(r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// The default theme JSON with `colors` patched by `patch` and `vars` set.
    fn theme_with(patch: &Value, vars: Value) -> Result<Theme> {
        let mut doc: Value = serde_json::from_str(DEFAULT_JSON).unwrap();
        for (k, v) in patch.as_object().unwrap() {
            if v.is_null() {
                doc["colors"].as_object_mut().unwrap().remove(k);
            } else {
                doc["colors"][k] = v.clone();
            }
        }
        doc["vars"] = vars;
        Theme::from_json(&doc.to_string())
    }

    #[test]
    fn tab_strip_band_is_derived_for_a_dark_or_light_theme_that_leaves_it_out() {
        let mut doc: Value = serde_json::from_str(DEFAULT_JSON).unwrap();
        doc["colors"].as_object_mut().unwrap().remove("tabStripBg");
        let dark = Theme::from_json(&doc.to_string()).unwrap();
        assert_eq!(dark.color(Token::TabStripBg), Color::Rgb(0x15, 0x18, 0x1d));
        doc["appearance"] = json!("light");
        let light = Theme::from_json(&doc.to_string()).unwrap();
        assert_eq!(light.color(Token::TabStripBg), Color::Rgb(0xdf, 0xe2, 0xe7));
        let set = theme_with(&json!({"tabStripBg": "#101010"}), json!({})).unwrap();
        assert_eq!(
            set.color(Token::TabStripBg),
            Color::Rgb(0x10, 0x10, 0x10),
            "a set color wins"
        );
    }

    #[test]
    fn a_theme_is_light_by_its_appearance_or_by_its_dark_text() {
        let light = |name: &str| named(name, Path::new("")).unwrap().light;
        assert_eq!(
            [light("dark"), light("light"), light("high-contrast")],
            [false, true, false]
        );
        let mut doc: Value = serde_json::from_str(DEFAULT_JSON).unwrap();
        doc.as_object_mut().unwrap().remove("appearance");
        assert!(
            !Theme::from_json(&doc.to_string()).unwrap().light,
            "the terminal's text color says nothing"
        );
        doc["colors"]["text"] = json!("#222222");
        assert!(
            Theme::from_json(&doc.to_string()).unwrap().light,
            "dark text is for a light terminal"
        );
    }

    #[test]
    fn default_theme_parses() {
        let t = Theme::default();
        assert_eq!(t.name, "spidair-minimal");
        assert_eq!(t.color(Token::Accent), Color::Indexed(12));
        assert_eq!(t.color(Token::Border), Color::Rgb(0x5B, 0x6E, 0xE1));
        assert_eq!(t.color(Token::Text), Color::Reset);
        assert_eq!(t.color(Token::ThinkingMax), Color::Indexed(1));
        assert_eq!(t.fg(Token::MdHeading), Style::new().fg(Color::Indexed(3)));
        assert_eq!(t.bg(Token::SelectedBg), Style::new().bg(Color::Indexed(237)));
    }

    #[test]
    fn colors_index_hex_empty_and_vars() {
        let t = theme_with(
            &json!({"accent": "brand", "border": "#abc", "error": "", "success": 200}),
            json!({"brand": "base", "base": "#102030"}),
        )
        .unwrap();
        assert_eq!(t.color(Token::Accent), Color::Rgb(0x10, 0x20, 0x30));
        assert_eq!(t.color(Token::Border), Color::Rgb(0xaa, 0xbb, 0xcc));
        assert_eq!(t.color(Token::Error), Color::Reset);
        assert_eq!(t.color(Token::Success), Color::Indexed(200));
    }

    #[test]
    fn optional_tokens_fall_back() {
        let t = theme_with(
            &json!({"scrollbarTrack": null, "thinkingMax": null, "searchMatchBg": null}),
            json!({}),
        )
        .unwrap();
        assert_eq!(t.color(Token::ScrollbarTrack), t.color(Token::Muted));
        assert_eq!(t.color(Token::ThinkingMax), t.color(Token::ThinkingXhigh));
        assert_eq!(t.color(Token::SearchMatchBg), t.color(Token::SelectedBg));
    }

    #[test]
    fn errors_name_the_problem() {
        let cases = [
            (json!({"accent": null}), json!({}), "missing color accent"),
            (json!({"mdHeading": "#12345"}), json!({}), "mdHeading: bad hex color"),
            (json!({"accent": "nope"}), json!({}), "unknown variable"),
            (json!({"accent": "a"}), json!({"a": "b", "b": "a"}), "circular variable"),
            (json!({"accent": "okhsl(1 2% 3%)"}), json!({}), "unsupported color"),
        ];
        for (patch, vars, want) in cases {
            let err = theme_with(&patch, vars).unwrap_err().to_string();
            assert!(err.contains(want), "{err} should contain {want}");
        }
        assert!(matches!(Theme::from_json("{not json"), Err(Error::Json(_))));
        assert!(matches!(
            Theme::load(Path::new("/nonexistent/theme.json")),
            Err(Error::Io(_))
        ));
    }

    #[test]
    fn token_from_name_uses_pi_names() {
        assert_eq!(Token::from_name("accent"), Some(Token::Accent));
        assert_eq!(Token::from_name("mdCodeBlockBorder"), Some(Token::MdCodeBlockBorder));
        assert_eq!(Token::from_name("bashMode"), Some(Token::BashMode));
        assert_eq!(Token::from_name("md_heading"), None);
        assert_eq!(Token::from_name("nope"), None);
        assert_eq!(Token::from_name(""), None);
    }

    #[test]
    fn every_built_in_theme_has_every_token() {
        for (name, json) in BUILTIN {
            let theme = Theme::from_json(json).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(theme.color(Token::Text), theme.colors.text, "{name}");
            assert_ne!(theme.color(Token::Accent), Color::Reset, "{name} has an accent");
        }
        let light = Theme::from_json(LIGHT_JSON).unwrap();
        assert_eq!(
            light.color(Token::Accent),
            Color::Rgb(0x3d, 0x55, 0xd6),
            "the mock-up's light accent"
        );
        let contrast = Theme::from_json(HIGH_CONTRAST_JSON).unwrap();
        assert_eq!(
            contrast.color(Token::Accent),
            Color::Rgb(0xff, 0xd4, 0x00),
            "the mock-up's contrast accent"
        );
    }

    #[test]
    fn named_reads_a_built_in_the_launcher_name_or_a_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(named("dark", dir.path()).unwrap(), Theme::default());
        assert_eq!(named("spidair-minimal", dir.path()).unwrap(), Theme::default());
        assert_eq!(named("light", dir.path()).unwrap().name, "spidair-light");
        assert_eq!(
            named("high-contrast", dir.path()).unwrap().name,
            "spidair-high-contrast"
        );
        std::fs::write(
            dir.path().join("mine.json"),
            DEFAULT_JSON.replace("spidair-minimal", "mine"),
        )
        .unwrap();
        assert_eq!(named("mine", dir.path()).unwrap().name, "mine");
        assert!(named("missing", dir.path()).is_err());
        // A theme file sits where "../mine" and "" would lead: the name is refused, not merely not found.
        let themes = dir.path().join("themes");
        std::fs::create_dir(&themes).unwrap();
        std::fs::write(themes.join(".json"), DEFAULT_JSON).unwrap();
        assert!(named("../mine", &themes).is_err(), "a name is one file name");
        assert!(named("", &themes).is_err());
    }

    #[test]
    fn choices_are_the_built_ins_then_the_loadable_user_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(choices(dir.path()), ["dark", "light", "high-contrast"]);
        assert_eq!(choices(&dir.path().join("absent")), ["dark", "light", "high-contrast"]);
        std::fs::write(
            dir.path().join("zed.json"),
            DEFAULT_JSON.replace("spidair-minimal", "zed"),
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.json"), "{not json").unwrap();
        std::fs::write(dir.path().join("notes.txt"), DEFAULT_JSON).unwrap();
        std::fs::write(dir.path().join("light.json"), DEFAULT_JSON).unwrap();
        std::fs::write(dir.path().join("spidair-minimal.json"), DEFAULT_JSON).unwrap();
        assert_eq!(choices(dir.path()), ["dark", "light", "high-contrast", "zed"]);
    }

    #[test]
    fn load_reads_a_file() {
        let path = std::env::temp_dir().join(format!("spidair-tui-theme-{}.json", std::process::id()));
        std::fs::write(&path, DEFAULT_JSON).unwrap();
        let t = Theme::load(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(t.unwrap(), Theme::default());
    }
}
