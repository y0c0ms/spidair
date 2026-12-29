//! Directory walk: lists the usable files under a root (ignored dirs, binaries and secret-looking paths left out).

use crate::secret::is_secret_path;
use ignore::WalkBuilder;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Directory names never walked.
const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".cache",
    ".venv",
    "__pycache__",
    ".pytest_cache",
    "dist",
    "target",
    "build",
    "out",
    ".next",
    ".turbo",
    "coverage",
    ".gradle",
    "obj",
];
/// Extensions that are binary without a look at the content.
const BINARY_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "pdf", "zip", "gz", "tgz", "tar", "7z", "rar", "wasm", "so",
    "dylib", "dll", "exe", "bin", "o", "a", "class", "jar", "mp3", "mp4", "mov", "wav", "ogg", "woff", "woff2", "ttf",
    "otf", "sqlite", "db",
];
/// Bytes read to decide whether a file is binary (a NUL byte means binary).
const SAMPLE_BYTES: usize = 512;
/// Directory entries visited before the walk stops, so a huge tree cannot stall the prompt.
pub(crate) const MAX_SCAN_ENTRIES: usize = 20_000;

/// A usable file under the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileEntry {
    /// Path relative to the root, `/`-separated.
    pub(crate) rel: String,
    /// Absolute (root-joined) path.
    pub(crate) abs: PathBuf,
    /// Size in bytes.
    pub(crate) size: u64,
}

/// Lists files under `root`, sorted by name within each directory (depth-first). Honours `.ignore` and, inside a git
/// repo, `.gitignore` and friends, as `rg` does. Stops after `limit` files or `max_entries` entries.
pub(crate) fn list_files(root: &Path, limit: usize, max_entries: usize) -> Vec<FileEntry> {
    let mut out = Vec::new();
    let mut visited = 0;
    let real_root = fs::canonicalize(root).ok();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .parents(true)
        .ignore(true)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(true)
        .follow_links(false)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(|e| e.depth() == 0 || !e.path().is_dir() || !is_skipped_dir(e.path()))
        .build();
    for item in walker {
        if out.len() >= limit || visited >= max_entries {
            break;
        }
        // An unreadable entry or a broken link is skipped.
        let Ok(entry) = item else { continue };
        if entry.depth() == 0 {
            continue;
        }
        visited += 1;
        let abs = entry.path();
        // A repository's link may name any file of the machine, and what is listed goes to the model with the first prompt: a
        // link counts only when the file it names is in the workspace too, and is no secret there. A linked folder is not
        // walked (inside the workspace it is listed under its own name).
        if entry.path_is_symlink() {
            let target = fs::canonicalize(abs).ok();
            let inside =
                |file: &PathBuf| real_root.as_ref().is_some_and(|root| file.starts_with(root)) && !is_secret_path(file);
            if !target.as_ref().is_some_and(inside) {
                continue;
            }
        }
        let Ok(meta) = fs::metadata(abs) else { continue };
        if !meta.is_file() || is_secret_path(abs) || is_binary(abs) {
            continue;
        }
        let Ok(rel) = abs.strip_prefix(root) else { continue };
        let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
        let Some(parts) = parts else { continue };
        out.push(FileEntry {
            rel: parts.join("/"),
            abs: abs.to_path_buf(),
            size: meta.len(),
        });
    }
    out
}

/// Directories never walked, whatever the ignore files say: dependency and build output.
fn is_skipped_dir(dir: &Path) -> bool {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if IGNORED_DIRS.contains(&name) || name.starts_with(".venv") || dir.join("CACHEDIR.TAG").exists() {
        return true;
    }
    if name == "bin" {
        return dir.parent().is_some_and(is_dotnet_project_dir);
    }
    false
}

/// A directory with a dotnet project or solution file, or an `obj` dir: its `bin` is build output.
fn is_dotnet_project_dir(dir: &Path) -> bool {
    if dir.join("obj").is_dir() {
        return true;
    }
    let Ok(read) = fs::read_dir(dir) else { return false };
    read.filter_map(Result::ok).any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        [".csproj", ".fsproj", ".vbproj", ".sln"]
            .iter()
            .any(|x| name.ends_with(x))
    })
}

/// True for a binary extension, an unreadable file, or a NUL byte in the first bytes.
fn is_binary(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    if BINARY_EXT.contains(&ext) {
        return true;
    }
    let Ok(file) = File::open(path) else { return true };
    let mut buf = Vec::with_capacity(SAMPLE_BYTES);
    match file.take(SAMPLE_BYTES as u64).read_to_end(&mut buf) {
        Ok(_) => buf.contains(&0),
        Err(_) => true,
    }
}
