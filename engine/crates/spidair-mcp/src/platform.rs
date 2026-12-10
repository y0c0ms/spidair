//! The one place that knows about file modes: the token files are readable and writable by their owner only.
// Off unix there are no file modes: `is_private` is always true, so its Result is never Err there.
#![cfg_attr(
    not(unix),
    allow(
        clippy::unnecessary_wraps,
        reason = "no file modes off unix, so the Result is never Err"
    )
)]

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Creates or truncates `path` for writing, with mode 0600 on Unix. The mode applies only when the file is created,
/// so callers remove an old file first.
pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// True when no group or other user can access the open file. Always true where file modes do not exist.
pub(crate) fn is_private(file: &File) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata()?.permissions().mode();
        let group_and_other = mode & 0o077;
        Ok(group_and_other == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(true)
    }
}
