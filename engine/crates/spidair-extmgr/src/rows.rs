//! The Settings rows an extension declares (the extension API for rows; `docs/engine/design/settings-tab.md`). A property
//! of the extension's `settings.schema.json` that has an `x-row` object is a row of the Settings tab: `label` and `group`
//! are required (the group is a core group, such as `Web search`, or a new one), `help` is optional and falls back to the
//! property's `description`. The kind follows the schema: a boolean is a toggle, a string with an `enum` is a choice, a
//! number or integer is a number (its range from `minimum` and `maximum`, its change from `x-row.step`, 1 by default).
//! The default is the property's `default`, else false, the first choice, or the minimum. A property whose `x-row` is not
//! an object with a label and a group, or whose type is none of these, is not a row (the schema still validates it).

use serde_json::{Map, Value};

/// A row an extension declared in its schema.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredRow {
    /// The property's name: the key under `nativeExtensions.settings.<extension>`.
    pub key: String,
    /// The text before the value.
    pub label: String,
    /// The heading the row is listed under.
    pub group: String,
    /// One line under the row (`x-row.help`, else the property's `description`, else empty).
    pub help: String,
    /// The kind of value and its choices or range.
    pub kind: DeclaredKind,
    /// The value when the settings do not hold one.
    pub default: Value,
}

/// The kind of a declared row's value.
#[derive(Debug, Clone, PartialEq)]
pub enum DeclaredKind {
    /// `true` or `false`.
    Toggle,
    /// One of the strings of the property's `enum`, in order.
    Choice(Vec<String>),
    /// A number in `min..=max` (each bound optional), changed by `step`.
    Number {
        /// The lowest value, from `minimum`.
        min: Option<f64>,
        /// The highest value, from `maximum`.
        max: Option<f64>,
        /// The change of one step, from `x-row.step`.
        step: f64,
        /// The property's type is `integer`: a fraction is not a value of it.
        whole: bool,
    },
}

/// The rows an extension's schema declares, in the schema's property order. A schema without properties declares none.
#[must_use]
pub fn declared_rows(schema: &Value) -> Vec<DeclaredRow> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    properties
        .iter()
        .filter_map(|(key, property)| declared_row(key, property))
        .collect()
}

/// The row of one property, `None` when it declares none (see the module's rules).
fn declared_row(key: &str, property: &Value) -> Option<DeclaredRow> {
    let row = property.get("x-row")?.as_object()?;
    let label = row.get("label")?.as_str()?.to_owned();
    let group = row.get("group")?.as_str()?.to_owned();
    let help = row
        .get("help")
        .or_else(|| property.get("description"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let (kind, fallback) = kind_of(property, row)?;
    let default = property.get("default").cloned().unwrap_or(fallback);
    Some(DeclaredRow {
        key: key.to_owned(),
        label,
        group,
        help,
        kind,
        default,
    })
}

/// The kind of a property and the value it takes when it has no default.
fn kind_of(property: &Value, row: &Map<String, Value>) -> Option<(DeclaredKind, Value)> {
    if let Some(choices) = property.get("enum").and_then(Value::as_array) {
        let list: Vec<String> = choices
            .iter()
            .map(|c| c.as_str().map(str::to_owned))
            .collect::<Option<_>>()?;
        let first = list.first()?.clone();
        return Some((DeclaredKind::Choice(list), Value::String(first)));
    }
    match property.get("type").and_then(Value::as_str)? {
        "boolean" => Some((DeclaredKind::Toggle, Value::Bool(false))),
        kind @ ("number" | "integer") => {
            let min = property.get("minimum").and_then(Value::as_f64);
            let max = property.get("maximum").and_then(Value::as_f64);
            let step = row.get("step").and_then(Value::as_f64).unwrap_or(1.0);
            let fallback = min.map_or(Value::from(0), Value::from);
            let whole = kind == "integer";
            Some((DeclaredKind::Number { min, max, step, whole }, fallback))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "enabled": { "type": "boolean", "default": true },
                "mode": {
                    "enum": ["fast", "safe"],
                    "description": "How it runs.",
                    "x-row": { "label": "Mode", "group": "Web search" }
                },
                "every": {
                    "type": "integer", "minimum": 1, "maximum": 50,
                    "x-row": { "label": "Every", "group": "Herdr", "help": "Seconds.", "step": 5 }
                },
                "unlabelled": { "type": "boolean", "x-row": { "group": "Herdr" } },
                "plain": { "type": "string", "x-row": { "label": "Text", "group": "Herdr" } },
                "hidden": { "type": "boolean" }
            }
        })
    }

    #[test]
    fn only_properties_with_a_label_and_a_group_and_a_known_type_are_rows() {
        let keys: Vec<String> = declared_rows(&schema()).into_iter().map(|row| row.key).collect();
        assert_eq!(
            keys,
            ["every", "mode"],
            "a row needs x-row, a label, a group and a toggle, choice or number type"
        );
    }

    #[test]
    fn the_kind_range_step_help_and_default_come_from_the_schema() {
        let rows = declared_rows(&schema());
        let mode = &rows[1];
        assert_eq!(mode.label, "Mode");
        assert_eq!(mode.group, "Web search", "a core group name is allowed");
        assert_eq!(
            mode.help, "How it runs.",
            "the description is the help when x-row has none"
        );
        assert_eq!(mode.kind, DeclaredKind::Choice(vec!["fast".into(), "safe".into()]));
        assert_eq!(mode.default, json!("fast"), "the first choice when no default");
        let every = &rows[0];
        assert_eq!(
            every.kind,
            DeclaredKind::Number {
                min: Some(1.0),
                max: Some(50.0),
                step: 5.0,
                whole: true,
            }
        );
        assert_eq!(every.default, json!(1.0), "the minimum when no default");
        assert_eq!(every.help, "Seconds.");
    }

    #[test]
    fn a_number_property_takes_fractions_and_an_integer_does_not() {
        let toggle = json!({ "type": "boolean", "x-row": { "label": "On", "group": "Herdr" } });
        let rows = declared_rows(&json!({ "properties": { "on": toggle } }));
        assert_eq!(rows[0].kind, DeclaredKind::Toggle);
        for (of, whole) in [("number", false), ("integer", true)] {
            let property = json!({ "type": of, "x-row": { "label": "Every", "group": "Herdr" } });
            let rows = declared_rows(&json!({ "properties": { "every": property } }));
            let DeclaredKind::Number { whole: got, .. } = &rows[0].kind else {
                panic!("a number row: {rows:?}");
            };
            assert_eq!(*got, whole, "{of}");
        }
    }

    #[test]
    fn a_schema_without_properties_declares_nothing() {
        assert_eq!(declared_rows(&json!({ "type": "object" })), Vec::new());
    }
}
