//! What the approval question shows under its title: the command of a shell call; for an edit, a unified diff of the
//! file's current text against the text after the replacements; for a write, a diff against the file's current text
//! (all `+` when the file is new); the call's summary for any other tool. A file that cannot be read as text (missing,
//! over 1 MiB, no regular file, not UTF-8) is said so in the detail. The file is read here, before the question, never
//! after the answer. It is found and, for an edit, changed by the rules of the tools themselves.

use std::io::Read as _;
use std::path::Path;

use serde_json::Value;
use similar::TextDiff;

/// Files over this size are not read for the diff.
const MAX_FILE: u64 = 1 << 20;
/// Lines of a diff that the question shows; the rest are counted in a last line. The dialog pages through them. A command has
/// no limit: whoever says yes to it must be able to read its end.
const MAX_DIFF_LINES: usize = 2000;
/// Unchanged lines kept around each change.
const CONTEXT: usize = 2;

/// The detail of the call to `tool` with `args` in a session in `cwd`, whose one-line `summary` is the fallback for
/// other tools. `home` is what `~` stands for in a path.
pub(crate) fn detail(cwd: &Path, home: &Path, summary: &str, tool: &str, args: &Value) -> String {
    let lines: Vec<String> = match tool {
        "bash" => text_of(args, "command").lines().map(str::to_owned).collect(),
        "edit" => cap(edit_lines(cwd, home, args)),
        "write" => cap(write_lines(cwd, home, args)),
        _ => vec![summary.to_owned()],
    };
    let lines = if lines.is_empty() {
        vec![summary.to_owned()]
    } else {
        lines
    };
    lines.join("\n")
}

/// The file as it is now.
enum Current {
    /// No file there.
    Missing,
    /// The text, with a BOM and CRLF line ends removed (the edit tool matches on that text too).
    Text(String),
    /// Not readable as text: why.
    Unreadable(String),
}

fn current(cwd: &Path, home: &Path, path: &str) -> Current {
    let abs = spidair_types::path::resolve(path, cwd, home);
    let meta = match std::fs::metadata(&abs) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Current::Missing,
        Err(e) => return Current::Unreadable(e.to_string()),
    };
    // A pipe or a device says it is empty, then never ends or never answers.
    if !meta.is_file() {
        return Current::Unreadable("not a regular file".into());
    }
    // Read to one byte past the limit, not to the end: the size can lie (`/proc`) or grow meanwhile.
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(&abs).and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes)) {
        return Current::Unreadable(e.to_string());
    }
    if bytes.len() as u64 > MAX_FILE {
        return Current::Unreadable("over 1 MiB".into());
    }
    match String::from_utf8(bytes) {
        Ok(text) => {
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            Current::Text(text.replace("\r\n", "\n"))
        }
        Err(_) => Current::Unreadable("not UTF-8 text".into()),
    }
}

/// `edit`: a header with the path, then the diff of the file against what the edit tool would make of it, or the error
/// the tool would give.
fn edit_lines(cwd: &Path, home: &Path, args: &Value) -> Vec<String> {
    let path = path_of(args);
    let old = match current(cwd, home, &path) {
        Current::Text(text) => text,
        Current::Missing => return vec![format!("edit `{path}`: the file does not exist, the edit would fail")],
        Current::Unreadable(why) => return vec![format!("edit `{path}`: the file cannot be read ({why})")],
    };
    match spidair_tools::preview_edit(&old, args.clone()) {
        Ok((before, after)) => std::iter::once(format!("edit `{path}`:"))
            .chain(unified(&before, &after))
            .collect(),
        Err(why) => std::iter::once(format!("edit `{path}`: the edit would fail"))
            .chain(why.lines().map(str::to_owned))
            .collect(),
    }
}

/// `write`: a header with the path and the line count, then the diff of the file's current text against the content.
fn write_lines(cwd: &Path, home: &Path, args: &Value) -> Vec<String> {
    let path = path_of(args);
    let content = text_of(args, "content");
    let header = format!("write `{path}` ({} lines):", content.lines().count());
    match current(cwd, home, &path) {
        Current::Text(old) => std::iter::once(header).chain(unified(&old, &content)).collect(),
        Current::Missing => std::iter::once(format!("write `{path}` (new file, {} lines):", content.lines().count()))
            .chain(unified("", &content))
            .collect(),
        Current::Unreadable(why) => std::iter::once(header)
            .chain([format!("the current text is not shown ({why}); the content:")])
            .chain(unified("", &content))
            .collect(),
    }
}

/// The unified diff of `old` against `new` (hunk headers and the lines), or `no change`.
fn unified(old: &str, new: &str) -> Vec<String> {
    if old == new {
        return vec!["no change".into()];
    }
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(CONTEXT)
        .to_string()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn text_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn path_of(args: &Value) -> String {
    args.get("path").and_then(Value::as_str).unwrap_or("?").to_owned()
}

/// The first [`MAX_DIFF_LINES`] lines, and a line counting the rest.
fn cap(mut lines: Vec<String>) -> Vec<String> {
    if lines.len() > MAX_DIFF_LINES {
        let more = lines.len() - MAX_DIFF_LINES;
        lines.truncate(MAX_DIFF_LINES);
        lines.push(format!("… {more} more lines, not shown here"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(dir: &tempfile::TempDir, name: &str, text: &str) {
        std::fs::write(dir.path().join(name), text).unwrap();
    }

    #[test]
    fn bash_shows_the_command() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            detail(
                dir.path(),
                dir.path(),
                "bash `rm x`",
                "bash",
                &json!({"command": "rm x"})
            ),
            "rm x"
        );
    }

    #[test]
    fn edit_shows_the_diff_of_the_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let lines = format!("{}\n", (1..=20).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n"));
        file(&dir, "a.rs", &lines);
        let args = json!({"path": "a.rs", "edits": [{"oldText": "l10", "newText": "L10"}]});
        let text = detail(dir.path(), dir.path(), "edit `a.rs`", "edit", &args);
        assert!(text.starts_with("edit `a.rs`:\n"), "{text}");
        assert!(text.contains("\n-l10\n+L10\n"), "{text}");
        assert!(text.contains("\n l8\n"), "context is kept: {text}");
        assert!(!text.contains("l15"), "far lines are left out: {text}");
    }

    #[test]
    fn edit_counts_an_old_text_that_is_not_there() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "x\n");
        let args = json!({"path": "a.rs", "edits": [{"oldText": "nope", "newText": "y"}]});
        let text = detail(dir.path(), dir.path(), "edit `a.rs`", "edit", &args);
        assert!(
            text.starts_with("edit `a.rs`: the edit would fail\nCould not find the exact text in a.rs."),
            "{text}"
        );
    }

    #[test]
    fn edit_of_a_missing_file_says_it_would_fail() {
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"path": "gone.rs", "oldText": "x", "newText": "y"});
        assert_eq!(
            detail(dir.path(), dir.path(), "edit `gone.rs`", "edit", &args),
            "edit `gone.rs`: the file does not exist, the edit would fail"
        );
    }

    #[test]
    fn string_edits_are_read_too() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "x\n");
        let args = json!({"path": "a.rs", "edits": "[{\"oldText\":\"x\",\"newText\":\"y\"}]"});
        let text = detail(dir.path(), dir.path(), "s", "edit", &args);
        assert!(text.contains("-x\n+y"), "{text}");
    }

    #[test]
    fn write_shows_the_diff_against_the_current_file() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "n.md", "a\nb\n");
        let args = json!({"path": "n.md", "content": "a\nc\n"});
        let text = detail(dir.path(), dir.path(), "s", "write", &args);
        assert!(text.starts_with("write `n.md` (2 lines):\n"), "{text}");
        assert!(text.contains("\n-b\n+c"), "{text}");
    }

    #[test]
    fn write_of_a_new_file_shows_every_line_as_added() {
        let dir = tempfile::tempdir().unwrap();
        let args = json!({"path": "new.md", "content": "a\nb"});
        let text = detail(dir.path(), dir.path(), "s", "write", &args);
        assert!(text.starts_with("write `new.md` (new file, 2 lines):\n"), "{text}");
        assert!(text.contains("\n+a\n+b"), "{text}");
    }

    #[test]
    fn unreadable_files_are_said_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bin"), [0xff, 0xfe, 0x00]).unwrap();
        let args = json!({"path": "bin", "content": "text"});
        let text = detail(dir.path(), dir.path(), "s", "write", &args);
        assert!(
            text.contains("the current text is not shown (not UTF-8 text)"),
            "{text}"
        );
        assert!(text.contains("+text"), "{text}");
        std::fs::create_dir(dir.path().join("d")).unwrap();
        let edit = json!({"path": "d", "oldText": "x", "newText": "y"});
        assert!(detail(dir.path(), dir.path(), "s", "edit", &edit).starts_with("edit `d`: the file cannot be read ("));
    }

    #[test]
    fn other_tools_show_the_summary() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            detail(
                dir.path(),
                dir.path(),
                "tool `subagent`",
                "subagent",
                &json!({"secret": "x"})
            ),
            "tool `subagent`"
        );
    }

    /// A path below a file is no new file: the write fails, and the operator is not told that a file is created.
    #[cfg(unix)]
    #[test]
    fn a_path_below_a_file_is_not_shown_as_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "x\n");
        let write = json!({"path": "a.rs/b.rs", "content": "y"});
        let text = detail(dir.path(), dir.path(), "s", "write", &write);
        assert!(
            text.contains("the current text is not shown (Not a directory"),
            "{text}"
        );
        let edit = json!({"path": "a.rs/b.rs", "oldText": "x", "newText": "y"});
        let text = detail(dir.path(), dir.path(), "s", "edit", &edit);
        assert!(
            text.starts_with("edit `a.rs/b.rs`: the file cannot be read (Not a directory"),
            "{text}"
        );
    }

    #[test]
    fn a_file_of_one_mebibyte_is_compared_and_a_larger_one_is_said_to_be_too_large() {
        let dir = tempfile::tempdir().unwrap();
        let mut content = "x".repeat(1_048_576);
        file(&dir, "big.txt", &content);
        let args = json!({"path": "big.txt", "content": content});
        assert_eq!(
            detail(dir.path(), dir.path(), "s", "write", &args),
            "write `big.txt` (1 lines):\nno change"
        );
        content.push('x');
        file(&dir, "big.txt", &content);
        let text = detail(
            dir.path(),
            dir.path(),
            "s",
            "write",
            &json!({"path": "big.txt", "content": "y"}),
        );
        assert!(text.contains("the current text is not shown (over 1 MiB)"), "{text}");
    }

    /// The edit tool refuses an empty `oldText`: the preview must not show its new text as added.
    #[test]
    fn an_empty_old_text_would_fail_and_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "x\n");
        let args = json!({"path": "a.rs", "edits": [{"oldText": "", "newText": "y"}]});
        assert_eq!(
            detail(dir.path(), dir.path(), "s", "edit", &args),
            "edit `a.rs`: the edit would fail\noldText must not be empty in a.rs."
        );
    }

    #[test]
    fn the_top_level_pair_is_an_edit_and_half_a_pair_fails() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "x\n");
        let shown = |args: Value| detail(dir.path(), dir.path(), "s", "edit", &args);
        assert_eq!(
            shown(json!({"path": "a.rs", "oldText": "x", "newText": "y"})),
            "edit `a.rs`:\n@@ -1 +1 @@\n-x\n+y"
        );
        for half in [json!({"path": "a.rs", "newText": "y"}), json!({"path": "a.rs"})] {
            assert!(
                shown(half.clone()).starts_with("edit `a.rs`: the edit would fail\n"),
                "{half}"
            );
        }
    }

    /// The shapes the tool accepts, and the ones it refuses: the question shows what will happen.
    #[test]
    fn the_preview_of_an_edit_is_what_the_tool_does() {
        let dir = tempfile::tempdir().unwrap();
        file(&dir, "a.rs", "one\r\ntwo\r\ntwo\r\n");
        let shown = |args: Value| detail(dir.path(), dir.path(), "s", "edit", &args);
        let object = shown(json!({"path": "a.rs", "edits": {"oldText": "one", "newText": "1"}}));
        assert!(object.contains("\n-one\n+1"), "one object is one edit: {object}");
        let both = shown(json!({"path": "a.rs", "edits": [{"oldText": "one", "newText": "1"}],
            "oldText": "two\r\ntwo", "newText": "2"}));
        assert!(
            both.contains("\n-two\n-two\n"),
            "both forms apply, CRLF matches: {both}"
        );
        let twice = shown(json!({"path": "a.rs", "oldText": "two", "newText": "2"}));
        assert!(
            twice.contains("would fail") && twice.contains("2 occurrences"),
            "{twice}"
        );
        let chained = shown(json!({"path": "a.rs", "edits": [
            {"oldText": "one", "newText": "three"}, {"oldText": "three", "newText": "4"}]}));
        assert!(
            chained.contains("would fail"),
            "each edit is matched against the file: {chained}"
        );
        let nothing = shown(json!({"path": "a.rs", "edits": []}));
        assert!(nothing.contains("at least one replacement"), "{nothing}");
    }

    /// `~` is the home folder, as for the tools: a file there is not shown as a new one.
    #[test]
    fn a_path_in_the_home_folder_is_compared_with_the_file_there() {
        let dir = tempfile::tempdir().unwrap();
        let (cwd, home) = (dir.path().join("work"), dir.path().join("home"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".bashrc"), "keep\n").unwrap();
        for path in ["~/.bashrc", "@~/.bashrc"] {
            let text = detail(&cwd, &home, "s", "write", &json!({"path": path, "content": "new\n"}));
            assert!(!text.contains("new file"), "{text}");
            assert!(text.contains("\n-keep\n+new"), "{text}");
            let text = detail(
                &cwd,
                &home,
                "s",
                "edit",
                &json!({"path": path, "oldText": "keep", "newText": "k"}),
            );
            assert!(text.contains("\n-keep\n+k"), "{text}");
        }
    }

    /// A pipe nobody writes to would never open; `/dev/zero` would never end.
    #[cfg(unix)]
    #[test]
    fn a_pipe_or_a_device_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        for path in [pipe.to_str().unwrap(), "/dev/zero"] {
            let (tx, rx) = std::sync::mpsc::channel();
            let (cwd, args) = (dir.path().to_owned(), json!({"path": path, "content": "x"}));
            std::thread::spawn(move || tx.send(detail(&cwd, &cwd, "s", "write", &args)));
            let text = rx
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("the preview returns");
            assert!(
                text.contains("the current text is not shown (not a regular file)"),
                "{text}"
            );
        }
    }

    /// It was cut after 24 lines, and the last one is the one that matters here.
    #[test]
    fn a_long_command_is_shown_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let command = format!("{}\nrm -rf ~/data", vec!["echo ok"; 3000].join("\n"));
        assert_eq!(
            detail(dir.path(), dir.path(), "s", "bash", &json!({"command": command})),
            command
        );
    }

    #[test]
    fn a_diff_of_thousands_of_lines_is_cut_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let write = |lines: usize| {
            let content = vec!["l"; lines].join("\n");
            detail(
                dir.path(),
                dir.path(),
                "s",
                "write",
                &json!({"path": "new.md", "content": content}),
            )
        };
        // The header, the hunk line and git's note about the end of the file are lines, too.
        let fits = write(MAX_DIFF_LINES - 3);
        assert_eq!(fits.lines().count(), MAX_DIFF_LINES);
        assert!(!fits.contains("not shown"), "{fits}");
        let cut = write(MAX_DIFF_LINES);
        assert_eq!(cut.lines().count(), MAX_DIFF_LINES + 1);
        assert!(cut.ends_with("\n… 3 more lines, not shown here"), "{cut}");
    }
}
