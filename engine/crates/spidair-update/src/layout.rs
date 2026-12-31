//! The install layout: `~/.local/lib/spidair/versions/<version>/spidair`, the `current` and `previous` symlinks, and
//! the atomic swap between versions.
//!
//! The swap is `symlink` to a temporary name in the same directory, then `rename` over `current`: on Unix a reader
//! sees either the old version or the new one, never a missing or half-made link. The version directory the link names
//! was fully written and preflighted before the swap, so a failed install never leaves `current` pointing at it.
//!
//! On Windows the links are directory junctions (`mklink /J`): a directory symlink needs Developer Mode or admin
//! (`WinError` 1314), a junction needs neither. Windows cannot rename over a junction, so the swap removes the old one
//! first (see [`replace`]).

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;

use crate::error::{Result, UpdateError};

/// The link that names the active version.
pub(crate) const CURRENT: &str = "current";

/// The link that names the rollback target: the version `current` had before the last swap.
pub(crate) const PREVIOUS: &str = "previous";

/// How many versions an install keeps (the newest ones; `current` and `previous` are always kept).
pub(crate) const KEEP: usize = 3;

/// The file name of the engine binary on this platform.
pub(crate) fn binary_name() -> &'static str {
    if cfg!(windows) { "spidair.exe" } else { "spidair" }
}

/// The file name of the PDF helper (`spidair-pdf`) on this platform: the release archive holds it next to the engine.
pub(crate) fn helper_binary_name() -> &'static str {
    if cfg!(windows) {
        "spidair-pdf.exe"
    } else {
        "spidair-pdf"
    }
}

/// The file name of the voice helper (`spidair-voice-io`) on this platform: the release archive holds it next to the engine,
/// and the engine starts it from its own directory when voice turns on.
pub(crate) fn voice_helper_binary_name() -> &'static str {
    if cfg!(windows) {
        "spidair-voice-io.exe"
    } else {
        "spidair-voice-io"
    }
}

/// The install under a home directory: `<home>/.local/lib/spidair` with the binaries in `<home>/.local/bin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
    bin_dir: PathBuf,
}

impl Layout {
    /// The layout of `home` (the process's `HOME`, or `USERPROFILE` on Windows).
    pub fn for_home(home: &Path) -> Self {
        let local = home.join(".local");
        Self {
            root: local.join("lib").join("spidair"),
            bin_dir: local.join("bin"),
        }
    }

    /// The layout of the user running this process.
    pub fn locate() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|home| !home.is_empty())
            .ok_or_else(|| {
                UpdateError::Refused("HOME is not set: cannot tell where spidair is installed".to_owned())
            })?;
        Ok(Self::for_home(Path::new(&home)))
    }

    /// The engine's directory (`~/.local/lib/spidair`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the `spidair` launcher link belongs (`~/.local/bin`).
    pub fn bin_dir(&self) -> &Path {
        &self.bin_dir
    }

    /// The directory of all installed versions.
    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }

    /// The `current` link.
    pub fn current_link(&self) -> PathBuf {
        self.root.join(CURRENT)
    }

    /// The `previous` link.
    pub fn previous_link(&self) -> PathBuf {
        self.root.join(PREVIOUS)
    }

    /// `versions/<version>`.
    pub fn version_dir(&self, version: &Version) -> PathBuf {
        self.versions().join(version.to_string())
    }

    /// `versions/<version>/spidair`.
    pub fn binary(&self, version: &Version) -> PathBuf {
        self.version_dir(version).join(binary_name())
    }

    /// Whether the binary at `exe` is this layout's, i.e. a release install and not a checkout's `target/` build.
    ///
    /// Both sides are resolved (`current_exe` is already the kernel's view, symlinks and all): a `HOME` that is
    /// itself a symlink (`/home/x -> /var/home/x`) must not turn its own release install into a "development build".
    pub fn is_managed(&self, exe: &Path) -> bool {
        let canonical = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
        // The root is compared as given and resolved: with a home that is a symlink (`/home` -> `/var/home` on an
        // ostree system) the binary resolves under the real path and the root was only the symlinked one, so a
        // release install counted as a development build and `/update` refused it (found by a test, 2026-12-09).
        let root = self.root.canonicalize().unwrap_or_else(|_| self.root.clone());
        canonical.starts_with(&self.root) || canonical.starts_with(&root) || exe.starts_with(&self.root)
    }

    /// The active version, from the `current` link; `None` when nothing is installed.
    pub fn current(&self) -> Result<Option<Version>> {
        read_version_link(&self.current_link())
    }

    /// The rollback target, from the `previous` link.
    pub fn previous(&self) -> Result<Option<Version>> {
        read_version_link(&self.previous_link())
    }

    /// The versions with a directory under `versions/`, oldest first.
    pub fn installed(&self) -> Result<Vec<Version>> {
        let entries = match fs::read_dir(self.versions()) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut versions = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(version) = entry.file_name().to_str().and_then(|name| Version::parse(name).ok()) {
                versions.push(version);
            }
        }
        versions.sort();
        Ok(versions)
    }

    /// Whether `version` has an installed binary.
    pub fn is_installed(&self, version: &Version) -> bool {
        self.binary(version).is_file()
    }

    /// The helper programs (PDF, voice) that are not beside the engine of `version`, by file name.
    pub(crate) fn missing_helpers(&self, version: &Version) -> Vec<&'static str> {
        let dir = self.version_dir(version);
        [helper_binary_name(), voice_helper_binary_name()]
            .into_iter()
            .filter(|name| !dir.join(name).is_file())
            .collect()
    }

    /// Makes `version` active, atomically, and makes the old active version the rollback target. Returns the version
    /// that was active before (equal to `version` when it already was).
    ///
    /// The rollback link is written first and `current` last, so a failure to write the rollback target leaves the
    /// active version as it was (the old order repointed `current` first and then reported the failure).
    pub fn swap_to(&self, version: &Version) -> Result<Option<Version>> {
        if !self.is_installed(version) {
            return Err(UpdateError::Refused(format!(
                "spidair {version} is not installed in {}",
                self.versions().display()
            )));
        }
        let old = self.current()?;
        fs::create_dir_all(&self.root)?;
        if let Some(old) = &old
            && old != version
        {
            // The old version stays for --rollback; if its directory is gone, the link goes too.
            if self.is_installed(old) {
                repoint(&self.previous_link(), &Path::new("versions").join(old.to_string()))?;
            } else {
                remove_link(&self.previous_link())?;
            }
        }
        repoint(&self.current_link(), &Path::new("versions").join(version.to_string()))?;
        Ok(old)
    }

    /// The launcher a user starts: `~/.local/bin/spidair`, a link into `current`; on Windows the shim `spidair.cmd`.
    pub fn launcher(&self) -> PathBuf {
        self.bin_dir.join(if cfg!(windows) { "spidair.cmd" } else { "spidair" })
    }

    /// Makes the launcher, as `engine/tools/install.sh` does. A program that lies in its place, or beside it under a name
    /// that starts first (Windows runs `spidair.exe` before `spidair.cmd`), is renamed to `<name>.old`, never deleted.
    /// Returns the new names.
    pub(crate) fn place_launcher(&self) -> Result<Vec<PathBuf>> {
        fs::create_dir_all(&self.bin_dir)?;
        let mut moved = Vec::new();
        for name in COMMAND_NAMES {
            let path = self.bin_dir.join(name);
            // Unix: a link is replaced and not kept; what it points to stays where it is.
            let in_the_way = |meta: fs::Metadata| cfg!(windows) || !meta.is_symlink();
            if fs::symlink_metadata(&path).is_ok_and(in_the_way) && !is_shim(&path) {
                moved.push(set_aside(&path)?);
            }
        }
        #[cfg(unix)]
        repoint(
            &self.launcher(),
            &Path::new("../lib/spidair").join(CURRENT).join(binary_name()),
        )?;
        #[cfg(windows)]
        {
            let temp = self.bin_dir.join(format!(".spidair.cmd.tmp-{}", std::process::id()));
            fs::write(&temp, SHIM)?;
            fs::rename(&temp, self.launcher())?;
        }
        Ok(moved)
    }

    /// Renames a real folder that lies where the `current` or `previous` link belongs (an install laid out by hand), so
    /// the link can be made. Returns the new names.
    pub(crate) fn clear_link_places(&self) -> Result<Vec<PathBuf>> {
        let mut moved = Vec::new();
        for link in [self.current_link(), self.previous_link()] {
            if link.symlink_metadata().is_ok() && fs::read_link(&link).is_err() {
                moved.push(set_aside(&link)?);
            }
        }
        Ok(moved)
    }

    /// Whether a running process executes from the folder of `version`, where the system can say so (Linux, Windows).
    #[cfg(not(windows))]
    pub(crate) fn is_running(&self, version: &Version) -> bool {
        running_exes().is_some_and(|running| running_versions(&self.versions(), &running).contains(version))
    }

    /// Windows opens no running program for writing (`ERROR_SHARING_VIOLATION`, 32). It does rename the folder of one,
    /// seen on Windows 11, 2026-12-28, so a rename that works says nothing.
    #[cfg(windows)]
    pub(crate) fn is_running(&self, version: &Version) -> bool {
        let dir = self.version_dir(version);
        [binary_name(), helper_binary_name(), voice_helper_binary_name()]
            .iter()
            .any(|name| {
                let opened = fs::OpenOptions::new().write(true).open(dir.join(name));
                opened.is_err_and(|error| error.raw_os_error() == Some(32))
            })
    }

    /// What typing `spidair` starts with this `PATH`.
    pub fn check_path(&self, path: &OsStr) -> PathCheck {
        let resolved = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let bin = resolved(&self.bin_dir);
        let mut other = None;
        for dir in std::env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()) {
            if resolved(&dir) == bin {
                return PathCheck { on_path: true, other };
            }
            if other.is_none() {
                other = COMMAND_NAMES
                    .iter()
                    .map(|name| dir.join(name))
                    .find(|file| file.is_file() && !self.is_managed(file));
            }
        }
        PathCheck { on_path: false, other }
    }

    /// Makes the `previous` version active again, and the version that was active the rollback target. Returns
    /// `(from, to)`: what was active, and what is active now.
    pub fn rollback(&self) -> Result<(Version, Version)> {
        let from = self.current()?.ok_or_else(|| {
            UpdateError::Refused("nothing is installed: there is no version to roll back from".to_owned())
        })?;
        let to = self
            .previous()?
            .ok_or_else(|| UpdateError::Refused("there is no previous version to roll back to".to_owned()))?;
        if to == from {
            return Err(UpdateError::Refused(format!(
                "spidair {from} is the only installed version"
            )));
        }
        self.swap_to(&to)?;
        Ok((from, to))
    }

    /// Removes all but the newest `keep` versions, always keeping `current`, `previous` and every version a running
    /// process executes from. Returns what was removed. A folder that cannot be removed is kept, not an error: the
    /// install that prunes has already swapped, and Windows refuses to delete a running binary.
    pub fn prune(&self, keep: usize) -> Result<Vec<Version>> {
        match running_exes() {
            Some(running) => self.prune_except(keep, &running),
            // Nothing says which versions run here (no /proc): every version stays.
            None => Ok(Vec::new()),
        }
    }

    /// [`Layout::prune`] with the running executables given as the kernel names them (a replaced one with ` (deleted)`).
    fn prune_except(&self, keep: usize, running: &[PathBuf]) -> Result<Vec<Version>> {
        let in_use = running_versions(&self.versions(), running);
        let installed = self.installed()?;
        let keep_set: BTreeSet<Version> = installed
            .iter()
            .rev()
            .take(keep)
            .cloned()
            .chain(self.current()?)
            .chain(self.previous()?)
            .chain(in_use)
            .collect();
        let mut removed = Vec::new();
        for version in installed {
            if !keep_set.contains(&version) && fs::remove_dir_all(self.version_dir(&version)).is_ok() {
                removed.push(version);
            }
        }
        Ok(removed)
    }
}

/// What typing `spidair` starts, as far as `PATH` says ([`Layout::check_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCheck {
    /// Whether the launcher's folder is on `PATH`.
    pub on_path: bool,
    /// Another `spidair` that `PATH` finds before the launcher.
    pub other: Option<PathBuf>,
}

/// The file names that typing `spidair` finds in a folder, the first one first (Windows: `PATHEXT`; PowerShell puts a
/// `.ps1` before all of them).
const COMMAND_NAMES: &[&str] = if cfg!(windows) {
    &[
        "spidair.ps1",
        "spidair.com",
        "spidair.exe",
        "spidair.bat",
        "spidair.cmd",
    ]
} else {
    &["spidair"]
};

/// The Windows launcher, the same bytes as `write_shim` of `engine/tools/install.sh`: CRLF, as `cmd` reads it.
#[cfg(any(windows, test))]
const SHIM: &str = "@echo off\r\n\"%~dp0..\\lib\\spidair\\current\\spidair.exe\" %*\r\n";

/// Whether `path` is the launcher already.
#[cfg(windows)]
fn is_shim(path: &Path) -> bool {
    fs::read(path).is_ok_and(|bytes| bytes == SHIM.as_bytes())
}

/// Unix has a link for a launcher, never a file.
#[cfg(unix)]
fn is_shim(_path: &Path) -> bool {
    false
}

/// Renames `path` to the first free of `<name>.old`, `<name>.old-2`, ... and returns that name.
fn set_aside(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let free = (1..=999)
        .map(|n| {
            path.with_file_name(if n == 1 {
                format!("{name}.old")
            } else {
                format!("{name}.old-{n}")
            })
        })
        .find(|candidate| candidate.symlink_metadata().is_err())
        .unwrap_or_default();
    fs::rename(path, &free).map_err(|error| {
        UpdateError::Refused(format!(
            "{} is in the way and cannot be renamed ({error}). Close every spidair that runs from it, then try again",
            path.display()
        ))
    })?;
    Ok(free)
}

/// Renames the folder `from` to `to`. Windows refuses that for as long as a virus scanner reads a program in it that was
/// just written or run, so there it is tried again for a few seconds.
pub(crate) async fn move_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    for _ in 0..50 {
        match fs::rename(from, to) {
            Err(error) if cfg!(windows) && error.kind() == std::io::ErrorKind::PermissionDenied => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            done => return done,
        }
    }
    fs::rename(from, to)
}

/// The suffix the kernel adds to a `/proc/<pid>/exe` whose file was replaced or removed while the process ran.
const DELETED: &str = " (deleted)";

/// The executables of the running processes, as the kernel names them. Linux reads `/proc/<pid>/exe` (a process this
/// user cannot read is skipped). Windows has no such list, but it refuses to delete a running binary, so a failed delete
/// is the check: an empty list. Elsewhere (macOS) a running binary can be unlinked and still run and nothing lists the
/// executables here, so `None`: nothing is pruned.
#[cfg(target_os = "linux")]
fn running_exes() -> Option<Vec<PathBuf>> {
    let procs = fs::read_dir("/proc").ok()?;
    Some(
        procs
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
            })
            .filter_map(|entry| fs::read_link(entry.path().join("exe")).ok())
            .collect(),
    )
}

#[cfg(windows)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the other platforms answer None when nothing lists the running binaries"
)]
fn running_exes() -> Option<Vec<PathBuf>> {
    Some(Vec::new())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn running_exes() -> Option<Vec<PathBuf>> {
    None
}

/// The version folders the running executables are in: an executable under `versions` (as given, or resolved, since
/// the kernel reports the resolved path) names its version. A ` (deleted)` suffix is not part of the path.
fn running_versions(versions: &Path, running: &[PathBuf]) -> BTreeSet<Version> {
    let resolved = fs::canonicalize(versions).unwrap_or_else(|_| versions.to_path_buf());
    running
        .iter()
        .filter_map(|exe| {
            let text = exe.to_string_lossy();
            let path = Path::new(text.strip_suffix(DELETED).unwrap_or(&text));
            let inside = path
                .strip_prefix(versions)
                .or_else(|_| path.strip_prefix(&resolved))
                .ok()?;
            let name = inside.components().next()?.as_os_str().to_str()?;
            Version::parse(name).ok()
        })
        .collect()
}

/// The version a link names, when it is a link to `versions/<version>`.
fn read_version_link(link: &Path) -> Result<Option<Version>> {
    match fs::read_link(link) {
        Ok(target) => Ok(target
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| Version::parse(name).ok())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // Not a link: this is not a versioned install.
        Err(e) if not_a_link(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Whether `error` from `read_link` says the path is not a link: EINVAL on Unix, `ERROR_NOT_A_REPARSE_POINT` (4390) on
/// Windows (no Unix error has that number, so it is looked for everywhere and tested everywhere).
fn not_a_link(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::InvalidInput || error.raw_os_error() == Some(4390)
}

/// Points `link` at `target` through a temporary link and a rename.
fn repoint(link: &Path, target: &Path) -> Result<()> {
    let name = link.file_name().and_then(|name| name.to_str()).unwrap_or("link");
    let temp = link.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    remove_link(&temp)?;
    symlink(target, &temp)?;
    replace(&temp, link)?;
    Ok(())
}

/// Renames `temp` over `link`. On Unix the rename replaces the old link atomically. Windows refuses to rename over an
/// existing link, so the old one is removed first: the window between the two is one `RemoveDirectory`. A crash inside
/// it leaves no `current` (and the new junction under its temporary name); `spidair install`, run with the version's own
/// binary, points `current` at it again (`docs/engine/UPDATE.md`, "Windows").
fn replace(temp: &Path, link: &Path) -> Result<()> {
    #[cfg(windows)]
    if link.symlink_metadata().is_ok() {
        remove_link(link)?;
    }
    fs::rename(temp, link)?;
    Ok(())
}

fn remove_link(link: &Path) -> Result<()> {
    match remove_link_entry(link) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(unix)]
fn remove_link_entry(link: &Path) -> std::io::Result<()> {
    fs::remove_file(link)
}

/// Windows deletes a directory link (a junction or a directory symlink) only with `RemoveDirectory`, which removes the
/// link and not what it points to; `remove_file` refuses it with "Access is denied". A real directory at the link's
/// place is not a link, so `read_link` refuses it and it is still refused (as on Unix), not removed.
#[cfg(windows)]
fn remove_link_entry(link: &Path) -> std::io::Result<()> {
    if fs::read_link(link).is_ok() {
        fs::remove_dir(link)
    } else {
        fs::remove_file(link)
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

/// On Windows the link is a directory junction: `mklink /J` needs no privilege, where a directory symlink needs Developer
/// Mode or admin (`WinError` 1314). A junction stores an absolute target, so a relative one is joined to the link's
/// directory. `mklink` is a `cmd` builtin; the crate forbids `unsafe`, so there is no `DeviceIoControl` call.
#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        link.parent().unwrap_or_else(|| Path::new(".")).join(target)
    };
    let output = std::process::Command::new("cmd")
        .raw_arg(format!("/C mklink /J \"{}\" \"{}\"", link.display(), target.display()))
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let message = format!(
        "mklink /J {} failed: {}{}",
        link.display(),
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Err(std::io::Error::other(message).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_is_no_link_is_told_from_a_read_that_failed() {
        use std::io::{Error as IoError, ErrorKind};
        assert!(not_a_link(&IoError::from(ErrorKind::InvalidInput)), "EINVAL");
        assert!(
            not_a_link(&IoError::from_raw_os_error(4390)),
            "Windows: not a reparse point"
        );
        for code in [2, 5, 13] {
            assert!(
                !not_a_link(&IoError::from_raw_os_error(code)),
                "error {code} is a failure"
            );
        }
        assert!(!not_a_link(&IoError::from(ErrorKind::PermissionDenied)));
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// A layout with `versions` installed (each with a dummy binary) and `current` at the last one.
    fn with_versions(home: &Path, versions: &[&str]) -> Layout {
        let layout = Layout::for_home(home);
        for text in versions {
            let dir = layout.version_dir(&version(text));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(binary_name()), format!("#!/bin/sh\necho {text}\n")).unwrap();
        }
        // A first install, then the last version: `previous` then names the oldest one.
        if let Some(first) = versions.first() {
            layout.swap_to(&version(first)).unwrap();
        }
        if let Some(last) = versions.last() {
            layout.swap_to(&version(last)).unwrap();
        }
        layout
    }

    #[test]
    fn a_fresh_layout_has_nothing_installed() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        assert_eq!(layout.root(), home.path().join(".local/lib/spidair"));
        assert_eq!(layout.bin_dir(), home.path().join(".local/bin"));
        assert_eq!(layout.current().unwrap(), None);
        assert_eq!(layout.previous().unwrap(), None);
        assert_eq!(layout.installed().unwrap(), Vec::new());
    }

    #[test]
    fn the_versions_are_read_oldest_first() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0", "0.10.0", "0.2.0"]);
        assert_eq!(
            layout.installed().unwrap(),
            vec![version("0.1.0"), version("0.2.0"), version("0.10.0")]
        );
        assert_eq!(layout.current().unwrap(), Some(version("0.2.0")));
        assert_eq!(layout.previous().unwrap(), Some(version("0.1.0")));
    }

    #[cfg(unix)]
    #[test]
    fn the_swap_is_a_relative_link_rename() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        let target = fs::read_link(layout.current_link()).unwrap();
        assert_eq!(target, Path::new("versions").join("0.1.0"));
        // no temporary links are left behind
        let names: Vec<String> = fs::read_dir(layout.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn swapping_remembers_the_previous_version() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        let old = layout.swap_to(&version("0.1.0")).unwrap();
        assert_eq!(old, Some(version("0.1.0")));
        let error = layout.swap_to(&version("0.2.0")).err().unwrap().to_string();
        assert!(error.contains("0.2.0 is not installed"), "{error}");
        fs::create_dir_all(layout.version_dir(&version("0.2.0"))).unwrap();
        fs::write(layout.binary(&version("0.2.0")), b"new").unwrap();
        assert_eq!(layout.swap_to(&version("0.2.0")).unwrap(), Some(version("0.1.0")));
        assert_eq!(layout.current().unwrap(), Some(version("0.2.0")));
        assert_eq!(layout.previous().unwrap(), Some(version("0.1.0")));
    }

    #[test]
    fn rollback_swaps_back_and_forth() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0", "0.2.0"]);
        assert_eq!(layout.current().unwrap(), Some(version("0.2.0")));
        assert_eq!(layout.rollback().unwrap(), (version("0.2.0"), version("0.1.0")));
        assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
        assert_eq!(layout.previous().unwrap(), Some(version("0.2.0")));
        assert_eq!(layout.rollback().unwrap(), (version("0.1.0"), version("0.2.0")));
    }

    #[test]
    fn rollback_needs_a_previous_version() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        let error = layout.rollback().err().unwrap().to_string();
        assert!(error.contains("no previous version"), "{error}");
    }

    #[test]
    fn rollback_refuses_a_previous_version_whose_directory_is_gone() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0", "0.2.0"]);
        fs::remove_dir_all(layout.version_dir(&version("0.1.0"))).unwrap();
        let error = layout.rollback().err().unwrap().to_string();
        assert!(error.contains("0.1.0 is not installed"), "{error}");
        assert_eq!(layout.current().unwrap(), Some(version("0.2.0")));
    }

    #[test]
    fn prune_keeps_the_newest_three_and_the_links() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.0.1", "0.0.2", "0.0.3", "0.0.4", "0.0.5"]);
        // current is 0.0.5; make 0.0.1 the rollback target so the "always keep" rule is visible.
        layout.swap_to(&version("0.0.1")).unwrap();
        layout.swap_to(&version("0.0.5")).unwrap();
        assert_eq!(layout.previous().unwrap(), Some(version("0.0.1")));
        let removed = layout.prune(KEEP).unwrap();
        assert_eq!(removed, vec![version("0.0.2")]);
        assert_eq!(
            layout.installed().unwrap(),
            vec![version("0.0.1"), version("0.0.3"), version("0.0.4"), version("0.0.5")]
        );
        assert_eq!(layout.current().unwrap(), Some(version("0.0.5")));
        assert_eq!(layout.previous().unwrap(), Some(version("0.0.1")));
        // Rolled back: the active version is the old one, and the rollback target is among the newest. Current stays.
        layout.rollback().unwrap();
        assert_eq!(layout.current().unwrap(), Some(version("0.0.1")));
        assert_eq!(layout.prune(KEEP).unwrap(), Vec::<Version>::new());
        assert!(layout.binary(&version("0.0.1")).is_file());
    }

    /// A running process keeps its version folder, even when the version is not among the newest ones and its binary was
    /// replaced (`... (deleted)`): the 2026-12-12 incident, where the install pruned the folder of the running spidair.
    #[test]
    fn prune_keeps_a_version_a_running_process_executes_from() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.0.1", "0.0.2", "0.0.3", "0.0.4", "0.0.5"]);
        let deleted = PathBuf::from(format!("{} (deleted)", layout.binary(&version("0.0.2")).display()));
        let running = [deleted, layout.binary(&version("0.0.3"))];
        assert_eq!(layout.prune_except(KEEP, &running).unwrap(), Vec::<Version>::new());
        assert_eq!(layout.installed().unwrap().len(), 5);
    }

    #[test]
    fn prune_removes_the_same_version_when_no_process_runs_it() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.0.1", "0.0.2", "0.0.3", "0.0.4", "0.0.5"]);
        assert_eq!(layout.prune_except(KEEP, &[]).unwrap(), vec![version("0.0.2")]);
    }

    /// The kernel reports the resolved path: a `HOME` that is a symlink still finds its running version.
    #[cfg(unix)]
    #[test]
    fn a_running_version_is_found_under_a_symlinked_home() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let home = dir.path().join("home");
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let layout = with_versions(&home, &["0.0.1", "0.0.2", "0.0.3", "0.0.4", "0.0.5"]);
        let resolved = layout.binary(&version("0.0.2")).canonicalize().unwrap();
        assert!(!resolved.starts_with(layout.root()));
        assert_eq!(layout.prune_except(KEEP, &[resolved]).unwrap(), Vec::<Version>::new());
    }

    /// On Linux, a real process: a copy of `sleep` runs from its version folder, then its binary is removed while it runs
    /// (the kernel then names `... (deleted)`). The prune must keep that folder.
    #[cfg(target_os = "linux")]
    #[test]
    fn prune_keeps_the_folder_of_a_real_process_whose_binary_was_removed() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.0.1", "0.0.2", "0.0.3", "0.0.4", "0.0.5"]);
        let binary = layout.binary(&version("0.0.2"));
        fs::copy("/bin/sleep", &binary).unwrap();
        // spawn returns once exec has happened, so the process's /proc/<pid>/exe is the copy before it is removed.
        let mut child = std::process::Command::new(&binary).arg("30").spawn().unwrap();
        fs::remove_file(&binary).unwrap();
        let removed = layout.prune(KEEP);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(removed.unwrap(), Vec::<Version>::new());
        assert!(layout.version_dir(&version("0.0.2")).is_dir());
    }

    #[test]
    fn a_checkout_binary_is_not_managed() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        assert!(layout.is_managed(&layout.binary(&version("0.1.0"))));
        assert!(!layout.is_managed(Path::new("/repo/engine/target/release/spidair")));
    }

    /// The operator's `~/.local/bin/spidair` is a link to `current/spidair`: its own path is outside the root, the file
    /// it resolves to is inside it, and it must count as managed (or `/update` refuses a release install as a dev build).
    #[cfg(unix)]
    #[test]
    fn the_bin_link_into_the_layout_is_managed() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let layout = with_versions(&home, &["0.1.0"]);
        let bin = home.join(".local/bin");
        fs::create_dir_all(&bin).unwrap();
        let link = bin.join("spidair");
        std::os::unix::fs::symlink(layout.current_link().join("spidair"), &link).unwrap();
        assert!(!link.starts_with(layout.root()), "the link's text is outside the root");
        assert!(layout.is_managed(&link));
    }

    /// A `HOME` that is itself a symlink (`/home -> /var/home` on Fedora Silverblue, or any home on a symlinked mount):
    /// `current_exe()` hands back the resolved path, and the release install it names must still count as managed.
    #[cfg(unix)]
    #[test]
    fn a_home_that_is_a_symlink_still_owns_its_release_install() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let home = dir.path().join("home");
        std::os::unix::fs::symlink(&real, &home).unwrap();
        let layout = with_versions(&home, &["0.1.0"]);
        let exe = layout.binary(&version("0.1.0")).canonicalize().unwrap();
        assert!(
            !exe.starts_with(layout.root()),
            "the resolved path leaves the unresolved root"
        );
        assert!(layout.is_managed(&exe));
        assert!(!layout.is_managed(&real.join("engine/target/release/spidair")));
    }

    /// A rollback link that cannot be written (a directory sits where the link belongs) must make the swap fail before
    /// `current` changes: a failed swap never leaves another version active.
    #[test]
    fn a_failed_swap_leaves_the_active_version_alone() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        assert_eq!(layout.previous().unwrap(), None);
        fs::create_dir_all(layout.previous_link()).unwrap();
        fs::create_dir_all(layout.version_dir(&version("0.2.0"))).unwrap();
        fs::write(layout.binary(&version("0.2.0")), b"new").unwrap();
        assert!(layout.swap_to(&version("0.2.0")).is_err());
        assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
    }

    /// `spidair install` and `install.sh` leave the same launcher on Windows.
    #[test]
    fn the_shim_is_the_one_of_the_install_script() {
        let script = include_str!("../../../tools/install.sh");
        assert!(script.contains(r#"printf '@echo off\r\n%s %%*\r\n' "$2" > "$bin/$1.cmd""#));
        assert!(script.contains(r#"write_shim spidair "\"%~dp0..\\lib\\spidair\\current\\$binary\"""#));
        assert_eq!(
            SHIM,
            "@echo off\r\n\"%~dp0..\\lib\\spidair\\current\\spidair.exe\" %*\r\n"
        );
    }

    /// A second copy in the way does not overwrite the first one that was kept.
    #[test]
    fn a_file_set_aside_never_replaces_one_kept_before() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        fs::create_dir_all(layout.bin_dir()).unwrap();
        let hand = layout.bin_dir().join(binary_name());
        let mut kept = Vec::new();
        for text in ["one", "two"] {
            // The launcher of the round before is a link on Unix: writing through it would change the install.
            fs::remove_file(layout.launcher()).ok();
            fs::write(&hand, text).unwrap();
            kept.extend(layout.place_launcher().unwrap());
        }
        let names: Vec<_> = kept
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [format!("{}.old", binary_name()), format!("{}.old-2", binary_name())]
        );
        assert_eq!(fs::read_to_string(&kept[0]).unwrap(), "one");
        assert_eq!(fs::read_to_string(&kept[1]).unwrap(), "two");
        assert_eq!(
            layout.place_launcher().unwrap(),
            Vec::<PathBuf>::new(),
            "its own launcher is not in the way"
        );
        assert!(layout.launcher().symlink_metadata().is_ok());
    }

    #[test]
    fn the_path_check_finds_the_spidair_that_starts_first() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        layout.place_launcher().unwrap();
        let (tools, empty) = (home.path().join("tools"), home.path().join("empty"));
        fs::create_dir_all(&tools).unwrap();
        fs::create_dir_all(&empty).unwrap();
        let hand = tools.join(binary_name());
        fs::write(&hand, "by hand").unwrap();
        let bin = layout.bin_dir().to_path_buf();
        let version = layout.version_dir(&version("0.1.0"));
        let check = |dirs: &[&PathBuf]| {
            let found = layout.check_path(&std::env::join_paths(dirs).unwrap());
            (found.on_path, found.other)
        };
        assert_eq!(check(&[&empty, &bin, &tools]), (true, None));
        assert_eq!(check(&[&empty, &tools, &bin]), (true, Some(hand.clone())));
        assert_eq!(check(&[&tools]), (false, Some(hand)));
        assert_eq!(check(&[&empty]), (false, None));
        assert_eq!(
            check(&[&version, &bin]),
            (true, None),
            "a version of the layout is no other spidair"
        );
    }

    /// The environment belongs to the whole process, so each case is this test again in a process of its own.
    #[test]
    fn the_install_is_found_in_home_and_an_empty_home_is_refused() {
        const CASE: &str = "SPIDAIR_TEST_HOME_CASE";
        if let Ok(case) = std::env::var(CASE) {
            let found = Layout::locate();
            if case == "empty" {
                let error = found.err().unwrap().to_string();
                assert!(error.contains("HOME is not set"), "{error}");
            } else {
                assert_eq!(found.unwrap().root(), Path::new("/home/somebody/.local/lib/spidair"));
            }
            return;
        }
        for (case, home) in [("set", "/home/somebody"), ("empty", "")] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "layout::tests::the_install_is_found_in_home_and_an_empty_home_is_refused",
                ])
                .env("HOME", home)
                .env(CASE, case)
                .output()
                .unwrap();
            assert!(out.status.success(), "{case}: {}", String::from_utf8_lossy(&out.stdout));
        }
    }

    /// "Nothing is installed" would let an update or a prune go on over an install it cannot read.
    #[cfg(unix)]
    #[test]
    fn an_install_that_cannot_be_read_is_an_error_and_not_an_empty_one() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        fs::create_dir_all(layout.root().parent().unwrap()).unwrap();
        // A file where the engine's folder belongs.
        fs::write(layout.root(), "").unwrap();
        assert!(layout.installed().is_err());
        assert!(layout.current().is_err());
        assert!(layout.previous().is_err());
    }

    /// An install made by hand (`current` is a real folder) has no version the updater knows.
    #[cfg(unix)]
    #[test]
    fn a_folder_in_place_of_the_link_names_no_version() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        fs::create_dir_all(layout.current_link()).unwrap();
        assert_eq!(layout.current().unwrap(), None);
    }

    /// Swapping away from a version whose folder is gone leaves nothing to roll back to: the older `previous` would name the
    /// version that is active now.
    #[test]
    fn a_swap_from_a_version_that_is_gone_leaves_no_rollback_target() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0", "0.2.0"]);
        fs::remove_dir_all(layout.version_dir(&version("0.2.0"))).unwrap();
        assert_eq!(layout.swap_to(&version("0.1.0")).unwrap(), Some(version("0.2.0")));
        assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
        assert_eq!(layout.previous().unwrap(), None);
        // Again, with no rollback link to remove.
        fs::create_dir_all(layout.version_dir(&version("0.3.0"))).unwrap();
        fs::write(layout.binary(&version("0.3.0")), b"new").unwrap();
        fs::remove_dir_all(layout.version_dir(&version("0.1.0"))).unwrap();
        layout.swap_to(&version("0.3.0")).unwrap();
        assert_eq!(layout.previous().unwrap(), None);
    }

    #[test]
    fn a_rollback_link_that_cannot_be_removed_stops_the_swap() {
        let home = tempfile::tempdir().unwrap();
        let layout = with_versions(home.path(), &["0.1.0"]);
        fs::create_dir_all(layout.version_dir(&version("0.2.0"))).unwrap();
        fs::write(layout.binary(&version("0.2.0")), b"new").unwrap();
        fs::remove_dir_all(layout.version_dir(&version("0.1.0"))).unwrap();
        fs::create_dir_all(layout.previous_link()).unwrap();
        assert!(layout.swap_to(&version("0.2.0")).is_err());
        assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
    }

    /// Windows: `current` and `previous` are directory junctions. Creating, reading and swapping them needs no privilege
    /// (a directory symlink needs Developer Mode or admin: `WinError` 1314), so these run natively on the Windows test
    /// machine (`wintest spidair-update`, filtered to `junctions::`).
    #[cfg(windows)]
    mod junctions {
        use super::*;

        #[test]
        fn a_swap_makes_a_junction_that_names_and_reaches_its_version() {
            let home = tempfile::tempdir().unwrap();
            let layout = with_versions(home.path(), &["0.1.0"]);
            assert!(layout.current_link().is_dir());
            let target = fs::read_link(layout.current_link()).unwrap();
            assert_eq!(target.file_name(), Some(OsStr::new("0.1.0")), "{}", target.display());
            assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
            assert!(layout.current_link().join(binary_name()).is_file());
        }

        #[test]
        fn a_swap_replaces_both_junctions_and_keeps_the_version_folders() {
            let home = tempfile::tempdir().unwrap();
            let layout = with_versions(home.path(), &["0.1.0", "0.2.0"]);
            assert_eq!(layout.current().unwrap(), Some(version("0.2.0")));
            assert_eq!(layout.previous().unwrap(), Some(version("0.1.0")));
            assert_eq!(layout.rollback().unwrap(), (version("0.2.0"), version("0.1.0")));
            assert_eq!(layout.current().unwrap(), Some(version("0.1.0")));
            assert_eq!(layout.previous().unwrap(), Some(version("0.2.0")));
            // Removing a junction removes the link and not the folder it points to: both binaries still run.
            assert!(layout.binary(&version("0.1.0")).is_file());
            assert!(layout.binary(&version("0.2.0")).is_file());
            let names: Vec<String> = fs::read_dir(layout.root())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                names.len(),
                3,
                "current, previous and versions, no temporary junction: {names:?}"
            );
        }

        /// Another build of the same version must not replace the files of a spidair that runs.
        #[test]
        fn a_running_program_is_found_and_a_closed_one_is_not() {
            let home = tempfile::tempdir().unwrap();
            let layout = with_versions(home.path(), &["0.1.0"]);
            assert!(!layout.is_running(&version("0.1.0")));
            let ping = Path::new(&std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join("PING.EXE");
            fs::copy(ping, layout.binary(&version("0.1.0"))).unwrap();
            let mut child = std::process::Command::new(layout.binary(&version("0.1.0")))
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let running = layout.is_running(&version("0.1.0"));
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(running);
            assert!(!layout.is_running(&version("0.1.0")));
        }

        #[test]
        fn a_real_directory_where_current_belongs_is_refused_and_kept() {
            let home = tempfile::tempdir().unwrap();
            let layout = Layout::for_home(home.path());
            fs::create_dir_all(layout.current_link()).unwrap();
            fs::write(layout.current_link().join("keep.txt"), b"not a link").unwrap();
            fs::create_dir_all(layout.version_dir(&version("0.2.0"))).unwrap();
            fs::write(layout.binary(&version("0.2.0")), b"new").unwrap();
            assert_eq!(layout.current().unwrap(), None, "a directory is not a version link");
            assert!(layout.swap_to(&version("0.2.0")).is_err());
            assert!(
                layout.current_link().join("keep.txt").is_file(),
                "the directory is not removed"
            );
        }
    }
}
