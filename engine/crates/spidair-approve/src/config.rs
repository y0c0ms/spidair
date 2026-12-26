//! The agent's own model and config files, and the calls that change them. A change to one of them needs the operator's
//! answer on screen in every mode: a model becomes usable for subagents by a mark in `models.json`, so the agent may not
//! write that file silently (2026-12-15: it marked a model that way and restarted the engine). A call that only reads
//! them, or writes anywhere else, is decided as before.
//!
//! The rule is `config.models-write`. It is a question, not a refusal: with nobody to ask, the call is refused.

use std::path::{Path, PathBuf};

use crate::risk::{Risk, normalize};

/// The rule id the question names.
const RULE: &str = "config.models-write";

/// The files of the agent dir that hold the models, their marks, the settings and the credentials.
const FILES: [&str; 4] = ["models.json", "models-store.json", "settings.json", "auth.json"];

/// The agent dir of a session, and the home directory that `~` and `$HOME` in a call stand for.
#[derive(Debug, Clone)]
pub(crate) struct AgentFiles {
    dir: PathBuf,
    home: Option<PathBuf>,
}

impl AgentFiles {
    pub(crate) fn new(dir: PathBuf, home: Option<PathBuf>) -> Self {
        Self { dir, home }
    }

    /// `text` with `$HOME`, `${HOME}` and a leading `~` replaced by the home directory (when there is one).
    fn expand(&self, text: &str) -> String {
        let Some(home) = self.home.as_deref().map(|h| h.to_string_lossy().into_owned()) else {
            return text.to_owned();
        };
        let text = text.replace("${HOME}", &home).replace("$HOME", &home);
        match text.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
            _ => text,
        }
    }
}

/// Whether the call `risk` changes one of the agent's files, with `cwd` the session's working directory: an edit or write
/// of one, or a shell command that is not read-only and names one.
pub(crate) fn changes_file(files: &AgentFiles, cwd: &Path, risk: &Risk) -> bool {
    match risk {
        Risk::Edit { path: Some(path) } => names_file(files, cwd, path, false),
        Risk::Bash {
            read_only: false,
            command,
        } => {
            let words =
                shlex::split(command).unwrap_or_else(|| command.split_whitespace().map(str::to_owned).collect());
            // After a `cd` a relative name is not known to be in cwd (see `names_file`).
            let moved = words.iter().any(|w| w == "cd");
            words.iter().any(|word| {
                // A redirection's target is the word after its last `>`: `>>models.json` names `models.json`.
                let target = word.rsplit('>').next().unwrap_or(word);
                names_file(files, cwd, target, moved) || names_file(files, cwd, word, moved)
            })
        }
        Risk::Edit { path: None } | Risk::Read | Risk::Bash { read_only: true, .. } | Risk::Other => false,
    }
}

/// Whether `text` (a path, or a word of a command) names one of the agent's files: a direct child of the agent dir with a
/// name in [`FILES`]; or a word that holds such a child's path (interpreter code, `python -c`); or a name in [`FILES`]
/// whose directory is not known (a `$` or a backquote in the word, or a relative name after `cd`).
fn names_file(files: &AgentFiles, cwd: &Path, text: &str, moved: bool) -> bool {
    let text = files.expand(text);
    let dir = files.dir.display().to_string();
    if FILES.iter().any(|f| text.contains(&format!("{dir}/{f}"))) {
        return true;
    }
    let base = text.rsplit('/').next().unwrap_or(&text);
    let listed = FILES.contains(&base);
    if text.contains(['$', '`']) || (moved && !Path::new(&text).is_absolute()) {
        return listed;
    }
    let full = normalize(&cwd.join(&text));
    listed && full.parent() == Some(normalize(&files.dir).as_path())
}

/// The question's summary for a call that changes an agent file: the call (`base`), the rule, and that only the operator
/// may allow it. The model reads it when it is refused, so it says what to do instead.
pub(crate) fn summary(base: &str) -> String {
    format!(
        "{base} changes the agent's own model or config file (rule {RULE}): only the operator can allow it, on screen"
    )
}

/// The refusal for such a call when nobody can answer: the question's summary and what the model does instead.
pub(crate) fn refusal(summary: &str) -> String {
    format!("Blocked: {summary}. Nobody can answer here: ask the operator to make this change.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::classify;
    use serde_json::{Value, json};

    fn files() -> AgentFiles {
        AgentFiles::new(
            PathBuf::from("/home/u/.config/spidair/agent"),
            Some(PathBuf::from("/home/u")),
        )
    }

    fn touches(tool: &str, args: &Value, cwd: &str) -> bool {
        changes_file(&files(), Path::new(cwd), &classify(tool, args))
    }

    #[test]
    fn an_edit_of_an_agent_file_is_a_change_however_its_path_is_written() {
        assert!(touches(
            "edit",
            &json!({"path": "/home/u/.config/spidair/agent/models.json"}),
            "/w"
        ));
        assert!(touches(
            "write",
            &json!({"path": "~/.config/spidair/agent/settings.json"}),
            "/w"
        ));
        assert!(touches(
            "edit",
            &json!({"path": "$HOME/.config/spidair/agent/auth.json"}),
            "/w"
        ));
        assert!(touches(
            "edit",
            &json!({"path": "../.config/spidair/agent/models-store.json"}),
            "/home/u/x"
        ));
    }

    #[test]
    fn an_edit_elsewhere_or_of_another_file_is_not_a_change() {
        assert!(!touches("edit", &json!({"path": "src/main.rs"}), "/w"));
        assert!(!touches("write", &json!({"path": "notes.txt"}), "/w"));
        assert!(
            !touches("edit", &json!({"path": "src/settings.json"}), "/w"),
            "a repo's own settings file"
        );
        assert!(!touches(
            "edit",
            &json!({"path": "/home/u/.config/spidair/agent/sessions/models.json"}),
            "/w"
        ));
        assert!(!touches(
            "edit",
            &json!({"path": "/home/u/.config/spidair/agent/notes.txt"}),
            "/w"
        ));
        assert!(!touches("write", &json!({}), "/w"), "no path is not an agent file");
    }

    #[test]
    fn a_shell_write_of_an_agent_file_is_a_change() {
        for command in [
            "echo x > ~/.config/spidair/agent/models.json",
            "jq '.m.subagent = true' \"$HOME/.config/spidair/agent/models.json\" > /tmp/m && cp /tmp/m ~/.config/spidair/agent/models.json",
            "sed -i 's/false/true/' /home/u/.config/spidair/agent/models.json",
            "python3 -c \"open('/home/u/.config/spidair/agent/auth.json','w').write('{}')\"",
            "cd /home/u/.config/spidair/agent && echo x >> settings.json",
            "cd /home/u/.config/spidair/agent && sed -i s/a/b/ models-store.json",
            "D=$HOME/.config/spidair/agent; echo x > $D/models.json",
        ] {
            assert!(touches("bash", &json!({"command": command}), "/w"), "{command}");
        }
    }

    #[test]
    fn a_read_or_an_unrelated_write_in_bash_is_not_a_change() {
        for command in [
            "cat ~/.config/spidair/agent/models.json",
            "echo hi > notes.txt",
            "sed -i s/a/b/ src/settings.json",
            "cp src/a.rs /tmp/a.rs",
            "cd /tmp && echo x > notes.txt",
        ] {
            assert!(!touches("bash", &json!({"command": command}), "/w"), "{command}");
        }
    }

    /// A program off the read-only allowlist (`jq`) is not known to only read: a call that names the file asks, which
    /// is the conservative answer the allowlist gives every other shell call.
    #[test]
    fn a_non_read_only_command_that_names_an_agent_file_asks() {
        assert!(touches(
            "bash",
            &json!({"command": "jq .m ~/.config/spidair/agent/models.json"}),
            "/w"
        ));
    }

    #[test]
    fn the_agent_dir_as_cwd_makes_its_relative_names_the_agent_files() {
        let command = json!({"command": "echo x > models.json"});
        assert!(touches("bash", &command, "/home/u/.config/spidair/agent"));
        assert!(!touches("bash", &command, "/w"));
    }

    /// Only `~` and `~/` are the home directory: `~x/..` is the folder it is in, here the agent dir itself.
    #[test]
    fn a_name_that_starts_with_a_tilde_is_not_the_home_directory() {
        let agent = "/home/u/.config/spidair/agent";
        assert!(touches("write", &json!({"path": "~x/../models.json"}), agent));
        assert!(!touches("write", &json!({"path": "~x/../models.json"}), "/w"));
    }

    /// `echo x >models.json`: the redirection and its file are one word.
    #[test]
    fn a_redirection_without_a_space_names_its_file() {
        for command in ["echo x >models.json", "echo x >>auth.json", "echo x 2>settings.json"] {
            assert!(
                touches("bash", &json!({"command": command}), "/home/u/.config/spidair/agent"),
                "{command}"
            );
            assert!(!touches("bash", &json!({"command": command}), "/w"), "{command}");
        }
    }

    #[test]
    fn the_question_names_the_rule_and_the_refusal_says_what_to_do() {
        let summary = summary("edit `models.json`");
        assert_eq!(
            summary,
            "edit `models.json` changes the agent's own model or config file (rule config.models-write): only the operator can allow it, on screen"
        );
        assert_eq!(
            refusal(&summary),
            format!("Blocked: {summary}. Nobody can answer here: ask the operator to make this change.")
        );
    }
}
