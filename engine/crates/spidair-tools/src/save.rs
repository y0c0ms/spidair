//! Writing a file for `edit` and `write`. The new content goes to a temp file beside it and is renamed over it, so a
//! write that fails (a full disk, a quota) or a process that dies in the middle leaves the old content.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use spidair_types::{create_like, replace_file, temp_beside};

/// Puts `bytes` in the file at `path`, off the runtime's thread.
pub(crate) async fn save(path: PathBuf, bytes: Vec<u8>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || save_with(&path, &bytes, &DISK))
        .await
        .map_err(io::Error::other)?
}

/// The steps of a save that a test stands in for.
struct Disk {
    /// The temp file, made with the permissions of the file it is to replace.
    make: fn(&Path, &Path) -> io::Result<File>,
    rename: fn(&Path, &Path) -> io::Result<()>,
    put: fn(&mut File, &[u8]) -> io::Result<()>,
}

const DISK: Disk = Disk {
    make: create_like,
    rename: replace_file,
    put: File::write_all,
};

/// Writes over the file at `path`, which cannot be renamed over. What makes it longer goes first and is taken back when
/// it does not fit: a full disk then leaves the old content, not the start of the new one. A pipe or a device takes the
/// bytes as they come.
fn in_place(path: &Path, bytes: &[u8], put: fn(&mut File, &[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return put(&mut file, bytes);
    }
    let old = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if let Some(more) = bytes.get(old..) {
        file.seek(SeekFrom::Start(meta.len()))?;
        if let Err(e) = put(&mut file, more) {
            file.set_len(meta.len()).ok();
            return Err(e);
        }
        file.seek(SeekFrom::Start(0))?;
    }
    put(&mut file, &bytes[..old.min(bytes.len())])?;
    file.set_len(bytes.len() as u64)
}

/// [`save`] on the steps of `disk`.
fn save_with(path: &Path, bytes: &[u8], disk: &Disk) -> io::Result<()> {
    let &Disk { make, rename, put } = disk;
    // Only a plain file with one name has content that a rename can keep whole, and that stays the same file to everyone
    // else. A new file, a pipe, a device and a hard link are written in place. A link is followed, and stays.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(old) = fs::metadata(&target).ok().filter(alone) else {
        return in_place(path, bytes, put);
    };
    // A file the user may not write stays refused: a rename over it would not ask.
    OpenOptions::new().write(true).open(&target)?;
    let tmp = temp_beside(&target);
    // Made with the old file's permissions: the new content is never open to more than the old one was.
    let mut file = match make(&tmp, &target) {
        Ok(file) => file,
        // A folder that takes no new file still lets its file be written, and so does a name too long for a longer one
        // beside it. Any other failure (a full disk) is the write's: writing in place would empty the file first.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidFilename
            ) =>
        {
            return in_place(&target, bytes, put);
        }
        Err(e) => return Err(e),
    };
    let saved = take_owner(&old, &file).and_then(|ours| {
        if !ours {
            // Renamed over it, another user's file would become ours.
            return Err(io::ErrorKind::ResourceBusy.into());
        }
        put(&mut file, bytes)?;
        // After the write: writing clears the set-user-id and set-group-id bits.
        file.set_permissions(old.permissions())?;
        file.sync_data()?;
        drop(file);
        rename(&tmp, &target)
    });
    if saved.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    match saved {
        // A file mounted on its own cannot be renamed over.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy => in_place(&target, bytes, put),
        other => other,
    }
}

/// Whether `file` has the owner and group of `old`, or could be given its group (one the user is in).
#[cfg(unix)]
fn take_owner(old: &Metadata, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    if file.metadata()?.gid() != old.gid() {
        std::os::unix::fs::fchown(file, None, Some(old.gid())).ok();
    }
    Ok(same_owner(old, &file.metadata()?))
}

#[cfg(not(unix))]
fn take_owner(old: &Metadata, file: &File) -> io::Result<bool> {
    Ok(same_owner(old, &file.metadata()?))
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
        let full = Disk {
            rename: |_, _| Err(io::ErrorKind::StorageFull.into()),
            ..DISK
        };
        let err = save_with(&file, b"new", &full).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(names(dir.path()), ["f.txt"]);
    }

    #[test]
    fn a_file_mounted_on_its_own_is_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        fs::write(&file, "old").unwrap();
        let busy = Disk {
            rename: |_, _| Err(io::ErrorKind::ResourceBusy.into()),
            ..DISK
        };
        save_with(&file, b"new", &busy).unwrap();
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
        save_with(&file, b"new", &DISK).unwrap();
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
        save_with(&link, b"through the link", &DISK).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "through the link");

        let other = dir.path().join("other-name");
        fs::hard_link(&real, &other).unwrap();
        let before = fs::metadata(&real).unwrap().ino();
        save_with(&real, b"both names", &DISK).unwrap();
        assert_eq!(fs::metadata(&real).unwrap().ino(), before);
        assert_eq!(fs::read_to_string(&other).unwrap(), "both names");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_and_a_link_to_a_missing_one_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("not-yet", &link).unwrap();
        save_with(&link, b"new", &DISK).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(dir.path().join("not-yet")).unwrap(), "new");
        save_with(&dir.path().join("plain"), b"x", &DISK).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("plain")).unwrap(), "x");
    }

    #[test]
    fn a_temp_file_that_cannot_be_made_for_a_full_disk_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "old").unwrap();
        let full = Disk {
            make: |_, _| Err(io::ErrorKind::StorageFull.into()),
            ..DISK
        };
        let err = save_with(&file, b"new", &full).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
    }

    /// The temp name is longer than the file's: the longest names are written in place.
    #[test]
    fn a_file_with_the_longest_name_is_still_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("n".repeat(250));
        fs::write(&file, "old").unwrap();
        save_with(&file, b"new", &DISK).unwrap();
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
        let err = save_with(&file, b"new", &DISK).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        mode(&file, 0o644);
        mode(dir.path(), 0o555);
        let saved = save_with(&file, b"new", &DISK);
        mode(dir.path(), 0o755);
        saved.unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }

    /// Only the owner may read the file: so it is with the temp file that gets the new content.
    #[cfg(unix)]
    #[test]
    fn the_temp_file_is_as_closed_as_the_old_one_while_it_is_written() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".env");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let look = Disk {
            put: |f, bytes| {
                let mode = f.metadata()?.permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "while it is written: {mode:o}");
                f.write_all(bytes)
            },
            ..DISK
        };
        save_with(&file, b"secret", &look).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "secret");
    }

    /// A write that stops half way, as a full disk stops it.
    fn half(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        file.write_all(&bytes[..bytes.len() / 2])?;
        Err(io::ErrorKind::StorageFull.into())
    }

    /// Where the file is written in place (mounted on its own, another user's), a full disk leaves what was there.
    #[test]
    fn a_write_in_place_that_does_not_fit_leaves_the_old_content() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        fs::write(&file, "the old content").unwrap();
        let err = in_place(&file, &[b'x'; 100], half).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_to_string(&file).unwrap(), "the old content");
    }

    /// A shorter and a longer content each replace the whole file.
    #[test]
    fn a_write_in_place_leaves_the_new_content_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        for text in [
            "12345678",
            "abc",
            "",
            "a longer one than before",
            "a longer one than BEFORE",
        ] {
            in_place(&file, text.as_bytes(), File::write_all).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
    }

    /// A file of a group the user is in, but not the one a new file gets, is renamed over and keeps its group.
    #[cfg(unix)]
    #[test]
    fn a_file_of_another_group_keeps_it_and_arrives_by_a_rename() {
        use std::os::unix::fs::{MetadataExt as _, chown};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "old").unwrap();
        let first = fs::metadata(&file).unwrap().gid();
        // A group of the user's beside the first one; a user with one group has nothing to show.
        let groups = std::process::Command::new("id").arg("-G").output().unwrap().stdout;
        let other = String::from_utf8(groups)
            .unwrap()
            .split_whitespace()
            .filter_map(|g| g.parse::<u32>().ok())
            .find(|g| *g != first && chown(&file, None, Some(*g)).is_ok());
        let Some(other) = other else {
            return;
        };
        let before = fs::metadata(&file).unwrap().ino();
        save_with(&file, b"new", &DISK).unwrap();
        let after = fs::metadata(&file).unwrap();
        assert_eq!(after.gid(), other);
        assert_ne!(after.ino(), before, "renamed into place, not written over");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    }
}
