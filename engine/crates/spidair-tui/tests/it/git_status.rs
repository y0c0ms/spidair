//! Behaviour of the prompt-frame git reader against real git repositories in temp directories.

#![expect(
    clippy::expect_used,
    reason = "test setup: a failed git or fs step should fail loudly"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use spidair_tui::git_status::{GitCounts, GitStatus, GitWatch, count_dirty, parse_branch, parse_counts, read};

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

/// A commit that needs no user identity from the machine's global git config (CI has none).
fn commit(dir: &Path, message: &str) {
    git(
        dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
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

#[test]
fn parse_counts_splits_changed_added_and_deleted() {
    assert_eq!(
        parse_counts(" M a.ts\n?? b.ts\nA  c.ts\n D d.ts\n"),
        GitCounts {
            changed: 1,
            added: 2,
            deleted: 1
        }
    );
    // A file staged new and modified again (`AM`) is one added file, not two entries.
    assert_eq!(
        parse_counts("AM both.ts\n"),
        GitCounts {
            changed: 0,
            added: 1,
            deleted: 0
        }
    );
    // A rename counts as changed, not as added and deleted.
    assert_eq!(
        parse_counts("R  old.ts -> new.ts\n"),
        GitCounts {
            changed: 1,
            added: 0,
            deleted: 0
        }
    );
    // A merge conflict (`UU`, `AA`, `DD`, ...) counts as changed.
    for line in [
        "UU conflict.ts",
        "AA conflict.ts",
        "DD conflict.ts",
        "AU conflict.ts",
        "UA conflict.ts",
        "DU conflict.ts",
        "UD conflict.ts",
    ] {
        assert_eq!(
            parse_counts(&format!("{line}\n")),
            GitCounts {
                changed: 1,
                added: 0,
                deleted: 0
            },
            "{line}"
        );
    }
    // A staged new file deleted again (`AD`) counts as deleted.
    assert_eq!(
        parse_counts("AD gone.ts\n"),
        GitCounts {
            changed: 0,
            added: 0,
            deleted: 1
        }
    );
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
fn parse_counts_classifies_every_porcelain_xy_and_totals_all_kinds() {
    let counts = |xy: &str| parse_counts(&format!("{xy} path\n"));
    let one = |kind| match kind {
        '~' => GitCounts {
            changed: 1,
            added: 0,
            deleted: 0,
        },
        '+' => GitCounts {
            changed: 0,
            added: 1,
            deleted: 0,
        },
        '-' => GitCounts {
            changed: 0,
            added: 0,
            deleted: 1,
        },
        _ => unreachable!(),
    };
    for (xy, kind) in [
        // Untracked is both question marks; a stray one is not an untracked record.
        ("??", '+'),
        ("?M", '~'),
        // Conflicts: U on either side, both added, both deleted.
        ("UU", '~'),
        ("AU", '~'),
        ("UA", '~'),
        ("DU", '~'),
        ("UD", '~'),
        ("AA", '~'),
        ("DD", '~'),
        // Deletes, in either column and together with a staged add or rename.
        ("D ", '-'),
        (" D", '-'),
        ("AD", '-'),
        ("DA", '-'),
        ("RD", '-'),
        // Added new and copied files, staged or in the worktree.
        ("A ", '+'),
        (" A", '+'),
        ("AM", '+'),
        ("MA", '+'),
        ("C ", '+'),
        (" C", '+'),
        ("CM", '+'),
        ("MC", '+'),
        // Renames, modified and type-changed files count as changed.
        ("R ", '~'),
        (" R", '~'),
        ("RM", '~'),
        ("MR", '~'),
        (" M", '~'),
        ("M ", '~'),
        ("MM", '~'),
        ("T ", '~'),
        (" T", '~'),
    ] {
        assert_eq!(counts(xy), one(kind), "status {xy:?}");
    }
    // Lines shorter than the two status letters are ignored, not indexed.
    assert_eq!(parse_counts("X\n\n"), GitCounts::default());
    // `total` adds all three kinds; none is dropped or multiplied.
    assert_eq!(
        parse_counts(" M a\n?? b\n D c\n").total(),
        3,
        "changed 1 + added 1 + deleted 1"
    );
    assert_eq!(
        GitCounts {
            changed: 2,
            added: 3,
            deleted: 5
        }
        .total(),
        10
    );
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
            changed: 0,
            added: 0,
            deleted: 0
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
            changed: 1,
            added: 1,
            deleted: 0
        }
    );
}

#[test]
fn read_counts_each_kind_and_a_file_counts_once() {
    let dir = repo_with_commit("main");
    fs::write(dir.path().join("old-name.txt"), "rename me\n").expect("write old-name.txt");
    fs::write(dir.path().join("gone.txt"), "gone\n").expect("write gone.txt");
    git(dir.path(), &["add", "old-name.txt", "gone.txt"]);
    commit(dir.path(), "add sources");
    // Modified (worktree), staged-new and modified again (`AM`), deleted, renamed and untracked.
    fs::write(dir.path().join("a.txt"), "two\n").expect("modify a.txt");
    fs::write(dir.path().join("staged.txt"), "new\n").expect("write staged.txt");
    git(dir.path(), &["add", "staged.txt"]);
    fs::write(dir.path().join("staged.txt"), "newer\n").expect("modify staged.txt again");
    fs::remove_file(dir.path().join("gone.txt")).expect("delete gone.txt");
    git(dir.path(), &["mv", "old-name.txt", "new-name.txt"]);
    fs::write(dir.path().join("untracked.txt"), "u\n").expect("write untracked.txt");
    assert_eq!(
        read(dir.path()),
        GitStatus {
            branch: Some("main".to_owned()),
            changed: 2, // a.txt and the renamed new-name.txt
            added: 2,   // staged.txt (AM, once) and untracked.txt
            deleted: 1, // gone.txt
        }
    );
}

#[test]
fn read_counts_a_merge_conflict_as_changed() {
    let dir = repo_with_commit("main");
    git(dir.path(), &["checkout", "-q", "-b", "other"]);
    fs::write(dir.path().join("a.txt"), "other\n").expect("write other");
    git(dir.path(), &["add", "a.txt"]);
    commit(dir.path(), "other");
    git(dir.path(), &["checkout", "-q", "main"]);
    fs::write(dir.path().join("a.txt"), "main\n").expect("write main");
    git(dir.path(), &["add", "a.txt"]);
    commit(dir.path(), "main");
    let merge = git_output(
        dir.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--no-commit",
            "other",
        ],
    );
    assert!(
        !merge.status.success(),
        "the merge conflicts: {}",
        String::from_utf8_lossy(&merge.stderr)
    );
    assert_eq!(
        read(dir.path()),
        GitStatus {
            branch: Some("main".to_owned()),
            changed: 1,
            added: 0,
            deleted: 0
        },
        "a merge conflict counts as changed (~), once"
    );
}

#[test]
fn read_counts_a_modified_submodule_once_as_changed() {
    let sub = repo_with_commit("sub");
    let super_dir = TempDir::new("super");
    git(super_dir.path(), &["init", "-q", "-b", "main"]);
    git(
        super_dir.path(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let add = git_output(
        super_dir.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "submodule",
            "add",
            "-q",
            sub.path().to_str().expect("utf-8 path"),
            "sub",
        ],
    );
    assert!(
        add.status.success(),
        "submodule add: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    commit(super_dir.path(), "add submodule");
    // Change a file inside the submodule: the superproject sees one modified submodule, not each file in it.
    fs::write(super_dir.path().join("sub/a.txt"), "changed inside\n").expect("modify submodule file");
    assert_eq!(
        read(super_dir.path()),
        GitStatus {
            branch: Some("main".to_owned()),
            changed: 1,
            added: 0,
            deleted: 0
        },
        "a modified submodule counts once as changed (~)"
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
            changed: 0,
            added: 0,
            deleted: 0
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
