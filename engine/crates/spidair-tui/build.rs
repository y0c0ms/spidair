//! Sets `INSTA_WORKSPACE_ROOT` at compile time, so the snapshot tests resolve their `.snap` files against the workspace
//! root without running `cargo metadata`. insta falls back to the crate directory when that command fails (under Wine
//! it does: "Invalid handle"), and the snapshot paths, which are workspace-relative, then point nowhere. A runtime
//! `INSTA_WORKSPACE_ROOT` does not win under nextest: it applies a build script's `rustc-env` values to the test
//! process too, over the caller's environment. So a build for another machine names that machine's root in
//! `SPIDAIR_INSTA_ROOT` (engine/tools/wintest.sh does, for the remapped winvm1 tree); without it 124 snapshot tests
//! there looked under the Linux path and failed as "new" (2026-12-03).

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SPIDAIR_INSTA_ROOT");
    if let Some(root) = std::env::var_os("SPIDAIR_INSTA_ROOT") {
        println!("cargo:rustc-env=INSTA_WORKSPACE_ROOT={}", root.to_string_lossy());
        return;
    }
    // crates/spidair-tui -> crates -> engine, the workspace root.
    let root = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .and_then(|manifest| manifest.parent()?.parent().map(Path::to_path_buf));
    if let Some(root) = root {
        println!("cargo:rustc-env=INSTA_WORKSPACE_ROOT={}", root.display());
    }
}
