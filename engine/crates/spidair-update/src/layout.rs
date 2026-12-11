//! The install layout: `~/.local/lib/spidair/versions/<version>/spidair`, the `current` and `previous` symlinks, and
//! the atomic swap between versions.
//!
//! The swap is `symlink` to a temporary name in the same directory, then `rename` over `current`: on Unix a reader
//! sees either the old version or the new one, never a missing or half-made link. The version directory the link names
//! was fully written and preflighted before the swap, so a failed install never leaves `current` pointing at it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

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

    /// Removes all but the newest `keep` versions, always keeping `current` and `previous`. Returns what was removed.
    pub fn prune(&self, keep: usize) -> Result<Vec<Version>> {
        let keep_set: BTreeSet<Version> = self
            .installed()?
            .into_iter()
            .rev()
            .take(keep)
            .chain(self.current()?)
            .chain(self.previous()?)
            .collect();
        let mut removed = Vec::new();
        for version in self.installed()? {
            if !keep_set.contains(&version) {
                fs::remove_dir_all(self.version_dir(&version))?;
                removed.push(version);
            }
        }
        Ok(removed)
    }
}

/// The version a link names, when it is a link to `versions/<version>`.
fn read_version_link(link: &Path) -> Result<Option<Version>> {
    match fs::read_link(link) {
        Ok(target) => Ok(target
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| Version::parse(name).ok())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // Not a symlink (EINVAL on Unix): this is not a versioned install.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Ok(None),
        Err(e) => Err(e.into()),
    }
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

/// Renames `temp` over `link`. On Unix the rename replaces the old link atomically; Windows refuses to rename over an
/// existing file, so the old link is removed first (the window is one unlink, and no Windows release is published
/// yet: see `docs/engine/UPDATE.md`).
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

/// Windows deletes a directory symlink only with `RemoveDirectory`: `remove_file` refuses it with "Access is denied".
/// A real directory at the link's place is not a link, so it is still refused (as on Unix), not removed.
#[cfg(windows)]
fn remove_link_entry(link: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt as _;
    if fs::symlink_metadata(link)?.file_type().is_symlink_dir() {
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

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    // A directory symlink needs Developer Mode (or admin) on Windows; the layout targets a link, not a copy.
    std::os::windows::fs::symlink_dir(target, link)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
