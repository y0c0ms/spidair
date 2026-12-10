//! `spidair browser setup` as the built binary: the arguments parse, the help names it, and a machine without git
//! fails with the manual commands. No network, no real git or pnpm.

use crate::support::IsolateState;
use std::process::{Command, Output};

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| panic!("{e:?}"))
}

fn spidair(args: &[&str], path: &std::path::Path, home: &std::path::Path) -> Output {
    ok(Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    )
    .args(args)
    .env("PATH", path)
    .env("HOME", home)
    .isolate_state(home)
    .env("USERPROFILE", home)
    .env_remove("SPIDAIR_BROWSERMCP_REPO")
    .output())
}

#[test]
fn help_mentions_setup_and_its_options() {
    let root = ok(tempfile::tempdir());
    let out = spidair(&["browser", "--help"], root.path(), root.path());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("setup"), "{text}");
    let out = spidair(&["browser", "setup", "--help"], root.path(), root.path());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--dir") && text.contains("--repo"), "{text}");
    let out = spidair(&["--help"], root.path(), root.path());
    assert!(String::from_utf8_lossy(&out.stdout).contains("browser"));
}

#[test]
fn without_git_on_path_setup_fails_and_prints_the_manual_commands() {
    let root = ok(tempfile::tempdir());
    let empty = root.path().join("empty");
    std::fs::create_dir(&empty).unwrap_or_else(|e| panic!("{e}"));
    let dir = root.path().join("fork");
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = spidair(
        &[
            "browser",
            "setup",
            "--dir",
            &dir_arg,
            "--repo",
            "http://example.invalid/fork",
        ],
        &empty,
        root.path(),
    );
    assert!(!out.status.success());
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("git was not found"), "{text}");
    assert!(text.contains("git clone http://example.invalid/fork"), "{text}");
    for line in ["git checkout ", "pnpm install --frozen-lockfile", "pnpm build"] {
        assert!(text.contains(line), "{line} in {text}");
    }
    assert!(!dir.exists(), "nothing was created");
}
