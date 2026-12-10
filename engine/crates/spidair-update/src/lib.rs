//! Release-based updates for the spidair engine, without a toolchain on the target.
//!
//! The CI (`release.yml`) publishes, for a `v<version>` tag on `main`, one archive per target, `SHA384SUMS` and
//! `SHA384SUMS.mldsa` (an ML-DSA-65 signature over the exact bytes of `SHA384SUMS`). This crate discovers the newest
//! stable release on the GitHub API (or a Forgejo API, when `update.baseUrl` names one), verifies the signature with the release key compiled into the binary, then the
//! SHA-384 of the archive, unpacks the engine into `versions/<version>` and repoints the `current` symlink atomically.
//! Nothing unverified is ever unpacked or installed; the previous version stays for `--rollback`.
//!
//! Layout (see `engine/tools/install.sh`, which creates it):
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

mod archive;
mod client;
mod config;
mod error;
mod hex;
mod install;
mod key;
mod layout;
mod release;
pub mod release_key;
mod verify;

pub use client::ReleaseClient;
pub use config::{DEFAULT_BASE_URL, DEFAULT_REPO, REPO_VAR, TOKEN_VAR, URL_VAR, UpdateConfig};
pub use error::{Result, UpdateError};
pub use install::{Check, InstallOutcome, Preflight, check, check_version, install, preflight, rollback};
pub use layout::Layout;
pub use release::{Asset, MAX_ASSET_BYTES, Release, SUMS_ASSET, SUMS_SIG_ASSET, newest};
pub use verify::{ReleaseTrust, Sums};

/// The version of the running engine (the workspace version, which a release tag must match).
pub const RUNNING_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The commit the running binary was built from: `SPIDAIR_BUILD_COMMIT` when the build set it (the release workflow
/// sets the tag's commit), else `dev`. `engine/restart-away` adds a `build.rs` that sets the same variable from git.
pub fn build_commit() -> &'static str {
    option_env!("SPIDAIR_BUILD_COMMIT")
        .map(str::trim)
        .filter(|commit| !commit.is_empty())
        .unwrap_or("dev")
}

/// What `--version` prints after the name: the version and the commit it was built from.
pub fn version_line() -> String {
    format!("{} ({})", RUNNING_VERSION, build_commit())
}

/// The parsed [`RUNNING_VERSION`].
pub fn running_version() -> semver::Version {
    semver::Version::parse(RUNNING_VERSION).unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_version_and_the_commit() {
        let line = version_line();
        assert!(line.starts_with(RUNNING_VERSION), "{line}");
        assert!(line.ends_with(&format!("({})", build_commit())), "{line}");
        assert_eq!(running_version().to_string(), RUNNING_VERSION);
    }
}
