//! `spidair install`: the managed layout made from the files of an unpacked release archive, without a download and
//! without a script (a company's filter may refuse `install.sh`).
//!
//! The running binary and the helpers beside it are copied into `versions/<version>`; the links, the swap, the launcher
//! and the pruning are [`Layout`]'s, the same ones an update uses. Nothing is verified here: the files come from the
//! user's disk, and one of them is already running. The archive is what can be checked, against `SHA384SUMS`, before it
//! is unpacked; every later `spidair update` checks the signature and the sums itself.
//!
//! Settings, keys and sessions are not in the layout (they are in the agent dir), and nothing here reads or writes them.

use std::fs;
use std::path::{Path, PathBuf};

use semver::Version;

use crate::error::{Result, UpdateError};
use crate::install::{Reported, reported};
use crate::layout::{KEEP, Layout, binary_name, helper_binary_name, move_dir, voice_helper_binary_name};

/// What [`install_local`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalInstall {
    /// The active version now, by the name of its folder (a development build: `<version>-<commit>`).
    pub version: Version,
    /// The version that was active before, when it was another one.
    pub previous: Option<Version>,
    /// Whether files were copied; `false` when this version was in place already.
    pub copied: bool,
    /// The helper programs that this version lacks, because they were not beside the binary.
    pub missing: Vec<&'static str>,
    /// What was in the way, under its new name.
    pub set_aside: Vec<PathBuf>,
}

/// Sets up `layout` from the binary `exe` and the helper programs beside it, and makes that version the active one.
///
/// Until the copy has answered `--version`, nothing that was there has changed. The version that was active stays for
/// `--rollback`. Run again, or from the installed version itself, it repairs the links and the launcher.
pub async fn install_local(layout: &Layout, exe: &Path) -> Result<LocalInstall> {
    let version = folder_name(&reported(exe).await?)?;
    let dir = layout.version_dir(&version);
    let parts = parts_beside(exe);
    let copied = !is_inside(exe, &dir) && !holds(&dir, &parts);
    if copied {
        copy_in(layout, &parts, &version).await?;
    }
    let mut set_aside = layout.clear_link_places()?;
    let previous = layout.swap_to(&version)?.filter(|old| *old != version);
    set_aside.extend(layout.place_launcher()?);
    layout.prune(KEEP)?;
    Ok(LocalInstall {
        missing: layout.missing_helpers(&version),
        version,
        previous,
        copied,
        set_aside,
    })
}

/// The folder of a version: `<version>`, or `<version>-<commit>` for a development build, as `engine/tools/install.sh`
/// names it, so that a build does not take the place of the release of the same number.
fn folder_name(line: &Reported) -> Result<Version> {
    match &line.commit {
        Some(commit) if line.dev => Version::parse(&format!("{}-{commit}", line.version))
            .map_err(|e| UpdateError::Refused(format!("the commit {commit} cannot name a folder: {e}"))),
        _ => Ok(line.version.clone()),
    }
}

/// The files to install and the names they get: the engine (under whatever name it runs) and the helpers beside it.
fn parts_beside(exe: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut parts = vec![(exe.to_path_buf(), binary_name())];
    for name in [helper_binary_name(), voice_helper_binary_name()] {
        let helper = exe.with_file_name(name);
        if helper.is_file() {
            parts.push((helper, name));
        }
    }
    parts
}

/// Whether `exe` is the engine of the version folder `dir` itself.
fn is_inside(exe: &Path, dir: &Path) -> bool {
    match (exe.canonicalize(), dir.join(binary_name()).canonicalize()) {
        (Ok(exe), Ok(installed)) => exe == installed,
        _ => false,
    }
}

/// Whether `dir` has every one of `parts` already, byte for byte.
fn holds(dir: &Path, parts: &[(PathBuf, &str)]) -> bool {
    parts.iter().all(|(from, name)| {
        let to = dir.join(name);
        let size = |path: &Path| fs::metadata(path).map(|meta| meta.len()).ok();
        size(&to).is_some()
            && size(from) == size(&to)
            && matches!((fs::read(from), fs::read(&to)), (Ok(new), Ok(old)) if new == old)
    })
}

/// Copies `parts` into the folder of `version`, by way of a staging folder beside it.
async fn copy_in(layout: &Layout, parts: &[(PathBuf, &str)], version: &Version) -> Result<()> {
    let pid = std::process::id();
    let staging = layout.versions().join(format!(".{version}.tmp-{pid}"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let mut placed = stage(&staging, parts, version).await;
    if placed.is_ok() {
        placed = put_in_place(layout, &staging, version).await;
    }
    if placed.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    placed
}

async fn stage(staging: &Path, parts: &[(PathBuf, &str)], version: &Version) -> Result<()> {
    for (from, name) in parts {
        let to = staging.join(name);
        fs::copy(from, &to)?;
        // An unpacker may have dropped the executable bit of a helper.
        #[cfg(unix)]
        crate::archive::set_mode(&to)?;
    }
    let copy = reported(&staging.join(binary_name())).await?;
    if folder_name(&copy)? == *version {
        return Ok(());
    }
    Err(UpdateError::Refused(format!(
        "the copy reports spidair {}, not {version}: nothing was changed",
        copy.version
    )))
}

/// Moves the finished `staging` to the folder of `version`. A folder of the same version with other files makes room
/// first and comes back when that fails; one that a running spidair uses is left alone.
async fn put_in_place(layout: &Layout, staging: &Path, version: &Version) -> Result<()> {
    let dir = layout.version_dir(version);
    if !dir.exists() {
        return Ok(move_dir(staging, &dir).await?);
    }
    let in_use = || {
        UpdateError::Refused(format!(
            "spidair {version} is installed with other files and is running: close every spidair, then try again. \
             Nothing was changed"
        ))
    };
    if layout.is_running(version) {
        return Err(in_use());
    }
    let old = layout.versions().join(format!(".{version}.old-{}", std::process::id()));
    move_dir(&dir, &old).await.map_err(|_| in_use())?;
    if let Err(error) = move_dir(staging, &dir).await {
        move_dir(&old, &dir).await?;
        return Err(error.into());
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{binary_name, holds, is_inside};
    use std::fs;
    use std::path::Path;

    /// The installed program is inside its version folder; one elsewhere, or a path that is not there, is not.
    #[test]
    fn the_installed_program_is_inside_its_version_folder() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("lib/spidair/versions/0.1.1");
        fs::create_dir_all(&dir).unwrap();
        let installed = dir.join(binary_name());
        fs::write(&installed, "the engine").unwrap();
        assert!(is_inside(&installed, &dir), "the program in the folder itself");
        let outside = home.path().join("bin/spidair");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, "another engine").unwrap();
        assert!(!is_inside(&outside, &dir), "a program outside the folder");
        assert!(
            !is_inside(&home.path().join("gone/spidair"), &dir),
            "a program that is not there"
        );
        assert!(
            !is_inside(&installed, &home.path().join("gone")),
            "a folder that is not there"
        );
    }

    /// Every file must be there with the same bytes: one name right and the other wrong does not hold.
    #[test]
    fn holds_needs_every_file_to_match() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("installed");
        let source = home.path().join("unpacked");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("right"), "same bytes").unwrap();
        fs::write(source.join("wrong"), "aaaa").unwrap();
        fs::write(dir.join("right"), "same bytes").unwrap();
        fs::write(dir.join("wrong"), "bbbb").unwrap();
        let parts = [(source.join("right"), "right"), (source.join("wrong"), "wrong")];
        assert!(!holds(&dir, &parts), "the second file differs");
        // The same size is not the same file.
        fs::write(dir.join("wrong"), "aaaa").unwrap();
        assert!(holds(&dir, &parts), "both are there byte for byte");
        // A different size and a missing destination do not hold either.
        fs::write(source.join("wrong"), "longer aaaa").unwrap();
        assert!(!holds(&dir, &parts), "the second file has another size");
        fs::remove_file(dir.join("right")).unwrap();
        assert!(!holds(&dir, &parts), "one file is missing");
        assert!(!holds(Path::new("/nonexistent/folder"), &parts));
    }
}
