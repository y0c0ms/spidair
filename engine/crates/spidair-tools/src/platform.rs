//! Platform specific process handling for the bash tool: shell lookup, own process group, group kill, exit codes
//! and private output files.

#[cfg(unix)]
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::{Mutex, MutexGuard, PoisonError};

use spidair_proctree::ProcessTree;
use tokio::process::Command;

use crate::leftover::Purpose;

/// How long a terminated group gets to exit before it is killed.
#[cfg(unix)]
const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The first `name` on `PATH` that exists.
fn find_on_path(name: &str) -> Option<PathBuf> {
    spidair_types::path_dirs()
        .iter()
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// A command's text in a script file, removed when dropped. The shell runs the file rather than `-c command`, so the
/// text is not in the shell's argv: `pgrep -f` and `pkill -f` in the command would otherwise match the tool's own shell.
pub(crate) struct Script {
    path: PathBuf,
}

impl Script {
    /// Writes `command` to a new private file in the temp folder, byte for byte.
    pub(crate) fn write(command: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("spidair-cmd-{}-{n}.sh", std::process::id()));
        // Created before the guard exists: a failed create must not remove a file that was there already.
        let mut file = create_private(&path)?;
        let script = Self { path };
        let written = file.write_all(command.as_bytes());
        drop(file);
        written.map(|()| script)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `shell script` in `cwd`, stdin closed, stdout and stderr piped, in its own process group. On Windows with a console of its
/// own that is set to UTF-8 (see `spidair_proctree::utf8_console`).
pub(crate) fn shell_command(shell: &Path, script: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(shell);
    // The shell reads the script itself, so `$0`, the line numbers and the messages are those of `bash script`.
    #[cfg(windows)]
    cmd.arg("-c")
        .arg(format!("{}; . \"$0\"", spidair_proctree::utf8_console()));
    cmd.arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    own_group(&mut cmd);
    cmd
}

/// Pi's lookup (`getShellConfig`): `/bin/bash`, then `bash` on `PATH`, then `sh`. The `Option` is for the signature's
/// sake: unlike Windows, unix always has a shell to fall back on.
#[cfg(unix)]
pub fn find_shell() -> Option<PathBuf> {
    let bin_bash = Path::new("/bin/bash");
    if bin_bash.exists() {
        return Some(bin_bash.to_path_buf());
    }
    Some(find_on_path("bash").unwrap_or_else(|| PathBuf::from("sh")))
}

/// Starts the command in its own session, with no controlling terminal (Node's `detached: true`), leading its own
/// process group, so [`kill_group`] can end everything it starts. Call before the spawn.
#[cfg(unix)]
pub fn own_group(cmd: &mut Command) {
    spidair_proctree::new_session(cmd);
}

/// Sends `signal` to the group led by `pid`; a group that is gone already is fine.
#[cfg(unix)]
fn signal_group(pid: u32, signal: nix::sys::signal::Signal) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), signal);
    }
}

/// Set by [`end_everything_at_exit`].
static ONE_SHOT: AtomicBool = AtomicBool::new(false);

/// For a run that answers one prompt and exits (`-p`): whoever waits for it gets a machine without its programs back, so also
/// what a command detached (`nohup server &`) ends with it. Call it before the first command.
pub fn end_everything_at_exit() {
    ONE_SHOT.store(true, Ordering::Relaxed);
}

/// Whether what a command of this [`Purpose`] left running ends when the engine does.
fn ends_with_engine(purpose: Purpose) -> bool {
    match purpose {
        Purpose::Session => true,
        Purpose::Detached => ONE_SHOT.load(Ordering::Relaxed),
        Purpose::Opened => false,
    }
}

/// The process groups of the commands that have not ended, and of the killed ones whose SIGKILL is still due: each with
/// that time once it has had its SIGTERM. The engine's exit ends them all (see [`finish_group_kills`]).
#[cfg(unix)]
static GROUPS: Mutex<BTreeMap<u32, Option<std::time::Instant>>> = Mutex::new(BTreeMap::new());

#[cfg(unix)]
fn groups() -> MutexGuard<'static, BTreeMap<u32, Option<std::time::Instant>>> {
    GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A command runs in the group led by `pid`.
#[cfg(unix)]
pub(crate) fn group_started(pid: u32) {
    groups().insert(pid, None);
}

/// The groups in which an ended command left something running (`server &`) that ends with the engine.
#[cfg(unix)]
static LEFT: Mutex<Vec<u32>> = Mutex::new(Vec::new());

#[cfg(unix)]
fn left() -> MutexGuard<'static, Vec<u32>> {
    LEFT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a group that was led by the ended process `leader` still has a process. The system gives a process id to nobody
/// while a group has that number, so a process with the number `leader` is somebody else's, and so is its group.
#[cfg(unix)]
fn is_left(leader: u32) -> bool {
    let Ok(pid) = i32::try_from(leader) else {
        return false;
    };
    let pid = nix::unistd::Pid::from_raw(pid);
    nix::sys::signal::killpg(pid, None).is_ok() && nix::sys::signal::kill(pid, None).is_err()
}

/// The command of group `pid` ended on its own. What it left running goes on, until the engine ends or for good (see
/// [`ends_with_engine`]).
#[cfg(unix)]
pub(crate) fn group_ended(pid: u32, _tree: ProcessTree, purpose: Purpose) {
    groups().remove(&pid);
    let mut left = left();
    left.retain(|pid| is_left(*pid));
    if ends_with_engine(purpose) && is_left(pid) {
        left.push(pid);
    }
}

/// Before the process ends (an exit, or a restart's exec): SIGTERM to every group still running a command, then SIGKILL to
/// each one that lives past its grace. Waits for that, 2 s at most. Nobody else does it: the tasks that would are not run
/// to their end once the engine's main returns.
///
/// What ended commands left running gets the SIGHUP of a terminal that closes: a script's own `nohup` holds. After a run of
/// one prompt it is ended as the commands are.
#[cfg(unix)]
pub fn finish_group_kills() {
    for pid in std::mem::take(&mut *left()).into_iter().filter(|pid| is_left(*pid)) {
        if ONE_SHOT.load(Ordering::Relaxed) {
            groups().insert(pid, None);
        } else {
            signal_group(pid, nix::sys::signal::Signal::SIGHUP);
        }
    }
    let at = std::time::Instant::now() + KILL_GRACE;
    let due: Vec<FinalKill> = std::mem::take(&mut *groups())
        .into_iter()
        .map(|(pid, terminated)| {
            if terminated.is_none() {
                signal_group(pid, nix::sys::signal::Signal::SIGTERM);
            }
            FinalKill {
                pid,
                at: terminated.unwrap_or(at),
            }
        })
        .collect();
    drop(due);
}

/// The SIGKILL that follows a group's SIGTERM, sent when this is dropped. Dropped before its time (the runtime stops: the
/// engine exits), it gives the group the rest of its grace first, so a command that ignores SIGTERM does not outlive the
/// engine and one that cleans up on it still can.
#[cfg(unix)]
struct FinalKill {
    pid: u32,
    at: std::time::Instant,
}

#[cfg(unix)]
impl FinalKill {
    /// Whether the group still has a process. The shell itself is reaped here when it has exited: at the runtime's end
    /// nobody else does, and a zombie would count as one.
    fn group_lives(&self) -> bool {
        let Ok(pid) = i32::try_from(self.pid) else {
            return false;
        };
        let pid = nix::unistd::Pid::from_raw(pid);
        let _ = nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG));
        nix::sys::signal::killpg(pid, None).is_ok()
    }
}

#[cfg(unix)]
impl Drop for FinalKill {
    fn drop(&mut self) {
        while std::time::Instant::now() < self.at {
            if !self.group_lives() {
                groups().remove(&self.pid);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        signal_group(self.pid, nix::sys::signal::Signal::SIGKILL);
        groups().remove(&self.pid);
    }
}

/// Ends the group led by `pid`: SIGTERM now, SIGKILL after a grace period (for members that ignore SIGTERM), which the
/// engine's exit does not skip (see [`FinalKill`]).
#[cfg(unix)]
pub fn kill_group(pid: u32, _tree: &ProcessTree) {
    signal_group(pid, nix::sys::signal::Signal::SIGTERM);
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        let kill = FinalKill {
            pid,
            at: std::time::Instant::now() + KILL_GRACE,
        };
        groups().insert(pid, Some(kill.at));
        rt.spawn(async move {
            tokio::time::sleep(KILL_GRACE).await;
            drop(kill);
        });
    } else {
        signal_group(pid, nix::sys::signal::Signal::SIGKILL);
    }
}

/// The exit code, or 128 + signal for a process killed by a signal (the shell convention).
#[cfg(unix)]
pub(crate) fn exit_code(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.code().or_else(|| status.signal().map(|s| 128 + s))
}

/// Creates a new file only the user may read (output can carry private data); never follows an existing path.
#[cfg(unix)]
pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options().write(true).create_new(true).mode(0o600).open(path)
}

/// Pi's lookup on Windows: Git Bash in Program Files, Git Bash of `git.exe` on `PATH`, then `bash.exe` on `PATH`.
#[cfg(windows)]
pub fn find_shell() -> Option<PathBuf> {
    let known = ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| PathBuf::from(dir).join(r"Git\bin\bash.exe"));
    known
        .chain(git_bash_of_git_on_path())
        .find(|p| p.is_file())
        .or_else(|| find_on_path("bash.exe"))
}

/// `<root>\bin\bash.exe` of the Git for Windows whose `git.exe` is on `PATH` (`git var GIT_SHELL_PATH`).
#[cfg(windows)]
fn git_bash_of_git_on_path() -> Option<PathBuf> {
    let git = find_on_path("git.exe")?;
    let out = std::process::Command::new(git)
        .args(["var", "GIT_SHELL_PATH"])
        .output()
        .ok()?;
    let shell = String::from_utf8(out.stdout).ok()?;
    let root = shell.trim().replace('/', "\\");
    let root = root.to_ascii_lowercase().ends_with(r"\usr\bin\sh.exe").then(|| {
        let n = root.len() - r"\usr\bin\sh.exe".len();
        root[..n].to_string()
    })?;
    Some(PathBuf::from(root).join(r"bin\bash.exe"))
}

/// Windows: the Job Object of each command ends its tree when the process ends, so no list is kept.
#[cfg(windows)]
pub(crate) fn group_started(_pid: u32) {}

/// The jobs in which an ended command left something running (`server &`) that ends with the engine: a job that closes ends
/// its processes, however the engine ends.
#[cfg(windows)]
static LEFT: std::sync::Mutex<Vec<ProcessTree>> = std::sync::Mutex::new(Vec::new());

/// The command ended on its own. What it left running goes on, until the engine ends or for good (see [`ends_with_engine`]).
#[cfg(windows)]
pub(crate) fn group_ended(_pid: u32, mut tree: ProcessTree, purpose: Purpose) {
    let mut left = LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    left.retain(ProcessTree::is_running);
    if ends_with_engine(purpose) {
        left.push(tree);
    } else {
        tree.release();
    }
}

/// Windows: ends what the ended commands left running. The commands that still run end with the process.
#[cfg(windows)]
pub fn finish_group_kills() {
    LEFT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
}

/// Starts the command in a new process group without a console window (pair it with a [`ProcessTree`]). Call before
/// the spawn.
#[cfg(windows)]
pub fn own_group(cmd: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// Ends the process tree: the tree ends the child and everything it started, including a grandchild whose
/// parent already exited. Windows has no graceful group signal, so this is a hard kill.
#[cfg(windows)]
pub fn kill_group(_pid: u32, tree: &ProcessTree) {
    tree.kill();
}

/// The exit code.
#[cfg(windows)]
pub(crate) fn exit_code(status: ExitStatus) -> Option<i32> {
    status.code()
}

/// Creates a new file; never opens an existing path.
#[cfg(windows)]
pub(crate) fn create_private(path: &Path) -> io::Result<File> {
    File::options().write(true).create_new(true).open(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The group of a shell that has ended is known by its number, until the number is somebody else's.
    #[test]
    fn a_group_is_left_while_it_has_a_process_and_no_new_leader() {
        use std::os::unix::process::CommandExt as _;

        let start = |script: &str| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", script]).process_group(0).stdout(Stdio::null());
            cmd.spawn().unwrap()
        };
        let mut shell = start("sleep 30 & exit 0");
        shell.wait().unwrap();
        assert!(is_left(shell.id()), "its sleep runs");
        signal_group(shell.id(), nix::sys::signal::Signal::SIGKILL);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while is_left(shell.id()) {
            assert!(std::time::Instant::now() < deadline, "nothing runs in it");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // A process that got the number leads a group of its own.
        let mut other = start("exec sleep 30");
        assert!(!is_left(other.id()));
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(!is_left(u32::MAX));
    }

    /// The shell of a system without `/bin/bash` (NixOS, some containers) is the one on `PATH`.
    #[test]
    fn a_program_is_found_on_path_with_its_folder() {
        let sh = find_on_path("sh").unwrap();
        assert!(
            sh.is_absolute() && sh.is_file() && sh.ends_with("sh"),
            "{}",
            sh.display()
        );
        assert_eq!(find_on_path("spidair-no-such-program"), None);
    }
}
