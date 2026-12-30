//! What `redact` hides and what it leaves readable: several secrets in one text, text around a key body, templates, and the
//! sources a session's secrets are read from. Every value here is fake.

use std::path::{Path, PathBuf};
use std::process::Command;

use spidair_guard::learned::LearnedSecrets;
use spidair_guard::redact::{Redactor, credential_files, referenced_credential_files};

/// A GitHub-shaped token, built so no token shape sits in the source.
fn gh_token() -> String {
    format!("ghp_{}", "a1".repeat(18))
}

/// `n` lines of 64 base64 characters, as the body of a PEM key has them (fake; no key).
fn key_body(n: usize) -> String {
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    format!("{alphabet}\n").repeat(n)
}

fn redact(text: &str) -> String {
    Redactor::new([]).redact(text).into_owned()
}

#[test]
fn a_key_body_is_hidden_beside_another_secret_in_the_same_text() {
    // The armor is altered, so only the body finds the key; the token is found by its shape.
    let text = format!("token {}\n~~BEGIN RSA KEY~~\n{}done\n", gh_token(), key_body(3));
    let out = redact(&text);
    assert!(!out.contains(&gh_token()), "{out}");
    assert!(!out.contains("ABCDEFGHIJKLMNOP"), "{out}");
}

#[test]
fn the_line_after_a_key_body_stays_readable() {
    let text = format!("BEGIN KEY\n{}build finished in 3 s\n", key_body(3));
    assert_eq!(
        redact(&text),
        "[REDACTED:pem-private-key-pattern]\nbuild finished in 3 s\n"
    );
}

#[test]
fn a_key_body_cut_off_at_the_end_of_the_text_is_hidden_once() {
    let text = format!("BEGIN KEY\n{}", key_body(2));
    assert_eq!(redact(&text), "[REDACTED:pem-private-key-pattern]\n");
}

#[test]
fn long_lines_of_prose_under_a_line_about_keys_are_no_key_body() {
    let prose = "the key of this table begins in the second column of every row here\n";
    assert_eq!(prose.trim_end().len(), 67, "as long as a body line");
    let text = format!("BEGIN KEY\n{prose}{prose}{prose}");
    assert_eq!(redact(&text), text);
}

#[test]
fn a_template_value_of_a_vendor_key_stays_readable() {
    let text = format!("adafruit_token = \"{}\"\n", "x".repeat(32));
    assert_eq!(redact(&text), text);
}

#[test]
fn a_known_value_far_into_a_text_with_wide_characters_is_hidden() {
    let value = "FAKE_KNOWN_VALUE_0001";
    let redactor = Redactor::new([("API_KEY".to_owned(), value.to_owned())]);
    // 256 bytes before the value, where the look back for a marker begins, lies inside the two bytes of the first `é`.
    let before = format!("é{}", "a".repeat(255));
    assert_eq!(
        redactor.redact(&format!("{before}{value}")),
        format!("{before}[REDACTED:API_KEY]")
    );
}

/// The environment and the home directory are the process's own: a second run of this test, with both set, looks at them.
#[test]
fn the_secrets_of_the_environment_and_of_the_home_directory_are_hidden() {
    const IN_ENV: &str = "FAKE_ENV_VALUE_0001";
    const IN_HOME: &str = "FAKE_NPMRC_VALUE_0002";
    let said = format!("{IN_ENV} and {IN_HOME}");
    if std::env::var_os("SPIDAIR_GUARD_TEST_CHILD").is_some() {
        let out = Redactor::from_env().redact(&said).into_owned();
        assert!(!out.contains(IN_ENV) && !out.contains(IN_HOME), "{out}");
        let learned = LearnedSecrets::from_env_in(Path::new("/nonexistent-spidair-cwd"), Path::new(""));
        assert_eq!(learned.redact(IN_ENV), "[REDACTED:FAKE_SERVICE_API_KEY]");
        return;
    }
    let home = tempfile::tempdir().expect("home");
    std::fs::write(
        home.path().join(".npmrc"),
        format!("//registry.example/:_authToken={IN_HOME}\n"),
    )
    .expect("write");
    let out = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "redaction::the_secrets_of_the_environment_and_of_the_home_directory_are_hidden",
        ])
        .env("SPIDAIR_GUARD_TEST_CHILD", "1")
        .env("FAKE_SERVICE_API_KEY", IN_ENV)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .output()
        .expect("the test runs");
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && printed.contains("1 passed"), "{printed}");
}

#[test]
fn a_session_reads_the_env_files_of_its_repository_and_the_credential_files_of_home() {
    let dir = tempfile::tempdir().expect("dir");
    let (above, repo, home) = (
        dir.path().to_path_buf(),
        dir.path().join("repo"),
        dir.path().join("home"),
    );
    let cwd = repo.join("sub");
    for d in [&cwd, &home, &repo.join(".git")] {
        std::fs::create_dir_all(d).expect("dirs");
    }
    for file in [
        above.join(".env"),
        repo.join(".env"),
        cwd.join(".env.local"),
        cwd.join(".env.example"),
        cwd.join("notes.txt"),
    ] {
        std::fs::write(file, "API_KEY=FAKE_VALUE_0003\n").expect("write");
    }
    let of_home: Vec<PathBuf> = [
        ".omp/agent/.env",
        ".npmrc",
        ".config/spidair/agent/auth.json",
        ".config/spidair/agent/models.json",
    ]
    .map(|r| home.join(r))
    .to_vec();
    // Up to the repository's root and no further; no template, no other file.
    let expected: Vec<PathBuf> = [repo.join(".env"), cwd.join(".env.local")]
        .into_iter()
        .chain(of_home)
        .collect();
    assert_eq!(credential_files(&cwd, &home), expected);
    // Without a repository only the folder itself counts, and without a home there are no files of it.
    std::fs::remove_dir(repo.join(".git")).expect("no repository");
    assert_eq!(credential_files(&cwd, Path::new("")), [cwd.join(".env.local")]);
}

#[test]
fn the_credential_files_of_a_folder_under_home_are_read_up_to_home() {
    let home = tempfile::tempdir().expect("home");
    let project = home.path().join("project");
    std::fs::create_dir_all(&project).expect("dirs");
    for file in [home.path().join(".netrc"), project.join(".env")] {
        std::fs::write(file, "password=FAKE_VALUE_0004\n").expect("write");
    }
    let files = referenced_credential_files(std::slice::from_ref(&project), home.path());
    assert_eq!(files, [home.path().join(".netrc"), project.join(".env")]);
}
