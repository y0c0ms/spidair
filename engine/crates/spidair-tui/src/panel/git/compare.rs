//! The compare of a branch with the current one, as the edit pane's compare view shows it: the commits the branch
//! has and the current one lacks (`current..branch`), the commits the current one has and the branch lacks
//! (`branch..current`), and the combined diff stat of the two (`current...branch`, from the merge base).
//!
//! Reads only; the view runs [`read`] on its own thread.

use std::path::{Path, PathBuf};

use super::branches;
use super::status::{self, TIMEOUT};

/// One commit of a side of the compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    /// The abbreviated hash.
    pub(crate) hash: String,
    /// The subject line.
    pub(crate) subject: String,
    /// The author time, in Unix seconds.
    pub(crate) when: i64,
}

/// One file of the combined diff stat; `None` counts are binary files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStat {
    /// The repository-relative path.
    pub(crate) path: String,
    /// Lines added.
    pub(crate) added: Option<u32>,
    /// Lines removed.
    pub(crate) removed: Option<u32>,
}

/// A finished compare of `branch` with `current`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Compare {
    /// The repository's top directory: the file paths of [`Compare::files`] are relative to it.
    pub(crate) top: PathBuf,
    /// The branch the compare is about (the one the operator picked).
    pub(crate) branch: String,
    /// The branch it is compared with: the checked-out one, as the header names it.
    pub(crate) current: String,
    /// Commits the branch has and `current` lacks, newest first.
    pub(crate) ahead: Vec<Listed>,
    /// Commits `current` has and the branch lacks, newest first.
    pub(crate) behind: Vec<Listed>,
    /// The files the two differ in, in git's order.
    pub(crate) files: Vec<FileStat>,
}

/// Reads the compare of `branch` with `current` in the repository at `repo`.
///
/// # Errors
///
/// When git fails or times out (an unknown branch is git's own message).
pub(crate) fn read(repo: &Path, branch: &str, current: &str) -> Result<Compare, String> {
    let top =
        PathBuf::from(status::git(repo, &["rev-parse", "--show-toplevel"], TIMEOUT)?.trim_end_matches(['\n', '\r']));
    let (from, to) = (branches::revision(repo, current), branches::revision(repo, branch));
    let ahead = list(repo, &format!("{from}..{to}"))?;
    let behind = list(repo, &format!("{to}..{from}"))?;
    let stat = status::git(
        repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            "--numstat",
            // A name with a quote, a tab or a line break comes as it is, not as git's quoted form.
            "-z",
            &format!("{from}...{to}"),
        ],
        TIMEOUT,
    )?;
    Ok(Compare {
        top,
        branch: branch.to_owned(),
        current: current.to_owned(),
        ahead,
        behind,
        files: parse_numstat(&stat),
    })
}

/// The commits of one range, newest first.
fn list(repo: &Path, range: &str) -> Result<Vec<Listed>, String> {
    let out = status::git(repo, &["log", "--format=%h%x1f%ct%x1f%s", range], TIMEOUT)?;
    Ok(parse_log(&out))
}

/// Parses `%h`, `%ct` and `%s` fields, one commit a line; a line that does not parse is dropped.
pub(crate) fn parse_log(out: &str) -> Vec<Listed> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let hash = fields.next()?.trim();
            let when = fields.next()?.trim().parse().ok()?;
            let subject = fields.next().unwrap_or("").trim();
            (!hash.is_empty()).then(|| Listed {
                hash: hash.to_owned(),
                subject: subject.to_owned(),
                when,
            })
        })
        .collect()
}

/// Parses `git diff --numstat -z`: `added<TAB>removed<TAB>path` records ended by NUL, with `-` counts for a binary file.
pub(crate) fn parse_numstat(out: &str) -> Vec<FileStat> {
    out.split('\0')
        .filter_map(|record| {
            let mut fields = record.splitn(3, '\t');
            let added = fields.next()?;
            let removed = fields.next()?;
            let path = fields.next()?;
            (!path.is_empty()).then(|| FileStat {
                path: path.to_owned(),
                added: added.parse().ok(),
                removed: removed.parse().ok(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_line_is_a_hash_a_time_and_a_subject() {
        let commits = parse_log("a1b2c3d\u{1f}1765000000\u{1f}add the compare view\n");
        assert_eq!(
            commits,
            vec![Listed {
                hash: "a1b2c3d".to_owned(),
                subject: "add the compare view".to_owned(),
                when: 1_765_000_000,
            }]
        );
    }

    #[test]
    fn numstat_counts_each_file_and_marks_a_binary_one_without_counts() {
        let files = parse_numstat("3\t1\tsrc/a.rs\0-\t-\timg/logo.png\0");
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!((files[0].added, files[0].removed), (Some(3), Some(1)));
        assert_eq!((files[1].added, files[1].removed), (None, None));
    }
}
