//! Content hashes and the atomic file writes of the store.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

/// Distinguishes the temp files of concurrent writes.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// The lowercase hex SHA-256 of `bytes`.
pub(crate) fn hash(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in &Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The hash of the file at `path`; `None` when there is no such file.
pub(crate) fn hash_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(hash(&bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The permission bits of the file at `path`, where the system has them.
#[cfg(unix)]
pub(crate) fn mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).ok().map(|m| m.permissions().mode())
}

#[cfg(not(unix))]
pub(crate) const fn mode(_path: &Path) -> Option<u32> {
    None
}

/// Gives the file at `path` the bits [`mode`] read.
#[cfg(unix)]
pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the Unix one can fail")]
pub(crate) const fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Writes `bytes` to `path` through a temp file in the same directory and a rename, so a reader never sees half a
/// file. An existing file keeps its permissions.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("blob");
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp: PathBuf = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let result = write_once(&tmp, path, bytes);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_once(tmp: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    drop(file);
    if let Ok(meta) = fs::metadata(path) {
        fs::set_permissions(tmp, meta.permissions())?;
    }
    spidair_types::replace_file(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_sha256_hex() {
        assert_eq!(
            hash(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hash_file_is_none_for_a_missing_file_and_an_error_for_any_other_read_failure() {
        let dir = tempfile::TempDir::new().expect("dir");
        assert_eq!(hash_file(&dir.path().join("missing")).expect("missing file"), None);
        let err = hash_file(dir.path()).expect_err("a directory is not a file");
        assert_ne!(err.kind(), io::ErrorKind::NotFound, "{err}");
        fs::write(dir.path().join("f"), b"").expect("write");
        assert_eq!(hash_file(&dir.path().join("f")).expect("empty file"), Some(hash(b"")));
    }
}
