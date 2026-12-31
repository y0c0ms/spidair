//! `/auto-compact` (Node `extensions/auto-compact` and `lib/auto-compact.mjs`): the context size at which sessions
//! auto-compact, on every model with a larger window. `/auto-compact <size|off|status>`:
//!
//! - the size is saved in the user settings file (`SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json`),
//!   namespace `auto-compact`, key `tokens` (Node's `saveConfigValue`); `off` saves null;
//! - the agent's `settings.json` gets the matching `compaction.modelOverrides[key].reserveTokens` and our record
//!   `compaction.spidairAutoCompact` (Node's `applyAutoCompact`, which Node runs at each launch). The engine reads that
//!   file at start, so the next start uses it. Other keys of both files are kept.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use spidair::config::Env;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::Model;
use spidair_types::settings_file::{self, FileKind};
use tokio::sync::mpsc::UnboundedSender;

const NAMESPACE: &str = "auto-compact";
const KEY: &str = "tokens";
/// Our record under `settings.json` `compaction`: the overrides this feature wrote.
const MARKER: &str = "spidairAutoCompact";
/// Largest integer JavaScript holds exactly (`Number.isSafeInteger`).
const MAX_SAFE: u64 = (1 << 53) - 1;
const FORMS: &str = "use 800000, 800_000, 800k or 1.2m, or off, or status";

/// What the argument asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// Show the saved size (`""` or `status`).
    Status,
    /// Pi's default threshold (`off`).
    Off,
    /// A size in tokens.
    Set(u64),
}

/// A usable size: a positive safe integer.
fn valid(n: u64) -> Option<u64> {
    (1..=MAX_SAFE).contains(&n).then_some(n)
}

/// `800000`, `800_000` (digit groups joined by single underscores). Overflowing or unsafe numbers are not sizes.
fn plain_size(text: &str) -> Option<u64> {
    let groups: Vec<&str> = text.split('_').collect();
    if groups
        .iter()
        .any(|g| g.is_empty() || !g.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let digits = groups.concat();
    let trimmed = digits.trim_start_matches('0');
    if trimmed.len() > 16 {
        return None;
    }
    let n: u64 = if trimmed.is_empty() { 0 } else { trimmed.parse().ok()? };
    valid(n)
}

/// `800k`, `1.2m` (a decimal number and a `k` or `m` suffix; the product must be a whole number of tokens).
fn unit_size(text: &str) -> Option<u64> {
    let (number, scale) = if let Some(n) = text.strip_suffix('k') {
        (n, 1_000.0)
    } else {
        (text.strip_suffix('m')?, 1_000_000.0)
    };
    let (whole, frac) = number.split_once('.').unwrap_or((number, "0"));
    let shape_ok = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !shape_ok(whole) || !shape_ok(frac) {
        return None;
    }
    let scaled = number.parse::<f64>().ok()? * scale;
    let rounded = scaled.round();
    if (scaled - rounded).abs() >= 1e-6 {
        return None;
    }
    // A whole f64 prints as its digits (no exponent), so this is the exact integer.
    rounded.to_string().parse::<u64>().ok().and_then(valid)
}

/// The argument of `/auto-compact`, as Node's `parseAutoCompactArg`. An error names the accepted forms.
pub(crate) fn parse_arg(raw: &str) -> Result<Action, String> {
    let shown = raw.trim();
    let text = shown.to_lowercase();
    if text.is_empty() || text == "status" {
        return Ok(Action::Status);
    }
    if text == "off" {
        return Ok(Action::Off);
    }
    plain_size(&text)
        .or_else(|| unit_size(&text))
        .map(Action::Set)
        .ok_or_else(|| format!("\"{shown}\" is not a size: {FORMS}"))
}

/// 800000 as "800,000" (`toLocaleString("en-US")`).
pub(crate) fn format_tokens(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One sentence: what the threshold does, given the models (Node's `describeAutoCompact`).
pub(crate) fn describe(tokens: Option<u64>, models: &[Model]) -> String {
    let Some(tokens) = tokens else {
        return "Auto-compact is off: every model uses Pi's default threshold.".into();
    };
    let reached: Vec<String> = models
        .iter()
        .filter(|m| m.context_window > tokens)
        .map(|m| format!("{} (window {})", m.id, format_tokens(m.context_window)))
        .collect();
    let on = if reached.is_empty() {
        "on no catalog model (every window is at or below this size)".to_owned()
    } else {
        format!("on: {}", reached.join(", "))
    };
    format!(
        "Auto-compacts at {} tokens {on}; models with a smaller window use Pi's default.",
        format_tokens(tokens)
    )
}

/// The size in a JSON value, as Node's `validTokens`: an integer (a JSON `800000.0` counts) above zero and safe.
fn saved_size(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return valid(n);
    }
    let f = v.as_f64()?;
    if f.fract() != 0.0 {
        return None;
    }
    f.to_string().parse::<u64>().ok().and_then(valid)
}

/// The user settings file: `SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json`.
pub(crate) fn user_settings_path(env: &Env) -> PathBuf {
    env.get("SPIDAIR_USER_SETTINGS").map_or_else(
        || {
            let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or_default();
            PathBuf::from(home)
                .join(".config")
                .join("spidair")
                .join("user-settings.json")
        },
        PathBuf::from,
    )
}

/// The saved size, or None when unset, not a size, or the file is unreadable or not a JSON object (Node's
/// `savedTokens` catches the same errors).
pub(crate) fn saved_tokens(file: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let block = value.as_object()?.get(NAMESPACE)?;
    saved_size(block.as_object()?.get(KEY)?)
}

/// Saves the size (None: Pi's default) under `auto-compact.tokens` in the user settings file, keeping the other keys
/// (Node's `saveConfigValue`). A file that is not a JSON object is not overwritten.
pub(crate) fn save_tokens(file: &Path, tokens: Option<u64>) -> Result<(), String> {
    settings_file::change_object(file, FileKind::Settings, |all| {
        settings_file::set_path(all, &[NAMESPACE, KEY], tokens.map_or(Value::Null, Value::from));
        Ok(())
    })
}

/// `provider/id`, the key of a model in `compaction.modelOverrides`.
fn model_key(m: &Model) -> String {
    format!("{}/{}", m.provider, m.id)
}

/// An override is ours to write when the model has none, or one with no `reserveTokens` (the user's other keys stay),
/// or a `reserveTokens` this feature wrote before. A non-object entry is the user's.
fn writable(overrides: &Map<String, Value>, wrote: &[String], key: &str) -> bool {
    match overrides.get(key) {
        None => true,
        Some(Value::Object(entry)) => !entry.contains_key("reserveTokens") || wrote.iter().any(|k| k == key),
        Some(_) => false,
    }
}

/// `settings` with the threshold applied (Node's `applyAutoCompact`): `reserveTokens = window - tokens` for each model
/// with a larger window, our record updated; `None` removes what this feature wrote. Other keys are kept. A
/// `compaction` that is not an object is an error.
pub(crate) fn apply_settings(
    settings: &Map<String, Value>,
    tokens: Option<u64>,
    models: &[Model],
) -> Result<Map<String, Value>, String> {
    if settings.get("compaction").is_some_and(|c| !c.is_object()) {
        return Err("settings.json compaction must be an object".into());
    }
    let mut compaction = settings
        .get("compaction")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut overrides = compaction
        .get("modelOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let marker = compaction
        .get(MARKER)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let wrote: Vec<String> = marker
        .get("models")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let mut owned: Vec<String> = Vec::new();
    if let Some(t) = tokens {
        for m in models {
            let key = model_key(m);
            if m.context_window <= t || !writable(&overrides, &wrote, &key) {
                continue;
            }
            let mut entry = overrides
                .get(&key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            entry.insert("reserveTokens".into(), Value::from(m.context_window - t));
            overrides.insert(key.clone(), Value::Object(entry));
            owned.push(key);
        }
    }
    for key in &wrote {
        if owned.contains(key) {
            continue;
        }
        let Some(Value::Object(entry)) = overrides.get(key) else {
            continue;
        };
        let mut rest = entry.clone();
        rest.remove("reserveTokens");
        if rest.is_empty() {
            overrides.remove(key);
        } else {
            overrides.insert(key.clone(), Value::Object(rest));
        }
    }
    if overrides.is_empty() {
        compaction.remove("modelOverrides");
    } else {
        compaction.insert("modelOverrides".into(), Value::Object(overrides));
    }
    match tokens {
        None => {
            compaction.remove(MARKER);
        }
        Some(t) => {
            compaction.insert(MARKER.into(), json!({ "tokens": t, "models": owned }));
        }
    }
    let mut out = settings.clone();
    if compaction.is_empty() {
        out.remove("compaction");
    } else {
        out.insert("compaction".into(), Value::Object(compaction));
    }
    Ok(out)
}

/// Applies the threshold to the agent's `settings.json` (Node's `writeAutoCompactSettings`). A missing file is an empty
/// object; one that is not a JSON object is not overwritten.
pub(crate) fn write_agent_settings(agent_dir: &Path, tokens: Option<u64>, models: &[Model]) -> Result<(), String> {
    settings_file::change_object(&agent_dir.join("settings.json"), FileKind::Settings, |settings| {
        *settings = apply_settings(settings, tokens, models)?;
        Ok(())
    })
}

/// The size our record in the agent's `settings.json` applies, and the models it wrote an override for. Compaction
/// reads only that record, so a size in the user settings file alone does nothing.
fn applied(agent_dir: &Path) -> (Option<u64>, Vec<String>) {
    let text = std::fs::read_to_string(agent_dir.join("settings.json")).unwrap_or_default();
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    let record = &value["compaction"][MARKER];
    let keys = record["models"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    (saved_size(&record["tokens"]), keys)
}

/// `/auto-compact status`: the size that is applied and the models it is applied to (not today's model list: a model
/// that came later has no override). A saved size that is not applied is said first: the notice is one row, cut at the
/// screen's width.
fn status(saved: Option<u64>, agent_dir: &Path, models: &[Model]) -> String {
    let (tokens, keys) = applied(agent_dir);
    let covered: Vec<Model> = models
        .iter()
        .filter(|m| keys.contains(&model_key(m)))
        .cloned()
        .collect();
    let text = describe(tokens, &covered);
    match saved {
        Some(saved) if Some(saved) != tokens => format!(
            "Saved size {} not applied: run /auto-compact {saved}. {text}",
            format_tokens(saved)
        ),
        _ => text,
    }
}

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// `/auto-compact <arg>`: shows the saved size, or saves the new one and applies it to `settings.json`.
pub(crate) fn run(ui: &UnboundedSender<UiRequest>, env: &Env, agent_dir: &Path, models: &[Model], args: &str) {
    let action = match parse_arg(args) {
        Ok(action) => action,
        Err(e) => return notify(ui, format!("auto-compact: {e}"), Level::Error),
    };
    let file = user_settings_path(env);
    let next = match action {
        Action::Status => {
            return notify(ui, status(saved_tokens(&file), agent_dir, models), Level::Info);
        }
        Action::Off => None,
        Action::Set(t) => Some(t),
    };
    if let Err(e) = save_tokens(&file, next) {
        return notify(ui, format!("auto-compact not saved: {e}"), Level::Error);
    }
    if let Err(e) = write_agent_settings(agent_dir, next, models) {
        return notify(ui, format!("auto-compact not applied: {e}"), Level::Error);
    }
    notify(ui, describe(next, models), Level::Info);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str, window: u64) -> Model {
        Model {
            id: id.into(),
            provider: provider.into(),
            context_window: window,
            ..Model::default()
        }
    }

    fn obj(v: &Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn models() -> Vec<Model> {
        vec![
            model("anthropic", "big", 1_000_000),
            model("anthropic", "small", 200_000),
        ]
    }

    #[test]
    fn a_settings_file_with_a_byte_order_mark_is_saved_too() {
        // Windows editors write one. The size was read from such a file, but `/auto-compact 800k` could not save to it.
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("user-settings.json");
        let text = "\u{feff}{\"other\":1,\"auto-compact\":{\"tokens\":5}}";
        std::fs::write(&file, text).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), Some(5));
        assert_eq!(save_tokens(&file, Some(800_000)), Ok(()));
        assert_eq!(saved_tokens(&file), Some(800_000));
        let kept = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{e}"));
        assert!(kept.contains("\"other\": 1"), "{kept}");
    }

    #[test]
    fn argument_forms_match_node() {
        for (arg, tokens) in [
            ("800000", 800_000),
            ("800_000", 800_000),
            ("800k", 800_000),
            ("800K", 800_000),
            ("1.2m", 1_200_000),
            (" 1.2M ", 1_200_000),
            ("0.5m", 500_000),
        ] {
            assert_eq!(parse_arg(arg), Ok(Action::Set(tokens)), "{arg}");
        }
        assert_eq!(parse_arg(""), Ok(Action::Status));
        assert_eq!(parse_arg("status"), Ok(Action::Status));
        assert_eq!(parse_arg("OFF"), Ok(Action::Off));
    }

    #[test]
    fn bad_arguments_name_the_forms() {
        for bad in [
            "lots",
            "0",
            "800,000",
            "1.2.3m",
            "800_",
            "_800",
            "1e5",
            "0.0000001k",
            "9007199254740993",
            "99999999999999999999",
        ] {
            assert_eq!(
                parse_arg(bad),
                Err(format!("\"{bad}\" is not a size: {FORMS}")),
                "{bad}"
            );
        }
    }

    #[test]
    fn format_groups_thousands() {
        assert_eq!(format_tokens(800_000), "800,000");
        assert_eq!(format_tokens(1_000_000), "1,000,000");
        assert_eq!(format_tokens(999), "999");
    }

    #[test]
    fn describe_matches_node_wording() {
        assert_eq!(
            describe(None, &models()),
            "Auto-compact is off: every model uses Pi's default threshold."
        );
        assert_eq!(
            describe(Some(800_000), &models()),
            "Auto-compacts at 800,000 tokens on: big (window 1,000,000); models with a smaller window use Pi's default."
        );
        assert_eq!(
            describe(Some(2_000_000), &models()),
            "Auto-compacts at 2,000,000 tokens on no catalog model (every window is at or below this size); models with a smaller window use Pi's default."
        );
    }

    #[test]
    fn saved_size_reads_the_namespace_and_ignores_bad_files() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("config.json");
        assert_eq!(saved_tokens(&file), None, "missing");
        std::fs::write(&file, r#"{"auto-compact":{"tokens":800000}}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), Some(800_000));
        std::fs::write(&file, r#"{"auto-compact":{"tokens":800000.0}}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), Some(800_000));
        std::fs::write(&file, r#"{"auto-compact":{"tokens":null}}"#).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), None, "off");
        std::fs::write(&file, "[1]").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), None, "not an object");
        std::fs::write(&file, "{ nope").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(saved_tokens(&file), None, "invalid json");
    }

    #[test]
    fn save_keeps_the_other_keys_and_refuses_a_non_object() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("config.json");
        std::fs::write(&file, r#"{"skillInject":{"enabled":true},"auto-compact":{"other":1}}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        save_tokens(&file, Some(800_000)).unwrap_or_else(|e| panic!("{e}"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
        assert_eq!(
            v,
            json!({"skillInject":{"enabled":true},"auto-compact":{"other":1,"tokens":800_000}})
        );
        save_tokens(&file, None).unwrap_or_else(|e| panic!("{e}"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap_or_default()).unwrap_or_default();
        assert_eq!(v["auto-compact"]["tokens"], Value::Null);
        std::fs::write(&file, "[]").unwrap_or_else(|e| panic!("{e}"));
        assert!(save_tokens(&file, Some(1)).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap_or_default(), "[]");
    }

    /// The settings.json Node's `applyAutoCompact` gives for these inputs (fixtures made by running lib/auto-compact.mjs
    /// on the same settings, models and sizes; key order aside, which JSON does not carry).
    #[test]
    fn settings_equal_nodes_for_the_same_command() {
        let start = obj(&json!({"defaultProvider": "anthropic", "compaction": {"keepRecentTokens": 5}}));
        let out = apply_settings(&start, Some(800_000), &models()).unwrap_or_default();
        assert_eq!(
            Value::Object(out.clone()),
            json!({
                "defaultProvider": "anthropic",
                "compaction": {
                    "keepRecentTokens": 5,
                    "modelOverrides": {"anthropic/big": {"reserveTokens": 200_000}},
                    "spidairAutoCompact": {"tokens": 800_000, "models": ["anthropic/big"]}
                }
            })
        );
        let off = apply_settings(&out, None, &models()).unwrap_or_default();
        assert_eq!(
            Value::Object(off),
            json!({"defaultProvider": "anthropic", "compaction": {"keepRecentTokens": 5}})
        );
    }

    #[test]
    fn user_overrides_are_kept_and_only_our_reserve_is_removed() {
        let start = obj(&json!({"compaction": {
            "modelOverrides": {
                "anthropic/big": {"contextWindow": 1},
                "anthropic/small": {"reserveTokens": 42}
            }
        }}));
        // small has the user's own reserve: left alone. big gets ours; the user's contextWindow stays.
        let on = apply_settings(&start, Some(100_000), &models()).unwrap_or_default();
        assert_eq!(
            Value::Object(on.clone()),
            json!({"compaction": {
                "modelOverrides": {
                    "anthropic/big": {"contextWindow": 1, "reserveTokens": 900_000},
                    "anthropic/small": {"reserveTokens": 42}
                },
                "spidairAutoCompact": {"tokens": 100_000, "models": ["anthropic/big"]}
            }})
        );
        let off = apply_settings(&on, None, &models()).unwrap_or_default();
        assert_eq!(
            Value::Object(off),
            json!({"compaction": {"modelOverrides": {
                "anthropic/big": {"contextWindow": 1},
                "anthropic/small": {"reserveTokens": 42}
            }}})
        );
    }

    #[test]
    fn a_compaction_that_is_not_an_object_is_an_error() {
        assert!(apply_settings(&obj(&json!({"compaction": null})), Some(1), &models()).is_err());
        assert!(apply_settings(&obj(&json!({"compaction": "x"})), None, &models()).is_err());
    }

    /// The notice `/auto-compact <args>` sends.
    fn notice(env: &Env, agent: &Path, models: &[Model], args: &str) -> String {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run(&ui, env, agent, models, args);
        match rx.try_recv() {
            Ok(UiRequest::Notify { text, .. }) => text,
            _ => panic!("no notice"),
        }
    }

    #[test]
    fn status_names_only_the_models_the_applied_size_covers() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap_or_else(|e| panic!("{e}"));
        let user = dir.path().join("user.json");
        let env = Env::fixed([("SPIDAIR_USER_SETTINGS", user.display().to_string())]);
        notice(&env, &agent, &models(), "800k");
        // A model signed in after the size was set has no override: status must not list it.
        let mut later = models();
        later.push(model("google", "huge", 2_000_000));
        assert_eq!(
            notice(&env, &agent, &later, "status"),
            "Auto-compacts at 800,000 tokens on: big (window 1,000,000); models with a smaller window use Pi's default."
        );
    }

    #[test]
    fn status_says_when_the_saved_size_is_not_applied() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap_or_else(|e| panic!("{e}"));
        let user = dir.path().join("user.json");
        save_tokens(&user, Some(900_000)).unwrap_or_else(|e| panic!("{e}"));
        let env = Env::fixed([("SPIDAIR_USER_SETTINGS", user.display().to_string())]);
        assert_eq!(
            notice(&env, &agent, &models(), "status"),
            "Saved size 900,000 not applied: run /auto-compact 900000. Auto-compact is off: every model uses Pi's \
             default threshold."
        );
        notice(&env, &agent, &models(), "900000");
        assert_eq!(
            notice(&env, &agent, &models(), "status"),
            "Auto-compacts at 900,000 tokens on: big (window 1,000,000); models with a smaller window use Pi's default."
        );
    }

    #[test]
    fn set_writes_both_files_and_off_clears_them() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap_or_else(|e| panic!("{e}"));
        let user = dir.path().join("user.json");
        let env = Env::fixed([("SPIDAIR_USER_SETTINGS", user.display().to_string())]);
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run(&ui, &env, &agent, &models(), "800k");
        let Some(UiRequest::Notify { text, level }) = rx.try_recv().ok() else {
            panic!("no notice");
        };
        assert_eq!(level, Level::Info);
        assert!(
            text.starts_with("Auto-compacts at 800,000 tokens on: big (window 1,000,000)"),
            "{text}"
        );
        assert_eq!(saved_tokens(&user), Some(800_000));
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(agent.join("settings.json")).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(
            written["compaction"]["spidairAutoCompact"],
            json!({"tokens": 800_000, "models": ["anthropic/big"]})
        );
        run(&ui, &env, &agent, &models(), "off");
        let _ = rx.try_recv();
        assert_eq!(saved_tokens(&user), None);
        let cleared: Value =
            serde_json::from_str(&std::fs::read_to_string(agent.join("settings.json")).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(cleared, json!({}));
    }
}
