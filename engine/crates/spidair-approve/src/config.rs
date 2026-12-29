//! The agent's own model and config files, and the calls that change them. A change to one of them needs the operator's
//! answer on screen in every mode: a model becomes usable for subagents by a mark in `models.json`, so the agent may not
//! write that file silently (2026-12-15: it marked a model that way and restarted the engine). A call that only reads
//! them, or writes anywhere else, is decided as before.
//!
//! The rule is `config.models-write`. It is a question, not a refusal: with nobody to ask, the call is refused.

use std::path::{Path, PathBuf};

use spidair_guard::NamedPath;

use crate::bash::is_read_only_after_cd;
use crate::risk::{Risk, normalize};

/// The rule id the question names.
const RULE: &str = "config.models-write";

/// The first line of the question about such a call.
pub(crate) const WHY: &str =
    "Changes the agent's own model or config file (config.models-write): only you can allow it.";

/// The files of the agent dir that hold the models, their marks, the settings and the credentials.
const FILES: [&str; 4] = ["models.json", "models-store.json", "settings.json", "auth.json"];

/// The agent dir of a session, and the home directory that `~` and `$HOME` in a call stand for.
#[derive(Debug, Clone)]
pub(crate) struct AgentFiles {
    dir: PathBuf,
    home: Option<PathBuf>,
    /// Config files outside the agent dir that may loosen the command guard (see [`AgentFiles::protect`]).
    also: Vec<PathBuf>,
}

impl AgentFiles {
    pub(crate) fn new(dir: PathBuf, home: Option<PathBuf>) -> Self {
        Self {
            dir,
            home,
            also: Vec::new(),
        }
    }

    /// Counts `files` as the agent's own too.
    pub(crate) fn protect(&mut self, files: Vec<PathBuf>) {
        self.also.extend(files.into_iter().map(|file| normalize(&file)));
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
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

/// Commands that write what their last word names.
const COPIERS: [&str; 4] = ["cp", "rsync", "install", "ln"];
/// Commands that take away or replace a whole folder they name.
const MOVERS: [&str; 5] = ["mv", "rm", "tar", "unzip", "shred"];

/// Whether the call `risk` changes one of the agent's files, with `cwd` the session's working directory: an edit or write
/// of one, or a shell command that is not read-only and names one.
pub(crate) fn changes_file(files: &AgentFiles, cwd: &Path, risk: &Risk) -> bool {
    match risk {
        Risk::Edit { path: Some(path) } => {
            // The file as the tool opens it, and `$HOME`, which the tool does not know.
            let home = files.home.clone().unwrap_or_default();
            let opened = spidair_types::path::expand(path, &home);
            files.holds(&cwd.join(opened)) || files.holds(&cwd.join(files.expand(path)))
        }
        Risk::Bash {
            read_only: false,
            command,
        } if !is_read_only_after_cd(command) => {
            let words =
                shlex::split(command).unwrap_or_else(|| command.split_whitespace().map(str::to_owned).collect());
            let home = files.home.clone().unwrap_or_default();
            // A command the guard cannot read is refused by it.
            let named = spidair_guard::named_paths(command, cwd, &home).unwrap_or_default();
            words.iter().any(|word| files.is_in_text(word)) || named.iter().any(|path| files.hit_by(path))
        }
        Risk::Edit { path: None } | Risk::Read | Risk::Bash { .. } | Risk::Other => false,
    }
}

impl AgentFiles {
    /// Whether `text` holds the path of one of the files: interpreter code (`python -c`).
    fn is_in_text(&self, text: &str) -> bool {
        let text = self.expand(text);
        let dir = self.dir.display().to_string();
        let also = |file: &PathBuf| text.contains(&file.display().to_string());
        FILES.iter().any(|f| text.contains(&format!("{dir}/{f}"))) || self.also.iter().any(also)
    }

    /// Whether `path` is one of the files, also through a link.
    fn holds(&self, path: &Path) -> bool {
        let path = normalize(path);
        let dir = normalize(&self.dir);
        let named = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let listed = path.parent() == Some(dir.as_path()) && FILES.iter().any(|file| may_be(named, file));
        let also = |file: &PathBuf| {
            let name = file.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            path.parent() == file.parent() && may_be(named, name)
        };
        if listed || self.also.iter().any(also) {
            return true;
        }
        let files = FILES.iter().map(|file| dir.join(file)).chain(self.also.iter().cloned());
        real(&path).is_some_and(|path| files.into_iter().any(|file| real(&file).as_ref() == Some(&path)))
    }

    /// Whether a command that is not read-only changes one of the files by the word `named`: it names the file, or the
    /// folder in a place where the command writes or removes it. A name whose folder is known only at run time counts.
    fn hit_by(&self, named: &NamedPath) -> bool {
        if matches!(named.head.as_str(), "cd" | "pushd") {
            return false;
        }
        if named.paths.is_empty() {
            let base = named.text.rsplit('/').next().unwrap_or_default();
            return FILES.contains(&base);
        }
        let head = named.head.as_str();
        named.paths.iter().any(|path| {
            let whole = path == &normalize(&self.dir);
            let inside = self.dir.starts_with(path) || self.also.iter().any(|file| file.starts_with(path));
            let above = path.file_name().is_some() && inside;
            self.holds(path) || (whole && named.last && COPIERS.contains(&head)) || (above && MOVERS.contains(&head))
        })
    }
}

/// Whether the name `written`, which may hold a glob, can be `file`. A bracket is taken to match: when unsure, ask.
fn may_be(written: &str, file: &str) -> bool {
    let Some(at) = written.find(['*', '?', '[']) else {
        return written == file;
    };
    let tail = written.rsplit(['*', '?', ']']).next().unwrap_or_default();
    file.starts_with(&written[..at]) && file.ends_with(tail)
}

/// The file `path` leads to through links; for one that does not exist yet, through the links of its folder.
fn real(path: &Path) -> Option<PathBuf> {
    let through_folder = || Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?));
    path.canonicalize().ok().or_else(through_folder)
}

/// The question's summary for a call that changes an agent file: the call (`base`), the rule, and that only the operator
/// may allow it. The model reads it when it is refused, so it says what to do instead.
pub(crate) fn summary(base: &str) -> String {
    format!(
        "{base} changes the agent's own model or config file (rule {RULE}): only the operator can allow it, on screen"
    )
}

/// The refusal for such a call when nobody can answer: the question's summary and what the model does instead. A shell
/// command can only be judged by what it mentions, so one that writes other files gets the way past that.
pub(crate) fn refusal(summary: &str) -> String {
    let other = if summary.starts_with("bash ") {
        " A shell command or script that only mentions such a file cannot be told from one that writes it: change other \
         files with edit or write, which are judged by their path."
    } else {
        ""
    };
    format!("Blocked: {summary}. Nobody can answer here: ask the operator to make this change.{other}")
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
    fn an_edit_of_an_agent_file_is_a_change_in_every_spelling_the_tools_take() {
        for path in [
            "@~/.config/spidair/agent/models.json",
            "file:///home/u/.config/spidair/agent/models%2Ejson",
            "file://localhost/home/u/.config/spidair/agent/auth.json",
        ] {
            assert!(touches("write", &json!({"path": path}), "/w"), "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_through_a_link_is_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("agent");
        std::fs::create_dir(&agent).unwrap();
        std::fs::write(agent.join("models.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&agent, dir.path().join("dir-link")).unwrap();
        std::os::unix::fs::symlink(agent.join("models.json"), dir.path().join("file-link")).unwrap();
        let files = AgentFiles::new(agent, None);
        let touches = |path: &str| changes_file(&files, dir.path(), &classify("edit", &json!({"path": path})));
        assert!(touches("dir-link/models.json"));
        assert!(touches("dir-link/settings.json"), "a file that does not exist yet");
        assert!(touches("file-link"));
        assert!(!touches("dir-link/notes.txt"));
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
            "(cd ~/.config/spidair/agent && sed -i s/a/b/ models.json && true)",
            "cd ~/.config/spidair/agent; echo x > models.json; ls",
            "pushd ~/.config/spidair/agent && rm auth.json",
            "cp /tmp/models.json ~/.config/spidair/agent/",
            "sed -i s/a/b/ ~/.config/spidair/agent/mod*.json",
            "dd if=/tmp/m of=~/.config/spidair/agent/models.json",
            "sort -uo ~/.config/spidair/agent/models.json /tmp/m",
            "mv ~/.config/spidair /tmp/old",
            "env -C ~/.config/spidair/agent tee models.json",
            // Code that a program reads: no word of a shell command.
            "python3 - <<'EOF'\nopen('/home/u/.config/spidair/agent/auth.json', 'w').write('{}')\nEOF",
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
            "cd ~/.config/spidair/agent && touch notes.txt",
            "cp -r ~/.config/spidair/agent /tmp/backup",
            "rm ~/.config/spidair/agent/mod*.bak",
            "rm -rf build/old",
            "cd ~/.config/spidair/agent && cd /w && echo x > models.json",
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

    /// The call of 25 December: it only reads, behind a `cd`.
    #[test]
    fn reading_the_agent_files_behind_a_cd_is_not_a_change() {
        for command in [
            "cd /w; cat job.sh | head -60; grep -n -A3 -i '\"subagent' ~/.config/spidair/agent/settings.json | head; \
             grep -o '\"id\": *\"[^\"]*-free\"' ~/.config/spidair/agent/models.json | sort -u | head -20; \
             cat ~/.local/bin/cargo | head -40",
            "cd ~/.config/spidair/agent && cat models.json",
            "cd /w && ls ~/.config/spidair/agent/auth.json",
        ] {
            assert!(!touches("bash", &json!({"command": command}), "/w"), "{command}");
        }
        for command in [
            "cd /w; tee ~/.config/spidair/agent/settings.json",
            "cd /w; cat a > ~/.config/spidair/agent/models.json",
            "cd /w; sort -o ~/.config/spidair/agent/models.json x",
            "cd /w && sed -i s/a/b/ ~/.config/spidair/agent/settings.json",
            "cd /w && cp x ~/.config/spidair/agent/settings.json",
            "cd /w && mv x ~/.config/spidair/agent/auth.json",
            "cd /w && python3 -c \"open('/home/u/.config/spidair/agent/auth.json','w')\"",
            "cd ~/.config/spidair/agent && sed -i s/a/b/ models.json",
        ] {
            assert!(touches("bash", &json!({"command": command}), "/w"), "{command}");
        }
    }

    /// `~` alone or before a `/` is the operator's home. A name that only begins with `~` is a file of that name, not one in
    /// the home folder with the rest of the name glued to it.
    #[test]
    fn a_name_that_only_begins_with_a_tilde_is_not_a_file_of_the_home_folder() {
        let mut files = files();
        files.protect(vec![PathBuf::from("/home/user/settings.json")]);
        let edits = |path: &str| changes_file(&files, Path::new("/w"), &classify("edit", &json!({ "path": path })));
        assert!(edits("/home/user/settings.json"));
        assert!(!edits("~ser/settings.json"));
    }

    /// A script that writes another file and only mentions an agent file cannot be told from one that writes it (the
    /// path may be built, split or passed on): it is still asked about.
    #[test]
    fn a_script_that_mentions_an_agent_file_is_still_asked_about() {
        let command =
            "cd /w; python3 - <<'E'\np = '~/.config/spidair/agent/settings.json'\nopen('a.rs','w').write(p)\nE";
        assert!(touches("bash", &json!({"command": command}), "/w"));
    }

    #[test]
    fn a_protected_config_file_is_an_agent_file() {
        let mut files = files();
        files.protect(vec![PathBuf::from("/home/u/.config/spidair/./user-settings.json")]);
        let changes = |tool: &str, args: Value| changes_file(&files, Path::new("/w"), &classify(tool, &args));
        for path in [
            "~/.config/spidair/user-settings.json",
            "/home/u/.config/spidair/user-set*.json",
        ] {
            assert!(changes("write", json!({ "path": path })), "{path}");
        }
        for command in [
            "echo x > ~/.config/spidair/user-settings.json",
            "sed -i s/block/off/ $HOME/.config/spidair/user-settings.json",
            "python3 -c \"open('/home/u/.config/spidair/user-settings.json','w')\"",
            "cd ~/.config/spidair && echo x > user-settings.json",
            "mv /tmp/x ~/.config/spidair/user-settings.json",
            "rm -r ~/.config/spidair",
        ] {
            assert!(changes("bash", json!({ "command": command })), "{command}");
        }
        assert!(!changes("write", json!({"path": "~/.config/spidair/notes.json"})));
        assert!(!changes("write", json!({"path": "/w/user-settings.json"})));
        assert!(!changes(
            "bash",
            json!({"command": "cat ~/.config/spidair/user-settings.json"})
        ));
        assert!(!changes("bash", json!({"command": "echo x > notes.txt"})));
        assert!(
            !touches("write", &json!({"path": "~/.config/spidair/user-settings.json"}), "/w"),
            "unprotected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_protected_file_is_known_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("user-settings.json");
        std::fs::write(&own, "{}").unwrap();
        std::os::unix::fs::symlink(&own, dir.path().join("link")).unwrap();
        let mut files = AgentFiles::new(dir.path().join("agent"), None);
        files.protect(vec![own]);
        assert!(changes_file(
            &files,
            dir.path(),
            &classify("edit", &json!({"path": "link"}))
        ));
    }

    /// Git Bash on Windows has its own names for the folders.
    #[cfg(windows)]
    #[test]
    fn an_agent_file_is_known_by_the_paths_of_git_bash() {
        let agent = PathBuf::from(spidair_types::path::shell_path("/tmp")).join("agent");
        let mut files = AgentFiles::new(agent, Some(PathBuf::from(r"C:\Users\u")));
        files.protect(vec![PathBuf::from(r"C:\Users\u\.config\spidair\user-settings.json")]);
        let touches = |tool: &str, args: Value| changes_file(&files, Path::new(r"C:\w"), &classify(tool, &args));
        for path in [
            "/tmp/agent/models.json",
            "/c/Users/u/.config/spidair/user-settings.json",
        ] {
            assert!(touches("write", json!({"path": path})), "{path}");
            assert!(touches("bash", json!({"command": format!("cp x {path}")})), "{path}");
        }
        assert!(!touches("write", json!({"path": "/tmp/models.json"})));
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
        let shell = super::summary("bash `x`");
        assert_eq!(
            refusal(&shell),
            format!(
                "Blocked: {shell}. Nobody can answer here: ask the operator to make this change. A shell command or \
                 script that only mentions such a file cannot be told from one that writes it: change other files with \
                 edit or write, which are judged by their path."
            )
        );
    }
}
