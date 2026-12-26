//! Which repository the Git tab shows, and the folders it is found from.
//!
//! The order is the operator's: the repository of the file open in the main view, else the Files tab's folder, else the
//! session's folder. A repository the operator picked from the list ([`super::GitView`]'s `picked`) is remembered for the
//! session and wins over all three. When none of them is inside a repository, the tab shows the empty state and the
//! repositories one or two levels below the active folder (the file's or the Files tab's, else the session's).

use std::fs;
use std::path::{Path, PathBuf};

use super::status;

/// The most child repositories the picker lists.
const MAX_REPOS: usize = 50;
/// Folders the picker never looks into.
const SKIP: [&str; 3] = ["node_modules", "target", ".git"];

/// The folders the tab resolves its repository from, in the order they win.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sources {
    /// The folder of the file open in the main view, when one is open.
    pub(crate) file_dir: Option<PathBuf>,
    /// The Files tab's current folder.
    pub(crate) files_dir: Option<PathBuf>,
    /// The session's folder (the fallback, and the folder the session started in).
    pub(crate) session: PathBuf,
}

impl Sources {
    /// The folder the empty state names and the picker lists: the first of the three that is set.
    pub(crate) fn active(&self) -> &Path {
        self.file_dir
            .as_deref()
            .or(self.files_dir.as_deref())
            .unwrap_or(&self.session)
    }
}

/// The repository the tab shows. The open file's folder and then the Files folder win (follow): the repository of the
/// first of them inside one. Otherwise the picked repository, then the session's folder's. `None` outside any
/// repository.
///
/// # Errors
///
/// When git cannot say (see [`status::toplevel`]) about a folder that is there.
pub(crate) fn resolve(sources: &Sources, picked: Option<&Path>) -> Result<Option<PathBuf>, String> {
    // A folder that was deleted under the tab is in no repository.
    let top = |dir: &Path| match status::toplevel(dir) {
        Err(_) if !dir.is_dir() => Ok(None),
        answer => answer,
    };
    for dir in [sources.file_dir.as_deref(), sources.files_dir.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(repo) = top(dir)? {
            return Ok(Some(repo));
        }
    }
    match picked {
        Some(repo) => Ok(Some(repo.to_path_buf())),
        None => top(&sources.session),
    }
}

/// The repositories one or two levels below `dir` (the session's folder), sorted: a child that is a repository is listed and not searched
/// further, the others are searched one level more. Hidden folders and `node_modules`/`target` are skipped.
pub(crate) fn child_repos(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for child in subfolders(dir) {
        if is_repo(&child) {
            found.push(child);
            continue;
        }
        found.extend(subfolders(&child).into_iter().filter(|grand| is_repo(grand)));
    }
    found.sort();
    found.truncate(MAX_REPOS);
    found
}

/// The folders directly in `dir` that the picker may search.
fn subfolders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.starts_with('.') && !SKIP.contains(&name))
        })
        .collect()
}

/// Whether `dir` holds a repository's `.git` (a folder, or a file in a worktree).
fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// A relative path as text with `/` between its parts, on every platform: a repository row names a folder, and on
/// Windows a `\` would read as a different path than the one the user types.
pub(crate) fn slash_path(relative: &Path) -> String {
    relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Breaks `text` into lines of at most `width` columns: at the last space before the limit, else inside a word (a
/// path has no spaces to break at). Nothing is cut off.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for c in text.chars() {
        let used = line.width();
        if used + c.width().unwrap_or(0) > width && !line.is_empty() {
            match line.rfind(' ') {
                Some(at) => {
                    let rest = line.split_off(at + 1);
                    lines.push(line.trim_end().to_owned());
                    line = rest;
                }
                None => lines.push(std::mem::take(&mut line)),
            }
        }
        line.push(c);
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_at_a_space_and_inside_a_long_path() {
        assert_eq!(wrap("not a repo here", 9), vec!["not a", "repo here"]);
        assert_eq!(wrap("/a/b/cdefgh", 4), vec!["/a/b", "/cde", "fgh"]);
        assert_eq!(wrap("", 4), vec![""]);
    }

    #[test]
    fn child_repos_lists_one_and_two_levels_and_skips_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for repo in ["shelf", "apps/web", "node_modules/left", ".hidden/x"] {
            fs::create_dir_all(root.join(repo).join(".git")).expect("repo");
        }
        fs::create_dir_all(root.join("notes/deep/x/.git")).expect("deep");
        fs::create_dir_all(root.join("plain")).expect("plain");
        let names: Vec<String> = child_repos(root)
            .iter()
            .map(|path| slash_path(path.strip_prefix(root).expect("below root")))
            .collect();
        assert_eq!(names, vec!["apps/web", "shelf"]);
    }
}
