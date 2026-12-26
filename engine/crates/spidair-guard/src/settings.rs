//! The settings of the secret rules: `mode` and `allow` of the `secret-guard` namespace of the config files. Only a file
//! of the user's own may loosen them: one in a repository or in the working directory is a project's. A file that cannot
//! be read, or holds a wrong value, leaves the guard at its defaults.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::command::{RuleClass, Verdict, rule_class};

/// What the secret rules do. The destructive rules are not part of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    /// A call that reads or sends a secret is blocked, and results are redacted.
    #[default]
    Block,
    /// No call is blocked for a secret; results are redacted.
    Redact,
    /// No call is blocked for a secret, and results are not redacted.
    Off,
}

impl Mode {
    /// The word the config files write.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Redact => "redact",
            Self::Off => "off",
        }
    }

    fn of(value: &Value) -> Option<Self> {
        let word = value.as_str()?;
        [Self::Block, Self::Redact, Self::Off]
            .into_iter()
            .find(|mode| mode.as_str() == word)
    }
}

/// The settings in force. `Default` blocks, with no rule allowed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardSettings {
    /// What the secret rules do.
    pub mode: Mode,
    /// Rule ids that never block. Only the ids of secret rules (`secret.file`, ...) count.
    pub allow: Vec<String>,
}

impl GuardSettings {
    /// The settings of the config `files`, the lowest first (a later file wins, key by key), for a session in `cwd` of
    /// the user whose home is `home`; and what was wrong or left out, one sentence each, for the user. A missing file says
    /// nothing. See [`may_loosen`].
    #[must_use]
    pub fn load(files: &[PathBuf], cwd: &Path, home: &Path) -> (Self, Vec<String>) {
        let (mut settings, mut problems, mut broken) = (Self::default(), Vec::new(), false);
        for path in files {
            match namespace(path) {
                Ok(Some(namespace)) => {
                    let own = may_loosen(path, cwd, home);
                    broken |= !settings.take(&namespace, path, own, &mut problems);
                }
                Ok(None) => {}
                Err(why) => {
                    broken = true;
                    problems.push(wrong(path, why));
                }
            }
        }
        if broken {
            settings = Self::default();
        }
        (settings, problems)
    }

    /// Takes what the `namespace` of the file at `path` says; `own`: see [`may_loosen`]. `false` when a value is wrong.
    fn take(&mut self, namespace: &Map<String, Value>, path: &Path, own: bool, problems: &mut Vec<String>) -> bool {
        let (mut sound, mut ignored) = (true, Vec::new());
        match namespace.get("mode").map(Mode::of) {
            None => {}
            Some(Some(mode)) if own || mode == Mode::Block => self.mode = mode,
            Some(Some(mode)) => ignored.push(format!("mode \"{}\"", mode.as_str())),
            Some(None) => {
                sound = false;
                problems.push(wrong(path, "has a mode that is not block, redact or off"));
            }
        }
        match namespace.get("allow").map(Value::as_array) {
            None => {}
            Some(Some(items)) => {
                let allow: Vec<String> = items.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                if own || allow.is_empty() {
                    self.allow = allow;
                } else if allow.iter().any(|rule| rule_class(rule) == RuleClass::Secret) {
                    ignored.push("allow".to_owned());
                }
            }
            Some(None) => {
                sound = false;
                problems.push(wrong(path, "has an allow that is not a list"));
            }
        }
        if !ignored.is_empty() {
            // One short line: it is a notice at the start, and a warning in the narrow Settings tab.
            problems.push(format!(
                "Secret guard: {} ignored, a project's file cannot loosen it: {}",
                ignored.join(" and "),
                path.display()
            ));
        }
        sound
    }

    /// Whether a call that breaks `rule` passes all the same: a secret rule, in another mode than block or allowed by name.
    #[must_use]
    pub fn waives(&self, rule: &str) -> bool {
        rule_class(rule) == RuleClass::Secret && (self.mode != Mode::Block || self.allow.iter().any(|a| a == rule))
    }

    /// `verdict` without the rules these settings waive. The worst rule left blocks the call.
    #[must_use]
    pub fn apply(&self, verdict: Verdict) -> Verdict {
        let Verdict::Block {
            rule,
            reason,
            target,
            mut also,
        } = verdict
        else {
            return Verdict::Allow;
        };
        also.retain(|(rule, _)| !self.waives(rule));
        if !self.waives(rule) {
            return Verdict::Block {
                rule,
                reason,
                target,
                also,
            };
        }
        if also.is_empty() {
            return Verdict::Allow;
        }
        let (rule, reason) = also.remove(0);
        Verdict::Block {
            rule,
            reason,
            target: None,
            also,
        }
    }
}

fn wrong(path: &Path, why: &str) -> String {
    format!("Secret guard: {} {why}. The guard keeps blocking.", path.display())
}

/// The `secret-guard` object of the file at `path`; `Ok(None)` when there is no file or it has none.
fn namespace(path: &Path) -> Result<Option<Map<String, Value>>, &'static str> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("cannot be read"),
    };
    let Ok(Value::Object(mut all)) = serde_json::from_slice(&bytes) else {
        return Err("is not a JSON object");
    };
    match all.remove("secret-guard") {
        None => Ok(None),
        Some(Value::Object(namespace)) => Ok(Some(namespace)),
        Some(_) => Err("has a secret-guard that is not an object"),
    }
}

/// Whether the config file at `path` is one of the user's own, which may loosen the guard: it is in no repository (a home
/// directory that is one does not count) and not in the working directory of a project, both judged through links.
#[must_use]
pub fn may_loosen(path: &Path, cwd: &Path, home: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    // A file that is not there yet is judged by its folder.
    let file = path.canonicalize().unwrap_or_else(|_| {
        let parts = path.parent().zip(path.file_name());
        parts.map_or_else(|| path.to_path_buf(), |(folder, name)| real(folder).join(name))
    });
    let (cwd, home) = (real(cwd), real(home));
    let in_repository = file
        .ancestors()
        .skip(1)
        .any(|folder| folder != home && folder.join(".git").exists());
    // From the home directory or above, everything is in the working directory.
    let in_project =
        !home.starts_with(&cwd) && file.starts_with(&cwd) && !file.starts_with(home.join(".config/spidair"));
    !in_repository && !in_project
}
