//! Manual check (not run by the gate): the generated spidair-user-exts crate, with one fixture extension, must pass
//! `cargo check`. Needs the engine checkout to build spidair-ext, and network or a warm registry cache. Run once with
//! `eb cargo nextest run -p spidair-userexts --run-ignored only cargo_check` (or `cargo test ... -- --ignored`).

use std::path::PathBuf;

use spidair_userexts::{UserExt, cargo_command, engine_dir, write_workspace};

#[test]
#[ignore = "manual: runs cargo check on the generated workspace"]
fn generated_user_exts_crate_passes_cargo_check() {
    let base = tempfile::tempdir().expect("tempdir");
    let root = base.path().join("gen");
    let fixture =
        PathBuf::from(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("tests/fixtures/fixture-ext");
    let exts = [UserExt {
        id: "fixture-ext".into(),
        dir: fixture,
    }];
    write_workspace(&root, &engine_dir(), &exts).expect("write_workspace");

    let status = cargo_command(&root, &["check", "-p", "spidair-user-exts"])
        .status()
        .expect("start cargo check");
    assert!(status.success(), "cargo check of the generated workspace failed");
}
