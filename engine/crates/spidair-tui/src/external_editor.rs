//! `Ctrl+G`-style external editing: the editor's text goes to `$VISUAL` (else `$EDITOR`, else `nano`, as Pi does) in a
//! temporary file, and the saved text comes back. The terminal hand-off (leaving raw mode and the alternate screen,
//! stopping the input thread, and taking them back) is the run loop's job (`app/run.rs`).

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The notice shown when neither `VISUAL` nor `EDITOR` is set and `nano` is used instead.
pub const FALLBACK_NOTICE: &str = "Neither VISUAL nor EDITOR is set: using nano";

/// The editor to run: its command line (program and arguments, separated by spaces) and whether it is the fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The program and its arguments, as typed in `VISUAL` or `EDITOR`.
    pub command: String,
    /// Neither variable is set: `nano` is the editor.
    pub fallback: bool,
}

/// The editor Pi picks: `visual`, else `editor` (an empty value counts as unset), else `nano`.
pub fn choose(visual: Option<&str>, editor: Option<&str>) -> Choice {
    let set = |value: Option<&str>| value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    match set(visual).or_else(|| set(editor)) {
        Some(command) => Choice {
            command,
            fallback: false,
        },
        None => Choice {
            command: "nano".into(),
            fallback: true,
        },
    }
}

/// [`choose`] with the process's `VISUAL` and `EDITOR`.
pub fn choose_from_env() -> Choice {
    choose(
        std::env::var("VISUAL").ok().as_deref(),
        std::env::var("EDITOR").ok().as_deref(),
    )
}

/// Runs the editor `command` on a temp file holding `text`: the command's words, then the file's path. Shell quoting is not
/// interpreted. The terminal must already be handed over to the editor. `Ok(None)` when the editor left the text
/// unchanged, `Ok(Some(text))` with the saved text otherwise; a failing editor is an error and the text stays as it
/// was.
///
/// # Errors
/// The editor could not be started or exited non-zero, or the file could not be read back.
pub fn edit_with(command: &str, text: &str) -> io::Result<Option<String>> {
    let mut words = command.split_whitespace();
    let program = words
        .next()
        .ok_or_else(|| io::Error::other("the editor command is empty"))?;
    let path = temp_file();
    let result = run_editor(program, words, &path, text);
    let saved = std::fs::read_to_string(&path);
    std::fs::remove_file(&path).ok();
    result?;
    let saved = saved?;
    // As Pi does: a byte-order mark is not part of the text, and one trailing newline (which editors add) is not
    // either.
    let saved = saved.strip_prefix('\u{feff}').unwrap_or(&saved);
    // As a paste does: an editor that writes CRLF line ends or tabs must not leave invisible characters in the prompt.
    let saved = crate::editor::clean_paste(saved);
    let saved = saved.strip_suffix('\n').unwrap_or(&saved);
    Ok((saved != text).then(|| saved.to_owned()))
}

/// Runs the editor `command` on `path` itself — not a temp copy — with the terminal handed over, and waits for it.
///
/// The line comes first: [`editor_argv`] puts `+LINE` before the path for every command, because the editors that read
/// it (vim, nvim, vi, nano) want it as the first argument and an editor that does not know it opens the file at the
/// top, which is what no line at all would give. Nothing is read back: the caller re-reads the file once the editor is
/// gone (the edit pane's `reload`).
///
/// # Errors
/// The editor command is empty, the editor could not be started, or it exited non-zero.
pub fn edit_file_with(command: &str, path: &Path, line: u32) -> io::Result<()> {
    let (program, args) = editor_argv(command, path, line);
    if program.is_empty() {
        return Err(io::Error::other("the editor command is empty"));
    }
    let status = Command::new(&program)
        .args(&args)
        .status()
        .map_err(|e| io::Error::new(e.kind(), format!("failed to launch the external editor {program}: {e}")))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(io::Error::other(format!(
            "external editor {program} exited with code {code}; the file is left as it is"
        ))),
        None => Err(io::Error::other(format!(
            "external editor {program} was stopped by a signal; the file is left as it is"
        ))),
    }
}

/// The program and the arguments of `command` editing `path` at `line`: the command's own words first, then `+LINE`,
/// then the path. `command` is split on spaces and shell quoting is not interpreted, as in [`edit_with`].
#[must_use]
pub fn editor_argv(command: &str, path: &Path, line: u32) -> (String, Vec<String>) {
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or_default().to_owned();
    let mut args: Vec<String> = words.map(str::to_owned).collect();
    args.push(format!("+{line}"));
    args.push(path.to_string_lossy().into_owned());
    (program, args)
}

/// Writes `text` to `path` (a new file), runs the editor on it with the inherited stdio and waits.
fn run_editor<'a>(program: &str, args: impl Iterator<Item = &'a str>, path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(text.as_bytes())?;
    drop(file);
    let status = Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .map_err(|e| io::Error::new(e.kind(), format!("failed to launch the external editor {program}: {e}")))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(io::Error::other(format!(
            "external editor exited with code {code}; prompt unchanged"
        ))),
        None => Err(io::Error::other(
            "external editor was stopped by a signal; prompt unchanged",
        )),
    }
}

/// A file name in the temp dir that no other process picks: the process id and the time in nanoseconds.
fn temp_file() -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("spidair-edit-{}-{nanos}.md", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_argv_puts_the_line_before_the_path() {
        let (program, args) = editor_argv("vim -R", Path::new("src/a.rs"), 12);
        assert_eq!(program, "vim");
        assert_eq!(args, vec!["-R".to_owned(), "+12".to_owned(), "src/a.rs".to_owned()]);

        let (program, args) = editor_argv("  nano  ", Path::new("a b.txt"), 1);
        assert_eq!(program, "nano");
        assert_eq!(args, vec!["+1".to_owned(), "a b.txt".to_owned()]);

        let (program, args) = editor_argv("", Path::new("a.txt"), 3);
        assert_eq!(program, "", "an empty command is the caller's error to report");
        assert_eq!(args.len(), 2, "the line and the path are still built");
    }

    #[cfg(unix)]
    #[test]
    fn edit_file_with_runs_the_editor_on_the_real_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "body\n").unwrap();

        // The editor is a script that records its arguments: the line, then the file's own path.
        let script = dir.path().join("editor.sh");
        let log = dir.path().join("argv");
        std::fs::write(&script, format!("printf '%s\\n' \"$@\" > '{}'\n", log.display())).unwrap();
        assert!(edit_file_with(&format!("sh {}", script.display()), &path, 7).is_ok());
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("+7\n{}\n", path.display())
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "body\n",
            "the editor ran on the file itself"
        );

        let err = edit_file_with("false", &path, 7).unwrap_err();
        assert!(err.to_string().contains("exited with code 1"), "{err}");
        assert!(edit_file_with("  ", &path, 7).is_err(), "an empty command is an error");
    }

    #[cfg(unix)]
    #[test]
    fn what_the_editor_saves_with_crlf_and_tabs_comes_back_clean() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("ed.sh");
        std::fs::write(&script, "printf 'a\\tb\\r\\nc\\rd\\r\\n' > \"$1\"\n").unwrap();
        let command = format!("sh {}", script.display());
        assert_eq!(edit_with(&command, "x").unwrap().as_deref(), Some("a    b\nc\nd"));
        // An editor that only changed the line ends changed nothing.
        assert_eq!(edit_with(&command, "a    b\nc\nd").unwrap(), None);
    }
}
