//! `/edit [path]`: opens a file in the edit view (the main area's pane) at an optional line. Bare, the app opens the
//! last file the pane showed, else the session's first changed file. The path is resolved by the app against the
//! session's cwd; the command itself only reads `~` and a `:line`/`:line:col` suffix.

use std::path::PathBuf;

use super::{Command, CommandData, CommandOutcome};
use crate::app::AppCommand;

/// The command table row.
pub(super) const COMMAND: Command = Command {
    name: "edit",
    description: "Open a file in the edit view; bare, the last file or the first changed one",
    argument_hint: Some("[path]"),
    inline: false,
    run,
};

fn run(args: &str, _data: &CommandData) -> CommandOutcome {
    let (path, line) = parse_argument(args);
    CommandOutcome::Send(AppCommand::OpenEditView { path, line })
}

/// What the argument names: the path (`None` when it is empty, so the app opens the last file) and the line to start
/// at. Everything else is the path as typed: no file-system read happens here, and the app resolves a relative one
/// against the session's cwd.
fn parse_argument(args: &str) -> (Option<PathBuf>, Option<u32>) {
    let args = args.trim();
    if args.is_empty() {
        return (None, None);
    }
    let (path, line) = split_line(args);
    (Some(expand_home(path)), line)
}

/// Splits a trailing `:line` or `:line:col` off `text` (the editor's `file:line` jump form), keeping only the line: the
/// column is dropped. The part before the suffix must end in a plausible file name, so `localhost:8080` and a bare
/// `:42` stay paths.
fn split_line(text: &str) -> (&str, Option<u32>) {
    // `path:42:7` — the column is the last part, the line the one before it.
    if let Some((rest, col)) = text.rsplit_once(':')
        && is_number(col)
        && let Some((path, line)) = rest.rsplit_once(':')
        && let Some(n) = number(line)
        && looks_like_file(path)
    {
        return (path, Some(n));
    }
    if let Some((path, line)) = text.rsplit_once(':')
        && let Some(n) = number(line)
        && looks_like_file(path)
    {
        return (path, Some(n));
    }
    (text, None)
}

/// The number `text` spells, if it is all digits (`None` for an empty string or one too large for a `u32`).
fn number(text: &str) -> Option<u32> {
    if !is_number(text) {
        return None;
    }
    text.parse().ok()
}

/// Whether `text` is non-empty and made of digits only.
fn is_number(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
}

/// Whether `text` ends in something that can be a file name: a last path component that is neither empty nor `.`/`..`
/// and has a dot in it (`src/main.rs`, `.env`). A bare word (`foo`, `src`) does not, so `foo:42` stays a path.
fn looks_like_file(text: &str) -> bool {
    let name = text.rsplit(['/', '\\']).next().unwrap_or(text);
    !name.is_empty() && name != "." && name != ".." && name.contains('.')
}

/// `~` or `~/rest` becomes a path under the home directory (the typed path when there is no home directory); anything
/// else is the path as typed.
fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => std::env::home_dir().unwrap_or_else(|| PathBuf::from(path)),
        Some(rest) if rest.starts_with('/') || rest.starts_with('\\') => match std::env::home_dir() {
            Some(home) => home.join(rest.trim_start_matches(['/', '\\'])),
            None => PathBuf::from(path),
        },
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_named_for_its_command_and_opens_the_pane() {
        assert_eq!(COMMAND.name, "edit");
        assert_eq!(COMMAND.argument_hint, Some("[path]"));
    }

    #[test]
    fn a_bare_command_asks_for_the_last_file() {
        assert_eq!(parse_argument(""), (None, None));
        assert_eq!(parse_argument("   "), (None, None));
    }

    #[test]
    fn a_path_is_taken_as_typed() {
        assert_eq!(
            parse_argument("src/main.rs"),
            (Some(PathBuf::from("src/main.rs")), None)
        );
        assert_eq!(
            parse_argument("  ./notes.md  "),
            (Some(PathBuf::from("./notes.md")), None)
        );
        assert_eq!(parse_argument("/etc/hosts"), (Some(PathBuf::from("/etc/hosts")), None));
    }

    #[test]
    fn a_trailing_line_goes_to_the_pane() {
        assert_eq!(
            parse_argument("src/main.rs:42"),
            (Some(PathBuf::from("src/main.rs")), Some(42))
        );
        assert_eq!(
            parse_argument("src/main.rs:42:7"),
            (Some(PathBuf::from("src/main.rs")), Some(42)),
            "the column is dropped"
        );
    }

    #[test]
    fn a_colon_that_is_not_a_line_suffix_stays_in_the_path() {
        assert_eq!(
            parse_argument("localhost:8080"),
            (Some(PathBuf::from("localhost:8080")), None),
            "no file name before the colon"
        );
        assert_eq!(parse_argument("src:42"), (Some(PathBuf::from("src:42")), None));
        assert_eq!(parse_argument(":42"), (Some(PathBuf::from(":42")), None));
        assert_eq!(
            parse_argument("a.txt:999999999999"),
            (Some(PathBuf::from("a.txt:999999999999")), None),
            "a line that is not a u32"
        );
        assert_eq!(parse_argument("a.txt:x"), (Some(PathBuf::from("a.txt:x")), None));
        assert_eq!(
            parse_argument("a.txt:42:x"),
            (Some(PathBuf::from("a.txt:42:x")), None),
            "a column that is not a number"
        );
    }

    #[test]
    fn a_leading_tilde_is_the_home_directory() {
        let Some(home) = std::env::home_dir() else {
            return;
        };
        assert_eq!(parse_argument("~"), (Some(home.clone()), None));
        assert_eq!(parse_argument("~/x.rs"), (Some(home.join("x.rs")), None));
        assert_eq!(parse_argument("~/src/x.rs:9"), (Some(home.join("src/x.rs")), Some(9)));
        assert_eq!(
            parse_argument("~other/x.rs"),
            (Some(PathBuf::from("~other/x.rs")), None),
            "only the operator's own home is expanded"
        );
    }

    #[test]
    fn the_handler_sends_the_open_to_the_app() {
        let data = CommandData::default();
        assert_eq!(
            run("src/main.rs:7", &data),
            CommandOutcome::Send(AppCommand::OpenEditView {
                path: Some(PathBuf::from("src/main.rs")),
                line: Some(7),
            })
        );
        assert_eq!(
            run("", &data),
            CommandOutcome::Send(AppCommand::OpenEditView { path: None, line: None })
        );
    }
}
