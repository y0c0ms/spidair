//! What `build.rs` watches: cargo takes a watched file that does not exist as changed, and then rebuilds the crate and links
//! every test binary of it on each command.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../build.rs"]
#[expect(dead_code, reason = "the script's own entry point does not run here")]
mod build_script;

/// Runs git in `dir`, apart from the repository and the settings around the test.
fn git(dir: &Path, args: &[&str]) {
    let identity = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    let out = Command::new("git")
        .args(identity)
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// The name and the content of every watched file.
fn contents(paths: &[PathBuf]) -> Vec<(PathBuf, Vec<u8>)> {
    let files = paths.iter().filter(|path| path.is_file());
    files.map(|path| (path.clone(), std::fs::read(path).unwrap())).collect()
}

#[test]
fn the_build_script_watches_only_files_that_exist() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
    let paths = build_script::watched(Path::new(&manifest));
    for path in &paths {
        assert!(path.exists(), "{}", path.display());
    }
    assert!(paths.iter().any(|path| path.ends_with("src")));
    let rules = |path: &PathBuf| path.ends_with("DECISIONS.md") || path.ends_with("operator_rules.md");
    assert_eq!(
        paths.iter().filter(|path| rules(path)).count(),
        1,
        "the rules' source: {paths:?}"
    );
}

#[test]
fn the_build_script_watches_the_rules_and_the_commits_of_its_checkout() {
    let root = tempfile::tempdir().unwrap();
    let manifest = root.path().join("engine/crates/spidair");
    std::fs::create_dir_all(&manifest).unwrap();
    std::fs::write(manifest.join("operator_rules.md"), "the export's copy").unwrap();
    let ends = |name: &str| build_script::watched(&manifest).iter().any(|path| path.ends_with(name));
    assert!(ends("operator_rules.md") && !ends("DECISIONS.md"));
    std::fs::write(root.path().join("DECISIONS.md"), "the repo's").unwrap();
    assert!(ends("DECISIONS.md") && !ends("operator_rules.md"));

    git(root.path(), &["init", "-q"]);
    git(root.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
    let before = contents(&build_script::watched(&manifest));
    assert_eq!(before, contents(&build_script::watched(&manifest)));
    git(root.path(), &["commit", "-q", "--allow-empty", "-m", "two"]);
    assert_ne!(
        before,
        contents(&build_script::watched(&manifest)),
        "a commit on the same branch"
    );
}
