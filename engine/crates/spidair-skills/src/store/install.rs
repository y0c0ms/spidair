//! Installing a shop skill: a copy of its folder into the user skills folder, with a provenance file. Nothing from the
//! folder runs: the bytes are copied, and git only ever cloned the repository ([`super::refresh`]).

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::json;

use super::{ShopSkill, source_named};

/// The provenance file written beside the skill's files.
pub const PROVENANCE: &str = "PROVENANCE.json";
/// Files in one skill folder at most (the Node discover limit, `extensions/discover/install/files.ts`).
pub const MAX_FILES: usize = 40;
/// Bytes in one skill folder at most (the same limit).
pub const MAX_BYTES: u64 = 500 * 1024;

/// Copies `skill` from its clone into `user_dir/<name>/` and returns that folder. `head` is the clone's `HEAD`: the
/// install refuses when it is not the commit the entry was indexed at. `now` is the ISO time for the provenance file.
///
/// # Errors
/// The source is not one the shop reads, the path is not a plain folder path inside the clone (a link that leads out of
/// the clone counts), the name is not a plain folder name, the skill is already installed, the index is older than the
/// clone, the folder holds a link or another non-regular file, it is over the limits, or a file cannot be copied.
/// Nothing is left behind in `user_dir` when the copy fails.
pub fn install(skill: &ShopSkill, clone: &Path, head: &str, user_dir: &Path, now: &str) -> Result<PathBuf, String> {
    if source_named(&skill.source).is_none() {
        return Err(format!("{} is not a source the shop reads", skill.source));
    }
    if !plain_relative(&skill.path) {
        return Err(format!("\"{}\" is not a folder path of a repository", skill.path));
    }
    if !valid_name(&skill.name) {
        return Err(format!(
            "\"{}\" is not a folder name the loader can use (a-z, 0-9, -)",
            skill.name
        ));
    }
    if head != skill.commit {
        return Err("the index is older than the clone: refresh the index (ctrl+r) first".to_owned());
    }
    let target = user_dir.join(&skill.name);
    if target.exists() {
        return Err(format!("already installed: {}", target.display()));
    }
    let src = contained_folder(clone, &skill.path)?;
    let files = folder_files(&src)?;
    if !src.join("SKILL.md").is_file() {
        return Err(format!("{} has no SKILL.md", skill.path));
    }
    let stage = user_dir.join(format!(".{}.installing-{}", skill.name, std::process::id()));
    let copied = copy_all(&src, &files, &stage).and_then(|()| {
        let provenance = json!({
            "schema": 1,
            "source": skill.source,
            "path": skill.path,
            "commit": skill.commit,
            "license": skill.license,
            "installed": now,
        });
        fs::write(stage.join(PROVENANCE), format!("{provenance:#}\n")).map_err(|e| e.to_string())
    });
    if let Err(why) = copied {
        let _ = fs::remove_dir_all(&stage);
        return Err(why);
    }
    fs::rename(&stage, &target).map_err(|e| {
        let _ = fs::remove_dir_all(&stage);
        e.to_string()
    })?;
    Ok(target)
}

/// A relative path of normal components only: no `..`, no root, no drive, no backslash.
fn plain_relative(path: &str) -> bool {
    !path.is_empty() && !path.contains('\\') && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The folder at `path` in `clone`, resolved through its links. It must lie inside the clone: a link in the repository
/// cannot name a folder outside it.
fn contained_folder(clone: &Path, path: &str) -> Result<PathBuf, String> {
    let clone_real = fs::canonicalize(clone).map_err(|e| e.to_string())?;
    let src = fs::canonicalize(clone.join(path)).map_err(|_| format!("{path} is not in the clone"))?;
    if src.starts_with(&clone_real) {
        Ok(src)
    } else {
        Err(format!("{path} is outside the clone: refused"))
    }
}

/// A folder name the loader and the user can both use: lowercase letters, digits and hyphens.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The regular files under `dir`, relative to it, with the limits applied. A link or a non-regular file is refused.
fn folder_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let meta = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    let mut out = Vec::new();
    let mut bytes = 0u64;
    walk(dir, Path::new(""), &mut out, &mut bytes)?;
    if out.len() > MAX_FILES {
        return Err(format!(
            "{} files: more than the {MAX_FILES} the shop installs",
            out.len()
        ));
    }
    if bytes > MAX_BYTES {
        return Err(format!(
            "{bytes} bytes: more than the {} KB the shop installs",
            MAX_BYTES / 1024
        ));
    }
    Ok(out)
}

fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>, bytes: &mut u64) -> Result<(), String> {
    let dir = root.join(rel);
    let entries = fs::read_dir(&dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let child = rel.join(entry.file_name());
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err(format!("{} is a link: refused", child.display()));
        } else if meta.is_dir() {
            walk(root, &child, out, bytes)?;
        } else if meta.is_file() {
            *bytes += meta.len();
            out.push(child);
            if out.len() > MAX_FILES {
                return Err(format!("more than {MAX_FILES} files in the folder: refused"));
            }
        } else {
            return Err(format!("{} is not a regular file: refused", child.display()));
        }
    }
    Ok(())
}

fn copy_all(src: &Path, files: &[PathBuf], stage: &Path) -> Result<(), String> {
    fs::create_dir_all(stage).map_err(|e| e.to_string())?;
    for rel in files {
        let to = stage.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::copy(src.join(rel), &to).map_err(|e| format!("{}: {e}", rel.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKILL: &str = "---\nname: pdf\ndescription: Read and write PDF files.\n---\nBody.\n";

    fn entry(commit: &str) -> ShopSkill {
        ShopSkill {
            source: "anthropics/skills".into(),
            commit: commit.into(),
            path: "skills/pdf".into(),
            name: "pdf".into(),
            description: "Read and write PDF files.".into(),
            license: "Apache-2.0".into(),
            files: vec!["SKILL.md".into(), "scripts/extract.py".into()],
        }
    }

    /// A clone with `skills/pdf/SKILL.md` and a script; returns (clone, user dir).
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path().join("clone");
        fs::create_dir_all(clone.join("skills/pdf/scripts")).expect("mkdir");
        fs::write(clone.join("skills/pdf/SKILL.md"), SKILL).expect("write");
        fs::write(clone.join("skills/pdf/scripts/extract.py"), "print('text')\n").expect("write");
        let user = dir.path().join("user");
        fs::create_dir_all(&user).expect("mkdir");
        (dir, clone, user)
    }

    #[test]
    fn install_writes_the_skill_and_its_provenance_and_refuses_a_second_copy() {
        let (_dir, clone, user) = fixture();
        let target = install(&entry("c0ffee"), &clone, "c0ffee", &user, "2026-12-21T10:00:00Z").expect("installs");
        assert_eq!(target, user.join("pdf"));
        assert_eq!(fs::read_to_string(target.join("SKILL.md")).expect("skill"), SKILL);
        assert!(target.join("scripts/extract.py").is_file(), "files keep their folders");
        let provenance = fs::read_to_string(target.join(PROVENANCE)).expect("provenance");
        assert!(provenance.contains("\"commit\": \"c0ffee\"") && provenance.contains("anthropics/skills"));
        assert!(
            install(&entry("c0ffee"), &clone, "c0ffee", &user, "now").is_err(),
            "not replaced"
        );
        assert!(
            fs::read_dir(&user)
                .expect("list")
                .all(|e| !e.expect("e").file_name().to_string_lossy().starts_with('.')),
            "no staging folder is left"
        );
    }

    #[test]
    fn install_refuses_a_stale_index_a_bad_name_and_a_link() {
        let (_dir, clone, user) = fixture();
        let stale = install(&entry("old"), &clone, "new", &user, "now").expect_err("stale");
        assert!(stale.contains("refresh"), "{stale}");
        let mut bad = entry("c0ffee");
        bad.name = "../escape".into();
        assert!(install(&bad, &clone, "c0ffee", &user, "now").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", clone.join("skills/pdf/link")).expect("link");
            let refused = install(&entry("c0ffee"), &clone, "c0ffee", &user, "now").expect_err("link");
            assert!(refused.contains("link"), "{refused}");
            assert!(!user.join("pdf").exists(), "nothing is installed");
        }
    }

    #[test]
    fn install_refuses_a_path_outside_the_clone_and_an_unknown_source() {
        let (dir, clone, user) = fixture();
        fs::create_dir_all(dir.path().join("outside/pdf")).expect("mkdir");
        fs::write(dir.path().join("outside/pdf/SKILL.md"), SKILL).expect("write");
        let mut up = entry("c0ffee");
        up.path = "../outside/pdf".into();
        let why = install(&up, &clone, "c0ffee", &user, "now").expect_err("a parent path");
        assert!(why.contains("not a folder path"), "{why}");
        let mut absolute = entry("c0ffee");
        absolute.path = dir.path().join("outside/pdf").display().to_string();
        assert!(
            install(&absolute, &clone, "c0ffee", &user, "now").is_err(),
            "an absolute path"
        );
        let mut stranger = entry("c0ffee");
        stranger.source = "evil/repo".into();
        let why = install(&stranger, &clone, "c0ffee", &user, "now").expect_err("a source not in the list");
        assert!(why.contains("not a source"), "{why}");
        assert!(!user.join("pdf").exists(), "nothing is installed");
    }

    #[cfg(unix)]
    #[test]
    fn install_refuses_a_skill_whose_ancestor_is_a_link_out_of_the_clone() {
        let (dir, clone, user) = fixture();
        let outside = dir.path().join("outside");
        fs::create_dir_all(outside.join("pdf")).expect("mkdir");
        fs::write(outside.join("pdf/SKILL.md"), SKILL).expect("write");
        fs::rename(clone.join("skills"), dir.path().join("moved")).expect("move");
        std::os::unix::fs::symlink(&outside, clone.join("skills")).expect("link");
        let why = install(&entry("c0ffee"), &clone, "c0ffee", &user, "now").expect_err("the link leads out");
        assert!(why.contains("outside the clone"), "{why}");
        assert!(!user.join("pdf").exists(), "no file of the outside folder is copied");
    }

    #[test]
    fn install_refuses_a_folder_over_the_file_limit() {
        let (_dir, clone, user) = fixture();
        for i in 0..MAX_FILES {
            fs::write(clone.join(format!("skills/pdf/f{i}.txt")), "x").expect("write");
        }
        let over = install(&entry("c0ffee"), &clone, "c0ffee", &user, "now").expect_err("over");
        assert!(over.contains("files"), "{over}");
    }

    #[test]
    fn names_are_plain_folder_names() {
        assert!(valid_name("pdf") && valid_name("doc-coauthoring") && valid_name("a1"));
        assert!(!valid_name("") && !valid_name("PDF") && !valid_name("-x") && !valid_name("a/b") && !valid_name("a.b"));
        assert!(plain_relative("skills/pdf") && !plain_relative("") && !plain_relative("skills/../x"));
        assert!(!plain_relative("skills\\pdf") && !plain_relative("/abs/pdf"));
    }
}
