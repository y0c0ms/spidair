//! Helpers shared by the session test binaries: a fresh temp dir and Pi's context of a session file.
//! Paths are resolved at run time: nextest sets `CARGO_MANIFEST_DIR` to the remapped package dir (`--workspace-remap`),
//! and scratch goes to `std::env::temp_dir()` (honours `TMP` on Windows, `TMPDIR` on Unix).
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

/// The package dir at run time (the compile-time path only when run outside cargo or nextest).
pub(crate) fn manifest_dir() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
}

/// A fresh directory under the system temp dir (per-run `TMP` on winvm1).
pub(crate) fn temp_dir() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "session-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Pi's context of `path` via node, or `None` when node or the Pi build is not on this machine.
pub(crate) fn pi_context(path: &Path) -> Option<Value> {
    let script = manifest_dir().join("tests/pi_context.mjs");
    let out = Command::new("node").arg(script).arg(path).output().ok()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("Cannot find module") || err.contains("ERR_MODULE_NOT_FOUND"),
            "pi failed: {err}"
        );
        return None;
    }
    Some(serde_json::from_slice(&out.stdout).unwrap())
}
