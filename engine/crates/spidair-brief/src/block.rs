//! The `<workspace>` block: which files go in (named, then docs, then source), under which caps, and the text. The
//! `already read` intro is only written when the block carries file contents.

use crate::secret::looks_like_secret;
use crate::tree::{shallow_tree, small_tree};
use crate::walk::{FileEntry, MAX_SCAN_ENTRIES, list_files};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

/// Written only when file contents follow it (see `build_block`).
const INTRO: &str = "Files below are already read. Do not read them again unless you change them.";
const MARKER: &str = "<workspace>";
const SECRET_LABEL: &str = "Not included (looks like a secret)";
/// Workspaces with more files than this get the shallow tree and only the named and doc files.
const SMALL_MAX_FILES: usize = 12;
/// A file over this size is listed as not included.
const FILE_MAX_BYTES: u64 = 4 * 1024;
/// Total bytes of included file bodies.
const FILES_TOTAL_BYTES: u64 = 12 * 1024;
/// Names listed per line before the count of the rest.
const NAME_LIST_MAX: usize = 5;

// Lower rank comes first. Named files are rank 0 and come in prompt order.
const RANK_TASK: u8 = 1;
const RANK_README: u8 = 2;
const RANK_DOCS: u8 = 3;
const RANK_INSTRUCTIONS: u8 = 4;
const RANK_SOURCE: u8 = 5;
const RANK_TEST: u8 = 6;

/// Appends the block to the prompt, after one blank line. A prompt that already holds a block comes back unchanged,
/// and so does a prompt for a workspace with no usable files or a broad workspace (home or root). `system` is the system
/// prompt of the conversation (see [`build_block`]).
pub fn add_brief(prompt: &str, cwd: &Path, system: &str) -> String {
    if prompt.contains(MARKER) {
        return prompt.to_string();
    }
    let block = build_block(prompt, cwd, system);
    if block.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt}\n\n{block}")
    }
}

/// The block without the prompt. Empty when the workspace has no usable files, or is a home directory or drive root.
/// The INTRO line is in it only when the `Files:` section is, so a block that carries no contents claims nothing was
/// read. A rules file (`AGENTS.md`) whose text the system prompt `system` holds is only in the tree: the model has it.
pub fn build_block(prompt: &str, cwd: &Path, system: &str) -> String {
    if is_broad_workspace(cwd) || is_build_output(cwd) {
        return String::new();
    }
    let probe = list_files(cwd, SMALL_MAX_FILES + 1, MAX_SCAN_ENTRIES);
    let small = probe.len() <= SMALL_MAX_FILES;
    let files = if small {
        probe
    } else {
        list_files(cwd, usize::MAX, MAX_SCAN_ENTRIES)
    };
    if files.is_empty() {
        return String::new();
    }

    let named = named_files(prompt, cwd, &files);
    let named_rels: HashSet<&str> = named.iter().map(|f| f.rel.as_str()).collect();
    let mut rest: Vec<(u8, &FileEntry)> = files
        .iter()
        .filter(|f| !named_rels.contains(f.rel.as_str()))
        .map(|f| (rank_of(&f.rel), f))
        .collect();
    rest.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.rel.to_lowercase().cmp(&b.1.rel.to_lowercase()))
            .then_with(|| a.1.rel.cmp(&b.1.rel))
    });

    // Large workspaces get the named files and the doc files. Source and tests are listed in the tree only.
    let mut candidates = named;
    candidates.extend(
        rest.iter()
            .filter(|(rank, _)| small || *rank <= RANK_INSTRUCTIONS)
            .map(|(_, f)| *f),
    );
    candidates.retain(|f| !in_system_prompt(f, system));
    let mut sel = select(&candidates);
    if !small {
        // The shallow tree already shows what is left out; the list would only cost tokens.
        sel.not_included.clear();
    }

    // Small workspaces list every file with its size and carry the file bodies. Large ones get a bare top-two-level
    // tree (no sizes, no counts) and only the named and doc files, so the tree stays cheap.
    let head = if small {
        format!("Tree:\n{}", small_tree(&files))
    } else {
        format!("Tree (top 2 levels):\n{}", shallow_tree(&files))
    };
    // The intro only when contents follow it: a tree-only block would lie, and it is the operator's measured waste.
    let mut parts = vec![MARKER.to_string()];
    if !sel.included.is_empty() {
        parts.push(INTRO.to_string());
    }
    parts.push(head);
    if !sel.included.is_empty() {
        parts.push(format!("Files:\n{}", sel.included.concat()));
    }
    if !sel.not_included.is_empty() {
        parts.push(format!("Not included: {}", list_names(&sel.not_included)));
    }
    if !sel.secret.is_empty() {
        parts.push(format!("{SECRET_LABEL}: {}", list_names(&sel.secret)));
    }
    parts.push("</workspace>".to_string());
    parts.join("\n")
}

/// Whether the system prompt holds the whole text of the rules file `f` already (`AGENTS.md` and its kind, which the engine
/// puts there). One that changed since is not in it.
fn in_system_prompt(f: &FileEntry, system: &str) -> bool {
    let name = f.rel.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    if !matches!(name.as_str(), "agents.md" | "agents.override.md" | "claude.md") {
        return false;
    }
    fs::read_to_string(&f.abs).is_ok_and(|text| system.contains(text.trim_start_matches('\u{feff}').trim()))
}

/// Tokens of the prompt that name a known file under the root: by its path, or by its name when only one file has it
/// (`prompts.rs` for `src/ui/prompts.rs`, in any case). A name without an extension (`Makefile`) counts as it is written
/// only, and one in lower case (`test`) not at all: it is a plain word. No globs, no paths outside the root.
fn named_files<'a>(prompt: &str, cwd: &Path, files: &'a [FileEntry]) -> Vec<&'a FileEntry> {
    let by_rel: HashMap<&str, &FileEntry> = files.iter().map(|f| (f.rel.as_str(), f)).collect();
    // Every file by its lower-case name; None for a name that two files have.
    let mut by_name: HashMap<String, Option<&FileEntry>> = HashMap::new();
    for f in files {
        let name = f.rel.rsplit('/').next().unwrap_or_default().to_lowercase();
        by_name.entry(name).and_modify(|one| *one = None).or_insert(Some(f));
    }
    let root = absolute_normal(cwd);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let is_token_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/');
    // Per whitespace word, in prompt order: the whole word when it is an absolute path (a Windows path such as
    // `C:\proj\a.py` has `:` and `\`, which the token split below would cut apart), then the split tokens.
    let mut tokens: Vec<&str> = Vec::new();
    for word in prompt.split_whitespace() {
        let whole = word.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '!' | '?' | '.' | ':'
            )
        });
        if Path::new(whole).is_absolute() {
            tokens.push(whole);
        }
        tokens.extend(
            word.split(|c: char| !is_token_char(c))
                .filter(|t| !t.is_empty())
                .map(|t| t.trim_end_matches('.')),
        );
    }
    let plain = |t: &str| !t.contains('/') && !has_extension(t) && !t.chars().any(char::is_uppercase);
    for token in tokens.into_iter().filter(|t| !plain(t)) {
        let by_path = rel_under(&root, token).and_then(|rel| by_rel.get(rel.as_str()).copied());
        let named = by_path.or_else(|| {
            let one = by_name.get(&token.to_lowercase()).copied().flatten()?;
            (has_extension(token) || one.rel.ends_with(token)).then_some(one)
        });
        if let Some(entry) = named.filter(|f| seen.insert(f.rel.as_str())) {
            out.push(entry);
        }
    }
    out
}

/// True when the token ends in `.` followed by letters or digits.
fn has_extension(token: &str) -> bool {
    token
        .rsplit_once('.')
        .is_some_and(|(_, ext)| !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The `/`-separated path of a token relative to the root, or None when it resolves outside the root.
fn rel_under(root: &Path, token: &str) -> Option<String> {
    let joined = if Path::new(token).is_absolute() {
        PathBuf::from(token)
    } else {
        root.join(token)
    };
    let abs = normalize(&joined);
    let rel = abs.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

/// Lexical normal form: drops `.`, resolves `..` (never above the root).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn absolute_normal(path: &Path) -> PathBuf {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// A home directory or drive root is not a project: walking it would read the whole disk.
fn is_broad_workspace(cwd: &Path) -> bool {
    let dir = absolute_normal(cwd);
    dir.parent().is_none() || std::env::home_dir().is_some_and(|home| absolute_normal(&home) == dir)
}

/// A build output folder (cargo `target/release`, anything under a `CACHEDIR.TAG` dir) is not a project.
fn is_build_output(cwd: &Path) -> bool {
    let dir = absolute_normal(cwd);
    if dir.join(".cargo-lock").exists() || dir.join(".fingerprint").is_dir() {
        return true;
    }
    dir.ancestors().any(|d| d.join("CACHEDIR.TAG").exists())
}

/// Rank of a file for the order of inclusion (see the constants).
fn rank_of(rel: &str) -> u8 {
    let lower = rel.to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or_default();
    if name.starts_with("task") {
        RANK_TASK
    } else if name.starts_with("readme") {
        RANK_README
    } else if lower.starts_with(".docs/") {
        RANK_DOCS
    } else if name.starts_with("instructions") {
        RANK_INSTRUCTIONS
    } else if is_test(&lower, name) {
        RANK_TEST
    } else {
        RANK_SOURCE
    }
}

/// A test directory component, `*.test.*` / `*.spec.*`, `test_*`, or `*_test.*` (the name must have text after the dot).
fn is_test(lower: &str, name: &str) -> bool {
    let in_test_dir = lower
        .split('/')
        .rev()
        .skip(1)
        .any(|c| matches!(c, "test" | "tests" | "__tests__"));
    let spec = [".test.", ".spec."]
        .iter()
        .any(|p| name.match_indices(p).any(|(i, _)| i + p.len() < name.len()));
    let test_name = name.starts_with("test_")
        || name.starts_with("test-")
        || name.match_indices("_test.").any(|(i, _)| i + 6 < name.len());
    in_test_dir || spec || test_name
}

/// Files picked for the block, with the names that were left out.
#[derive(Default)]
struct Selection {
    included: Vec<String>,
    not_included: Vec<String>,
    secret: Vec<String>,
}

fn select(candidates: &[&FileEntry]) -> Selection {
    let mut sel = Selection::default();
    let mut total = 0;
    for f in candidates {
        if f.size > FILE_MAX_BYTES || total + f.size > FILES_TOTAL_BYTES {
            sel.not_included.push(f.rel.clone());
            continue;
        }
        if looks_like_secret(&f.abs) {
            sel.secret.push(f.rel.clone());
            continue;
        }
        match fs::read(&f.abs) {
            Ok(bytes) => {
                total += f.size;
                let body = inert_tags(&String::from_utf8_lossy(&bytes));
                let nl = if body.ends_with('\n') { "" } else { "\n" };
                sel.included.push(format!("--- {}\n{body}{nl}", f.rel));
            }
            Err(_) => sel.not_included.push(f.rel.clone()),
        }
    }
    sel
}

/// `body` with a backslash in its workspace tags: text of a file must not end the block, because what follows it reads as the
/// user's own words.
fn inert_tags(body: &str) -> String {
    static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"(?i)<(\s*/?\s*workspace\b)").ok());
    match &*TAG {
        Some(tag) => tag.replace_all(body, r"<\$1").into_owned(),
        None => body.replace('<', r"<\"),
    }
}

/// At most `NAME_LIST_MAX` names, then a count of the rest.
fn list_names(names: &[String]) -> String {
    let shown = names.iter().take(NAME_LIST_MAX).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > NAME_LIST_MAX {
        format!("{shown}, ... {} more", names.len() - NAME_LIST_MAX)
    } else {
        shown
    }
}
