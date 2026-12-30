//! The update itself: check, verify, unpack, preflight, swap, and roll back.
//!
//! Nothing is unpacked before both checks hold (the signature over the manifest with the release key, then the
//! SHA-384 of the archive against the manifest), and `current` is not repointed before the new binary has passed its
//! preflight. A failure anywhere leaves the installed version as it was.

use std::process::Stdio;
use std::time::Duration;

use semver::Version;
use tokio::process::Command;

use crate::archive;
use crate::client::ReleaseClient;
use crate::error::{Result, UpdateError};
use crate::layout::Layout;
use crate::release::{self, SUMS_ASSET, SUMS_SIG_ASSET};
use crate::verify::{self, ReleaseTrust, Sums};

/// How long `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the restart preflight may take: it opens the session and the provider of a real agent dir.
const PREFLIGHT_TIMEOUT: Duration = Duration::from_mins(2);

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The newest stable release is not newer than the running version.
    UpToDate {
        /// The running version.
        current: Version,
    },
    /// A newer stable release is waiting.
    Available {
        /// The running version.
        current: Version,
        /// The release's version.
        version: Version,
        /// The release notes.
        notes: String,
    },
}

/// A finished install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    /// The version now installed and active.
    pub version: Version,
    /// The version that was active before it (`None` for a first install).
    pub previous: Option<Version>,
    /// The commit the new binary reported.
    pub commit: Option<String>,
    /// Whether the new binary answered the restart preflight (the `engine/restart` flag).
    pub restart: bool,
    /// Whether a copy of the version already on disk failed its preflight and was replaced by the verified download.
    pub replaced_broken: bool,
}

/// What the candidate binary said when it was run before the swap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preflight {
    /// The version it reports.
    pub version: Version,
    /// The commit it reports, when the build baked one in.
    pub commit: Option<String>,
    /// Whether it supports `--restart-preflight` (the `engine/restart` hand-over's check).
    pub restart: bool,
}

/// The newest stable release above `current`, without downloading anything.
pub async fn check(client: &ReleaseClient, current: &Version) -> Result<Check> {
    let releases = client.releases().await?;
    match release::newest(&releases, current) {
        Some((release, version)) => Ok(Check::Available {
            current: current.clone(),
            version,
            notes: release.body.trim().to_owned(),
        }),
        None => Ok(Check::UpToDate {
            current: current.clone(),
        }),
    }
}

/// What the source offers for a named `--to` target, without downloading anything.
///
/// The release is looked up by version, not by "newer than the running one": a downgrade is a supported install
/// (`spidair update --to 0.0.9`), so this must not answer "up to date" for a version that is older than `current`.
/// A version that is not a stable release of the repository is refused.
pub async fn check_version(client: &ReleaseClient, current: &Version, wanted: &Version) -> Result<Check> {
    let releases = client.releases().await?;
    let release = release::of_version(&releases, wanted).ok_or_else(|| {
        UpdateError::Refused(format!(
            "there is no stable release v{wanted} in {}",
            client.config().repo()
        ))
    })?;
    Ok(Check::Available {
        current: current.clone(),
        version: wanted.clone(),
        notes: release.body.trim().to_owned(),
    })
}

/// Installs a release: the newest one above `current`, or exactly `wanted` when it is named.
///
/// Steps: the release list, the checksum manifest and its signature, the archive, the signature over the manifest,
/// the SHA-384 of the archive, unpacking into `versions/<version>`, the preflight, the atomic swap, and pruning to
/// the newest `crate::layout::KEEP` versions. Returns the outcome; on an error nothing that was active changed.
///
/// The running version is refused, unless a helper program is missing beside it: see [`add_helpers`].
pub async fn install(
    client: &ReleaseClient,
    layout: &Layout,
    trust: &ReleaseTrust,
    wanted: Option<&Version>,
    current: &Version,
) -> Result<InstallOutcome> {
    let releases = client.releases().await?;
    if wanted == Some(current)
        && layout.is_installed(current)
        && !layout.missing_helpers(current).is_empty()
        && let Some(release) = release::of_version(&releases, current)
        && add_helpers(client, layout, trust, release, current).await?
    {
        return Ok(InstallOutcome {
            version: current.clone(),
            previous: None,
            commit: None,
            restart: false,
            replaced_broken: false,
        });
    }
    let (release, version) = choose(&releases, wanted, current, client.config().repo())?;
    let dir = layout.version_dir(&version);
    // On disk already (a rollback, another session's update, a kept version): when its binary passes the preflight it
    // is made active, with nothing to download. A broken copy (a cut binary, a wrong file) is replaced by the verified
    // download below instead.
    let mut replaced_broken = false;
    if layout.is_installed(&version) {
        match preflight(&layout.binary(&version), &version).await {
            Ok(preflight) => {
                let previous = layout.swap_to(&version)?;
                layout.prune(crate::layout::KEEP)?;
                return Ok(InstallOutcome {
                    version,
                    previous,
                    commit: preflight.commit,
                    restart: preflight.restart,
                    replaced_broken: false,
                });
            }
            Err(_) => replaced_broken = true,
        }
    }
    let (asset_name, archive_bytes) = verified_archive(client, trust, release, &version).await?;

    // The archive is verified: unpack it into a staging directory next to the target, preflight, then move it in.
    let staging = layout.versions().join(format!(".{version}.tmp-{}", std::process::id()));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    let staged = stage(&staging, &archive_bytes, &asset_name, &version).await;
    let preflight = match staged {
        Ok(preflight) => preflight,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    if dir.exists() {
        // Only now, with a verified copy that passed its preflight, is an older or broken directory of the version
        // replaced. One that cannot be removed (in use on Windows) leaves the active version as it is, and takes the
        // staging directory away with it.
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e.into());
        }
    }
    crate::layout::move_dir(&staging, &dir).await?;

    let previous = layout.swap_to(&version)?;
    layout.prune(crate::layout::KEEP)?;
    Ok(InstallOutcome {
        version,
        previous,
        commit: preflight.commit,
        restart: preflight.restart,
        replaced_broken,
    })
}

/// Puts the helper programs that are missing beside the installed `version` there, from its verified archive. Returns whether
/// the archive had one. The updater of 0.2.11 takes only the engine out of an archive, so an update made by it has no PDF helper. The
/// engine itself is left alone: Windows does not replace a running program.
async fn add_helpers(
    client: &ReleaseClient,
    layout: &Layout,
    trust: &ReleaseTrust,
    release: &release::Release,
    version: &Version,
) -> Result<bool> {
    let (asset_name, archive_bytes) = verified_archive(client, trust, release, version).await?;
    let staging = layout
        .versions()
        .join(format!(".{version}.helpers-{}", std::process::id()));
    std::fs::create_dir_all(&staging)?;
    let added = archive::Kind::of_name(&asset_name)
        .and_then(|kind| archive::unpack(&archive_bytes, kind, &staging))
        .and_then(|_engine| {
            let mut added = false;
            for name in layout.missing_helpers(version) {
                let staged = staging.join(name);
                if staged.is_file() {
                    std::fs::rename(staged, layout.version_dir(version).join(name))?;
                    added = true;
                }
            }
            Ok(added)
        });
    let _ = std::fs::remove_dir_all(&staging);
    added
}

/// The release to install and its version: exactly `wanted`, else the newest stable one above `current`.
fn choose<'a>(
    releases: &'a [release::Release],
    wanted: Option<&Version>,
    current: &Version,
    repo: &str,
) -> Result<(&'a release::Release, Version)> {
    if let Some(wanted) = wanted {
        if wanted == current {
            return Err(UpdateError::Refused(format!("spidair {wanted} is the running version")));
        }
        let release = release::of_version(releases, wanted)
            .ok_or_else(|| UpdateError::Refused(format!("there is no stable release v{wanted} in {repo}")))?;
        return Ok((release, wanted.clone()));
    }
    let (release, version) = release::newest(releases, current)
        .ok_or_else(|| UpdateError::Refused(format!("spidair {current} is up to date")))?;
    Ok((release, version))
}

/// Downloads the archive of `release` and verifies it: the signature over the checksum manifest with the release key,
/// then the SHA-384 of the archive against that manifest. Returns the asset's name and its verified bytes.
async fn verified_archive(
    client: &ReleaseClient,
    trust: &ReleaseTrust,
    release: &release::Release,
    version: &Version,
) -> Result<(String, Vec<u8>)> {
    let target = release::target().ok_or_else(|| {
        UpdateError::Refused(format!(
            "no release is built for {}-{}",
            std::env::consts::ARCH,
            std::env::consts::OS
        ))
    })?;
    let asset_name = release::engine_asset_name(version, target);
    let asset = release
        .asset(&asset_name)
        .ok_or_else(|| UpdateError::Refused(format!("release v{version} has no {asset_name}")))?;
    let sums_asset = release
        .asset(SUMS_ASSET)
        .ok_or_else(|| UpdateError::Refused(format!("release v{version} has no {SUMS_ASSET}")))?;
    let signature_asset = release
        .asset(SUMS_SIG_ASSET)
        .ok_or_else(|| UpdateError::Refused(format!("release v{version} has no {SUMS_SIG_ASSET}")))?;

    let download = |url: &str| client.config().download_url(url);
    let sums_bytes = client.sums(&download(&sums_asset.browser_download_url)).await?;
    let signature = client
        .sums_signature(&download(&signature_asset.browser_download_url))
        .await?;
    trust.verify_sums(&sums_bytes, &signature)?;
    let sums_text =
        std::str::from_utf8(&sums_bytes).map_err(|_| UpdateError::Verify(format!("{SUMS_ASSET} is not text")))?;
    let sums = Sums::parse(sums_text)?;
    let expected = *sums.digest(&asset_name).ok_or_else(|| {
        UpdateError::Verify(format!(
            "{SUMS_ASSET} has no line for {asset_name} (it names: {})",
            sums.names().collect::<Vec<_>>().join(", ")
        ))
    })?;

    let archive_bytes = client.asset(&download(&asset.browser_download_url)).await?;
    let digest = verify::sha384(&archive_bytes);
    if digest != expected {
        return Err(UpdateError::Verify(format!(
            "{asset_name}: SHA-384 is {}, the signed manifest says {}",
            crate::hex::encode(&digest),
            crate::hex::encode(&expected)
        )));
    }
    Ok((asset_name, archive_bytes))
}

/// Unpacks the verified archive into `staging` and runs the candidate's preflight.
async fn stage(
    staging: &std::path::Path,
    archive_bytes: &[u8],
    asset_name: &str,
    version: &Version,
) -> Result<Preflight> {
    let candidate = archive::unpack(archive_bytes, archive::Kind::of_name(asset_name)?, staging)?;
    preflight(&candidate, version).await
}

/// Runs the candidate binary the way the restart hand-over will: `--version` must report the release's version, and
/// `--restart-preflight` must pass when the binary knows it (`engine/restart`).
///
/// TODO(engine/restart): when `--restart-preflight` is on main (`engine/restart-away` has it, with `PREFLIGHT_FLAG`),
/// this is the one preflight: the minimal `--version` fallback below stays only for binaries older than that flag.
pub async fn preflight(exe: &std::path::Path, expected: &Version) -> Result<Preflight> {
    let Reported { version, commit, .. } = reported(exe).await?;
    if &version != expected {
        return Err(UpdateError::Preflight {
            path: exe.to_path_buf(),
            message: format!("reports {version}, the release is {expected}"),
        });
    }
    let restart = match run(exe, "--restart-preflight", PREFLIGHT_TIMEOUT).await {
        // The flag is not on main yet: the version line above is then the whole preflight.
        Ok(output) if output.unsupported_flag => false,
        Ok(output) if output.success => true,
        Ok(output) => {
            return Err(UpdateError::Preflight {
                path: exe.to_path_buf(),
                message: format!("--restart-preflight failed: {}", tail(&output.stderr)),
            });
        }
        Err(e) => {
            return Err(UpdateError::Preflight {
                path: exe.to_path_buf(),
                message: e.to_string(),
            });
        }
    };
    Ok(Preflight {
        version,
        commit,
        restart,
    })
}

/// What a binary's `--version` line says.
pub(crate) struct Reported {
    pub(crate) version: Version,
    pub(crate) commit: Option<String>,
    /// Whether it is a development build (`spidair 0.2.4 (dev, <commit>, built <date>)`).
    pub(crate) dev: bool,
}

/// Runs `exe --version` and reads its answer.
pub(crate) async fn reported(exe: &std::path::Path) -> Result<Reported> {
    let output = run(exe, "--version", VERSION_TIMEOUT).await?;
    let version = parse_version(&output.stdout).ok_or_else(|| UpdateError::Preflight {
        path: exe.to_path_buf(),
        message: format!("--version did not name a version: {:?}", output.stdout.trim()),
    })?;
    Ok(Reported {
        version,
        commit: parse_commit(&output.stdout),
        dev: output.stdout.contains("(dev"),
    })
}

/// Swaps back to the previous version. Returns `(from, to)`.
pub fn rollback(layout: &Layout) -> Result<(Version, Version)> {
    layout.rollback()
}

/// `spidair 0.1.1 (abc123)`: the version is the second word.
fn parse_version(stdout: &str) -> Option<Version> {
    let line = stdout.lines().find(|line| !line.trim().is_empty())?;
    let version = line.split_whitespace().nth(1)?;
    Version::parse(version.trim_start_matches('v')).ok()
}

/// The commit of `spidair 0.1.1 (abc123)` (or of a dev line), when it printed one.
fn parse_commit(stdout: &str) -> Option<String> {
    let line = stdout.lines().next()?;
    crate::commit_of_version_line(line).map(str::to_owned)
}

fn tail(text: &str) -> String {
    text.lines()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

struct RunOutput {
    success: bool,
    stdout: String,
    stderr: String,
    /// The binary refused `--restart-preflight` as an unknown argument (clap exits 2 and says so): it predates
    /// `engine/restart`.
    unsupported_flag: bool,
}

async fn run(exe: &std::path::Path, argument: &str, limit: Duration) -> Result<RunOutput> {
    let mut command = Command::new(exe);
    command
        .arg(argument)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().map_err(|e| UpdateError::Preflight {
        path: exe.to_path_buf(),
        message: e.to_string(),
    })?;
    let output = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| UpdateError::Preflight {
            path: exe.to_path_buf(),
            message: format!("{argument} did not finish within {} s", limit.as_secs()),
        })?
        .map_err(|e| UpdateError::Preflight {
            path: exe.to_path_buf(),
            message: e.to_string(),
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let unsupported_flag = output.status.code() == Some(2)
        && (stderr.contains("unexpected argument") || stdout.contains("unexpected argument"));
    Ok(RunOutput {
        success: output.status.success(),
        stdout,
        stderr,
        unsupported_flag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_and_commit_line() {
        assert_eq!(
            parse_version("spidair 0.1.1 (abc123)\n").unwrap(),
            Version::parse("0.1.1").unwrap()
        );
        assert_eq!(
            parse_version("spidair v0.1.1\n").unwrap(),
            Version::parse("0.1.1").unwrap()
        );
        assert!(parse_version("no version here\n").is_none());
        assert_eq!(parse_commit("spidair 0.1.1 (abc123)\n").as_deref(), Some("abc123"));
        assert_eq!(parse_commit("spidair 0.1.1\n"), None);
        assert_eq!(parse_commit("spidair 0.1.1 (dev)\n"), None);
        assert_eq!(
            parse_commit("spidair 0.1.1 (dev, abc123, built 2026-12-11)\n").as_deref(),
            Some("abc123")
        );
    }
}
