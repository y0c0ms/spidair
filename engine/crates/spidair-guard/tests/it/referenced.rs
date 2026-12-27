//! What a tool call names, and what the known-value layer learns from it (`referenced.rs`): the secret files the rules
//! evaluate, the directories a call names, the credential files of those directories, the cap, and the file cache.
//! Every value is fake and built at run time.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use spidair_guard::learned::LearnedSecrets;
use spidair_guard::redact::referenced_credential_files;
use spidair_guard::{Context, Verdict, check_noting, referenced_dirs};

const FIRST: &str = "FAKE_TOKEN_CACHE_0001";
const SECOND: &str = "FAKE_TOKEN_CACHE_0002";

fn cx(cwd: &Path) -> Context {
    Context {
        cwd: cwd.to_path_buf(),
        home: PathBuf::from("/nonexistent-spidair-home"),
        child: false,
    }
}

fn display(path: &Path) -> String {
    path.display().to_string()
}

#[test]
fn referenced_dirs_cover_cd_targets_and_path_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let context = cx(Path::new("/work/proj"));

    let cd = format!("cd {} && cut -d= -f2- \"$f\"", display(&outside));
    assert_eq!(
        referenced_dirs("bash", &json!({ "command": cd }), &context),
        std::slice::from_ref(&outside)
    );

    let notes = format!("cat {}/notes.txt", display(&outside));
    assert_eq!(
        referenced_dirs("bash", &json!({ "command": notes }), &context),
        std::slice::from_ref(&outside)
    );

    let flag = format!("git -C {} status", display(&outside));
    assert_eq!(
        referenced_dirs("bash", &json!({ "command": flag }), &context),
        std::slice::from_ref(&outside)
    );

    let relative = referenced_dirs("bash", &json!({ "command": "cat src/main.rs" }), &context);
    assert_eq!(relative, [PathBuf::from("/work/proj/src")]);

    let read = referenced_dirs(
        "read",
        &json!({ "path": format!("{}/sub/x.rs", display(&outside)) }),
        &context,
    );
    assert_eq!(
        read,
        [outside.join("sub")],
        "a path that is not a directory counts as its parent"
    );

    let plain = referenced_dirs("bash", &json!({ "command": "echo hello" }), &context);
    assert!(plain.is_empty(), "a word with no path names no directory: {plain:?}");
}

#[test]
fn referenced_dirs_are_capped_at_32() {
    let paths: Vec<String> = (0..40)
        .map(|i| format!("/nonexistent-spidair-dirs/d{i}/x.txt"))
        .collect();
    let command = format!("cat {}", paths.join(" "));
    let dirs = referenced_dirs("bash", &json!({ "command": command }), &cx(Path::new("/w")));
    assert_eq!(dirs.len(), 32);
    assert_eq!(dirs[0], PathBuf::from("/nonexistent-spidair-dirs/d0"));
    assert_eq!(dirs[31], PathBuf::from("/nonexistent-spidair-dirs/d31"));
}

#[test]
fn secret_files_the_rules_evaluate_are_reported_even_when_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    let context = cx(Path::new("/work/proj"));

    let (verdict, files) = check_noting("read", &json!({ "path": display(&env) }), &context);
    assert!(matches!(
        verdict,
        Verdict::Block {
            rule: "secret.file",
            ..
        }
    ));
    assert_eq!(files, std::slice::from_ref(&env));

    let (_, files) = check_noting(
        "bash",
        &json!({ "command": format!("cat {}", display(&env)) }),
        &context,
    );
    assert_eq!(files, std::slice::from_ref(&env));

    let notes = dir.path().join("notes.txt");
    let (verdict, files) = check_noting(
        "bash",
        &json!({ "command": format!("cat {}", display(&notes)) }),
        &context,
    );
    assert_eq!(verdict, Verdict::Allow);
    assert!(files.is_empty(), "a file that is not a secret path is not reported");
}

#[test]
fn referenced_credential_files_stop_at_the_repo_root() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let repo = base.join("repo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    for file in [
        base.join(".env"),
        repo.join(".env"),
        sub.join(".env"),
        sub.join(".env.example"),
        sub.join(".npmrc"),
    ] {
        std::fs::write(file, "X=1").unwrap();
    }
    let files = referenced_credential_files(std::slice::from_ref(&sub), Path::new("/nonexistent-spidair-home"));
    assert_eq!(files, [repo.join(".env"), sub.join(".env"), sub.join(".npmrc")]);
}

#[test]
fn a_directory_with_no_repo_above_it_is_read_alone() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let inner = parent.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(parent.join(".env"), "X=1").unwrap();
    std::fs::write(inner.join(".env"), "X=1").unwrap();
    let files = referenced_credential_files(std::slice::from_ref(&inner), Path::new("/nonexistent-spidair-home"));
    assert_eq!(files, [inner.join(".env")]);
}

#[test]
fn an_unchanged_secret_file_is_not_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".env");
    std::fs::write(&file, format!("API_TOKEN={FIRST}\n")).unwrap();
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    let mut secrets = LearnedSecrets::new([]);
    assert_eq!(secrets.learn_files(std::slice::from_ref(&file)), 1);

    // Same length and same modification time: only a read would see the new value.
    std::fs::write(&file, format!("API_TOKEN={SECOND}\n")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert_eq!(secrets.learn_files(std::slice::from_ref(&file)), 0);
    assert_eq!(secrets.redact(SECOND), SECOND, "the unchanged file was not read again");

    // A changed modification time is read again.
    let later = stamp + Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert_eq!(secrets.learn_files(std::slice::from_ref(&file)), 1);
    assert_eq!(secrets.redact(SECOND), "[REDACTED:API_TOKEN]");
}

/// Folders are looked for in commands inside commands, as deep as the guard follows them.
#[test]
fn referenced_dirs_are_found_in_nested_commands_up_to_the_limit() {
    let base = tempfile::tempdir().unwrap();
    let inner = base.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    let found = |depth: usize| {
        let cd = format!("cd {}", display(&inner));
        let command = (0..depth).fold(cd, |cmd, _| format!("echo $({cmd})"));
        let dirs = referenced_dirs("bash", &json!({ "command": command }), &cx(Path::new("/w")));
        dirs.contains(&inner)
    };
    assert_eq!(
        (0..=9).take_while(|&depth| found(depth)).count(),
        7,
        "none to six levels"
    );
}
