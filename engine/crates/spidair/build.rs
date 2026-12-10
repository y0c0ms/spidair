//! Bakes the commit this binary was built from into it, for the restart preflight's version line and the
//! `engine restarted: <old> -> <new>` line (see `restart.rs`).
//!
//! The commit is read from git at build time; a build outside a checkout (a shipped tarball) says `unknown`.
//! `SPIDAIR_BUILD_COMMIT` overrides it. The script reruns when the git `HEAD` moves, so a commit made before a
//! rebuild is what the new binary reports, and on any file of this crate, so an edit is a rebuild even without a
//! commit.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SPIDAIR_BUILD_COMMIT");
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(|| Path::new(".").to_path_buf(), Into::into);
    println!("cargo:rerun-if-changed=src");
    if let Ok(git_dir) = git(&manifest, &["rev-parse", "--git-dir"]) {
        let git_dir = if Path::new(&git_dir).is_absolute() {
            Path::new(&git_dir).to_path_buf()
        } else {
            manifest.join(&git_dir)
        };
        println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
    }
    let commit = std::env::var("SPIDAIR_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git(&manifest, &["rev-parse", "--short=12", "HEAD"]).ok())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=SPIDAIR_BUILD_COMMIT={commit}");
}

/// The trimmed stdout of `git -C dir <args>`, or `None` when git is missing or the command fails.
fn git(dir: &Path, args: &[&str]) -> Result<String, ()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    String::from_utf8(out.stdout)
        .map(|text| text.trim().to_owned())
        .map_err(|_| ())
        .and_then(|text| if text.is_empty() { Err(()) } else { Ok(text) })
}
