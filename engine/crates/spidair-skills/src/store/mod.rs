//! The skill shop: the public repositories it searches, the index of their skills, and the refresh that fetches them.
//!
//! The index is a cache on disk under the agent dir (`skills-store/`): one shallow clone per repository and `index.json`.
//! Nothing fetches on its own; [`refresh`] runs when the user asks. Git only clones and fetches; no file of a repository
//! is run here or at install (see [`install`]). Every git run has a deadline ([`GIT_DEADLINE`]) and a low-speed limit, so
//! a stalled connection is a failed source, not a hang.

pub mod install;

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::load::load_within;

/// One public repository the shop reads. `roots` are the folders (relative to the repository) that hold skill folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    /// `owner/name` on GitHub.
    pub repo: &'static str,
    /// The folders searched for `SKILL.md` folders.
    pub roots: &'static [&'static str],
}

/// The repositories the shop reads, checked on 2026-12-21 (see `docs/engine/design/skills-manager.md` §2). `ComposioHQ`
/// and travisvn's awesome lists are left out: they link to skills and carry no licence.
pub const SOURCES: &[Source] = &[
    Source {
        repo: "anthropics/skills",
        roots: &["skills"],
    },
    Source {
        repo: "openai/skills",
        roots: &["skills/.curated", "skills/.system"],
    },
    Source {
        repo: "obra/superpowers",
        roots: &["skills"],
    },
    Source {
        repo: "mattpocock/skills",
        roots: &["skills"],
    },
    Source {
        repo: "addyosmani/agent-skills",
        roots: &["skills"],
    },
    Source {
        repo: "vercel-labs/agent-skills",
        roots: &["skills"],
    },
];

/// The source with this repository name, if the shop reads it.
#[must_use]
pub fn source_named(repo: &str) -> Option<&'static Source> {
    SOURCES.iter().find(|s| s.repo == repo)
}

/// The store folder's name in the agent dir.
pub const STORE_DIR: &str = "skills-store";
const INDEX_FILE: &str = "index.json";
/// How long one git run may take before it is killed.
pub const GIT_DEADLINE: Duration = Duration::from_secs(180);
/// The licence files a skill folder or its repository may carry, in the order they are looked for.
const LICENCE_FILES: &[&str] = &[
    "LICENSE",
    "LICENSE.txt",
    "LICENSE.md",
    "LICENCE",
    "LICENCE.txt",
    "LICENCE.md",
];
/// Bytes of a licence file that are read: the name it gives is in its first part.
const LICENCE_HEAD_BYTES: u64 = 4096;

/// One skill of the index: the folder that holds its `SKILL.md`, at `commit` of `source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShopSkill {
    /// The repository, `owner/name`.
    pub source: String,
    /// The commit the entry was read at (the clone's `HEAD` when it was indexed).
    pub commit: String,
    /// The skill folder, relative to the repository (`skills/pdf`).
    pub path: String,
    /// The skill's name (frontmatter `name`, else the folder name).
    pub name: String,
    /// The frontmatter description.
    pub description: String,
    /// What the skill's licence file says (see [`licence_of`]); empty when neither the skill folder nor the repository
    /// has a licence file.
    pub license: String,
    /// The regular files of the skill folder, relative to it, sorted (`SKILL.md`, `scripts/extract.py`).
    pub files: Vec<String>,
}

impl ShopSkill {
    /// The entry's identity: the repository and the folder.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}#{}", self.source, self.path)
    }
}

/// The index: when it was fetched (an ISO time, empty when no refresh has fetched a source) and its skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    /// When the last refresh that fetched a source ran (ISO 8601), empty when none has.
    pub fetched: String,
    /// The skills, in source order.
    pub skills: Vec<ShopSkill>,
}

/// The store folder of an agent dir.
#[must_use]
pub fn store_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join(STORE_DIR)
}

/// The clone of a repository inside the store: `owner__name`, so one folder per repository.
#[must_use]
pub fn clone_dir(store: &Path, repo: &str) -> PathBuf {
    store.join("repos").join(repo.replace('/', "__"))
}

/// Reads `index.json`. A missing file is the empty index; an invalid one is an error with its reason.
///
/// # Errors
/// The file exists and cannot be read or is not an index.
pub fn read_index(store: &Path) -> Result<Index, String> {
    let text = match fs::read_to_string(store.join(INDEX_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Index::default()),
        Err(e) => return Err(e.to_string()),
    };
    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let fetched = value
        .get("fetched")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let skills = value
        .get("skills")
        .and_then(Value::as_array)
        .ok_or("no \"skills\" list")?
        .iter()
        .map(parse_entry)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Index { fetched, skills })
}

fn parse_entry(value: &Value) -> Result<ShopSkill, String> {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(clean)
            .ok_or_else(|| format!("an entry has no \"{key}\""))
    };
    let files = value
        .get("files")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(clean).collect())
        .unwrap_or_default();
    Ok(ShopSkill {
        source: text("source")?,
        commit: text("commit")?,
        path: text("path")?,
        name: text("name")?,
        description: text("description")?,
        license: text("license")?,
        files,
    })
}

/// Writes `index.json` atomically (a temp file in the same folder, then a rename).
///
/// # Errors
/// The folder or the file cannot be written.
pub fn write_index(store: &Path, index: &Index) -> io::Result<()> {
    let skills: Vec<Value> = index
        .skills
        .iter()
        .map(|s| {
            json!({
                "source": s.source, "commit": s.commit, "path": s.path,
                "name": s.name, "description": s.description, "license": s.license,
                "files": s.files,
            })
        })
        .collect();
    let text = serde_json::to_string_pretty(&json!({ "schema": 1, "fetched": index.fetched, "skills": skills }))
        .map_err(|e| io::Error::other(e.to_string()))?;
    fs::create_dir_all(store)?;
    let path = store.join(INDEX_FILE);
    let tmp = crate::temp_path(&path);
    fs::write(&tmp, format!("{text}\n"))?;
    fs::rename(&tmp, path)
}

/// Remote text without its control characters: a repository's name, description or licence line is shown in the
/// terminal, and an escape sequence in it would reach the terminal.
#[must_use]
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// The skills of one clone, read at `commit`: every `SKILL.md` folder under the source's roots that lies inside the
/// clone (a folder that links out of it is left out).
#[must_use]
pub fn skills_in_clone(source: &Source, clone: &Path, commit: &str) -> Vec<ShopSkill> {
    let Ok(clone_real) = fs::canonicalize(clone) else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = source.roots.iter().map(|root| clone.join(root)).collect();
    load_within(&dirs, Some(&clone_real))
        .into_iter()
        .filter(|skill| skill.path.file_name().is_some_and(|f| f == "SKILL.md"))
        .filter_map(|skill| {
            let folder = skill.path.parent()?;
            let path = folder.strip_prefix(clone).ok()?;
            Some(ShopSkill {
                source: source.repo.to_owned(),
                commit: commit.to_owned(),
                path: path.to_string_lossy().replace('\\', "/"),
                name: clean(&skill.name),
                description: clean(&skill.description),
                license: licence_of(folder, clone),
                files: file_list(folder),
            })
        })
        .collect()
}

/// The licence of a skill: the licence file of its folder, else the `license` its SKILL.md frontmatter names, else the
/// repository's licence file (`clone`'s root). Empty when none of them has one.
#[must_use]
pub fn licence_of(folder: &Path, clone: &Path) -> String {
    licence_file(folder)
        .or_else(|| declared_licence(folder))
        .or_else(|| licence_file(clone))
        .unwrap_or_default()
}

/// What the licence file of `dir` names. The names of [`LICENCE_FILES`] are matched without case: `LICENSE.TXT` is one.
fn licence_file(dir: &Path) -> Option<String> {
    let names: Vec<OsString> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| Some(e.ok()?.file_name()))
        .collect();
    LICENCE_FILES
        .iter()
        .find_map(|wanted| {
            let name = names
                .iter()
                .find(|n| n.to_string_lossy().eq_ignore_ascii_case(wanted))?;
            read_head(&dir.join(name))
        })
        .map(|text| summarise_licence(&text))
}

/// The `license` of the SKILL.md frontmatter in `folder`, cleaned and shortened as a licence file's first line is.
fn declared_licence(folder: &Path) -> Option<String> {
    let text = read_head(&folder.join("SKILL.md"))?;
    let named = crate::frontmatter::licence(crate::frontmatter::split(&text).0?)?;
    let named: String = clean(named.trim()).chars().take(60).collect();
    (!named.is_empty()).then_some(named)
}

/// The licence a licence file names: its SPDX-style name when it is a licence the shop knows, else its first line.
fn summarise_licence(text: &str) -> String {
    let lower = text.to_lowercase();
    if lower.contains("apache license") && lower.contains("version 2.0") {
        return "Apache-2.0".to_owned();
    }
    // The name only as a title line: "permit licensees" holds the same letters.
    let titled_mit = lower
        .lines()
        .map(str::trim)
        .any(|line| line.starts_with("mit license") || line.starts_with("the mit license"));
    if titled_mit || lower.contains("permission is hereby granted, free of charge") {
        return "MIT".to_owned();
    }
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let first: String = clean(first).chars().take(60).collect();
    if first.is_empty() {
        "licence file, no text".to_owned()
    } else {
        first
    }
}

/// The first bytes of a regular file (a link is not followed out of the clone). None when there is no such file.
fn read_head(path: &Path) -> Option<String> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(LICENCE_HEAD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The regular files under `dir`, relative to it with `/` separators, sorted. Links and other non-regular entries are
/// left out (install refuses a folder that has one).
#[must_use]
pub fn file_list(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_files(dir, Path::new(""), &mut out);
    out.sort();
    out
}

fn collect_files(root: &Path, rel: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(root.join(rel)) else {
        return;
    };
    for entry in entries.flatten() {
        let child = rel.join(entry.file_name());
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.is_dir() {
            collect_files(root, &child, out);
        } else if meta.is_file() {
            out.push(clean(&child.to_string_lossy().replace('\\', "/")));
        }
    }
}

/// The result of a refresh: the repositories that failed, with the reason. A failed repository keeps its old entries.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Refresh {
    /// `owner/name` and the reason, for each repository that could not be fetched.
    pub failed: Vec<(String, String)>,
}

/// Fetches every source into the store (a shallow clone, or a fetch of the default branch), indexes it and writes the
/// index. `now` is the ISO time the index is stamped with; it is stamped only when a source was fetched.
///
/// # Errors
/// The index cannot be written. A failed repository is reported in the result instead.
pub fn refresh(store: &Path, sources: &[Source], now: &str) -> io::Result<Refresh> {
    refresh_from(store, sources, now, &|repo| format!("https://github.com/{repo}.git"))
}

/// [`refresh`] with each repository's URL given by `url_of`.
///
/// # Errors
/// The index cannot be written.
pub fn refresh_from(
    store: &Path,
    sources: &[Source],
    now: &str,
    url_of: &dyn Fn(&str) -> String,
) -> io::Result<Refresh> {
    let old = read_index(store).unwrap_or_default();
    let mut report = Refresh::default();
    let mut skills = Vec::new();
    let mut fetched_any = false;
    for source in sources {
        let clone = clone_dir(store, source.repo);
        match fetch(&url_of(source.repo), &clone).and_then(|()| head_commit(&clone)) {
            Ok(commit) => {
                fetched_any = true;
                skills.extend(skills_in_clone(source, &clone, &commit));
            }
            Err(why) => {
                report.failed.push((source.repo.to_owned(), why));
                skills.extend(old.skills.iter().filter(|s| s.source == source.repo).cloned());
            }
        }
    }
    let fetched = if fetched_any { now.to_owned() } else { old.fetched };
    write_index(store, &Index { fetched, skills })?;
    Ok(report)
}

/// Brings the clone of `url` into `clone`: a fetch of the default branch when `clone` is a working clone, else a fresh
/// shallow clone. A folder that is not a working clone (an interrupted clone's leftover) is removed first. `clone` is
/// always a folder of the store (see [`clone_dir`]).
fn fetch(url: &str, clone: &Path) -> Result<(), String> {
    let pin = pin_of(url);
    if clone.join(".git").is_dir() && head_commit(clone).is_ok() {
        drop_stale_locks(&clone.join(".git"));
        git(&pinned(&pin, &["fetch", "--depth", "1", "origin", "HEAD"]), Some(clone))?;
        return git(&["reset", "--hard", "FETCH_HEAD"], Some(clone)).map(drop);
    }
    if clone.exists() {
        fs::remove_dir_all(clone).map_err(|e| format!("cannot clear {}: {e}", clone.display()))?;
    }
    if let Some(parent) = clone.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let dest = clone.to_string_lossy().into_owned();
    git(
        &pinned(
            &pin,
            &[
                "clone",
                "--depth",
                "1",
                "--single-branch",
                "--no-tags",
                "--template=",
                "--",
                url,
                &dest,
            ],
        ),
        None,
    )
    .map(drop)
}

/// Removes the lock files that a killed git left in `git_dir`: `shallow.lock` stops every later fetch, `index.lock` and
/// `HEAD.lock` the reset. Only a lock as old as [`GIT_DEADLINE`] goes: no run of the shop lives longer, so none holds it.
fn drop_stale_locks(git_dir: &Path) {
    let Ok(entries) = fs::read_dir(git_dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let age = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let stale = age
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age >= GIT_DEADLINE);
        if stale && path.extension().is_some_and(|e| e == "lock") {
            // A lock that cannot be removed shows itself in git's own error.
            let _ = fs::remove_file(path);
        }
    }
}

/// The setting that maps `url` to itself. git takes the longest `insteadOf` match, so a user's rule that rewrites https
/// to ssh (`url."git@github.com:".insteadOf`, which the shop does not allow) leaves the shop's own address alone. The
/// user's other settings (a proxy) still apply.
fn pin_of(url: &str) -> String {
    format!("url.{url}.insteadOf={url}")
}

/// `args` with the setting `pin` (see [`pin_of`]) in front.
fn pinned<'a>(pin: &'a str, args: &[&'a str]) -> Vec<&'a str> {
    let mut out = vec!["-c", pin];
    out.extend_from_slice(args);
    out
}

/// Variables with which git takes another repository than the clone (git sets them for hooks and aliases).
const GIT_ENV: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
];

/// The git command of the shop: no prompts, no LFS downloads, https only, and a transfer that falls below 1 KB/s for 30
/// seconds fails. In a clone (`cwd`) git is told which repository that is: when it searched for one itself, a clone with a
/// broken `.git` inside a repository of the user (dotfiles) made it reset that one.
fn git_command(args: &[&str], cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    for var in GIT_ENV {
        cmd.env_remove(var);
    }
    if let Some(dir) = cwd {
        let mut git_dir = OsString::from("--git-dir=");
        git_dir.push(dir.join(".git"));
        let mut work_tree = OsString::from("--work-tree=");
        work_tree.push(dir);
        cmd.current_dir(dir).args([git_dir, work_tree]);
    }
    cmd.args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=30"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_ALLOW_PROTOCOL", "https");
    cmd
}

/// Runs git with the shop's settings under [`GIT_DEADLINE`]. Returns stdout.
fn git(args: &[&str], cwd: Option<&Path>) -> Result<String, String> {
    run_with_deadline(git_command(args, cwd), GIT_DEADLINE)
}

/// Runs `cmd` and returns its stdout; a failed run gives its stderr. A run still going after `deadline` is killed and
/// fails with `timed out`.
fn run_with_deadline(mut cmd: Command, deadline: Duration) -> Result<String, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("git: {e}"))?;
    let stdout = child.stdout.take().map(read_in_thread);
    let stderr = child.stderr.take().map(read_in_thread);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {}s", deadline.as_secs()));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let out = stdout.map(join_reader).unwrap_or_default();
    let err = stderr.map(join_reader).unwrap_or_default();
    if status.success() {
        Ok(String::from_utf8_lossy(&out).into_owned())
    } else {
        Err(String::from_utf8_lossy(&err).trim().to_owned())
    }
}

fn read_in_thread<R: Read + Send + 'static>(mut pipe: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}

fn join_reader(handle: thread::JoinHandle<Vec<u8>>) -> Vec<u8> {
    handle.join().unwrap_or_default()
}

/// The commit a clone's `HEAD` points at.
///
/// # Errors
/// The folder is not a git clone, or git cannot say.
pub fn head_commit(clone: &Path) -> Result<String, String> {
    git(&["rev-parse", "HEAD"], Some(clone)).map(|c| c.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    const PDF: &str = "---\nname: pdf\ndescription: Read and write PDF files.\n---\nBody.\n";

    fn source(roots: &'static [&'static str]) -> Source {
        Source {
            repo: "owner/repo",
            roots,
        }
    }

    #[test]
    fn the_index_round_trips_through_its_file() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let index = Index {
            fetched: "2026-12-21T10:00:00Z".into(),
            skills: vec![ShopSkill {
                source: "obra/superpowers".into(),
                commit: "abc".into(),
                path: "skills/tdd".into(),
                name: "tdd".into(),
                description: "Test first.".into(),
                license: "MIT".into(),
                files: vec!["SKILL.md".into(), "scripts/run.sh".into()],
            }],
        };
        write_index(dir.path(), &index).expect("write");
        assert_eq!(read_index(dir.path()).expect("read"), index);
        assert_eq!(read_index(&dir.path().join("none")).expect("missing"), Index::default());
        fs::write(dir.path().join(INDEX_FILE), "{\"fetched\": \"x\"}").expect("write");
        assert!(read_index(dir.path()).is_err(), "no skills list is an invalid index");
    }

    #[test]
    fn skills_are_the_skill_folders_under_the_roots_with_their_folder_path() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path();
        fs::create_dir_all(clone.join("skills/engineering/pdf")).expect("mkdir");
        fs::write(clone.join("skills/engineering/pdf/SKILL.md"), PDF).expect("write");
        fs::write(clone.join("skills/README.md"), "---\ndescription: Not a skill.\n---\n").expect("write");
        fs::create_dir_all(clone.join("other/x")).expect("mkdir");
        fs::write(clone.join("other/x/SKILL.md"), PDF).expect("write");
        let found = skills_in_clone(&source(&["skills"]), clone, "c0ffee");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].path, "skills/engineering/pdf");
        assert_eq!(found[0].id(), "owner/repo#skills/engineering/pdf");
        assert_eq!(found[0].name, "pdf");
        assert_eq!(found[0].commit, "c0ffee");
    }

    #[test]
    fn the_shop_lists_the_sources_it_reads_with_their_roots() {
        assert_eq!(SOURCES.len(), 6);
        assert!(SOURCES.iter().all(|s| s.repo.contains('/') && !s.roots.is_empty()));
        assert!(
            SOURCES
                .iter()
                .any(|s| s.repo == "openai/skills" && s.roots.contains(&"skills/.curated"))
        );
        assert!(source_named("anthropics/skills").is_some() && source_named("evil/repo").is_none());
        assert_eq!(
            clone_dir(Path::new("/st"), "anthropics/skills"),
            Path::new("/st/repos/anthropics__skills")
        );
    }

    #[test]
    fn a_skill_folder_that_links_out_of_the_clone_is_left_out() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path().join("clone");
        let outside = dir.path().join("outside");
        fs::create_dir_all(clone.join("skills")).expect("mkdir");
        fs::create_dir_all(outside.join("x")).expect("mkdir");
        fs::write(outside.join("x/SKILL.md"), PDF).expect("write");
        fs::create_dir_all(clone.join("skills/own")).expect("mkdir");
        fs::write(
            clone.join("skills/own/SKILL.md"),
            "---\nname: own\ndescription: Inside.\n---\n",
        )
        .expect("write");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, clone.join("skills/linked")).expect("link");
        let found = skills_in_clone(&source(&["skills"]), &clone, "c0ffee");
        let paths: Vec<&str> = found.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["skills/own"], "a link out of the clone is not indexed");
    }

    /// The walk itself stays inside: an outside skill met first would take the name of a real one.
    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_clone_is_not_walked_so_it_hides_no_skill_of_the_repository() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path().join("clone");
        let outside = dir.path().join("outside");
        for skill in [outside.join("x"), clone.join("skills/pdf")] {
            fs::create_dir_all(&skill).expect("mkdir");
            fs::write(skill.join("SKILL.md"), PDF).expect("write");
        }
        std::os::unix::fs::symlink(&outside, clone.join("skills/a")).expect("link");
        let found = skills_in_clone(&source(&["skills"]), &clone, "c0ffee");
        let paths: Vec<&str> = found.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["skills/pdf"]);
    }

    #[test]
    fn each_skill_reads_its_own_licence_then_the_repository_and_none_is_empty() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path();
        fs::write(clone.join("LICENSE"), "MIT License\n\nCopyright (c) 2026\n").expect("write");
        fs::create_dir_all(clone.join("skills/docx")).expect("mkdir");
        fs::write(
            clone.join("skills/docx/SKILL.md"),
            "---\nname: docx\ndescription: Word.\n---\n",
        )
        .expect("write");
        fs::write(
            clone.join("skills/docx/LICENSE.txt"),
            "Use of these materials is governed by a proprietary licence.\n",
        )
        .expect("write");
        fs::create_dir_all(clone.join("skills/tdd")).expect("mkdir");
        fs::write(
            clone.join("skills/tdd/SKILL.md"),
            "---\nname: tdd\ndescription: Test.\n---\n",
        )
        .expect("write");
        fs::create_dir_all(clone.join("skills/bare")).expect("mkdir");
        fs::write(
            clone.join("skills/bare/SKILL.md"),
            "---\nname: bare\ndescription: Bare.\n---\n",
        )
        .expect("write");
        let repo_only = source(&["skills"]);
        let found = skills_in_clone(&repo_only, clone, "c0ffee");
        let licence = |name: &str| found.iter().find(|s| s.name == name).map(|s| s.license.clone());
        assert_eq!(
            licence("docx").as_deref(),
            Some("Use of these materials is governed by a proprietary licence.")
        );
        assert_eq!(licence("tdd").as_deref(), Some("MIT"), "the repository's licence");
        assert_eq!(licence("bare").as_deref(), Some("MIT"));
        fs::remove_file(clone.join("LICENSE")).expect("rm");
        let found = skills_in_clone(&repo_only, clone, "c0ffee");
        assert_eq!(
            found.iter().find(|s| s.name == "bare").map(|s| s.license.as_str()),
            Some("")
        );
    }

    #[test]
    fn a_licence_is_found_without_case_from_the_frontmatter_and_mit_only_by_its_title() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path();
        fs::write(clone.join("LICENSE"), "Apache License\nVersion 2.0, January 2004\n").expect("write");
        let skill = |name: &str, front: &str| {
            fs::create_dir_all(clone.join("skills").join(name)).expect("mkdir");
            fs::write(
                clone.join("skills").join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: D.\n{front}---\n"),
            )
            .expect("write");
        };
        skill("figma", "");
        fs::write(
            clone.join("skills/figma/LICENSE.TXT"),
            "Use of these Figma skills is governed by Figma.\n",
        )
        .expect("write");
        skill("vercel", "license: MIT\n");
        skill("closed", "");
        fs::write(
            clone.join("skills/closed/LICENSE"),
            "Proprietary.\nThis does not permit licensees to redistribute.\n",
        )
        .expect("write");
        skill("titled", "");
        fs::write(
            clone.join("skills/titled/LICENSE"),
            "The MIT License (MIT)\n\nCopyright (c) 2026\n",
        )
        .expect("write");
        skill("plain", "");
        skill("blank", "license: \"\"\n");
        let found = skills_in_clone(&source(&["skills"]), clone, "c0ffee");
        let licence = |name: &str| found.iter().find(|s| s.name == name).map(|s| s.license.clone());
        assert_eq!(
            licence("figma").as_deref(),
            Some("Use of these Figma skills is governed by Figma.")
        );
        assert_eq!(
            licence("vercel").as_deref(),
            Some("MIT"),
            "the frontmatter before the repository"
        );
        assert_eq!(licence("closed").as_deref(), Some("Proprietary."));
        assert_eq!(licence("titled").as_deref(), Some("MIT"));
        assert_eq!(
            licence("plain").as_deref(),
            Some("Apache-2.0"),
            "the repository's licence"
        );
        assert_eq!(
            licence("blank").as_deref(),
            Some("Apache-2.0"),
            "an empty field names nothing"
        );
    }

    #[test]
    fn a_skill_lists_its_files_and_remote_text_loses_its_control_characters() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path();
        fs::create_dir_all(clone.join("skills/pdf/scripts")).expect("mkdir");
        fs::write(clone.join("skills/pdf/scripts/extract.py"), "print(1)\n").expect("write");
        fs::write(
            clone.join("skills/pdf/SKILL.md"),
            "---\nname: pdf\ndescription: \"Read \u{1b}]52;c;aGk=\u{7} PDF.\"\n---\n",
        )
        .expect("write");
        let found = skills_in_clone(&source(&["skills"]), clone, "c0ffee");
        assert_eq!(found[0].files, ["SKILL.md", "scripts/extract.py"]);
        assert!(
            !found[0].description.chars().any(char::is_control),
            "{:?}",
            found[0].description
        );
        assert!(found[0].description.starts_with("Read "));
    }

    #[test]
    fn git_runs_with_the_low_speed_limits_and_no_prompt() {
        let cmd = git_command(&["fetch"], None);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&"http.lowSpeedLimit=1000".to_owned()), "{args:?}");
        assert!(args.contains(&"http.lowSpeedTime=30".to_owned()), "{args:?}");
        assert_eq!(args.last().map(String::as_str), Some("fetch"));
    }

    #[test]
    fn a_users_insteadof_rule_to_ssh_does_not_take_the_shops_address() {
        let url = "https://example.invalid/skills";
        let pin = pin_of(url);
        // The user's rule, as `~/.gitconfig` would give it, with the shop's own setting in front.
        let users = "url.ssh://git@example.invalid/.insteadOf=https://example.invalid/";
        let why = run_with_deadline(
            git_command(&pinned(&pin, &["-c", users, "ls-remote", url]), None),
            GIT_DEADLINE,
        )
        .expect_err("example.invalid has no server");
        // git got as far as asking for the host, so the address stayed https.
        assert!(why.contains("https://example.invalid/skills"), "{why}");
        let unpinned =
            run_with_deadline(git_command(&["-c", users, "ls-remote", url], None), GIT_DEADLINE).expect_err("refused");
        assert!(unpinned.contains("transport 'ssh' not allowed"), "{unpinned}");
    }

    #[cfg(unix)]
    #[test]
    fn a_git_run_past_its_deadline_is_killed_and_fails() {
        let started = Instant::now();
        let mut stall = Command::new("sleep");
        stall.arg("30");
        let why = run_with_deadline(stall, Duration::from_millis(200)).expect_err("killed");
        assert!(why.contains("timed out"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(20), "killed at the deadline");
        let mut echo = Command::new("sh");
        echo.args(["-c", "printf ok"]);
        assert_eq!(run_with_deadline(echo, Duration::from_secs(20)).as_deref(), Ok("ok"));
    }

    #[test]
    fn a_partial_clone_is_removed_before_the_fresh_clone_is_tried() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let store = dir.path().join("store");
        let leftover = clone_dir(&store, "owner/repo");
        fs::create_dir_all(leftover.join(".git")).expect("mkdir");
        fs::write(leftover.join("half-written"), "x").expect("write");
        let report =
            refresh_from(&store, &[source(&["skills"])], "now", &|_| "/nonexistent/repo".into()).expect("refresh");
        assert_eq!(report.failed.len(), 1, "the clone fails, the source is reported");
        assert!(
            !leftover.join("half-written").exists(),
            "the partial clone was removed, not cloned into"
        );
    }

    /// The store lies in a repository of the user (dotfiles), and a clone in it has a `.git` that is no repository: the refresh
    /// fetched into the user's repository and reset it.
    #[test]
    fn a_broken_clone_does_not_make_a_refresh_touch_the_repository_around_it() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let outer = dir.path();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .current_dir(outer)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output();
            String::from_utf8(out.expect("git").stdout).expect("utf-8")
        };
        run(&["init", "-q"]);
        fs::write(outer.join("mine"), "committed").expect("write");
        run(&["add", "mine"]);
        run(&["commit", "-q", "-m", "mine"]);
        let head = run(&["rev-parse", "HEAD"]);
        assert_eq!(head.trim().len(), 40, "{head}");
        let leftover = clone_dir(&outer.join("store"), "owner/repo");
        fs::create_dir_all(leftover.join(".git")).expect("mkdir");
        assert!(
            head_commit(&leftover).is_err(),
            "the commit of the repository around it is not the clone's"
        );
        let set: Vec<_> = git_command(&["reset"], Some(&leftover))
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.is_some()))
            .collect();
        for var in GIT_ENV {
            assert!(set.contains(&(var.into(), false)), "{var} is not passed on");
        }
        refresh_from(&outer.join("store"), &[source(&["skills"])], "now", &|_| {
            "/nonexistent/repo".into()
        })
        .expect("refresh");
        assert!(!leftover.exists(), "the leftover is removed as one");
        assert_eq!(run(&["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn a_lock_left_by_a_killed_git_is_removed_before_the_next_fetch() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let clone = dir.path();
        for args in [&["init", "-q"][..], &["commit", "-q", "--allow-empty", "-m", "one"]] {
            git(
                &[&["-c", "user.name=t", "-c", "user.email=t@t"], args].concat(),
                Some(clone),
            )
            .expect("git");
        }
        let left = |name: &str, age: Duration| {
            let path = clone.join(".git").join(name);
            let file = fs::File::options().create(true).append(true).open(&path).expect("open");
            file.set_modified(SystemTime::now() - age).expect("time");
            path
        };
        let killed = [left("shallow.lock", GIT_DEADLINE), left("index.lock", GIT_DEADLINE * 2)];
        let running = left("HEAD.lock", Duration::ZERO);
        let other = left("config", GIT_DEADLINE * 2);
        // No server answers: the locks are gone before git is asked to fetch.
        fetch("https://example.invalid/skills", clone).expect_err("no server");
        assert!(killed.iter().all(|path| !path.exists()), "the old locks are removed");
        assert!(running.exists(), "a lock a run may still hold stays");
        assert!(other.exists(), "only lock files are removed");
    }

    #[test]
    fn a_refresh_that_fetches_nothing_leaves_the_index_unstamped() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let store = dir.path().join("store");
        let report =
            refresh_from(&store, SOURCES, "2026-12-21T10:00:00Z", &|_| "/nonexistent/repo".into()).expect("refresh");
        assert_eq!(report.failed.len(), SOURCES.len(), "every source failed");
        assert_eq!(
            read_index(&store).expect("index"),
            Index::default(),
            "no source fetched: no date, no skills"
        );
    }
}
