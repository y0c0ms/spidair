//! One setting row: what it is, its current value, and the pure rules of its value (toggle flips, choice cycles,
//! number steps and clamps, number parsing, value text). Port of `settings-page.ts`.

use serde_json::{Number, Value};

/// What kind of value a row holds.
#[derive(Debug, Clone, PartialEq)]
pub enum RowKind {
    /// Buttons. The value is shown before them (the model in use, for example); Enter presses the focused button, which
    /// runs its command. Left and right move the focus between them.
    Buttons(Vec<Button>),
    /// `true` or `false`, shown as `on` or `off`.
    Toggle,
    /// One of the strings, in cycle order.
    Choice(Vec<String>),
    /// One of the values, in cycle order, each shown by its name: the pairs are `(value, name)`. The value is saved and
    /// the name is what the row shows (the Shell row: a program's path is the value, `Git Bash` its name).
    NamedChoice(Vec<(String, String)>),
    /// One pinned folder of the Files tab (see [`pins`](super::pins)): the value is its path. Left and right move it
    /// along the list and enter removes it; the Settings tab saves the whole list, so the row has no save key.
    Pin,
    /// A number in `min..=max`, changed by `step` with left and right.
    Number {
        /// Lowest accepted value, `None` for no lower bound.
        min: Option<f64>,
        /// Highest accepted value, `None` for no upper bound.
        max: Option<f64>,
        /// The change of one left or right press.
        step: f64,
        /// Whether the reader takes whole numbers only: a fraction is refused, not saved and then dropped at the next
        /// start.
        whole: bool,
    },
}

/// One button of a [`RowKind::Buttons`] row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    /// The text on the button.
    pub label: String,
    /// The colours it is drawn in.
    pub tone: Tone,
    /// The slash command Enter runs, without the slash (`model`, `restart`).
    pub command: String,
}

/// How a button is drawn: a filled block in the accent colour, or an outline in the ok colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// A filled block in the accent colour.
    Accent,
    /// An outline in the ok colour (the update check and install button).
    Ok,
}

/// The two sections of the Settings tab: the values of this session only, and the values every session reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// The values of this session only (saved on the session file, or an action of this session).
    Session,
    /// The values of every session (saved in the harness's settings files).
    Harness,
}

/// Where a change of a row is written. The names and the defaults are those of the file each engine reads, so the
/// host writes what the engine will read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveKey {
    /// The value at this path of the agent dir's settings.json, for example `["subagents", "mode"]`.
    Setting {
        /// The keys from the root of settings.json.
        path: Vec<String>,
    },
    /// The pinned folders of the Files tab, `files.pins` of the agent dir's settings. The value is the whole new list.
    Pins {
        /// The list as the view had it before the change. Another session may have pinned a folder since: the host saves
        /// what this view changed, not its list (see [`pins::merged`](super::pins::merged)).
        before: Vec<String>,
    },
    /// The value at this path of the user settings file (`SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json`),
    /// the layer the engine's icon mode and Node's config read: `["status-line", "icons"]` for the glyph set.
    UserSetting {
        /// The keys from the root of the user settings file.
        path: Vec<String>,
    },
    /// Whether this web search provider is one of the enabled ones: `searchRouting.providers` in the agent dir's
    /// web-search.json, the list both engines route through.
    SearchProvider {
        /// The provider id, as `web-search.json` names it (`searxng`, `duckduckgo`, `parallel-mcp`).
        id: String,
    },
    /// A value of this session only: written to the session file (the current branch), not to a settings file. The
    /// Session section of the Settings tab is the rows with this key.
    Session {
        /// Which of the session's values.
        key: SessionKey,
    },
}

/// A value the session keeps for itself (see [`SaveKey::Session`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKey {
    /// The thinking level, recorded as `/thinking` records it (`thinking_level_change`).
    Thinking,
    /// The prompt-cache lifetime of this session: `long` (1 h) or `short` (5 min), stored as `cache-control.retention`
    /// on the session file. A session without one uses the harness value.
    CacheRetention,
}

// Numbers in a row are finite (the page takes no NaN or infinity), so equality is reflexive and `Eq` holds. This lets
// the rows sit in `Overlay`, `CommandData` and `AppCommand`, which are `Eq`.
impl Eq for RowKind {}

impl RowKind {
    /// The values of a choice row in cycle order (none for the other kinds).
    fn choice_values(&self) -> Vec<&str> {
        match self {
            Self::Choice(list) => list.iter().map(String::as_str).collect(),
            Self::NamedChoice(list) => list.iter().map(|(value, _)| value.as_str()).collect(),
            _ => Vec::new(),
        }
    }
}

/// One row of the settings page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRow {
    /// Unique across the page, prefixed by its owner, for example `subagents.mode`.
    pub id: String,
    /// The section the row is listed under.
    pub section: Section,
    /// The extension that declared the row, `None` for a core row. Such a row is drawn with the plug icon.
    pub owner: Option<String>,
    /// The heading the row is listed under.
    pub group: String,
    /// The text before the value.
    pub label: String,
    /// The kind of value.
    pub kind: RowKind,
    /// The current value, read by the host when the page opens.
    pub value: Value,
    /// One line under the highlighted row.
    pub help: String,
    /// A warning line under the highlighted row, computed by the host for a risky value.
    pub warn: Option<String>,
    /// Where a change is written. `None` when a change is not kept.
    pub save: Option<SaveKey>,
}

/// Which way a value moves: left, right, or enter (which flips a toggle and moves a choice forward).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Left: a choice goes back, a number steps down.
    Back,
    /// Enter or space: a toggle flips, a choice goes forward.
    Enter,
    /// Right: a choice goes forward, a number steps up.
    Forward,
}

/// The value after a change in `dir`. Toggle flips, choice cycles with wrap, number steps and clamps to its range.
/// A non-number current value steps from the minimum (or 0).
pub fn next_value(row: &SettingRow, current: &Value, dir: Dir) -> Value {
    match &row.kind {
        RowKind::Toggle => Value::Bool(current != &Value::Bool(true)),
        RowKind::Buttons(_) | RowKind::Pin => current.clone(),
        RowKind::Choice(_) | RowKind::NamedChoice(_) => {
            let list = row.kind.choice_values();
            if list.is_empty() {
                return current.clone();
            }
            let text = text_of(current);
            let at = list.iter().position(|item| *item == text).unwrap_or(0);
            let len = list.len();
            let to = if dir == Dir::Back {
                (at + len - 1) % len
            } else {
                (at + 1) % len
            };
            Value::String(list[to].to_owned())
        }
        RowKind::Number { min, max, step, whole } => {
            let value = current.as_f64().or(*min).unwrap_or(0.0);
            let next = if dir == Dir::Back { value - step } else { value + step };
            // A fraction a file holds from before is not carried into the next value.
            let next = if *whole { next.round() } else { next };
            number_value(clamp(next, *min, *max))
        }
    }
}

/// `value` kept within `min..=max` (each bound optional).
pub fn clamp(value: f64, min: Option<f64>, max: Option<f64>) -> f64 {
    let mut out = value;
    if let Some(min) = min {
        out = out.max(min);
    }
    if let Some(max) = max {
        out = out.min(max);
    }
    out
}

/// A number typed into the page. `None` when it is not a finite number in the row's range (only a number row has one), or
/// has a fraction on a whole-number row.
pub fn parse_number(row: &SettingRow, raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let (min, max, whole) = match row.kind {
        RowKind::Number { min, max, whole, .. } => (min, max, whole),
        _ => (None, None, false),
    };
    if whole && value.fract() != 0.0 {
        return None;
    }
    if min.is_some_and(|min| value < min) || max.is_some_and(|max| value > max) {
        return None;
    }
    Some(value)
}

/// The text of a value on the page: `on` or `off` for a toggle, the name of a named choice's value, the string itself, a
/// whole float without `.0`, or the JSON text of the rest.
pub fn value_text(row: &SettingRow, value: &Value) -> String {
    match &row.kind {
        RowKind::Toggle => (if value == &Value::Bool(true) { "on" } else { "off" }).to_owned(),
        RowKind::NamedChoice(list) => list
            .iter()
            .find(|(item, _)| value.as_str() == Some(item.as_str()))
            .map_or_else(|| text_of(value), |(_, name)| name.clone()),
        _ if value.is_f64() => value
            .as_f64()
            .map_or_else(|| text_of(value), |n| number_value(n).to_string()),
        _ => text_of(value),
    }
}

/// A number as a JSON value: an integer when it is whole (so `3` is saved as `3`, not `3.0`).
pub fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.0e15 {
        // Whole and in range, so the cast is exact.
        #[expect(clippy::cast_possible_truncation, reason = "checked: whole and below 9e15")]
        return Value::from(n as i64);
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// A value as text: a string without quotes, anything else as its JSON text.
fn text_of(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}
