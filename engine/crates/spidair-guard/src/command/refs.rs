//! The directories a tool call names, whose credential files the known-value layer learns before the call's result is
//! scrubbed. From a bash command: the literal paths in its words (absolute, `~/`, or relative to the directory the
//! command is in, which a `cd` moves), the targets of `cd` and `pushd`, the values of `-C DIR` and `--cwd DIR`, and the
//! paths in its substitutions and in the code of interpreter one-liners. From the `path` of the read, grep, write and
//! edit tools. A path that is a directory counts as itself; any other path counts as its parent.

use super::split;
use super::{Cmd, Context, MAX_DEPTH, expand_home, normalize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The most directories one tool call contributes; the rest are not learned from that call.
const MAX_DIRS: usize = 32;

/// The directories a tool call names (see the module docs), in the order they are named, at most [`MAX_DIRS`].
pub fn referenced_dirs(tool: &str, input: &Value, cx: &Context) -> Vec<PathBuf> {
    let mut found = Found {
        dirs: Vec::new(),
        home: &cx.home,
    };
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    match (tool, field("command"), field("path")) {
        ("bash", Some(cmd), _) => found.line(cmd, &cx.cwd, 0),
        ("read" | "grep" | "write" | "edit", _, Some(path)) => {
            let opened = spidair_types::path::expand(path, &cx.home);
            found.path(&opened.to_string_lossy(), &cx.cwd);
        }
        _ => {}
    }
    found.dirs
}

/// The directories found so far, and the home directory that `~` stands for.
struct Found<'a> {
    dirs: Vec<PathBuf>,
    home: &'a Path,
}

impl Found<'_> {
    /// Adds `dir` unless it is already there or the call has its [`MAX_DIRS`].
    fn add(&mut self, dir: PathBuf) {
        if self.dirs.len() < MAX_DIRS && !self.dirs.contains(&dir) {
            self.dirs.push(dir);
        }
    }

    /// Adds `word` as a directory, resolved against `cur`.
    fn dir(&mut self, word: &str, cur: &Path) {
        let abs = normalize(&cur.join(expand_home(word, self.home)));
        self.add(abs);
    }

    /// Adds the directory a path names: the path itself when it is a directory, else its parent.
    fn path(&mut self, word: &str, cur: &Path) {
        let abs = normalize(&cur.join(expand_home(word, self.home)));
        if abs.is_dir() {
            self.add(abs);
        } else if let Some(parent) = abs.parent() {
            self.add(parent.to_path_buf());
        }
    }

    /// The paths in a text that is not a parsed command line: every token with a `/` or a leading `~` (on Windows also
    /// a `\`). `$HOME` is the home directory; the other characters that cannot be in a path (quotes, parentheses,
    /// spaces) split tokens.
    fn tokens(&mut self, text: &str, cur: &Path) {
        let text = if self.home.as_os_str().is_empty() {
            text.to_owned()
        } else {
            let home = self.home.display().to_string();
            text.replace("${HOME}", &home).replace("$HOME", &home)
        };
        for token in path_tokens(&text, cfg!(windows)) {
            self.path(token, cur);
        }
    }

    /// One word of a command: a word with white space is a script or code, read as a command line; any other word
    /// is tokenized for paths.
    fn word(&mut self, word: &str, cur: &Path, depth: usize) {
        if word.contains(char::is_whitespace) {
            self.line(word, cur, depth + 1);
        } else {
            self.tokens(word, cur);
        }
    }

    /// A command line: its stages in order, each one's words, redirections and substitutions. A `cd` moves the
    /// directory the later words resolve against.
    fn line(&mut self, src: &str, cur: &Path, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        match split::parse(src) {
            Ok(line) => self.stages(&line, cur, depth),
            Err(_) => self.tokens(src, cur),
        }
    }

    fn stages(&mut self, line: &split::Line, cur: &Path, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut cur = cur.to_path_buf();
        for stage in line.stages() {
            if let Some(cmd) = Cmd::of(&stage.words) {
                self.command_dirs(&cmd, &mut cur);
            }
            for word in stage.words.iter().chain(&stage.inputs).chain(&stage.outputs) {
                self.word(word, &cur, depth);
            }
            for sub in &stage.subs {
                self.stages(sub, &cur, depth + 1);
            }
        }
    }

    /// The directories one simple command names: the target of a `cd` or `pushd`, which then moves `cur`, and the
    /// value of `-C DIR` or `--cwd DIR` (or `--cwd=DIR`).
    fn command_dirs(&mut self, cmd: &Cmd<'_>, cur: &mut PathBuf) {
        if matches!(cmd.head, "cd" | "pushd")
            && let Some(target) = cmd.args.iter().find(|a| !a.starts_with('-'))
        {
            *cur = normalize(&cur.join(expand_home(target, self.home)));
            self.add(cur.clone());
        }
        for (i, arg) in cmd.args.iter().enumerate() {
            let value = match arg.as_str() {
                "-C" | "--cwd" => cmd.args.get(i + 1).map(String::as_str),
                other => other.strip_prefix("--cwd="),
            };
            if let Some(value) = value {
                self.dir(value, cur);
            }
        }
    }
}

/// The path tokens of a text (see [`Found::tokens`]): the runs of path characters that hold a `/`, a `\` when
/// `windows`, or start with `~`. A `\` is a path character only on Windows, where `C:\Users\x` is a path.
fn path_tokens(text: &str, windows: bool) -> impl Iterator<Item = &str> {
    let is_path_char = move |c: char| c.is_alphanumeric() || "._-/~+@%:".contains(c) || (windows && c == '\\');
    text.split(move |c: char| !is_path_char(c))
        .filter(move |t| t.contains('/') || (windows && t.contains('\\')) || t.starts_with('~'))
}

#[cfg(test)]
mod tests {
    use super::path_tokens;

    #[test]
    fn backslash_paths_are_tokens_only_on_windows() {
        let text = r"cat C:\Users\x\notes.txt";
        assert_eq!(path_tokens(text, true).collect::<Vec<_>>(), [r"C:\Users\x\notes.txt"]);
        assert_eq!(
            path_tokens(text, false).count(),
            0,
            "a backslash is not a path character on unix"
        );
    }

    #[test]
    fn unc_and_mixed_separator_paths_are_tokens_on_windows() {
        assert_eq!(
            path_tokens(r"cat \\server\share/x.txt", true).collect::<Vec<_>>(),
            [r"\\server\share/x.txt"]
        );
    }

    #[test]
    fn slash_and_home_tokens_are_the_same_on_every_platform() {
        for windows in [false, true] {
            assert_eq!(
                path_tokens("cat C:/Users/x/a.txt ~/b", windows).collect::<Vec<_>>(),
                ["C:/Users/x/a.txt", "~/b"]
            );
        }
    }
}
