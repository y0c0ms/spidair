//! Tree lines of the brief: the full list for small workspaces, the top levels (capped) for large ones.

use crate::walk::FileEntry;
use std::collections::BTreeMap;

/// Levels shown in the shallow tree.
const LARGE_TREE_DEPTH: usize = 2;
/// Character cap of the shallow tree (UTF-16 units, as the Node brief counted them).
const LARGE_TREE_MAX_CHARS: usize = 1536;

/// One line per file: path and size. Small workspaces keep the sizes (the Node brief does too).
pub(crate) fn small_tree(files: &[FileEntry]) -> String {
    files
        .iter()
        .map(|f| format!("  {} ({} B)", f.rel, f.size))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Files at the top levels as bare paths, and deeper paths as their top-level directory. No size and no count: the
/// large-workspace listing must stay small (a 15.6 KB brief came from per-file sizes and counts). Cut at the cap, with
/// a bare `  ...` line when lines were left out.
pub(crate) fn shallow_tree(files: &[FileEntry]) -> String {
    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    for f in files {
        let parts: Vec<&str> = f.rel.split('/').collect();
        if parts.len() <= LARGE_TREE_DEPTH {
            lines.insert(f.rel.clone(), format!("  {}", f.rel));
        } else {
            let dir = format!("{}/", parts[..LARGE_TREE_DEPTH].join("/"));
            lines.insert(dir.clone(), format!("  {dir}"));
        }
    }
    let all: Vec<&str> = lines.values().map(String::as_str).collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in &all {
        let width = line.encode_utf16().count() + 1;
        if size + width > LARGE_TREE_MAX_CHARS {
            break;
        }
        kept.push(line);
        size += width;
    }
    let mut out = kept.join("\n");
    if kept.len() < all.len() {
        out = format!("{out}\n  ...");
    }
    out
}
