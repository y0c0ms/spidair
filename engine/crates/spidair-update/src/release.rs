//! The releases API as the updater reads it, and which release it picks.
//!
//! The JSON is the one GitHub's `GET /repos/{owner}/{repo}/releases` and Forgejo's (Gitea's)
//! `GET /api/v1/repos/{owner}/{repo}/releases` share: a list, newest first, each release
//! carrying `tag_name`, `name`, `body` (the notes), `draft`, `prerelease` and `assets` with `name`,
//! `browser_download_url` and `size`. Unknown fields are ignored, as a server upgrade may add them.

use semver::Version;
use serde::Deserialize;

/// The checksum manifest's asset name.
pub const SUMS_ASSET: &str = "SHA384SUMS";

/// The ML-DSA-65 signature over the exact bytes of [`SUMS_ASSET`], hex, as the asset name.
pub const SUMS_SIG_ASSET: &str = "SHA384SUMS.mldsa";

/// The largest engine archive the updater accepts (the release is ~40 MB).
pub const MAX_ASSET_BYTES: u64 = 96 * 1024 * 1024;

/// One release of the API.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Release {
    /// The git tag, `v<version>` for a release the updater can install.
    #[serde(default)]
    pub tag_name: String,
    /// The release's display name (`null` in an older hand-made release reads as empty).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub name: String,
    /// The release notes (`null` reads as empty: one release without notes must not break the list).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub body: String,
    /// A draft is not published and is never installed.
    #[serde(default)]
    pub draft: bool,
    /// A prerelease is skipped on the stable channel.
    #[serde(default)]
    pub prerelease: bool,
    /// The uploaded files.
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// One file of a release.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Asset {
    /// The asset name, e.g. `spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz`.
    #[serde(default)]
    pub name: String,
    /// Its size in bytes.
    #[serde(default)]
    pub size: u64,
    /// Where to download it (`/repos/.../releases/download/...` on the same host).
    #[serde(default)]
    pub browser_download_url: String,
}

impl Release {
    /// The version of the tag: `v0.1.1` -> `0.1.1`; `None` for a tag that is not a version (a `ci-` build release).
    pub fn version(&self) -> Option<Version> {
        let tag = self.tag_name.trim();
        Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
    }

    /// The release the updater may install: not a draft, not a prerelease, and a version tag.
    pub fn stable_version(&self) -> Option<Version> {
        (!self.draft && !self.prerelease).then(|| self.version()).flatten()
    }

    /// The asset called `name`.
    pub fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// Whether `release` can be installed on this platform: it has this target's engine archive, the checksum manifest and
/// its signature. False on a platform no archive is built for.
fn installable(release: &Release, version: &Version) -> bool {
    target().is_some_and(|target| {
        [engine_asset_name(version, target).as_str(), SUMS_ASSET, SUMS_SIG_ASSET]
            .iter()
            .all(|name| release.asset(name).is_some())
    })
}

/// The newest stable release whose version is greater than `current` and that can be installed on this platform (see
/// `installable`), with its version.
pub fn newest<'a>(releases: &'a [Release], current: &Version) -> Option<(&'a Release, Version)> {
    releases
        .iter()
        .filter_map(|release| release.stable_version().map(|version| (release, version)))
        .filter(|(release, version)| version > current && installable(release, version))
        .max_by(|(_, left), (_, right)| left.cmp(right))
}

/// The stable release of exactly `version`.
pub(crate) fn of_version<'a>(releases: &'a [Release], version: &Version) -> Option<&'a Release> {
    releases
        .iter()
        .find(|release| release.stable_version().as_ref() == Some(version))
}

/// The target triples CI builds, by `std::env::consts::OS`. The names are the archive's, not cargo's: the Linux build
/// is the glibc 2.35 one from the release workflow.
const TARGETS: [(&str, &str); 2] = [
    ("linux", "x86_64-unknown-linux-gnu"),
    ("windows", "x86_64-pc-windows-gnu"),
];

/// The target triple the running engine's archive is named after; `None` on a platform CI builds no archive for.
pub(crate) fn target() -> Option<&'static str> {
    if std::env::consts::ARCH != "x86_64" {
        return None;
    }
    TARGETS
        .iter()
        .find(|(os, _)| *os == std::env::consts::OS)
        .map(|(_, triple)| *triple)
}

/// The engine archive's asset name for a version and target: `.tar.gz` on Linux, `.zip` on Windows.
pub(crate) fn engine_asset_name(version: &Version, target: &str) -> String {
    let extension = if target.contains("windows") { "zip" } else { "tar.gz" };
    format!("spidair-{version}-{target}.{extension}")
}

/// A string field the API may send as `null`: empty then.
fn null_as_empty<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, draft: bool, prerelease: bool) -> Release {
        Release {
            tag_name: tag.to_owned(),
            draft,
            prerelease,
            assets: platform_assets(tag.trim_start_matches('v'), target().unwrap()),
            ..Release::default()
        }
    }

    /// The files a release holds for one target.
    fn platform_assets(version: &str, target: &str) -> Vec<Asset> {
        let archive = Version::parse(version).map(|version| engine_asset_name(&version, target));
        [
            archive.unwrap_or_default(),
            SUMS_ASSET.to_owned(),
            SUMS_SIG_ASSET.to_owned(),
        ]
        .into_iter()
        .map(|name| Asset {
            name,
            ..Asset::default()
        })
        .collect()
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn only_version_tags_are_installable() {
        assert_eq!(release("v1.2.3", false, false).version(), Some(version("1.2.3")));
        assert_eq!(release("1.2.3", false, false).version(), Some(version("1.2.3")));
        assert_eq!(release("ci-40858ee1", false, false).version(), None);
        assert_eq!(release("build-95db9e73", false, false).version(), None);
    }

    #[test]
    fn drafts_and_prereleases_are_not_stable() {
        assert_eq!(release("v1.0.0", true, false).stable_version(), None);
        assert_eq!(release("v1.0.0-rc.1", false, true).stable_version(), None);
        assert_eq!(release("v1.0.0", false, false).stable_version(), Some(version("1.0.0")));
    }

    #[test]
    fn newest_skips_what_is_not_newer_and_picks_the_highest() {
        let releases = vec![
            release("v0.1.2", false, false),
            release("build-95db9e73", false, true),
            release("v0.2.0", true, false),
            release("v0.1.4-rc.1", false, true),
            release("v0.1.3", false, false),
            release("v0.1.1", false, false),
        ];
        let current = version("0.1.1");
        let (picked, picked_version) = newest(&releases, &current).unwrap();
        assert_eq!(picked_version, version("0.1.3"));
        assert_eq!(picked.tag_name, "v0.1.3");
        // Current is already the newest stable one.
        assert!(newest(&releases, &version("0.1.5")).is_none());
        assert!(of_version(&releases, &version("0.1.2")).is_some());
        assert!(of_version(&releases, &version("0.1.4-rc.1")).is_none());
    }

    #[test]
    fn a_release_without_this_platforms_files_is_not_offered() {
        let current = version("0.1.0");
        let mut other_platform = release("v0.3.0", false, false);
        other_platform.assets = platform_assets("0.3.0", "aarch64-apple-darwin");
        let mut unsigned = release("v0.4.0", false, false);
        unsigned.assets.retain(|asset| asset.name != SUMS_SIG_ASSET);
        let mut empty = release("v0.5.0", false, false);
        empty.assets.clear();
        let releases = vec![release("v0.2.0", false, false), other_platform, unsigned, empty];
        assert_eq!(newest(&releases, &current).unwrap().1, version("0.2.0"));
        assert!(newest(&releases[1..], &current).is_none());
    }

    #[test]
    fn the_asset_name_carries_the_version_and_target() {
        assert_eq!(
            engine_asset_name(&version("0.1.1"), "x86_64-unknown-linux-gnu"),
            "spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            engine_asset_name(&version("0.1.1"), "x86_64-pc-windows-gnu"),
            "spidair-0.1.1-x86_64-pc-windows-gnu.zip"
        );
    }

    #[test]
    fn this_platform_has_a_target() {
        let target = target().unwrap();
        assert!(target.starts_with("x86_64-"), "{target}");
        assert!(engine_asset_name(&version("0.1.0"), target).starts_with("spidair-0.1.0-"));
    }
}
