//! Writing a file for `edit` and `write`. The new content goes to a temp file beside it and is renamed over it, so a
//! write that fails (a full disk, a quota) or a process that dies in the middle leaves the old content.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use spidair_types::{replace_file, temp_beside};

/// Puts `bytes` in the file at `path`, off the runtime's thread.
pub(crate) async fn save(path: PathBuf, bytes: Vec<u8>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || save_with(&path, &bytes, new_file, replace_file))
        .await
        .map_err(io::Error::other)?
}

/// A file that was not there before.
fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// [`save`] with the making of the temp file and the rename injected.
fn save_with(
    path: &Path,
    bytes: &[u8],
    make: impl Fn(&Path) -> io::Result<File>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    // Only a plain file with one name has content that a rename can keep whole, and that stays the same file to everyone
    // else. A new file, a pipe, a device and a hard link are written in place. A link is followed, and stays.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(old) = fs::metadata(&target).ok().filter(alone) else {
        return fs::write(path, bytes);
    };
    // A file the user may not write stays refused: a rename over it would not ask.
    OpenOptions::new().write(true).open(&target)?;
    let tmp = temp_beside(&target);
    let mut file = match make(&tmp) {
        Ok(file) => file,
        // A folder that takes no new file still lets its file be written, and so does a name too long for a longer one
        // beside it. Any other failure (a full disk) is the write's: writing in place would empty the file first.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidFilename
            ) =>
        {
            return fs::write(&target, bytes);
        }
        Err(e) => return Err(e),
    };
    let saved = if same_owner(&old, &file.metadata()?) {
        file.write_all(bytes)
            .and_then(|()| file.set_permissions(old.permissions()))
            .and_then(|()| file.sync_data())
            .and_then(|()| {
                drop(file);
                rename(&tmp, &target)
            })
    } else {
        // Renamed over it, another user's file would become ours.
        Err(io::ErrorKind::ResourceBusy.into())
    };
    if saved.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    match saved {
        // A file mounted on its own cannot be renamed over.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy => fs::write(&target, bytes),
        other => other,
    }
}

#[cfg(unix)]
fn alone(meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    meta.is_file() && meta.nlink() == 1
}

#[cfg(not(unix))]
fn alone(meta: &Metadata) -> bool {
    meta.is_file()
}

#[cfg(unix)]
fn same_owner(old: &Metadata, new: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (old.uid(), old.gid()) == (new.uid(), new.gid())
}

#[cfg(not(unix))]
fn same_owner(_old: &Metadata, _new: &Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_rename_that_fails_leaves_the_old_content_and_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        fs::write(&file, "old").unwrap();
        let fail = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::StorageFull));
        let err = save_with(&file, b"new", new_file, fail).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(names(dir.path()), ["f.txt"]);
    }

    #[test]
    fn a_file_mounted_on_its_own_is_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        fs::write(&file, "old").unwrap();
        let busy = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::ResourceBusy));
        save_with(&file, b"new", new_file, busy).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(names(dir.path()), ["f.txt"]);
    }

    /// The old file is still there under another name (as it is for a reader that has it open) until the new one is whole.
    #[cfg(unix)]
    #[test]
    fn the_new_content_arrives_by_a_rename_and_keeps_the_mode() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.sh");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).unwrap();
        let before = fs::metadata(&file).unwrap().ino();
        save_with(&file, b"new", new_file, replace_file).unwrap();
        let after = fs::metadata(&file).unwrap();
        assert_ne!(after.ino(), before, "a new file was renamed into place");
        assert_eq!(after.permissions().mode() & 0o777, 0o750);
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(names(dir.path()), ["run.sh"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link_and_a_hard_link_stays_one_file() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink("real", &link).unwrap();
        save_with(&link, b"through the link", new_file, replace_file).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "through the link");

        let other = dir.path().join("other-name");
        fs::hard_link(&real, &other).unwrap();
        let before = fs::metadata(&real).unwrap().ino();
        save_with(&real, b"both names", new_file, replace_file).unwrap();
        assert_eq!(fs::metadata(&real).unwrap().ino(), before);
        assert_eq!(fs::read_to_string(&other).unwrap(), "both names");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_and_a_link_to_a_missing_one_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("not-yet", &link).unwrap();
        save_with(&link, b"new", new_file, replace_file).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(dir.path().join("not-yet")).unwrap(), "new");
        save_with(&dir.path().join("plain"), b"x", new_file, replace_file).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("plain")).unwrap(), "x");
    }

    #[test]
    fn a_temp_file_that_cannot_be_made_for_a_full_disk_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "old").unwrap();
        let full = |_: &Path| Err(io::Error::from(io::ErrorKind::StorageFull));
        let err = save_with(&file, b"new", full, replace_file).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
    }

    /// The temp name is longer than the file's: the longest names are written in place.
    #[test]
    fn a_file_with_the_longest_name_is_still_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("n".repeat(250));
        fs::write(&file, "old").unwrap();
        save_with(&file, b"new", new_file, replace_file).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }

    /// Renamed over it, another user's file would become ours. (Run as root, everything is root's and nothing shows.)
    #[cfg(unix)]
    #[test]
    fn a_file_of_another_owner_is_not_the_same() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let mine = fs::metadata(dir.path()).unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "x").unwrap();
        assert!(same_owner(&mine, &fs::metadata(&file).unwrap()));
        let root = fs::metadata("/").unwrap();
        assert_eq!(
            same_owner(&root, &mine),
            root.uid() == mine.uid() && root.gid() == mine.gid()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_is_refused_and_a_read_only_folder_is_not() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "old").unwrap();
        let mode = |path: &Path, m: u32| fs::set_permissions(path, fs::Permissions::from_mode(m)).unwrap();
        mode(&file, 0o444);
        // Root may write anything: nothing to show then.
        if OpenOptions::new().write(true).open(&file).is_ok() {
            return;
        }
        let err = save_with(&file, b"new", new_file, replace_file).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        mode(&file, 0o644);
        mode(dir.path(), 0o555);
        let saved = save_with(&file, b"new", new_file, replace_file);
        mode(dir.path(), 0o755);
        saved.unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }
}
