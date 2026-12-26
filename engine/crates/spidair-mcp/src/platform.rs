//! The one place that knows about file modes: the token files are readable and writable by their owner only.
// Off unix there are no file modes: `is_private` is always true, so its Result is never Err there.
#![cfg_attr(
    not(unix),
    allow(
        clippy::unnecessary_wraps,
        reason = "no file modes off unix, so the Result is never Err"
    )
)]

use std::fs::File;
use std::io;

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
