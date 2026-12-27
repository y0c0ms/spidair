//! The file-system I/O of the crate: the pane files that the sesync bridge reads (`reporter.ts` `writePaneFile` and
//! `removePaneFile`), and the process lookup that tells a live owner of a pane file from a stale one. Herdr commands go
//! out as `Effect::RunProcess`. Errors are ignored, as in the TypeScript: the phone loses one pane, nothing else depends
//! on the file.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes of pane files made in this process, for their temp names.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// Atomic replace of `dir/file`: write `<file>.<pid>.<write>.tmp`, then rename it over the target, so a reader never
/// sees a half-written record and two writers never share a temp file.
pub(crate) fn write_pane_file(dir: &Path, file: &str, pid: u32, contents: &str) {
    let _ = write_atomic(dir, file, pid, contents);
}

fn write_atomic(dir: &Path, file: &str, pid: u32, contents: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(file);
    let write = WRITES.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{file}.{pid}.{write}.tmp"));
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, &path)
}

/// [`write_pane_file`] for what only the user may read: the file, and the directory if it is made here.
pub(crate) fn write_private_file(dir: &Path, file: &str, pid: u32, contents: &str) {
    let _ = write_private(dir, file, pid, contents);
}

fn write_private(dir: &Path, file: &str, pid: u32, contents: &str) -> io::Result<()> {
    let mut make = fs::DirBuilder::new();
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    make.recursive(true).create(dir)?;
    let tmp = dir.join(format!("{file}.{pid}.tmp"));
    // One left by a crash may have another mode.
    let _ = fs::remove_file(&tmp);
    options
        .write(true)
        .create_new(true)
        .open(&tmp)?
        .write_all(contents.as_bytes())?;
    fs::rename(&tmp, dir.join(file))
}

/// Removes `dir/file`. A missing file is not an error.
pub(crate) fn remove_pane_file(dir: &Path, file: &str) {
    let _ = fs::remove_file(dir.join(file));
}

/// Removes `dir/file` only when its record names `pid` as the process that wrote it. A file of another process (the
/// parent's pane, after a child exited) or one that cannot be read is left alone.
pub(crate) fn remove_pane_file_of_pid(dir: &Path, file: &str, pid: u32) {
    let path = dir.join(file);
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let recorded = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|record| record.get("pid").and_then(serde_json::Value::as_u64));
    if recorded == Some(u64::from(pid)) {
        let _ = fs::remove_file(path);
    }
}

/// What the operating system says about a pid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Process {
    /// No live process has the pid: none was started with it, it exited (an exited process that is not reaped counts
    /// as exited), or the pid was never in use.
    Gone,
    /// A live process has the pid. `image` is the file name of its executable (`spidair`, `spidair.exe`), `None` when
    /// the system does not show it (a process of another user).
    Running { image: Option<String> },
}

/// The pid of a live spidair other than `pid` that wrote `dir/file`, when there is one. A record of a pid that is gone,
/// a record of `pid` itself, an unreadable file, no file, and a live process that is not spidair (a reused pid) are not
/// a live owner, so the pane file may be replaced. `process` is [`process`]; tests inject their own.
pub(crate) fn live_foreign_owner(dir: &Path, file: &str, pid: u32, process: &dyn Fn(u32) -> Process) -> Option<u32> {
    let text = fs::read_to_string(dir.join(file)).ok()?;
    let recorded = serde_json::from_str::<serde_json::Value>(&text)
        .ok()?
        .get("pid")?
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())?;
    let live_spidair = matches!(process(recorded), Process::Running { image: Some(image) } if is_spidair_image(&image));
    (recorded != pid && live_spidair).then_some(recorded)
}

/// Whether an executable's file name is spidair's: `spidair`, or `spidair.exe` on Windows.
pub(crate) fn is_spidair_image(image: &str) -> bool {
    image.eq_ignore_ascii_case("spidair") || image.eq_ignore_ascii_case("spidair.exe")
}

/// The process `pid` names now. Linux reads `/proc` (a zombie is exited), other unix asks `ps`, Windows asks
/// `tasklist`. A pid the lookup cannot answer for is gone, so its record is replaced.
#[cfg(target_os = "linux")]
pub(crate) fn process(pid: u32) -> Process {
    let dir = Path::new("/proc").join(pid.to_string());
    // The state is the field after the command name, which is in parentheses and may hold spaces.
    let stat = fs::read_to_string(dir.join("stat")).unwrap_or_default();
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    if matches!(state, None | Some("Z" | "X")) {
        return Process::Gone;
    }
    let image = fs::read_link(dir.join("exe"))
        .ok()
        .and_then(|exe| exe.file_name().map(|name| name.to_string_lossy().into_owned()))
        // A running binary that was replaced on disk reads `spidair (deleted)`.
        .map(|name| name.strip_suffix(" (deleted)").unwrap_or(&name).to_owned());
    Process::Running { image }
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn process(pid: u32) -> Process {
    use std::process::{Command, Stdio};
    // `stat` first (`Z` is a zombie), then the command, which is a path on macOS.
    let Ok(out) = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat=", "-o", "comm="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Process::Gone;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if !out.status.success() || text.is_empty() {
        return Process::Gone;
    }
    let (stat, command) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    if stat.starts_with('Z') {
        return Process::Gone;
    }
    let image = command
        .trim()
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Process::Running { image }
}

#[cfg(windows)]
pub(crate) fn process(pid: u32) -> Process {
    use std::process::{Command, Stdio};
    // One CSV line per live process with the pid: its image name comes first in quotes. Any other output is no task.
    let Ok(out) = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Process::Gone;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(quoted) = text.lines().next().and_then(|line| line.trim().strip_prefix('"')) else {
        return Process::Gone;
    };
    let image = quoted
        .split('"')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Process::Running { image }
}

#[cfg(test)]
mod race_tests {
    use std::sync::Barrier;

    use super::*;

    /// How many of 300 writes of `text` to the pane file in `dir` failed.
    fn failed_writes(dir: &Path, start: &Barrier, text: &str) -> usize {
        start.wait();
        (0..300)
            .filter(|_| write_atomic(dir, "a.json", 7, text).is_err())
            .count()
    }

    /// Two threads of one process writing one pane file: with the pid alone in the temp name, one rename found the other's
    /// temp file gone.
    #[test]
    fn two_writes_of_one_pane_file_at_once_both_succeed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (start, path) = (Barrier::new(2), dir.path());
        std::thread::scope(|scope| {
            let one = scope.spawn(|| failed_writes(path, &start, "one"));
            let two = scope.spawn(|| failed_writes(path, &start, "two"));
            assert_eq!(one.join().expect("writer"), 0, "a write failed");
            assert_eq!(two.join().expect("writer"), 0, "a write failed");
        });
        let left = fs::read_to_string(path.join("a.json")).expect("the file");
        assert!(left == "one" || left == "two", "{left:?}");
        assert_eq!(fs::read_dir(path).expect("dir").count(), 1, "no temp file is left");
    }
}
