//! The whole file with its changes marked in place: what the edit pane draws in [`Mode::Marked`](super::Mode::Marked).
//!
//! The marks are the unstaged changes of the file, the worktree against the index: what `git diff` shows and what the
//! Git tab's CHANGES group lists. A changed file is read with `-U0`, so every hunk is exactly its changed lines, and
//! [`mark`] lays the file out row by row: its own lines, with each hunk's removed lines (from the index side) inserted
//! where they were, as red rows. A hunk that only adds lines is green, a hunk that replaces lines is orange. An
//! untracked file is one hunk of added lines. A hunk's index in [`Diff::hunks`] is also the index of its change.
//!
//! The reads run in [`read`] on the pane's job thread; the writes that stage or discard one hunk go through
//! [`super::super::git::act`], which is where the Git tab's writes are too.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::panel::changes_local::strip_verbatim;
use crate::panel::git::{act, status};

/// The longest a read of the file's state may take.
const READ: Duration = Duration::from_secs(10);

/// One hunk of a `-U0` diff: the `@@` line, the counts git gives it and its `-` and `+` lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hunk {
    /// The `@@` line as git wrote it.
    pub(crate) header: Vec<u8>,
    /// The old side's line count: zero for a hunk that only adds lines.
    old_count: usize,
    /// The first line of the new side (1-based; the line before the hunk when `new_count` is zero).
    new_start: usize,
    /// The new side's line count: zero for a hunk that only removes lines.
    new_count: usize,
    /// The hunk's body lines as git wrote them, `-` and `+` lines and `\` notes. Bytes, not text: the patch of a stage
    /// or a discard must carry the file's own line ends and characters.
    lines: Vec<Vec<u8>>,
}

/// A parsed diff of one file: the lines before its first hunk, and the hunks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Diff {
    /// `diff --git`, `index`, `---` and `+++`: what a patch of one hunk needs in front of it.
    header: Vec<Vec<u8>>,
    /// The hunks, in file order.
    pub(crate) hunks: Vec<Hunk>,
}

/// What a row of the marked file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A line the change left alone.
    Same,
    /// A line a hunk adds to a file that had no lines there (green).
    Added,
    /// A line a hunk replaces (orange).
    Modified,
    /// A line of `HEAD`'s side (here: the index's) that the hunk removed (red, no number).
    Removed,
}

/// One row of the marked file, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    /// What the row is.
    pub(crate) kind: Kind,
    /// The line's number in the file, `None` for a removed line.
    pub(crate) number: Option<usize>,
    /// The line as it is drawn: tabs as spaces, control characters gone.
    pub(crate) text: String,
    /// The hunk the row belongs to; `None` for a line the changes left alone.
    pub(crate) hunk: Option<usize>,
}

/// A file read for the marked view: its rows, where each change starts, and what a write needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Marks {
    /// The repository's top directory, the folder git runs in.
    pub(crate) repo: PathBuf,
    /// The file's path relative to `repo`, in slash form.
    pub(crate) rel: String,
    /// The file is not tracked: its whole content is one change and it is staged or deleted as a file.
    pub(crate) untracked: bool,
    /// The parsed diff, the source of the patch of each change.
    pub(crate) diff: Diff,
    /// The file has only staged changes: its marks are the changes from `HEAD`, read-only (the Git tab unstages them).
    pub(crate) against_head: bool,
    /// The rows of the file with the marks.
    pub(crate) rows: Vec<Row>,
    /// The index in [`Marks::rows`] of the first row of each change.
    pub(crate) changes: Vec<usize>,
}

impl Marks {
    /// The number of rows the view draws: all of them, or only the changed ones when `diff_only`.
    pub(crate) fn shown(&self, diff_only: bool) -> usize {
        if diff_only {
            self.rows.iter().filter(|row| row.kind != Kind::Same).count()
        } else {
            self.rows.len()
        }
    }

    /// The position in the drawn list of row `row` (of [`Marks::rows`]): the scroll target of a change.
    pub(crate) fn position(&self, row: usize, diff_only: bool) -> usize {
        if diff_only {
            self.rows[..row.min(self.rows.len())]
                .iter()
                .filter(|row| row.kind != Kind::Same)
                .count()
        } else {
            row
        }
    }

    /// The lines change `change` covers, which is all a discard of it may touch.
    pub(crate) fn span(&self, change: usize) -> Option<act::Span> {
        self.diff.hunks.get(change).map(|hunk| act::Span {
            new_start: hunk.new_start,
            new_count: hunk.new_count,
            old_count: hunk.old_count,
        })
    }

    /// The patch that stages or discards change `change` alone: the file's header and that hunk.
    pub(crate) fn patch(&self, change: usize) -> Option<Vec<u8>> {
        let hunk = self.diff.hunks.get(change)?;
        let mut patch = Vec::new();
        for line in self
            .diff
            .header
            .iter()
            .chain(std::iter::once(&hunk.header))
            .chain(hunk.lines.iter())
        {
            patch.extend_from_slice(line);
            patch.push(b'\n');
        }
        Some(patch)
    }
}

/// Parses the output of `git diff -U0` for one file.
pub(crate) fn parse(out: &[u8]) -> Diff {
    let mut diff = Diff::default();
    // Split at `\n` alone: a `\r` before it belongs to the file's line.
    for line in out.strip_suffix(b"\n").unwrap_or(out).split(|&byte| byte == b'\n') {
        if line.starts_with(b"@@") {
            if let Some((old_count, new_start, new_count)) = parse_header(&String::from_utf8_lossy(line)) {
                diff.hunks.push(Hunk {
                    header: line.to_owned(),
                    old_count,
                    new_start,
                    new_count,
                    lines: Vec::new(),
                });
            }
        } else if let Some(hunk) = diff.hunks.last_mut() {
            hunk.lines.push(line.to_owned());
        } else {
            diff.header.push(line.to_owned());
        }
    }
    diff
}

/// `(old count, new start, new count)` of an `@@ -a[,b] +c[,d] @@` line; a missing count is one.
fn parse_header(line: &str) -> Option<(usize, usize, usize)> {
    let mut words = line.split_whitespace();
    words.next()?;
    let old = range(words.next()?.strip_prefix('-')?)?;
    let new = range(words.next()?.strip_prefix('+')?)?;
    Some((old.1, new.0, new.1))
}

/// `start[,count]` as `(start, count)`.
fn range(spec: &str) -> Option<(usize, usize)> {
    match spec.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((spec.parse().ok()?, 1)),
    }
}

/// The diff of a file that git does not track: one hunk that adds every line.
fn untracked(text: &str) -> Diff {
    let lines = text.lines().count();
    if lines == 0 {
        return Diff::default();
    }
    Diff {
        header: Vec::new(),
        hunks: vec![Hunk {
            header: format!("@@ -0,0 +1,{lines} @@").into_bytes(),
            old_count: 0,
            new_start: 1,
            new_count: lines,
            lines: Vec::new(),
        }],
    }
}

/// Lays the file `text` out with the hunks of `diff` marked: the rows, and where each change starts.
pub(crate) fn mark(text: &str, diff: &Diff) -> (Vec<Row>, Vec<usize>) {
    let new: Vec<&str> = text.lines().collect();
    let mut rows = Vec::new();
    let mut changes = Vec::new();
    // The next new-side line (1-based) that no row has drawn yet.
    let mut next = 1;
    for (index, hunk) in diff.hunks.iter().enumerate() {
        // The new-side lines up to the hunk's place: all of them, then the removed lines of the hunk, then its own.
        let after = if hunk.new_count == 0 {
            hunk.new_start
        } else {
            hunk.new_start.saturating_sub(1)
        };
        push_same(&new, &mut rows, next, after);
        changes.push(rows.len());
        for line in hunk.lines.iter().filter_map(|line| line.strip_prefix(b"-")) {
            rows.push(Row {
                kind: Kind::Removed,
                number: None,
                text: clean(&String::from_utf8_lossy(line)),
                hunk: Some(index),
            });
        }
        let kind = if hunk.old_count == 0 {
            Kind::Added
        } else {
            Kind::Modified
        };
        for number in hunk.new_start..hunk.new_start + hunk.new_count {
            if let Some(line) = new.get(number - 1) {
                rows.push(Row {
                    kind,
                    number: Some(number),
                    text: clean(line),
                    hunk: Some(index),
                });
            }
        }
        next = after + 1 + hunk.new_count;
    }
    push_same(&new, &mut rows, next, new.len());
    (rows, changes)
}

/// Draws the new-side lines `from..=to` (1-based) as unchanged rows.
fn push_same(new: &[&str], rows: &mut Vec<Row>, from: usize, to: usize) {
    for number in from.max(1)..=to.min(new.len()) {
        rows.push(Row {
            kind: Kind::Same,
            number: Some(number),
            text: clean(new[number - 1]),
            hunk: None,
        });
    }
}

/// A line as the view draws it: tabs become four spaces, control characters go.
fn clean(line: &str) -> String {
    line.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect()
}

/// The `-U0` diff of `rel` against `base` (the index when it is empty), as a patch `git apply` takes back: no textconv,
/// and the `a/` and `b/` prefixes whatever `diff.noprefix` says (without them the patch names another file).
fn diff_of(top: &Path, base: &[&str], rel: &str) -> Result<Diff, String> {
    let fixed = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U0",
    ];
    let args: Vec<&str> = fixed
        .into_iter()
        .chain(base.iter().copied())
        .chain(["--", rel])
        .collect();
    Ok(parse(&status::git_bytes(top, &args, READ)?))
}

/// Reads `path` for the marked view: its text, its changes against the index (or the whole file when git does not
/// track it) and the repository it sits in.
///
/// # Errors
///
/// The path is not a file in a git repository, is not UTF-8 text, or git fails to run.
pub(crate) fn read(path: &Path, base: Option<&str>) -> Result<Marks, String> {
    let shown = path.display().to_string();
    let path = resolve_for_git(path).map_err(|err| format!("{shown}: {err}"))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let top = PathBuf::from(status::git(dir, &["rev-parse", "--show-toplevel"], READ)?.trim_end_matches('\n'));
    let bytes = super::jobs::read_file(&path)?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8 text"))?;
    let rel = path
        .strip_prefix(&top)
        .map_err(|_| format!("{shown} is outside the repository"))?
        .to_string_lossy()
        .into_owned();
    // A backslash separates folders on Windows only; elsewhere it is part of the file's name.
    let rel = if cfg!(windows) { rel.replace('\\', "/") } else { rel };
    let tracked = base.is_some() || status::git(&top, &["ls-files", "--error-unmatch", "--", &rel], READ).is_ok();
    let mut against_head = false;
    let diff = if let Some(base) = base {
        diff_of(&top, &[base], &rel)?
    } else if tracked {
        let unstaged = diff_of(&top, &[], &rel)?;
        // A file whose changes are all staged has nothing unstaged to mark: its changes are marked against HEAD.
        let staged = status::git(&top, &["diff", "--cached", "--name-only", "--", &rel], READ)
            .is_ok_and(|names| !names.trim().is_empty());
        if unstaged.hunks.is_empty() && staged {
            against_head = true;
            diff_of(&top, &["HEAD"], &rel)?
        } else {
            unstaged
        }
    } else {
        untracked(&text)
    };
    let (rows, changes) = mark(&text, &diff);
    Ok(Marks {
        repo: top,
        rel,
        untracked: !tracked,
        diff,
        against_head,
        rows,
        changes,
    })
}

/// `path` as git names it: canonical, except that a symlink git does not track stays the link itself, so deleting it
/// deletes the link and not the file it points at.
fn resolve_for_git(path: &Path) -> std::io::Result<PathBuf> {
    let real = fs::canonicalize(path)?;
    let untracked_link = path.is_symlink()
        && path.parent().zip(path.file_name()).is_some_and(|(dir, name)| {
            let name = name.to_string_lossy();
            status::git(dir, &["ls-files", "--error-unmatch", "--", &name], READ).is_err()
        });
    let real = match (untracked_link, path.parent(), path.file_name()) {
        (true, Some(dir), Some(name)) => fs::canonicalize(dir)?.join(name),
        _ => real,
    };
    Ok(PathBuf::from(strip_verbatim(&real.to_string_lossy())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `-U0` diff of a file whose line 2 changed, line 4 was removed and lines 6 were added.
    const DIFF: &str = "diff --git a/f.rs b/f.rs\nindex 1..2 100644\n--- a/f.rs\n+++ b/f.rs\n\
        @@ -2 +2 @@\n-two\n+TWO\n@@ -4,2 +3,0 @@\n-four\n-four again\n@@ -6,0 +6 @@\n+seven\n";

    fn marked(text: &str, diff: &str) -> (Vec<Row>, Vec<usize>) {
        mark(text, &parse(diff.as_bytes()))
    }

    #[test]
    fn parse_keeps_the_header_and_each_hunk_with_its_counts() {
        let diff = parse(DIFF.as_bytes());
        assert_eq!(diff.header.len(), 4);
        assert_eq!(diff.hunks.len(), 3);
        assert_eq!(diff.hunks[1].old_count, 2);
        assert_eq!(diff.hunks[1].new_count, 0);
        assert_eq!(diff.hunks[2].old_count, 0);
        assert_eq!(diff.hunks[2].new_start, 6);
    }

    #[test]
    fn a_replaced_line_is_modified_and_its_old_text_sits_above_it() {
        let text = "one\nTWO\nthree\nfive\nsix\nseven\n";
        let (rows, changes) = marked(text, DIFF);
        assert_eq!(changes[0], 1, "the first change starts at its removed line");
        assert_eq!(rows[1].kind, Kind::Removed);
        assert_eq!(rows[1].text, "two");
        assert_eq!(rows[2].kind, Kind::Modified);
        assert_eq!(rows[2].number, Some(2));
    }

    #[test]
    fn removed_lines_have_no_number_and_stand_where_they_were() {
        let text = "one\nTWO\nthree\nfive\nsix\nseven\n";
        let (rows, changes) = marked(text, DIFF);
        let removed: Vec<&Row> = rows.iter().filter(|row| row.kind == Kind::Removed).collect();
        assert_eq!(removed.len(), 3);
        assert!(removed.iter().all(|row| row.number.is_none()));
        assert_eq!(changes.len(), 3);
        // The pure removal sits after `three`, the line before it.
        let after_three = rows.iter().position(|row| row.text == "three").unwrap();
        assert_eq!(rows[after_three + 1].kind, Kind::Removed);
        assert_eq!(rows[after_three + 1].text, "four");
    }

    #[test]
    fn an_added_line_is_green_and_the_rest_is_unchanged() {
        let text = "one\nTWO\nthree\nfive\nsix\nseven\n";
        let (rows, _) = marked(text, DIFF);
        let seven = rows.iter().find(|row| row.text == "seven").unwrap();
        assert_eq!(seven.kind, Kind::Added);
        assert_eq!(seven.number, Some(6));
        let six = rows.iter().find(|row| row.text == "six").unwrap();
        assert_eq!(six.kind, Kind::Same);
    }

    #[test]
    fn an_untracked_file_is_all_added_lines() {
        let diff = untracked("a\nb\n");
        let (rows, changes) = mark("a\nb\n", &diff);
        assert_eq!(changes, vec![0]);
        assert!(rows.iter().all(|row| row.kind == Kind::Added));
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn a_patch_is_the_file_header_and_one_hunk() {
        let marks = Marks {
            repo: PathBuf::new(),
            rel: "f.rs".to_owned(),
            untracked: false,
            diff: parse(DIFF.as_bytes()),
            against_head: false,
            rows: Vec::new(),
            changes: Vec::new(),
        };
        let patch = marks.patch(0).unwrap();
        assert_eq!(
            patch,
            b"diff --git a/f.rs b/f.rs\nindex 1..2 100644\n--- a/f.rs\n+++ b/f.rs\n@@ -2 +2 @@\n-two\n+TWO\n"
        );
        assert!(marks.patch(9).is_none());
    }

    #[test]
    fn diff_only_drops_the_unchanged_rows() {
        let text = "one\nTWO\nthree\nfive\nsix\nseven\n";
        let (rows, changes) = marked(text, DIFF);
        let marks = Marks {
            repo: PathBuf::new(),
            rel: String::new(),
            untracked: false,
            diff: parse(DIFF.as_bytes()),
            against_head: false,
            rows,
            changes,
        };
        assert_eq!(marks.shown(true), 5);
        assert_eq!(marks.shown(false), marks.rows.len());
        // The third change starts after four changed rows.
        assert_eq!(marks.position(marks.changes[2], true), 4);
    }
}
