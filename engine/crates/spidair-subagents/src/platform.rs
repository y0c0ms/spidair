//! Process-group handling per OS: a child runs in its own process group, so stopping it also stops what it started.
//! Also the file rules for run files, which differ on Windows.

use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use spidair_proctree::ProcessTree;

/// The JSON-lines event log of a run. Windows refuses to rename a directory while any file under it is open, even
/// one opened with `FILE_SHARE_DELETE`, so there the log holds no handle between lines and opens the file per line.
/// Elsewhere one handle stays open, as before.
pub(crate) struct EventLog {
    path: PathBuf,
    file: Option<File>,
}

impl EventLog {
    /// Creates the log file at `path` (appending to an existing one) and keeps it open where that does not block
    /// renaming the run directory.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let file = open_append(path)?;
        let held = (!cfg!(windows)).then_some(file);
        Ok(Self {
            path: path.to_owned(),
            file: held,
        })
    }

    /// Appends `line` and a newline (unless it has one already).
    pub(crate) fn write_line(&mut self, line: &[u8]) -> io::Result<()> {
        let newline: &[u8] = if line.ends_with(b"\n") { b"" } else { b"\n" };
        let write = |file: &mut File| file.write_all(line).and_then(|()| file.write_all(newline));
        match &mut self.file {
            Some(file) => write(file),
            None => write(&mut open_append(&self.path)?),
        }
    }
}

/// Opens `path` for appending, creating it. The handle lets the file be deleted while it is open, as on Unix:
/// Windows needs `FILE_SHARE_DELETE` for that.
fn open_append(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_WRITE: u32 = 0x2;
        const FILE_SHARE_DELETE: u32 = 0x4;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    options.open(path)
}

/// Starts the process started by `cmd` in its own session, with no controlling terminal (as the bash tool does, Node's
/// `detached: true`), leading its own process group, so [`kill_group`] still ends the whole tree.
#[cfg(unix)]
pub(crate) fn own_group(cmd: &mut tokio::process::Command) {
    spidair_proctree::new_session(cmd);
}

/// Puts the process started by `cmd` into a new process group.
#[cfg(windows)]
pub(crate) fn own_group(cmd: &mut tokio::process::Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
}

/// Whether a process with `pid` exists (a signal-0 probe). A pid that cannot be probed counts as alive.
#[cfg(unix)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None) {
        Ok(()) | Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

/// The start time of process `pid`, in clock ticks since boot (Linux, `/proc/<pid>/stat` field 22): with the pid, it tells
/// the owner of a run from a process that reused its pid. `None` where the platform keeps no such record.
#[cfg(target_os = "linux")]
pub(crate) fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may hold spaces: the fields after its last `)` start at the state (field 3).
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// The start time of process `pid`; no record on this platform.
#[cfg(not(target_os = "linux"))]
pub(crate) fn process_start(_pid: u32) -> Option<u64> {
    None
}

/// Whether a process with `pid` exists. The Win32 probe lives in `spidair-proctree`, the crate that holds the Win32
/// process FFI.
#[cfg(windows)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    spidair_proctree::pid_alive(pid)
}

/// Asks the process group led by `pid` to exit (SIGTERM). A group that is already gone is not an error.
#[cfg(unix)]
pub(crate) fn term_group(pid: u32) {
    signal_group(pid, nix::sys::signal::Signal::SIGTERM);
}

/// Kills the process group led by `pid` (SIGKILL). A group that is already gone is not an error.
#[cfg(unix)]
pub(crate) fn kill_group(pid: u32, _tree: &ProcessTree) {
    // A bash command runs in a session of its own (setsid), so killpg does not reach it: find the descendants by
    // their parent links while the child still lives, then end the group and every descendant found.
    let descendants = spidair_proctree::tree_pids(pid);
    signal_group(pid, nix::sys::signal::Signal::SIGKILL);
    spidair_proctree::kill(&descendants);
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: nix::sys::signal::Signal) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), signal);
    }
}

/// Asks the process tree of `pid` to close with `taskkill /T`, the closest Windows has to SIGTERM. Windows has no
/// signals: a console process without a window ignores this, and [`kill_group`] ends it after the grace period.
/// Blocks; call it off the async runtime.
#[cfg(windows)]
pub(crate) fn term_group(pid: u32) {
    taskkill(pid, &[]);
}

/// Ends the process tree of `pid`: the tree ends the child and everything it started, including a grandchild whose
/// parent already exited, which `taskkill /T` alone cannot reach. Blocks; call it off the async runtime.
#[cfg(windows)]
pub(crate) fn kill_group(_pid: u32, tree: &ProcessTree) {
    tree.kill();
}

/// Runs `taskkill /T <extra> /PID <pid>`. A tree that is already gone is not an error.
#[cfg(windows)]
fn taskkill(pid: u32, extra: &[&str]) {
    use std::process::{Command, Stdio};
    let _ = Command::new("taskkill")
        .arg("/T")
        .args(extra)
        .args(["/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_file_does_not_block_renaming_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        let mut log = EventLog::open(&run.join("events.jsonl")).unwrap();
        log.write_line(b"{}").unwrap();
        log.write_line(b"{\"n\":2}\n").unwrap();
        // Works on every OS: a log that is open (or was) must not keep its run directory from being renamed.
        std::fs::rename(&run, dir.path().join("moved")).unwrap();
        drop(log);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("moved/events.jsonl")).unwrap(),
            "{}\n{\"n\":2}\n"
        );
    }

    /// Elsewhere than on Windows the log keeps its file: a run directory that is moved takes its later lines with it.
    #[cfg(not(windows))]
    #[test]
    fn a_line_after_the_directory_moved_lands_in_the_same_log() {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        let mut log = EventLog::open(&run.join("events.jsonl")).unwrap();
        log.write_line(b"{\"n\":1}").unwrap();
        std::fs::rename(&run, dir.path().join("moved")).unwrap();
        log.write_line(b"{\"n\":2}").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("moved/events.jsonl")).unwrap(),
            "{\"n\":1}\n{\"n\":2}\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_live_process_has_a_start_time_and_an_ended_one_has_none() {
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let own = process_start(std::process::id()).unwrap();
        let later = process_start(child.id()).unwrap();
        assert!(own <= later, "this process ({own}) started before its child ({later})");
        // `wait` closes the child's stdin, which ends it.
        child.wait().unwrap();
        assert_eq!(process_start(child.id()), None);
    }

    /// A bash command runs in a session of its own, outside the child's process group: `kill_group` ends it too.
    /// Unix only: `setsid` and the process-group kill it tests do not exist on Windows (the Job Object is used there).
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_group_ends_a_descendant_in_its_own_session() {
        use tokio::io::AsyncBufReadExt as _;
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "setsid sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped());
        own_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let line = lines.next_line().await.unwrap().unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        assert!(
            pid_alive(grandchild),
            "the setsid command is running before the kill: line {line:?}"
        );
        let pid = child.id().unwrap();
        kill_group(pid, &ProcessTree::assign(Some(pid)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pid_alive(grandchild) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!pid_alive(grandchild), "the setsid command {grandchild} is gone");
        let _ = child.wait().await;
    }
}
