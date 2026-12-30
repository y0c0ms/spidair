//! Behaviour of the prompt-frame git reader against real git repositories in temp directories.

#![expect(
    clippy::expect_used,
    reason = "test setup: a failed git or fs step should fail loudly"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use spidair_tui::git_status::{GitStatus, GitWatch, count_dirty, parse_branch, read};

/// A fresh temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        Self::under(&std::env::temp_dir(), name)
    }

    fn under(base: &Path, name: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = base.join(format!("spidair-git-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs git in `dir` without the caller's `GIT_*` repository variables (a hook sets `GIT_DIR`).
fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .expect("run git")
}

fn git(dir: &Path, args: &[&str]) {
    let out = git_output(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository on branch `main` with one committed file `a.txt`.
fn repo_with_commit(branch: &str) -> TempDir {
    let dir = TempDir::new(branch);
    git(dir.path(), &["init", "-q", "-b", branch]);
    fs::write(dir.path().join("a.txt"), "one\n").expect("write a.txt");
    git(dir.path(), &["add", "a.txt"]);
    git(
        dir.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    dir
}

/// Polls `watch` until a status arrives or ten seconds pass, then returns it.
fn wait_for(watch: &mut GitWatch) -> Option<GitStatus> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(status) = watch.poll() {
            return Some(status);
        }
        std::thread::yield_now();
    }
    None
}

#[test]
fn parse_branch_trims_and_maps_empty_to_none() {
    assert_eq!(parse_branch("main\n"), Some("main".to_owned()));
    assert_eq!(parse_branch("  feature/x \n"), Some("feature/x".to_owned()));
    assert_eq!(parse_branch("HEAD\n"), Some("HEAD".to_owned()), "detached HEAD");
    assert_eq!(parse_branch(""), None);
    assert_eq!(parse_branch("\n"), None);
}

#[test]
fn count_dirty_counts_non_empty_porcelain_lines() {
    assert_eq!(count_dirty(""), 0);
    assert_eq!(count_dirty(" M a.ts\n?? b.ts\n"), 2);
    assert_eq!(count_dirty(" M a.ts\n\n   \n?? b.ts"), 2);
}

/// A temp directory that is not inside any git repository. `TMPDIR` may sit inside one (a checkout's cache),
/// so the first base directory that git reports as repository-free is used.
fn outside_any_repository() -> Option<TempDir> {
    let bases = [std::env::temp_dir(), PathBuf::from("/tmp"), PathBuf::from("/var/tmp")];
    bases.iter().find_map(|base| {
        let dir = TempDir::under(base, "plain");
        let inside = git_output(dir.path(), &["rev-parse", "--git-dir"]).status.success();
        (!inside).then_some(dir)
    })
}

#[test]
fn read_outside_a_repository_is_default() {
    let Some(dir) = outside_any_repository() else {
        eprintln!("skipped: every temp base directory is inside a git repository");
        return;
    };
    assert_eq!(read(dir.path()), GitStatus::default());
}

#[test]
fn read_clean_repository_has_branch_and_no_changes() {
    let dir = repo_with_commit("main");
    assert_eq!(
        read(dir.path()),
        GitStatus {
            branch: Some("main".to_owned()),
            dirty: 0
        }
    );
}

#[test]
fn read_counts_modified_and_untracked_files() {
    let dir = repo_with_commit("main");
    fs::write(dir.path().join("a.txt"), "two\n").expect("modify tracked file");
    fs::write(dir.path().join("new.txt"), "x\n").expect("write untracked file");
    assert_eq!(
        read(dir.path()),
        GitStatus {
            branch: Some("main".to_owned()),
            dirty: 2
        }
    );
}

#[test]
fn read_of_repository_without_commits_is_default() {
    // rev-parse HEAD fails before the first commit, so Node shows no branch either.
    let dir = TempDir::new("empty");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    assert_eq!(read(dir.path()), GitStatus::default());
}

#[test]
fn watch_reports_status_of_the_requested_directory() {
    let dir = repo_with_commit("main");
    let mut watch = GitWatch::new();
    assert_eq!(watch.poll(), None, "nothing requested yet");
    watch.request(dir.path().to_path_buf());
    assert_eq!(
        wait_for(&mut watch),
        Some(GitStatus {
            branch: Some("main".to_owned()),
            dirty: 0
        })
    );
    assert_eq!(watch.poll(), None, "a result is reported once");
}

#[test]
fn watch_request_while_in_flight_yields_the_newest_directory() {
    let alpha = repo_with_commit("alpha");
    let beta = repo_with_commit("beta");
    let mut watch = GitWatch::new();
    watch.request(alpha.path().to_path_buf());
    watch.request(beta.path().to_path_buf());
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(status) = watch.poll() {
            let done = status.branch.as_deref() == Some("beta");
            seen.push(status);
            if done {
                break;
            }
        }
        std::thread::yield_now();
    }
    let last = seen.last().expect("at least one result");
    assert_eq!(
        last.branch.as_deref(),
        Some("beta"),
        "newest request must be read last: {seen:?}"
    );
}

#[test]
fn watch_request_never_blocks_on_git() {
    let dir = repo_with_commit("main");
    // A clean filter that sleeps makes `git status` take a second: it reads a file again whose time changed. (The app turns
    // the repository's `core.fsmonitor` off for its own calls, so that cannot slow it.)
    git(dir.path(), &["config", "filter.slow.clean", "sleep 1; cat"]);
    fs::write(dir.path().join(".git/info/attributes"), "a.txt filter=slow\n").expect("write the attributes");
    fs::File::options()
        .write(true)
        .open(dir.path().join("a.txt"))
        .and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH))
        .expect("an old time for a.txt");
    let mut watch = GitWatch::new();
    let started = Instant::now();
    watch.request(dir.path().to_path_buf());
    watch.request(dir.path().to_path_buf());
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "request took {:?}",
        started.elapsed()
    );
    assert!(wait_for(&mut watch).is_some(), "the read answers");
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "git was slow, so the bound above means something: {:?}",
        started.elapsed()
    );
}
