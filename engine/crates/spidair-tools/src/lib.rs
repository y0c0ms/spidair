//! Core tools: read, bash, edit, write, grep, find, ls.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod bash;
mod edit;
mod edit_diff;
mod encoding;
mod escape;
mod find;
mod fuzzy;
mod grep;
mod leftover;
mod ls;
mod mutation;
pub mod path;
mod platform;
mod read;
mod save;
pub mod truncate;
mod write;

pub use edit::preview_edit;

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::Value;
use spidair_types::{Error, Result, Tool, ToolContext, ToolOutcome, ToolOutput};

/// The bash tool's process rule for other callers that run a shell command with a deadline: the shell it runs commands
/// in ([`process::find_shell`]: `/bin/bash`, `bash`, `sh`; Git Bash, then `bash.exe`, on Windows), the command leads
/// its own process group ([`process::own_group`], before the spawn), and a deadline ends the whole group, not only the
/// shell ([`process::kill_group`]: SIGTERM, SIGKILL after a grace period; the job's tree on Windows). Killing the shell
/// alone leaves what it started running, e.g. a `cargo test` under `sh -c`.
pub mod process {
    pub use crate::platform::{end_everything_at_exit, find_shell, finish_group_kills, kill_group, own_group};
    pub use spidair_proctree::ProcessTree;
}

pub use bash::{BashTool, UserRun, run_user};
pub use edit::EditTool;
pub use find::FindTool;
pub use grep::GrepTool;
pub use ls::LsTool;
pub use read::ReadTool;
pub use write::WriteTool;

/// The file tools: read, write, edit, ls.
pub fn file_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool),
        Arc::new(WriteTool),
        Arc::new(EditTool),
        Arc::new(LsTool),
    ]
}

/// Parses tool arguments; on failure, the error result Pi gives for arguments that do not match the schema.
fn parse_args<T: DeserializeOwned>(tool: &str, args: &Value) -> std::result::Result<T, ToolOutput> {
    T::deserialize(args).map_err(|e| {
        let received = serde_json::to_string_pretty(args).unwrap_or_default();
        ToolOutput::error(format!(
            "Validation failed for tool \"{tool}\":\n  - {e}\n\nReceived arguments:\n{received}"
        ))
    })
}

/// `Err(Aborted)` once the call is cancelled.
fn check_cancel(ctx: &ToolContext) -> Result<()> {
    if ctx.cancel.is_cancelled() {
        Err(Error::Aborted)
    } else {
        Ok(())
    }
}

/// How a tool body ends: a result, a model-visible failure (`Ok(Err(text))`) or an engine error.
type Body = Result<std::result::Result<ToolOutput, String>>;

/// Wraps a tool body's result into the outcome the agent expects.
fn finish(body: Body) -> Result<ToolOutcome> {
    Ok(ToolOutcome::Done(match body? {
        Ok(out) => out,
        Err(text) => ToolOutput::error(text),
    }))
}

/// Node's text for a failed file system call (`ENOENT: no such file or directory, open '/x'`).
fn io_text(e: &std::io::Error, syscall: &str, path: &std::path::Path) -> String {
    let (code, what) = io_code(e);
    format!("{code}: {what}, {syscall} '{}'", path.display())
}

/// Node's error code and message for an I/O error.
fn io_code(e: &std::io::Error) -> (&'static str, String) {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => ("ENOENT", "no such file or directory".into()),
        K::PermissionDenied => ("EACCES", "permission denied".into()),
        K::IsADirectory => ("EISDIR", "illegal operation on a directory".into()),
        K::NotADirectory => ("ENOTDIR", "not a directory".into()),
        K::AlreadyExists => ("EEXIST", "file already exists".into()),
        _ => ("EIO", e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{ConstrainedSampling, StrictMode};

    #[test]
    fn constrained_sampling_is_prefer_on_read_bash_edit_write_only() {
        let prefer = Some(ConstrainedSampling::JsonSchema {
            strict: StrictMode::Prefer,
        });
        let defs: Vec<(String, Option<ConstrainedSampling>)> = [
            ReadTool.definition(),
            BashTool::default().definition(),
            EditTool.definition(),
            WriteTool.definition(),
            FindTool.definition(),
            GrepTool.definition(),
            LsTool.definition(),
        ]
        .into_iter()
        .map(|d| (d.name, d.constrained_sampling))
        .collect();
        let expected = [
            ("read", prefer),
            ("bash", prefer),
            ("edit", prefer),
            ("write", prefer),
            ("find", None),
            ("grep", None),
            ("ls", None),
        ];
        let got: Vec<(&str, Option<ConstrainedSampling>)> = defs.iter().map(|(n, c)| (n.as_str(), *c)).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn tool_set_and_errors() {
        let names: Vec<String> = file_tools().iter().map(|t| t.definition().name).collect();
        assert_eq!(names, ["read", "write", "edit", "ls"]);
        let err = parse_args::<read::ReadArgs>("read", &serde_json::json!({"offset": 1}))
            .err()
            .unwrap();
        let text = err.content[0].as_text().unwrap();
        assert!(
            text.starts_with("Validation failed for tool \"read\":\n  - missing field `path`"),
            "{text}"
        );
        assert!(err.is_error);
        let e = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            io_text(&e, "open", "/x".as_ref()),
            "ENOENT: no such file or directory, open '/x'"
        );
        assert_eq!(
            io_code(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)).0,
            "EACCES"
        );
        assert_eq!(
            io_code(&std::io::Error::from(std::io::ErrorKind::IsADirectory)).0,
            "EISDIR"
        );
        assert_eq!(
            io_code(&std::io::Error::from(std::io::ErrorKind::NotADirectory)).0,
            "ENOTDIR"
        );
        assert_eq!(
            io_code(&std::io::Error::from(std::io::ErrorKind::AlreadyExists)).0,
            "EEXIST"
        );
        assert_eq!(io_code(&std::io::Error::other("x")).0, "EIO");
    }
}
