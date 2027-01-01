//! Platform-specific permission check for the daemon file. Only unix can check the 0600 mode.

use std::fs::File;

/// Refuses a file whose mode grants any access to group or others. Unix only.
#[cfg(unix)]
pub(crate) fn check_private(file: &File, path: &str) -> crate::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(crate::Error::InsecureFile(path.to_owned()));
    }
    Ok(())
}

/// Off unix there are no mode bits to check. The daemon file lives in the per-user browser profile directory, whose
/// ACL already limits it to the user (the same reliance `create_private_dir` has on Windows), so the file is read.
#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "same signature as the unix check, so the caller does not change per platform"
)]
pub(crate) fn check_private(_file: &File, _path: &str) -> crate::Result<()> {
    Ok(())
}
