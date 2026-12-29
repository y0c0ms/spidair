//! What a tool call can do, from its name and arguments: read, edit a file, run shell, or something else.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::bash;

/// The risk class of one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Risk {
    /// `read`, `grep`, `find`, `ls`: never changes anything.
    Read,
    /// `edit` or `write`: changes the file at `path` (as the model wrote it).
    Edit {
        /// The `path` argument, when given.
        path: Option<String>,
    },
    /// `bash`: runs a shell command.
    Bash {
        /// True when [`bash::is_read_only`] accepts the command.
        read_only: bool,
        /// The command text.
        command: String,
    },
    /// Any other tool: its effects are not known.
    Other,
}

/// The risk of the call to `tool` with `args`.
pub fn classify(tool: &str, args: &Value) -> Risk {
    match tool {
        "read" | "grep" | "find" | "ls" => Risk::Read,
        "edit" | "write" => Risk::Edit {
            path: args.get("path").and_then(Value::as_str).map(str::to_owned),
        },
        "bash" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Risk::Bash {
                read_only: bash::is_read_only(&command),
                command,
            }
        }
        _ => Risk::Other,
    }
}

/// The directory of an edited file, relative to `cwd` (`.` for the working directory itself). A file outside `cwd`
/// keeps its absolute directory, so a grant never covers a place the user did not see.
pub(crate) fn edit_dir(cwd: &Path, path: &str) -> String {
    let path = spidair_types::path::expand(path, &std::env::home_dir().unwrap_or_default());
    let full = normalize(&cwd.join(path));
    let dir = full.parent().map(Path::to_path_buf).unwrap_or_default();
    match dir.strip_prefix(normalize(cwd)) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => key_path(rel),
        Err(_) => key_path(&dir),
    }
}

/// A path as a key or pattern: its text with `/` separators on every OS, as Node writes them (a Windows path
/// `src\x` is `src/x`, the same key the user's `src/x` gives). On Unix `/` is the separator, so the text is unchanged.
pub(crate) fn key_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '/' {
        text.into_owned()
    } else {
        text.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

/// `path` with `.` and `..` resolved lexically (no file system access).
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn classifies_by_tool_name() {
        assert_eq!(classify("read", &json!({})), Risk::Read);
        assert_eq!(classify("grep", &json!({})), Risk::Read);
        assert_eq!(classify("find", &json!({})), Risk::Read);
        assert_eq!(classify("ls", &json!({})), Risk::Read);
        assert_eq!(
            classify("edit", &json!({"path": "a/b.rs"})),
            Risk::Edit {
                path: Some("a/b.rs".into())
            }
        );
        assert_eq!(classify("write", &json!({})), Risk::Edit { path: None });
        assert_eq!(classify("subagent", &json!({})), Risk::Other);
        assert_eq!(
            classify("bash", &json!({"command": "ls -la"})),
            Risk::Bash {
                read_only: true,
                command: "ls -la".into()
            }
        );
        assert_eq!(
            classify("bash", &json!({})),
            Risk::Bash {
                read_only: false,
                command: String::new()
            }
        );
    }

    #[test]
    fn edit_dir_is_relative_to_cwd_or_absolute_outside() {
        let cwd = Path::new("/work/proj");
        assert_eq!(edit_dir(cwd, "f.rs"), ".");
        assert_eq!(edit_dir(cwd, "./src/../src/a/b.rs"), "src/a");
        assert_eq!(edit_dir(cwd, "/work/proj/x/y.txt"), "x");
        assert_eq!(edit_dir(cwd, "/etc/hosts"), "/etc");
        assert_eq!(edit_dir(cwd, "../other/z"), "/work/other");
    }

    /// A project in the temp folder, and a file of it by the name the shell has for the folder.
    #[test]
    fn a_file_in_tmp_is_inside_a_project_that_is_there() {
        let cwd = PathBuf::from(spidair_types::path::shell_path("/tmp")).join("proj");
        assert_eq!(edit_dir(&cwd, "/tmp/proj/src/a.rs"), "src");
        let outside = edit_dir(&cwd, "/tmp/other/a.rs");
        assert_eq!(outside, key_path(&cwd.with_file_name("other")));
    }

    /// The key of a Windows path is the same as the user's `/` pattern: no backslash in the key on any OS.
    #[test]
    fn key_path_uses_forward_slashes() {
        assert_eq!(key_path(Path::new("src/x")), "src/x");
        assert_eq!(
            key_path(Path::new(r"src\x")),
            if cfg!(windows) { "src/x" } else { r"src\x" }
        );
        assert_eq!(edit_dir(Path::new("/work/proj"), "src/x/a.rs"), "src/x");
    }
}
