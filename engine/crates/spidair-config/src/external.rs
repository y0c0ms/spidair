//! External provider declarations: provider processes the user lists in their own config (never in a project).
//!
//! Sources, in order: `*.json` files in `<home>/.config/spidair/providers.d/` (by file name; the name defaults to the
//! file stem), then the `providers` array of `<home>/.config/spidair/user-settings.json`. The first declaration of a
//! name wins. On Unix a file or `providers.d` directory that group or others can write is refused.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;
use spidair_types::{DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS, Error, InputModality, Model, Result, ThinkingLevel};

use super::{Env, registry};

/// The `api` of a model served by an external provider process.
pub const EXTERNAL_API: &str = "external";

/// One external provider declaration (`providers.d/<name>.json`, or an entry of `providers` in user-settings).
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalProviderConfig {
    /// Provider name: `[A-Za-z0-9._-]`, 1 to 64 characters.
    pub name: String,
    /// Program to run (spawned without a shell).
    pub command: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Extra environment variables of the process.
    pub env: BTreeMap<String, String>,
    /// Working directory of the process.
    pub cwd: Option<String>,
    /// Models listed in the config; `None` asks the process (`list_models`). Entries as [`external_model`] reads.
    pub models: Option<Vec<Value>>,
    /// Seconds without a request after which the process is stopped; `None` is the host's default.
    pub idle_timeout_secs: Option<u64>,
    /// The file this declaration came from (not part of the JSON).
    #[serde(skip)]
    pub source: PathBuf,
}

impl Default for ExternalProviderConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            models: None,
            idle_timeout_secs: None,
            source: PathBuf::new(),
        }
    }
}

impl fmt::Debug for ExternalProviderConfig {
    /// Shows the names of the env vars only: their values may be secrets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalProviderConfig")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .field("models", &self.models.as_ref().map(Vec::len))
            .field("idle_timeout_secs", &self.idle_timeout_secs)
            .field("source", &self.source)
            .finish()
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Reads the user's external provider declarations: the configs and one problem line per skipped entry.
pub fn load_external_providers(env: &Env) -> (Vec<ExternalProviderConfig>, Vec<String>) {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    let Ok(home) = env.home() else {
        return (found, problems);
    };
    let base = home.join(".config").join("spidair");
    let mut raw: Vec<ExternalProviderConfig> = Vec::new();
    read_dir(&base.join("providers.d"), &mut raw, &mut problems);
    read_settings(&base.join("user-settings.json"), &mut raw, &mut problems);
    let builtin = registry::builtin_providers();
    for cfg in raw {
        let at = cfg.source.display();
        if !valid_name(&cfg.name) {
            problems.push(format!(
                "{at}: invalid provider name {:?} (use A-Z a-z 0-9 . _ -, 1 to 64)",
                cfg.name
            ));
        } else if cfg.command.trim().is_empty() {
            problems.push(format!("{at}: provider {:?} has no command", cfg.name));
        } else if builtin.contains(&cfg.name) {
            problems.push(format!("{at}: provider name {:?} is a built-in provider", cfg.name));
        } else if found.iter().any(|f: &ExternalProviderConfig| f.name == cfg.name) {
            problems.push(format!(
                "{at}: provider {:?} is already declared in {}",
                cfg.name,
                first_source(&found, &cfg.name)
            ));
        } else {
            found.push(cfg);
        }
    }
    (found, problems)
}

fn first_source(found: &[ExternalProviderConfig], name: &str) -> String {
    found
        .iter()
        .find(|f| f.name == name)
        .map_or_else(String::new, |f| f.source.display().to_string())
}

/// Text of a user-owned file; `Err` carries the problem line.
fn read_owned(path: &Path) -> std::result::Result<Option<String>, String> {
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    refuse_writable(path)?;
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim_start_matches('\u{feff}').to_owned())),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Unix: refuses a path that group or others can write (a command in it could be swapped by another user).
#[cfg(unix)]
fn refuse_writable(path: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .permissions()
        .mode();
    if mode & 0o022 == 0 {
        return Ok(());
    }
    Err(format!(
        "{}: refused, writable by group or others (mode {:o}); run chmod go-w on it",
        path.display(),
        mode & 0o777
    ))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "same signature as the Unix check")]
fn refuse_writable(_path: &Path) -> std::result::Result<(), String> {
    Ok(())
}

fn read_dir(dir: &Path, out: &mut Vec<ExternalProviderConfig>, problems: &mut Vec<String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => return problems.push(format!("{}: {e}", dir.display())),
    };
    if let Err(p) = refuse_writable(dir) {
        return problems.push(p);
    }
    let mut files: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && p.is_file())
        .collect();
    files.sort();
    for path in files {
        let text = match read_owned(&path) {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(p) => {
                problems.push(p);
                continue;
            }
        };
        match serde_json::from_str::<ExternalProviderConfig>(&text) {
            Ok(mut cfg) => {
                if cfg.name.is_empty() {
                    cfg.name = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                }
                cfg.source = path;
                out.push(cfg);
            }
            Err(e) => problems.push(format!("{}: {e}", path.display())),
        }
    }
}

fn read_settings(path: &Path, out: &mut Vec<ExternalProviderConfig>, problems: &mut Vec<String>) {
    let text = match read_owned(path) {
        Ok(Some(t)) => t,
        Ok(None) => return,
        Err(p) => return problems.push(p),
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return problems.push(format!("{}: {e}", path.display())),
    };
    let Some(items) = value.get("providers") else {
        return;
    };
    let Some(items) = items.as_array() else {
        return problems.push(format!("{}: providers must be an array", path.display()));
    };
    for (i, item) in items.iter().enumerate() {
        match serde_json::from_value::<ExternalProviderConfig>(item.clone()) {
            Ok(mut cfg) => {
                path.clone_into(&mut cfg.source);
                out.push(cfg);
            }
            Err(e) => problems.push(format!("{}: providers[{i}]: {e}", path.display())),
        }
    }
}

/// The [`Model`] of one `list_models` or config entry. Defaults: name = id, no reasoning, text input, context window
/// [`DEFAULT_CONTEXT_WINDOW`], output limit [`DEFAULT_MAX_TOKENS`]. For a reasoning model with `thinkingLevels`, only
/// those levels (and `off`, unless listed otherwise) are supported: other levels map to `null`.
pub fn external_model(provider: &str, entry: &Value) -> Result<Model> {
    let bad = |what: &str| Error::Config(format!("external provider {provider:?}: model entry {what}"));
    let id = match entry.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => id,
        _ => return Err(bad("has no id")),
    };
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let number = |key: &str, default: u64| match entry.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_u64().ok_or_else(|| bad(&format!("{id:?}: {key} is not a number"))),
    };
    let reasoning = entry.get("reasoning").and_then(Value::as_bool).unwrap_or(false);
    let input = match entry.get("input") {
        None | Some(Value::Null) => vec![InputModality::Text],
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|_| bad(&format!("{id:?}: input must be text and image names")))?,
    };
    let thinking_level_map = match entry.get("thinkingLevels") {
        Some(Value::Array(levels)) if reasoning => {
            let listed: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
            let map = ThinkingLevel::ALL
                .iter()
                .filter(|l| **l != ThinkingLevel::Off || listed.contains(&"off"))
                .map(|l| {
                    let s = l.as_str();
                    (s.to_owned(), listed.contains(&s).then(|| s.to_owned()))
                })
                .collect();
            Some(map)
        }
        _ => None,
    };
    Ok(Model {
        id: id.to_owned(),
        name: text("name").unwrap_or(id).to_owned(),
        api: EXTERNAL_API.to_owned(),
        provider: provider.to_owned(),
        base_url: String::new(),
        reasoning,
        input,
        context_window: number("contextWindow", DEFAULT_CONTEXT_WINDOW)?,
        max_tokens: number("maxTokens", DEFAULT_MAX_TOKENS)?,
        thinking_level_map,
        ..Model::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_allow_letters_digits_dot_underscore_dash() {
        assert!(valid_name("a.b_c-9"));
        assert!(!valid_name(""));
        assert!(!valid_name("a b"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(&"x".repeat(65)));
    }

    #[test]
    fn builtin_provider_names_are_known() {
        assert!(registry::builtin_providers().iter().any(|p| p == "anthropic"));
    }
}
