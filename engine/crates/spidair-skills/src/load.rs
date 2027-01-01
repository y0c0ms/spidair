//! Finds the skills under the skill directories, in the order Pi's skill loader reads them.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{Skill, frontmatter};

/// Walks each directory in order. A directory holding a SKILL.md is one skill and is not descended into; other
/// directories are searched recursively (dot entries and `node_modules` skipped). Directly in each given directory, a
/// `.md` file with a description is a skill too (Pi's root files). The first skill with a name wins.
pub(crate) fn load_dirs(dirs: &[PathBuf]) -> Vec<Skill> {
    load_within(dirs, None)
}

/// [`load_dirs`] that never leaves `bound` (a real path): a link out of a cloned repository is not walked.
pub(crate) fn load_within(dirs: &[PathBuf], bound: Option<&Path>) -> Vec<Skill> {
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    for dir in dirs {
        walk(dir, true, bound, &mut visited, &mut out);
    }
    out
}

fn walk(dir: &Path, root: bool, bound: Option<&Path>, visited: &mut HashSet<PathBuf>, out: &mut Vec<Skill>) {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return;
    };
    if bound.is_some_and(|bound| !canonical.starts_with(bound)) || !visited.insert(canonical) {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    let skill_file = dir.join("SKILL.md");
    if skill_file.is_file() {
        push(out, read_skill(&skill_file));
        return;
    }
    for entry in entries {
        let name = entry.file_name().and_then(|n| n.to_str());
        if name.is_none_or(|n| n.starts_with('.') || n == "node_modules") {
            continue;
        }
        if entry.is_dir() {
            walk(&entry, false, bound, visited, out);
        } else if root && entry.is_file() && entry.extension().is_some_and(|ext| ext == "md") {
            push(out, read_skill(&entry));
        }
    }
}

fn push(out: &mut Vec<Skill>, skill: Option<Skill>) {
    if let Some(skill) = skill.filter(|s| !out.iter().any(|o| o.name == s.name)) {
        out.push(skill);
    }
}

/// One skill file. None when it cannot be read, its frontmatter is not valid YAML, or it has no description (Pi skips
/// such files).
fn read_skill(path: &Path) -> Option<Skill> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let (front, body) = frontmatter::split(text);
    let front = front.unwrap_or("");
    let fields = frontmatter::fields(front)?;
    if fields.description.trim().is_empty() {
        return None;
    }
    let name = if fields.name.is_empty() {
        path.parent()?.file_name()?.to_str()?.to_string()
    } else {
        fields.name
    };
    Some(Skill {
        name,
        description: fields.description,
        path: path.to_path_buf(),
        body: body.to_string(),
        triggers: frontmatter::triggers(front),
        hidden: fields.disable_model_invocation,
    })
}
