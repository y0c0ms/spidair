//! The release signing key tool (`src/bin/spidair-release-key.rs`): `generate` writes a private seed owner-only and never
//! overwrites, and `public` reads the seed from a file or an environment variable.

#![expect(clippy::unwrap_used, reason = "tests fail loudly")]

use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Output};

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spidair-release-key"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn generate_writes_an_owner_only_seed_and_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("seed");
    let first = tool(&["generate", "--private-out", seed.to_str().unwrap()]);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let public = String::from_utf8_lossy(&first.stdout);
    assert!(public.contains("public key"), "{public}");
    let mode = std::fs::metadata(&seed).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the seed is readable by its owner only");
    let written = std::fs::read_to_string(&seed).unwrap();

    let second = tool(&["generate", "--private-out", seed.to_str().unwrap()]);
    assert!(!second.status.success(), "an existing seed file is never overwritten");
    assert_eq!(std::fs::read_to_string(&seed).unwrap(), written);
}

#[test]
fn public_reads_the_seed_from_a_file_or_from_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("seed");
    assert!(
        tool(&["generate", "--private-out", seed.to_str().unwrap()])
            .status
            .success()
    );
    let from_file = tool(&["public", "--key-file", seed.to_str().unwrap()]);
    assert!(from_file.status.success());
    let key = std::fs::read_to_string(&seed).unwrap();
    let from_env = Command::new(env!("CARGO_BIN_EXE_spidair-release-key"))
        .args(["public", "--key-env", "SPIDAIR_TEST_RELEASE_SEED"])
        .env("SPIDAIR_TEST_RELEASE_SEED", key.trim())
        .output()
        .unwrap();
    assert!(from_env.status.success());
    assert_eq!(
        from_env.stdout, from_file.stdout,
        "the same seed gives the same public key"
    );
    let missing = tool(&["public", "--key-file", dir.path().join("absent").to_str().unwrap()]);
    assert!(!missing.status.success());
}
