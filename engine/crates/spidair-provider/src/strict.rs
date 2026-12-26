//! Strict JSON-schema conversion for tool parameters, ported from Pi's `api/constrained-sampling.js`
//! (`makeStrictJsonSchema`, `resolveJsonSchemaStrictSampling`) and the Anthropic keyword check in
//! `api/anthropic-messages.js` (`isAnthropicStrictUnsupportedKeyword`).
//!
//! Pure over `serde_json::Value`: no provider state, no `spidair-types`. The golden fixtures under
//! `tests/fixtures/strict/` were generated from Pi itself by `generate.mjs` next to them.

// Nothing outside this module calls it yet: the Anthropic and OpenAI request builders (next step of the
// strict-tools area) are the callers.
#![allow(
    dead_code,
    reason = "callers (Anthropic/OpenAI request builders) are wired in a later step"
)]

use serde_json::{Value, json};

/// Keys that make a node unsupported for strict mode (Pi's `UNSUPPORTED_STRICT_SCHEMA_KEYS`, same order).
const UNSUPPORTED_STRICT_SCHEMA_KEYS: [&str; 16] = [
    "$ref",
    "$defs",
    "definitions",
    "allOf",
    "oneOf",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
    "unevaluatedProperties",
    "propertyNames",
    "contains",
    "prefixItems",
    "not",
    "if",
    "then",
    "else",
];

/// Keywords Anthropic strict tool use rejects (Pi's `ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS`, anthropic-messages.js).
const ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS: [&str; 11] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "maxItems",
    "uniqueItems",
    "minContains",
    "maxContains",
    "minProperties",
    "maxProperties",
];

/// Formats Anthropic strict tool use accepts (Pi's `ANTHROPIC_STRICT_STRING_FORMATS`, anthropic-messages.js).
const ANTHROPIC_STRICT_STRING_FORMATS: [&str; 10] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

const ROOT_NOT_OBJECT: &str = "root schema must have type object";

/// Pi's `isAnthropicStrictUnsupportedKeyword`: `minItems` other than 0 or 1, any `format` outside the accepted set,
/// and the keywords in [`ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS`].
#[expect(
    clippy::float_cmp,
    reason = "exact 0 and 1, as Pi's `value !== 0 && value !== 1`; 0.0 and 1.0 are the same JSON value"
)]
pub(crate) fn anthropic_unsupported_keyword(key: &str, value: &Value) -> bool {
    if ANTHROPIC_STRICT_UNSUPPORTED_KEYWORDS.contains(&key) {
        return true;
    }
    match key {
        "minItems" => !value.as_f64().is_some_and(|n| n == 0.0 || n == 1.0),
        "format" => !value
            .as_str()
            .is_some_and(|f| ANTHROPIC_STRICT_STRING_FORMATS.contains(&f)),
        _ => false,
    }
}

/// Pi's `makeStrictJsonSchema`: clone `schema`, then convert the clone. `unsupported` is the provider's extra keyword
/// check (Pi's `isUnsupportedKeyword`), called for every key of every node. `Err` carries Pi's
/// `UnsupportedStrictJsonSchemaError` message, e.g. `"$ref schemas are unsupported"`. `schema` is never modified.
pub(crate) fn make_strict_json_schema(
    schema: &Value,
    unsupported: &dyn Fn(&str, &Value) -> bool,
) -> Result<Value, String> {
    let mut cloned = schema.clone();
    if !cloned.is_object() {
        return Err(ROOT_NOT_OBJECT.to_owned());
    }
    node_strict(&mut cloned, unsupported)?;
    if cloned.get("type").and_then(Value::as_str) != Some("object") {
        return Err(ROOT_NOT_OBJECT.to_owned());
    }
    Ok(cloned)
}

/// Pi's `resolveJsonSchemaStrictSampling` for one tool whose `constrainedSampling` is `json_schema`.
///
/// `require` is Pi's `strict: "require"` (otherwise `"prefer"`). `Ok(true)`: send `strict: true` with the strict
/// schema from [`make_strict_json_schema`]. `Ok(false)`: send the tool non-strict (the caller keeps the original
/// schema). `Err(reason)` only when `require` is set and the tool cannot be strict; `reason` is the trailing text of
/// Pi's message (no prefix, no trailing dot).
pub(crate) fn resolve_strict(
    schema: &Value,
    require: bool,
    supports_strict: bool,
    unsupported: &dyn Fn(&str, &Value) -> bool,
) -> Result<bool, String> {
    if !supports_strict {
        return if require {
            Err("strict tools are unsupported".to_owned())
        } else {
            Ok(false)
        };
    }
    match make_strict_json_schema(schema, unsupported) {
        Ok(_) => Ok(true),
        Err(reason) if require => Err(reason),
        Err(_) => Ok(false),
    }
}

/// Pi's `makeJsonSchemaNodeStrict`. Checks run in Pi's order; the first violation wins.
fn node_strict(schema: &mut Value, unsupported: &dyn Fn(&str, &Value) -> bool) -> Result<(), String> {
    let Some(map) = schema.as_object_mut() else {
        return Err("boolean schemas are unsupported".to_owned());
    };
    for key in UNSUPPORTED_STRICT_SCHEMA_KEYS {
        if map.contains_key(key) {
            return Err(format!("{key} schemas are unsupported"));
        }
    }
    if let Some((key, value)) = map.iter().find(|(k, v)| unsupported(k.as_str(), v)) {
        return Err(format!("{key}: {} is unsupported", json_text(value)));
    }
    // OpenAI strict mode rejects nodes without a type; a bare enum counts as typed, a bare const does not.
    if !map.contains_key("type") && !map.contains_key("anyOf") && !map.contains_key("enum") {
        return Err("schemas without a type are unsupported".to_owned());
    }
    if let Some(any_of) = map.get_mut("anyOf") {
        let Some(variants) = any_of.as_array_mut().filter(|v| !v.is_empty()) else {
            return Err("anyOf must contain at least one schema".to_owned());
        };
        for variant in variants {
            if is_structured(variant) {
                return Err("object and array unions are unsupported".to_owned());
            }
            node_strict(variant, unsupported)?;
        }
    }
    if let Some(items) = map.get_mut("items") {
        if items.is_array() {
            return Err("tuple schemas are unsupported".to_owned());
        }
        node_strict(items, unsupported)?;
    }
    let is_object = map.get("type").and_then(Value::as_str) == Some("object");
    if map.contains_key("properties") && !is_object {
        return Err("properties require type object".to_owned());
    }
    if !is_object {
        return Ok(());
    }
    if map
        .get("additionalProperties")
        .is_some_and(|v| *v != Value::Bool(false))
    {
        return Err("schema-valued or true additionalProperties is unsupported".to_owned());
    }
    if map.get("properties").is_some_and(|p| !p.is_object()) {
        return Err("object properties must be a schema map".to_owned());
    }
    if let Some(required) = map.get("required")
        && !required.as_array().is_some_and(|a| a.iter().all(Value::is_string))
    {
        return Err("object required must be a string array".to_owned());
    }
    let required: Vec<String> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let names: Vec<String> = match map.get("properties").and_then(Value::as_object) {
        Some(props) => props.keys().cloned().collect(),
        None => Vec::new(),
    };
    if required.iter().any(|key| !names.contains(key)) {
        return Err("required contains an unknown property".to_owned());
    }
    if let Some(Value::Object(props)) = map.get_mut("properties") {
        for (key, property) in props.iter_mut() {
            node_strict(property, unsupported)?;
            // Optional properties may be sent as null, unless the schema already allows it.
            if !required.contains(key) && !schema_allows_null(property) {
                let inner = std::mem::take(property);
                *property = json!({ "anyOf": [inner, { "type": "null" }] });
            }
        }
    }
    map.insert(
        "required".to_owned(),
        Value::Array(names.into_iter().map(Value::String).collect()),
    );
    map.insert("additionalProperties".to_owned(), Value::Bool(false));
    Ok(())
}

/// Pi's `isStructuredSchema`: an object or array type, or `properties` / `items` present (null counts as present).
fn is_structured(schema: &Value) -> bool {
    let Some(map) = schema.as_object() else {
        return false;
    };
    let has_structured_type = match map.get("type") {
        Some(Value::String(t)) => t == "object" || t == "array",
        Some(Value::Array(types)) => types.iter().any(|t| t == "object" || t == "array"),
        _ => false,
    };
    has_structured_type || map.contains_key("properties") || map.contains_key("items")
}

/// Pi's `schemaAllowsNull`: `type` (string or array) includes "null", `const` is null, `enum` contains null, or an
/// `anyOf` variant allows null.
fn schema_allows_null(schema: &Value) -> bool {
    let Some(map) = schema.as_object() else {
        return false;
    };
    let type_allows_null = match map.get("type") {
        Some(Value::String(t)) => t == "null",
        Some(Value::Array(types)) => types.iter().any(|t| t == "null"),
        _ => false,
    };
    type_allows_null
        || matches!(map.get("const"), Some(Value::Null))
        || map
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|e| e.iter().any(Value::is_null))
        || map
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|v| v.iter().any(schema_allows_null))
}

/// The JSON text of a value, as JavaScript's `JSON.stringify` prints it in Pi's keyword error messages.
fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const READ_INPUT: &str = include_str!("../tests/fixtures/strict/read.input.json");
    const READ_STRICT: &str = include_str!("../tests/fixtures/strict/read.strict.json");
    const BASH_INPUT: &str = include_str!("../tests/fixtures/strict/bash.input.json");
    const BASH_STRICT: &str = include_str!("../tests/fixtures/strict/bash.strict.json");
    const EDIT_INPUT: &str = include_str!("../tests/fixtures/strict/edit.input.json");
    const EDIT_STRICT: &str = include_str!("../tests/fixtures/strict/edit.strict.json");
    const WRITE_INPUT: &str = include_str!("../tests/fixtures/strict/write.input.json");
    const WRITE_STRICT: &str = include_str!("../tests/fixtures/strict/write.strict.json");
    const CASES: &str = include_str!("../tests/fixtures/strict/cases.json");

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).expect("fixture is valid JSON")
    }

    /// `required` order is Pi's property insertion order, which the workspace's `serde_json::Map` (a `BTreeMap`, no
    /// `preserve_order`) does not keep. Compare `required` as a set; everything else is compared exactly.
    fn sort_required(v: &mut Value) {
        match v {
            Value::Object(map) => map.iter_mut().for_each(|(key, child)| {
                if key == "required"
                    && let Some(names) = child.as_array_mut()
                {
                    names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                }
                sort_required(child);
            }),
            Value::Array(items) => items.iter_mut().for_each(sort_required),
            _ => {}
        }
    }

    fn normalized(mut v: Value) -> Value {
        sort_required(&mut v);
        v
    }

    fn no_extra(_: &str, _: &Value) -> bool {
        false
    }

    #[test]
    fn golden_pi_tool_schemas() {
        let pairs = [
            (READ_INPUT, READ_STRICT, "read"),
            (BASH_INPUT, BASH_STRICT, "bash"),
            (EDIT_INPUT, EDIT_STRICT, "edit"),
            (WRITE_INPUT, WRITE_STRICT, "write"),
        ];
        for (input, strict, name) in pairs {
            let got = make_strict_json_schema(&parse(input), &anthropic_unsupported_keyword)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(normalized(got), normalized(parse(strict)), "{name}");
        }
    }

    #[test]
    fn golden_edge_cases() {
        let cases = parse(CASES);
        let cases = cases.as_array().expect("cases is an array");
        assert!(cases.len() >= 30, "fixture has {} cases", cases.len());
        for case in cases {
            let name = case["name"].as_str().expect("name");
            let schema = &case["schema"];
            let predicate: &dyn Fn(&str, &Value) -> bool = match case["predicate"].as_str() {
                Some("anthropic") => &anthropic_unsupported_keyword,
                Some("none") => &no_extra,
                other => panic!("{name}: unknown predicate {other:?}"),
            };
            let got = make_strict_json_schema(schema, predicate);
            let expect = &case["expect"];
            if let Some(ok) = expect.get("ok") {
                assert_eq!(got.map(normalized), Ok(normalized(ok.clone())), "{name}");
            } else {
                let err = expect["err"].as_str().expect("err text");
                assert_eq!(got, Err(err.to_owned()), "{name}");
            }
        }
    }

    #[test]
    fn resolve_truth_table() {
        let ok_schema = json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]});
        let bad_schema = json!({"type": "object", "properties": {"r": {"$ref": "#/x"}}, "required": ["r"]});
        let anth = &anthropic_unsupported_keyword;

        // prefer + supports + convertible => strict
        assert_eq!(resolve_strict(&ok_schema, false, true, anth), Ok(true));
        // prefer + supports + unsupported => non-strict
        assert_eq!(resolve_strict(&bad_schema, false, true, anth), Ok(false));
        // prefer + no support => non-strict
        assert_eq!(resolve_strict(&ok_schema, false, false, anth), Ok(false));
        assert_eq!(resolve_strict(&bad_schema, false, false, anth), Ok(false));
        // require + supports + unsupported => the Pi reason
        assert_eq!(
            resolve_strict(&bad_schema, true, true, anth),
            Err("$ref schemas are unsupported".to_owned())
        );
        // require + supports + convertible => strict
        assert_eq!(resolve_strict(&ok_schema, true, true, anth), Ok(true));
        // require + no support => the Pi reason, whatever the schema
        assert_eq!(
            resolve_strict(&ok_schema, true, false, anth),
            Err("strict tools are unsupported".to_owned())
        );
        assert_eq!(
            resolve_strict(&bad_schema, true, false, anth),
            Err("strict tools are unsupported".to_owned())
        );
    }

    #[test]
    fn predicate_is_called_per_key_and_can_reject() {
        let calls = Cell::new(0_usize);
        let counting = |key: &str, _: &Value| {
            calls.set(calls.get() + 1);
            key == "x-banned"
        };
        let schema =
            json!({"type": "object", "properties": {"a": {"type": "string", "x-banned": 1}}, "required": ["a"]});
        assert_eq!(
            make_strict_json_schema(&schema, &counting),
            Err("x-banned: 1 is unsupported".to_owned())
        );
        assert!(calls.get() > 0);
    }

    #[test]
    fn input_schema_is_not_mutated() {
        let schema = parse(READ_INPUT);
        let before = schema.clone();
        let _ = make_strict_json_schema(&schema, &anthropic_unsupported_keyword);
        assert_eq!(schema, before);

        // Also for a schema that is rejected halfway: the input stays intact.
        let bad =
            json!({"type": "object", "properties": {"a": {"type": "string"}, "b": {"$ref": "#/x"}}, "required": ["a"]});
        let before = bad.clone();
        assert!(make_strict_json_schema(&bad, &no_extra).is_err());
        assert_eq!(bad, before);
    }

    #[test]
    fn anthropic_keyword_rules() {
        assert!(anthropic_unsupported_keyword("minItems", &json!(2)));
        assert!(!anthropic_unsupported_keyword("minItems", &json!(0)));
        assert!(!anthropic_unsupported_keyword("minItems", &json!(1)));
        assert!(!anthropic_unsupported_keyword("minItems", &json!(1.0)));
        assert!(anthropic_unsupported_keyword("minItems", &json!("1")));
        assert!(anthropic_unsupported_keyword("maximum", &json!(5)));
        assert!(!anthropic_unsupported_keyword("format", &json!("uuid")));
        assert!(anthropic_unsupported_keyword("format", &json!("regex")));
        assert!(anthropic_unsupported_keyword("format", &json!(3)));
        assert!(!anthropic_unsupported_keyword("description", &json!("maximum")));
    }

    #[test]
    fn a_schema_is_structured_by_an_object_or_array_type_or_by_its_keys() {
        assert!(is_structured(&json!({"type": "object"})));
        assert!(is_structured(&json!({"type": "array"})));
        assert!(!is_structured(&json!({"type": "string"})));
        assert!(is_structured(&json!({"type": ["string", "object"]})));
        assert!(!is_structured(&json!({"type": ["string", "null"]})));
        assert!(is_structured(&json!({"properties": {}})));
        assert!(is_structured(&json!({"items": {}})));
        assert!(
            is_structured(&json!({"properties": null})),
            "a null properties key still counts as present"
        );
        assert!(!is_structured(&json!({})));
        assert!(
            !is_structured(&json!(true)),
            "a schema that is not an object is not structured"
        );
    }

    #[test]
    fn a_schema_allows_null_by_its_type_const_enum_or_an_any_of_variant() {
        assert!(schema_allows_null(&json!({"type": "null"})));
        assert!(schema_allows_null(&json!({"type": ["string", "null"]})));
        assert!(!schema_allows_null(&json!({"type": "string"})));
        assert!(!schema_allows_null(&json!({"type": ["string", "number"]})));
        assert!(schema_allows_null(&json!({"const": null})));
        assert!(
            !schema_allows_null(&json!({"const": "null"})),
            "the string \"null\" is not the null value"
        );
        assert!(schema_allows_null(&json!({"enum": [1, null]})));
        assert!(!schema_allows_null(&json!({"enum": [1, "null"]})));
        assert!(schema_allows_null(
            &json!({"anyOf": [{"type": "string"}, {"type": "null"}]})
        ));
        assert!(!schema_allows_null(&json!({"anyOf": [{"type": "string"}]})));
        assert!(!schema_allows_null(&json!(null)));
    }
}
