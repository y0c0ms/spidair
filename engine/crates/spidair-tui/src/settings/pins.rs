//! The pinned folders of the Files tab as rows of the Settings tab: one row per folder of `files.pins` in settings.json,
//! in the order the Files tab's roots row keeps them. A pin row moves with left and right and enter removes it; the
//! Settings tab saves the whole list, so a pin row has no save key of its own. With no pin, one row says so.

use serde_json::Value;

use super::row::{RowKind, Section, SettingRow};

/// The id of a pin row: this prefix and the folder's position in the list.
pub const PIN_PREFIX: &str = "files.pin.";
/// The id of the row that says there is no pinned folder.
pub const NO_PINS_ID: &str = "files.pins.none";
/// The settings path of the pinned folders.
pub const PINS_KEY: [&str; 2] = ["files", "pins"];

/// The pinned folders settings.json holds (`files.pins`), in order: the strings of the list, other items dropped.
#[must_use]
pub fn pins_of(settings: &Value) -> Vec<String> {
    pins_in(settings.pointer("/files/pins"))
}

/// The strings of the list `pins`; no list is no pin.
#[must_use]
pub fn pins_in(pins: Option<&Value>) -> Vec<String> {
    pins.and_then(Value::as_array)
        .map(|pins| pins.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The list to save when a view changed `before` to `after` and the settings hold `now`: what the view added is in, what it
/// removed is out, in the order of the view. A folder that another session pinned since stays (at the end), and one that it
/// unpinned stays out.
#[must_use]
pub fn merged(before: &[String], after: &[String], now: &[String]) -> Vec<String> {
    let kept = after.iter().filter(|pin| now.contains(pin) || !before.contains(pin));
    let theirs = now.iter().filter(|pin| !before.contains(pin) && !after.contains(pin));
    kept.chain(theirs).cloned().collect()
}

/// The row of the pinned folder at `index` in the list, showing `path`.
#[must_use]
pub fn pin_row(index: usize, path: &str) -> SettingRow {
    SettingRow {
        id: format!("{PIN_PREFIX}{index}"),
        section: Section::Harness,
        owner: None,
        group: "Files".to_owned(),
        label: "pinned folder".to_owned(),
        kind: RowKind::Pin,
        value: Value::String(path.to_owned()),
        help: "Left and right move this folder along the Files tab's roots row; enter removes it. + in the Files tab \
               pins the folder shown."
            .to_owned(),
        warn: None,
        save: None,
    }
}

/// The row that says there is no pinned folder.
fn no_pins_row() -> SettingRow {
    SettingRow {
        id: NO_PINS_ID.to_owned(),
        section: Section::Harness,
        owner: None,
        group: "Files".to_owned(),
        label: "no pinned folder".to_owned(),
        kind: RowKind::Pin,
        value: Value::String(String::new()),
        help: "The Files tab pins the folder shown with +; the pins are listed here.".to_owned(),
        warn: None,
        save: None,
    }
}

/// Whether `row` is a pin row, or the row that says there are none.
#[must_use]
pub fn is_pin_row(row: &SettingRow) -> bool {
    row.id == NO_PINS_ID || row.id.starts_with(PIN_PREFIX)
}

/// The position in the list of a pin row, `None` for any other row.
#[must_use]
pub fn position(row: &SettingRow) -> Option<usize> {
    row.id.strip_prefix(PIN_PREFIX)?.parse().ok()
}

/// The folders of the pin rows of `rows`, in the order they are listed.
#[must_use]
pub fn paths(rows: &[SettingRow]) -> Vec<String> {
    rows.iter()
        .filter(|row| position(row).is_some())
        .filter_map(|row| row.value.as_str().map(str::to_owned))
        .collect()
}

/// `rows` with the pin rows replaced by one row per folder of `pins` (the no-pin row when there are none). The pin rows
/// keep their place: the first pin row's, or the end of the list when there was none.
#[must_use]
pub fn with_pins(rows: &[SettingRow], pins: &[String]) -> Vec<SettingRow> {
    let first = rows.iter().position(is_pin_row).unwrap_or(rows.len());
    let mut out: Vec<SettingRow> = rows[..first].to_vec();
    if pins.is_empty() {
        out.push(no_pins_row());
    } else {
        out.extend(pins.iter().enumerate().map(|(at, path)| pin_row(at, path)));
    }
    out.extend(rows[first..].iter().filter(|row| !is_pin_row(row)).cloned());
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_pins_are_read_in_order_and_the_rows_keep_their_place() {
        let settings = json!({"files": {"pins": ["/a", 3, "/b"]}, "panel": {}});
        assert_eq!(pins_of(&settings), ["/a", "/b"], "the list's strings, in order");
        assert_eq!(pins_of(&json!({})), Vec::<String>::new());
        let other = |id: &str| SettingRow {
            id: id.to_owned(),
            ..pin_row(0, "x")
        };
        let rows = vec![other("a"), pin_row(0, "/old"), other("b"), other("c")];
        let rebuilt = with_pins(&rows, &["/x".to_owned(), "/y".to_owned()]);
        let ids: Vec<&str> = rebuilt.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["a", "files.pin.0", "files.pin.1", "b", "c"]);
        assert_eq!(paths(&rebuilt), ["/x", "/y"]);
        let none = with_pins(&rebuilt, &[]);
        assert_eq!(none.iter().filter(|row| row.id == NO_PINS_ID).count(), 1);
    }

    #[test]
    fn a_change_of_the_pins_is_put_on_what_the_settings_hold_now() {
        let list = |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_owned).collect() };
        for (before, after, now, saved) in [
            ("", "a", "", "a"),
            ("a", "a b", "a", "a b"),
            ("a b", "b", "a b", "b"),
            ("a b", "b a", "a b", "b a"),
            ("a", "a b", "a c", "a b c"),
            ("a", "a b", "a b", "a b"),
            ("a b", "a", "a b c", "a c"),
            ("a b", "a b d", "a", "a d"),
            ("a b", "b a", "c a b", "b a c"),
        ] {
            assert_eq!(
                merged(&list(before), &list(after), &list(now)),
                list(saved),
                "{before:?} to {after:?} on {now:?}"
            );
        }
    }
}
