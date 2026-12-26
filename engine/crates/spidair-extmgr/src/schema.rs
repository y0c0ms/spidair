//! Settings checks against an extension's `settings.schema.json`. An extension without a schema accepts no keys.

use serde_json::{Map, Value};

/// Checks `settings` (the keys under `extensions.settings.<id>`) against `schema`. Every key must be declared under
/// the schema's `properties`, and every value must satisfy the schema. Each message names the key path, e.g.
/// `settings.observeAt: 0 is less than the minimum of 1`.
pub fn validate_settings(schema: Option<&Value>, settings: &Map<String, Value>) -> Result<(), Vec<String>> {
    let errors = settings_errors(schema, settings);
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

fn settings_errors(schema: Option<&Value>, settings: &Map<String, Value>) -> Vec<String> {
    let Some(schema) = schema else {
        return settings
            .keys()
            .map(|key| format!("settings.{key}: unknown key (this extension has no settings)"))
            .collect();
    };
    let mut errors: Vec<String> = settings
        .keys()
        .filter(|key| !declares(schema, key))
        .map(|key| format!("settings.{key}: unknown key"))
        .collect();
    match jsonschema::validator_for(schema) {
        Err(e) => errors.push(format!("settings schema is invalid: {e}")),
        Ok(validator) => {
            let instance = Value::Object(settings.clone());
            errors.extend(validator.iter_errors(&instance).map(|e| {
                let path = e.instance_path().as_str().trim_start_matches('/').replace('/', ".");
                if path.is_empty() {
                    format!("settings: {e}")
                } else {
                    format!("settings.{path}: {e}")
                }
            }));
        }
    }
    errors
}

fn declares(schema: &Value, key: &str) -> bool {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key(key))
}

/// Parses a `settings.schema.json` and checks that it is a valid JSON Schema. Errors name the file and line.
pub(crate) fn parse_schema(text: &str, file: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("{file}:{}: {e}", e.line()))?;
    jsonschema::validator_for(&value).map_err(|e| format!("{file}: not a valid JSON Schema: {e}"))?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "enabled": { "type": "boolean" },
                "observeAt": { "type": "integer", "minimum": 1 }
            }
        })
    }

    fn settings(value: &Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn valid_settings_pass() {
        let s = settings(&json!({ "enabled": false, "observeAt": 2 }));
        assert!(validate_settings(Some(&schema()), &s).is_ok());
        assert!(validate_settings(Some(&schema()), &Map::new()).is_ok());
    }

    #[test]
    fn a_bad_value_names_its_key_path() {
        let s = settings(&json!({ "observeAt": 0 }));
        let errs = validate_settings(Some(&schema()), &s).expect_err("minimum");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].starts_with("settings.observeAt: "), "{errs:?}");
    }

    #[test]
    fn a_wrong_type_names_its_key_path() {
        let s = settings(&json!({ "enabled": "yes" }));
        let errs = validate_settings(Some(&schema()), &s).expect_err("type");
        assert!(errs[0].starts_with("settings.enabled: "), "{errs:?}");
    }

    #[test]
    fn unknown_keys_are_errors_even_without_additional_properties_false() {
        let loose = json!({ "type": "object", "properties": { "a": { "type": "boolean" } } });
        let s = settings(&json!({ "a": true, "typo": 1 }));
        let errs = validate_settings(Some(&loose), &s).expect_err("unknown");
        assert_eq!(errs, vec!["settings.typo: unknown key".to_string()]);
    }

    #[test]
    fn no_schema_accepts_no_keys() {
        assert!(validate_settings(None, &Map::new()).is_ok());
        let errs = validate_settings(None, &settings(&json!({ "x": 1 }))).expect_err("no keys");
        assert!(errs[0].starts_with("settings.x: unknown key"), "{errs:?}");
    }

    #[test]
    fn a_root_level_failure_is_named_without_a_path() {
        let s = json!({ "type": "array" });
        let errs = validate_settings(Some(&s), &settings(&json!({ "a": 1 }))).expect_err("root");
        assert!(errs.iter().any(|e| e.starts_with("settings: ")), "{errs:?}");
    }

    #[test]
    fn a_broken_schema_is_reported() {
        let broken = json!({ "type": "not-a-type" });
        let errs = validate_settings(Some(&broken), &Map::new()).expect_err("schema");
        assert!(errs[0].starts_with("settings schema is invalid"), "{errs:?}");
    }

    #[test]
    fn parse_schema_reads_json_and_checks_it() {
        assert!(parse_schema("{\"type\":\"object\"}", "s.json").is_ok());
        let bad_json = parse_schema("{\n\"type\":", "s.json").expect_err("json");
        assert!(bad_json.starts_with("s.json:2: "), "{bad_json}");
        let bad_schema = parse_schema("{\"type\":\"nope\"}", "s.json").expect_err("schema");
        assert!(
            bad_schema.starts_with("s.json: not a valid JSON Schema"),
            "{bad_schema}"
        );
    }
}
