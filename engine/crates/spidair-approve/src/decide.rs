//! The decision for one call: run it, ask the user, or refuse. Grants are keys the user allowed for this session.
//!
//! A key is `(tool, pattern)`. The pattern is:
//! - `bash`: the program of the first command, when the command is one simple command (`cargo build` gives
//!   `cargo`); a compound command (`a && b`, pipes, `;`) uses its whole text, so a grant never covers more than
//!   what the user saw;
//! - `edit` and `write`: the directory of the file, relative to the working directory (`.` for it; an absolute
//!   path outside it);
//! - any other tool: the tool name.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crate::bash;
use crate::mode::Mode;
use crate::risk::{Risk, edit_dir};

/// A grant key: the tool and the pattern (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    /// The tool name.
    pub tool: String,
    /// The pattern the tool's risk gives (program, directory or tool name).
    pub pattern: String,
}

/// The key of the call to `tool` with `risk`, for a session in `cwd`.
pub fn key(tool: &str, risk: &Risk, cwd: &Path) -> Key {
    let pattern = match risk {
        Risk::Bash { command, .. } => bash::pattern(command),
        Risk::Edit { path: Some(path) } => edit_dir(cwd, path),
        Risk::Edit { path: None } | Risk::Read | Risk::Other => tool.to_owned(),
    };
    Key {
        tool: tool.to_owned(),
        pattern,
    }
}

/// What the user is asked: the call's key and a summary for the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest {
    /// The tool name.
    pub tool: String,
    /// The key pattern the answer would grant.
    pub pattern: String,
    /// What the call does, for the question and the refusal (e.g. ``bash `rm x` ``).
    pub summary: String,
    /// What the question shows under its title: the command, or the diff of an edit or write (see `detail`). Empty
    /// from [`decide`]; [`Approver::check`](crate::Approver::check) fills it in from the arguments.
    pub detail: String,
    /// Whether "allow for this session" is offered: true in `cached` and `write`, the modes that consult grants. In
    /// `ask` a grant would never be used, so the question offers only once or deny.
    pub offers_session: bool,
    /// Whether the dialog starts on Deny instead of "Allow once", for a call whose harm a stray Enter must not do. Only
    /// the command guard's question for deleting the home folder or the filesystem root sets it.
    pub deny_focused: bool,
    /// The command guard's rule that asks (e.g. `secret.read`), set by the guard only; None for every other question.
    pub rule: Option<String>,
}

/// What to do with a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Run it.
    Allow,
    /// Ask the user first.
    Ask(AskRequest),
    /// Refuse, with this message for the model.
    Deny(String),
}

/// The keys granted for this session.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Grants(HashSet<Key>);

impl Grants {
    /// Remembers `key`: calls with it run without asking in `cached` mode.
    pub fn grant(&mut self, key: Key) {
        self.0.insert(key);
    }

    /// Whether `key` was granted.
    pub fn contains(&self, key: &Key) -> bool {
        self.0.contains(key)
    }

    /// The granted keys, in a stable order (`Approver::grants`).
    pub fn keys(&self) -> Vec<&Key> {
        let mut keys: Vec<&Key> = self.0.iter().collect();
        keys.sort_by(|a, b| (&a.tool, &a.pattern).cmp(&(&b.tool, &b.pattern)));
        keys
    }
}

/// The decision for a call of `risk` with `key` under `mode`, given the session's `grants`.
///
/// | mode   | read, read-only bash | edit  | mutating bash, other tool |
/// |--------|----------------------|-------|---------------------------|
/// | ask    | allow                | ask   | ask                       |
/// | cached | allow                | ask, or allow when granted | ask, or allow when granted |
/// | write  | allow                | allow | ask, or allow when granted |
/// | yolo   | allow                | allow | allow                     |
///
/// Grants are consulted in `cached` and `write`, never in `ask` (every call asks there) and never in `yolo`
/// (nothing asks).
pub fn decide(mode: Mode, risk: &Risk, key: &Key, grants: &Grants) -> Decision {
    match (mode, risk) {
        (Mode::Yolo, _) | (_, Risk::Read | Risk::Bash { read_only: true, .. }) | (Mode::Write, Risk::Edit { .. }) => {
            Decision::Allow
        }
        (Mode::Cached | Mode::Write, _) if grants.contains(key) => Decision::Allow,
        _ => Decision::Ask(AskRequest {
            tool: key.tool.clone(),
            pattern: key.pattern.clone(),
            summary: summary(risk, &key.tool),
            detail: String::new(),
            offers_session: matches!(mode, Mode::Cached | Mode::Write),
            deny_focused: false,
            rule: None,
        }),
    }
}

/// What the call does, in words for the user.
pub(crate) fn summary(risk: &Risk, tool: &str) -> String {
    match risk {
        Risk::Bash { command, .. } => format!("bash `{command}`"),
        Risk::Edit { path: Some(path) } => format!("{tool} `{path}`"),
        Risk::Read | Risk::Edit { path: None } | Risk::Other => format!("tool `{tool}`"),
    }
}

/// The refusal for an `ask` decision when nobody can answer (print mode, rpc, a subagent without a parent bridge).
pub fn no_bridge(mode: Mode, req: &AskRequest) -> String {
    format!(
        "Blocked by approval mode {mode}: {} needs approval and nobody can answer here. Run interactively, or switch with /approve write or yolo.",
        req.summary
    )
}

/// The user's answer to an [`AskRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Run this call only.
    AllowOnce,
    /// Run this call and every later call with the same key this session.
    AllowSession,
    /// Refuse this call. Refusals are not remembered.
    Deny,
    /// Refuse this call because nobody answered within the wait (the dialog's own timeout, named in the refusal). It is
    /// a refusal like [`Answer::Deny`]: silence is not consent, and it is not remembered.
    TimedOut(Duration),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::classify;
    use serde_json::{Value, json};

    fn risks() -> Vec<(&'static str, Risk)> {
        vec![
            ("read", classify("read", &json!({}))),
            ("bash-ro", classify("bash", &json!({"command": "git status"}))),
            ("edit", classify("edit", &json!({"path": "src/a.rs"}))),
            ("bash-mut", classify("bash", &json!({"command": "rm x"}))),
            ("other", classify("subagent", &json!({}))),
        ]
    }

    /// Every mode x risk: the decision the table in `decide` states.
    #[test]
    fn every_mode_and_risk() {
        use Decision::Allow;
        let cwd = Path::new("/w");
        let none = Grants::default();
        // (mode, [read, bash-ro, edit, bash-mut, other]) with true = Allow, false = Ask
        let table = [
            (Mode::Ask, [true, true, false, false, false]),
            (Mode::Cached, [true, true, false, false, false]),
            (Mode::Write, [true, true, true, false, false]),
            (Mode::Yolo, [true, true, true, true, true]),
        ];
        for (mode, want) in table {
            for ((name, risk), allow) in risks().into_iter().zip(want) {
                let k = key(tool_of(&risk), &risk, cwd);
                let got = decide(mode, &risk, &k, &none);
                assert_eq!(matches!(got, Allow), allow, "{mode} {name}: {got:?}");
            }
        }
    }

    fn tool_of(risk: &Risk) -> &'static str {
        match risk {
            Risk::Read => "read",
            Risk::Edit { .. } => "edit",
            Risk::Bash { .. } => "bash",
            Risk::Other => "subagent",
        }
    }

    #[test]
    fn cached_runs_a_granted_key_and_only_that() {
        let cwd = Path::new("/w");
        let rm = classify("bash", &json!({"command": "rm x"}));
        let k = key("bash", &rm, cwd);
        let mut grants = Grants::default();
        assert!(matches!(decide(Mode::Cached, &rm, &k, &grants), Decision::Ask(_)));
        grants.grant(k.clone());
        assert_eq!(decide(Mode::Cached, &rm, &k, &grants), Decision::Allow);
        let rm_other = classify("bash", &json!({"command": "rm -rf /"}));
        assert_eq!(key("bash", &rm_other, cwd), k, "same program, same key");
        let other = Key {
            tool: "subagent".into(),
            pattern: "subagent".into(),
        };
        assert!(matches!(
            decide(Mode::Cached, &Risk::Other, &other, &grants),
            Decision::Ask(_)
        ));
    }

    #[test]
    fn write_runs_a_granted_key_for_shell_and_other_tools() {
        let cwd = Path::new("/w");
        let rm = classify("bash", &json!({"command": "rm x"}));
        let k = key("bash", &rm, cwd);
        let mut grants = Grants::default();
        assert!(matches!(decide(Mode::Write, &rm, &k, &grants), Decision::Ask(_)));
        grants.grant(k.clone());
        assert_eq!(decide(Mode::Write, &rm, &k, &grants), Decision::Allow);
        let other = Key {
            tool: "subagent".into(),
            pattern: "subagent".into(),
        };
        assert!(matches!(
            decide(Mode::Write, &Risk::Other, &other, &grants),
            Decision::Ask(_)
        ));
    }

    #[test]
    fn ask_ignores_grants() {
        let cwd = Path::new("/w");
        let rm = classify("bash", &json!({"command": "rm x"}));
        let k = key("bash", &rm, cwd);
        let mut grants = Grants::default();
        grants.grant(k.clone());
        assert!(matches!(decide(Mode::Ask, &rm, &k, &grants), Decision::Ask(_)));
        assert!(matches!(decide(Mode::Write, &rm, &k, &grants), Decision::Allow));
    }

    #[test]
    fn key_patterns() {
        let cwd = Path::new("/w");
        let k = |tool: &str, args: Value| {
            let risk = classify(tool, &args);
            key(tool, &risk, cwd)
        };
        assert_eq!(k("bash", json!({"command": "cargo build --release"})).pattern, "cargo");
        assert_eq!(k("bash", json!({"command": "ls && rm x"})).pattern, "ls && rm x");
        assert_eq!(k("edit", json!({"path": "src/x/a.rs"})).pattern, "src/x");
        assert_eq!(k("write", json!({"path": "top.md"})).pattern, ".");
        assert_eq!(k("write", json!({})).pattern, "write");
        assert_eq!(k("subagent", json!({})).pattern, "subagent");
        assert_eq!(k("bash", json!({"command": "ls"})).tool, "bash");
    }

    #[test]
    fn summaries_and_refusal_name_the_mode_and_the_fix() {
        let rm = classify("bash", &json!({"command": "rm x"}));
        let Decision::Ask(req) = decide(Mode::Ask, &rm, &key("bash", &rm, Path::new("/w")), &Grants::default()) else {
            panic!("expected ask");
        };
        assert_eq!(req.summary, "bash `rm x`");
        assert_eq!(
            no_bridge(Mode::Ask, &req),
            "Blocked by approval mode ask: bash `rm x` needs approval and nobody can answer here. Run interactively, or switch with /approve write or yolo."
        );
        let edit = classify("edit", &json!({"path": "a.rs"}));
        assert_eq!(summary(&edit, "edit"), "edit `a.rs`");
        assert_eq!(summary(&Risk::Edit { path: None }, "write"), "tool `write`");
    }

    #[test]
    fn grants_store_keys() {
        let k = Key {
            tool: "t".into(),
            pattern: "p".into(),
        };
        let mut g = Grants::default();
        assert!(!g.contains(&k));
        g.grant(k.clone());
        assert!(g.contains(&k));
    }
}
