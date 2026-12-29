//! Release-based updates for the spidair engine, without a toolchain on the target.
//!
//! The CI (`release.yml`) publishes, for a `v<version>` tag on `main`, one archive per target, `SHA384SUMS` and
//! `SHA384SUMS.mldsa` (an ML-DSA-65 signature over the exact bytes of `SHA384SUMS`). This crate discovers the newest
//! stable release on the GitHub API (or a Forgejo API, when `update.baseUrl` names one), verifies the signature with the release key compiled into the binary, then the
//! SHA-384 of the archive, unpacks the engine into `versions/<version>` and repoints the `current` symlink atomically.
//! Nothing unverified is ever unpacked or installed; the previous version stays for `--rollback`.
//!
//! Layout (created by `spidair install` from an unpacked release, [`install_local`], or by `engine/tools/install.sh`):
//!
//! ```text
//! ~/.local/lib/spidair/versions/<version>/spidair   the real binaries
//! ~/.local/lib/spidair/current -> versions/<version>  the active one
//! ~/.local/lib/spidair/previous -> versions/<version> the rollback target
//! ~/.local/bin/spidair -> ../lib/spidair/current/spidair
//! ```
//!
//! The signature is the trust anchor: the default source is the public GitHub releases of `y0c0ms/spidair`
//! (`update.baseUrl`, `update.repo`, `SPIDAIR_UPDATE_URL`, `SPIDAIR_UPDATE_REPO` override it), and a TLS certificate
//! alone proves nothing about the archive. The crypto policy applies: ML-DSA-65 for
//! the signature (FIPS 204; the `ml-dsa` crate is not independently audited, which is stated here and in
//! `docs/engine/UPDATE.md`) and SHA-384 for the digest.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod archive;
mod client;
mod config;
mod error;
mod hex;
mod install;
mod key;
mod layout;
mod local;
mod release;
pub mod release_key;
mod verify;

pub use client::ReleaseClient;
pub use config::{DEFAULT_BASE_URL, DEFAULT_REPO, REPO_VAR, TOKEN_VAR, URL_VAR, UpdateConfig};
pub use error::{Result, UpdateError};
pub use install::{Check, InstallOutcome, Preflight, check, check_version, install, preflight, rollback};
pub use layout::{Layout, PathCheck};
pub use local::{LocalInstall, install_local};
pub use release::{Asset, MAX_ASSET_BYTES, Release, SUMS_ASSET, SUMS_SIG_ASSET, newest};
pub use verify::{ReleaseTrust, Sums};

/// The version of the running engine (the workspace version, which a release tag must match).
pub const RUNNING_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit in a `--version` line: `spidair 0.2.4 (dev, <commit>[+dirty], built <date>)` or `spidair 0.2.4 (<commit>)`
/// (a release). `None` when the line names no commit, as a `dev` line without one does.
pub fn commit_of_version_line(line: &str) -> Option<&str> {
    let inner = line
        .trim()
        .strip_prefix("spidair ")?
        .split_once('(')?
        .1
        .strip_suffix(')')?;
    let mut parts = inner.split(',').map(str::trim);
    let first = parts.next()?;
    let commit = if first == "dev" { parts.next()? } else { first };
    let commit = commit.trim_end_matches("+dirty");
    (!commit.is_empty()).then_some(commit)
}

/// The parsed [`RUNNING_VERSION`].
pub fn running_version() -> semver::Version {
    semver::Version::parse(RUNNING_VERSION).unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_script_follows_the_release_redirect() {
        // GitHub answers a release download with a redirect; the bootstrap's curl calls need -L, or they save an empty file.
        let script = include_str!("../../../tools/install.sh");
        let downloads: Vec<&str> = script
            .lines()
            .filter(|line| !line.trim_start().starts_with('#') && line.contains("curl "))
            .collect();
        assert_eq!(downloads.len(), 2, "{downloads:?}");
        assert!(downloads.iter().all(|line| line.contains("-fsSL")), "{downloads:?}");
    }

    #[test]
    fn the_commit_of_a_version_line_is_read_from_a_dev_or_a_release_build() {
        assert_eq!(
            commit_of_version_line("spidair 0.2.4 (dev, 4cc5dadc4fa2+dirty, built 2026-12-11)"),
            Some("4cc5dadc4fa2")
        );
        assert_eq!(
            commit_of_version_line("spidair 0.2.4 (dev, 4cc5dadc4fa2, built 2026-12-11)"),
            Some("4cc5dadc4fa2")
        );
        assert_eq!(
            commit_of_version_line("spidair 0.2.4 (4cc5dadc4fa2)"),
            Some("4cc5dadc4fa2")
        );
        assert_eq!(commit_of_version_line("spidair 0.2.4 (dev)"), None);
        assert_eq!(commit_of_version_line("spidair 0.2.4"), None);
        assert_eq!(commit_of_version_line("0.2.4 (abc)"), None);
    }

    #[test]
    fn the_running_version_parses() {
        assert_eq!(running_version().to_string(), RUNNING_VERSION);
    }
}
