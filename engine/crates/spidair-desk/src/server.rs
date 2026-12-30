//! The X server that draws into memory: its start, its cookie and the connection to it.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use x11rb::rust_connection::{DefaultStream, RustConnection};

use crate::{Error, Result};

/// The largest size the display can grow to. The server keeps this much memory (32 MB).
pub(crate) const LARGEST: (u16, u16) = (3840, 2160);
/// The name X gives the cookie's scheme.
const COOKIE: &str = "MIT-MAGIC-COOKIE-1";
/// "Any address" in a cookie file.
const ANY_ADDRESS: u16 = 0xffff;

/// A display that runs: its number and the file with its cookie.
#[derive(Debug, Clone)]
pub(crate) struct Address {
    pub(crate) number: u32,
    pub(crate) cookies: PathBuf,
}

/// Starts the server. Its files go to `dir`, which only this user can read.
pub(crate) fn start(dir: &Path) -> Result<(Child, Address)> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut cookie = [0_u8; 16];
    getrandom::fill(&mut cookie).map_err(|error| Error::Server(error.to_string()))?;
    let cookies = dir.join(format!("cookie-{}", std::process::id()));
    fs::remove_file(&cookies).ok();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&cookies)?
        .write_all(&cookie_entry(&cookie))?;
    let (width, height) = LARGEST;
    let mut child = Command::new("Xvfb")
        .args(["-displayfd", "1", "-nolisten", "tcp", "-noreset", "-screen", "0"])
        .arg(format!("{width}x{height}x24"))
        .arg("-auth")
        .arg(&cookies)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Ctrl+C in the terminal is not for it.
        .process_group(0)
        .spawn()
        .map_err(not_started)?;
    let mut line = String::new();
    if let Some(out) = child.stdout.take() {
        // The server writes its number when it takes connections, or closes the pipe when it cannot start.
        BufReader::new(out).read_line(&mut line)?;
    }
    let Ok(number) = line.trim().parse() else {
        stop(&mut child);
        return Err(Error::Server("Xvfb did not start".to_owned()));
    };
    let address = Address { number, cookies };
    fs::write(dir.join(CURRENT), format!("{number}\n{}\n", address.cookies.display()))?;
    Ok((child, address))
}

/// Why a program did not start: the operator can install a missing one.
fn not_started(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => Error::Missing,
        _ => Error::Io(error),
    }
}

/// The file that names the running display, for another spidair that shows the same browser.
const CURRENT: &str = "display";

/// The display another spidair started.
pub(crate) fn running(dir: &Path) -> Result<Address> {
    let text = fs::read_to_string(dir.join(CURRENT))?;
    let mut lines = text.lines();
    let number = lines.next().and_then(|line| line.parse().ok());
    match (number, lines.next()) {
        (Some(number), Some(cookies)) => Ok(Address {
            number,
            cookies: cookies.into(),
        }),
        _ => Err(Error::Server("no display runs".to_owned())),
    }
}

/// Ends the server. It is asked first, so that it takes its socket away; one that does not listen is killed after a second.
pub(crate) fn stop(child: &mut Child) {
    // The child was not waited for yet, so the number is still its own.
    if let Ok(pid) = i32::try_from(child.id()) {
        kill(Pid::from_raw(pid), Signal::SIGTERM).ok();
    }
    for _ in 0..100 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().ok();
    child.wait().ok();
}

/// One entry of an X cookie file, good for any address: the length of each field comes before it, big-endian.
fn cookie_entry(cookie: &[u8]) -> Vec<u8> {
    let mut entry = ANY_ADDRESS.to_be_bytes().to_vec();
    for field in [b"".as_slice(), b"", COOKIE.as_bytes(), cookie] {
        entry.extend(u16::try_from(field.len()).unwrap_or(0).to_be_bytes());
        entry.extend(field);
    }
    entry
}

/// Connects to the display.
pub(crate) fn connect(address: &Address) -> Result<RustConnection> {
    let entry = fs::read(&address.cookies)?;
    let cookie = entry.get(entry.len().saturating_sub(16)..).unwrap_or_default();
    let socket = UnixStream::connect(format!("/tmp/.X11-unix/X{}", address.number))?;
    let (stream, _) = DefaultStream::from_unix_stream(socket)?;
    RustConnection::connect_to_stream_with_auth_info(stream, 0, COOKIE.into(), cookie.to_vec())
        .map_err(|error| Error::Server(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_asked_to_end_and_killed_when_it_does_not_listen() {
        let run = |trap: &str| {
            let script = format!("trap '{trap}' TERM; echo ready; while :; do sleep 0.05; done");
            let mut child = Command::new("sh")
                .args(["-c", &script])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut ready = String::new();
            BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut ready)
                .unwrap();
            stop(&mut child);
            child.try_wait().unwrap().expect("ended and waited for")
        };
        assert_eq!(run("exit 7").code(), Some(7), "it ends by itself when it can");
        assert_eq!(run("").code(), None, "killed");
    }

    #[test]
    fn a_cookie_entry_has_each_length_before_its_field() {
        let entry = cookie_entry(&[7; 16]);
        assert_eq!(entry[..6], [0xff, 0xff, 0, 0, 0, 0]);
        assert_eq!(entry[6..8], [0, 18]);
        assert_eq!(&entry[8..26], COOKIE.as_bytes());
        assert_eq!(entry[26..], [&[0, 16][..], &[7; 16]].concat());
    }

    #[test]
    fn a_missing_program_is_told_from_one_that_fails() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        assert!(matches!(not_started(NotFound.into()), Error::Missing));
        assert!(matches!(not_started(PermissionDenied.into()), Error::Io(_)));
    }

    #[test]
    fn the_running_display_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(running(dir.path()).is_err());
        fs::write(dir.path().join(CURRENT), "104\n/run/cookie\n").unwrap();
        let address = running(dir.path()).unwrap();
        assert_eq!((address.number, address.cookies), (104, PathBuf::from("/run/cookie")));
    }
}
