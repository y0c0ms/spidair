//! Opens an image in the system viewer: the bytes go to a new file in the temporary folder, and `xdg-open` (`open` on
//! macOS, `explorer` on Windows, which opens a file with its associated program) shows it. The fallback for a terminal
//! that draws no images.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// The number of the next image file this process writes.
static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

/// Writes `bytes` to a new file in the temporary folder, named `spidair-image-<pid>-<n>.<extension>` with this process's
/// next number, and returns its path.
///
/// # Errors
/// The file could not be written.
pub fn write_temp_file(bytes: &[u8], extension: &str) -> io::Result<PathBuf> {
    let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("spidair-image-{}-{n}.{extension}", std::process::id()));
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Starts the system viewer on `path`. Does not wait for it: a thread reaps the viewer's process when it ends.
///
/// # Errors
/// The viewer program could not be started.
pub fn open_in_system_viewer(path: &Path) -> io::Result<()> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(program)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
