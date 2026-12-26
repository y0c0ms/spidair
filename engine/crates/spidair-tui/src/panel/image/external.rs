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

/// Starts the system viewer on `path`. Does not wait for it.
///
/// # Errors
/// The viewer program could not be started.
pub fn open_in_system_viewer(path: &Path) -> io::Result<()> {
    let (program, _) = opener(std::env::consts::OS);
    start(Command::new(program).arg(path))
}

/// Opens the web address `url` in the computer's browser. Does not wait for it.
///
/// # Errors
/// The program that opens addresses could not be started.
pub fn open_in_system_browser(url: &str) -> io::Result<()> {
    let (_, address) = opener(std::env::consts::OS);
    let mut command = Command::new(address[0]);
    start(command.args(&address[1..]).arg(url))
}

/// The program that shows a file on the system `os`, and the command that opens a web address there. `explorer` takes some
/// addresses for folders, so Windows gets its handler for addresses instead.
fn opener(os: &str) -> (&'static str, &'static [&'static str]) {
    match os {
        "macos" => ("open", &["open"]),
        "windows" => ("explorer", &["rundll32", "url.dll,FileProtocolHandler"]),
        _ => ("xdg-open", &["xdg-open"]),
    }
}

/// Starts `command` with no terminal; a thread reaps its process when it ends.
fn start(command: &mut Command) -> io::Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_opens_files_and_addresses_its_own_way() {
        assert_eq!(opener("macos"), ("open", &["open"][..]));
        assert_eq!(opener("linux"), ("xdg-open", &["xdg-open"][..]));
        assert_eq!(
            opener("windows"),
            ("explorer", &["rundll32", "url.dll,FileProtocolHandler"][..])
        );
    }

    /// The programs start for real, in a copy of this test whose `PATH` has only the test's own.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_and_an_address_are_handed_to_the_desktops_opener() {
        use std::os::unix::fs::PermissionsExt as _;
        const CHILD: &str = "SPIDAIR_TEST_OPENER";
        if std::env::var_os(CHILD).is_some() {
            open_in_system_viewer(Path::new("/a/picture.png")).unwrap();
            open_in_system_browser("https://a.example/?q=1&r=2").unwrap();
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (program, opened) = (dir.path().join("xdg-open"), dir.path().join("opened"));
        std::fs::write(&program, format!("#!/bin/sh\necho \"$@\" >> {}\n", opened.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ran = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "panel::image::external::tests::a_file_and_an_address_are_handed_to_the_desktops_opener",
            ])
            .env(CHILD, "1")
            .env("PATH", dir.path())
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let mut lines = Vec::new();
        for _ in 0..500 {
            let text = std::fs::read_to_string(&opened).unwrap_or_default();
            lines = text.lines().map(str::to_owned).collect();
            if lines.len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        lines.sort();
        assert_eq!(lines, ["/a/picture.png", "https://a.example/?q=1&r=2"]);
    }
}
