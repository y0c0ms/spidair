//! Process trees for spidair: end a spawned child and every process it started.
//!
//! On Unix the callers keep their own `killpg` (the child leads its own process group), so [`ProcessTree`] does
//! nothing there. On Windows, `taskkill /T` reaches the live part of a tree, but not a grandchild whose parent has
//! already exited. A Job Object with `KILL_ON_JOB_CLOSE` reaches those too. On any other platform it is a no-op.
//!
//! The crate also owns the Win32 process FFI, so `pid_alive` lives here beside it: it tells a live
//! process from a stale pid, which is what keeps a crashed run's worktree lock from being honoured forever.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

#[cfg(windows)]
#[expect(unsafe_code, reason = "Win32 Job Object FFI, confined to this module")]
mod win;

/// The text of what a program printed, on Windows also in the code pages of the system.
pub mod output;
/// CPU, memory and GPU use of a process tree (the Jobs tab samples its rows with it; the `/proc` reader is Linux only).
pub mod usage;

/// Starts `cmd` in a new session (Node's `detached: true`, which Pi uses for bash): the child has no controlling
/// terminal, so a read of `/dev/tty` fails at once and `ps` shows no tty, and it leads its own process group, which
/// the callers' `killpg` ends. Call before the spawn.
#[cfg(unix)]
pub fn new_session(cmd: &mut tokio::process::Command) {
    // The closure runs between fork and exec and only calls setsid, which is safe there; the child is not a group
    // leader yet, so setsid succeeds.
    #[expect(
        unsafe_code,
        reason = "pre_exec runs between fork and exec: the closure only calls setsid"
    )]
    unsafe {
        cmd.pre_exec(|| nix::unistd::setsid().map(drop).map_err(std::io::Error::from));
    }
}

#[cfg(windows)]
pub use win::pid_alive;

/// Whether the process `pid` exists. A pid that cannot be probed counts as alive.
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None) {
        Ok(()) | Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

/// Keeps this process's standard handles to itself: a parent that gave it a pipe made the handle one that every child
/// inherits, also a child with streams of its own. A program left in the background then held the pipe open, and whoever read
/// it waited for that program. A child that is meant to have them (`Stdio::inherit`) still gets them. Call it at the start of
/// `main`. Elsewhere there is nothing to do: a child has the streams it is given.
pub fn keep_std_handles() {
    #[cfg(windows)]
    win::keep_std_handles();
}

/// What a bash command line on Windows starts with so that the programs it runs print UTF-8: it sets the code page of the
/// console they share. Windows PowerShell, `cmd` and most console tools print in that code page, 850 in western Europe, which
/// has no `€`. Give the command a console of its own (`CREATE_NO_WINDOW`), or the user's terminal is changed.
#[cfg(windows)]
pub fn utf8_console() -> String {
    format!(
        "'{}' 65001 >/dev/null 2>&1",
        system_program("chcp.com").replace('\\', "/")
    )
}

/// [`utf8_console`] for a `cmd` command line.
#[cfg(windows)]
pub fn utf8_console_cmd() -> String {
    format!("\"{}\" 65001 >nul 2>&1", system_program("chcp.com"))
}

/// The path of `name` in `System32`, whatever `PATH` says.
#[cfg(windows)]
fn system_program(name: &str) -> String {
    std::env::var_os("SystemRoot").map_or_else(
        || name.to_owned(),
        |root| {
            let path = std::path::PathBuf::from(root).join("System32").join(name);
            path.to_string_lossy().into_owned()
        },
    )
}

/// Reads the environment variable `key` and removes it from this process's environment, so the children this process
/// starts do not inherit it. Call it at the start of `main`, before any thread exists: removing a variable races with
/// another thread's read of the environment.
#[expect(
    unsafe_code,
    reason = "remove_var is unsafe in edition 2024; the caller calls this before any thread starts (see the doc)"
)]
pub fn take_env(key: &str) -> Option<std::ffi::OsString> {
    let value = std::env::var_os(key);
    if value.is_some() {
        // SAFETY: the caller is the single-threaded start of the process (see the doc above).
        unsafe { std::env::remove_var(key) };
    }
    value
}

/// Reads every variable whose name starts with `prefix` and removes it from this process's environment (see
/// [`take_env`]): the children this process starts do not inherit them. Names that are not Unicode are left alone. Call
/// it at the start of `main`, before any thread exists.
pub fn take_env_prefix(prefix: &str) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    // `vars_os` iterates a snapshot of the environment, so removing a variable in the loop does not skip any.
    let mut taken = Vec::new();
    for (key, _) in std::env::vars_os() {
        let Some(name) = key.to_str().filter(|name| name.starts_with(prefix)) else {
            continue;
        };
        let name = name.to_owned();
        if let Some(value) = take_env(&name) {
            taken.push((key, value));
        }
    }
    taken
}

/// The names of this process's threads (`None` where they are not listed): Linux reads `/proc/self/task`. Used for the
/// hand-over's log, so a report can say which threads an engine left running.
#[cfg(target_os = "linux")]
pub fn thread_names() -> Option<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
        .ok()?
        .filter_map(Result::ok)
        .map(|task| {
            std::fs::read_to_string(task.path().join("comm"))
                .map(|name| name.trim().to_owned())
                .unwrap_or_default()
        })
        .collect();
    names.sort();
    Some(names)
}

/// The names of this process's threads (`None` where they are not listed).
#[cfg(not(target_os = "linux"))]
pub fn thread_names() -> Option<Vec<String>> {
    None
}

/// Keeps this process running through the console's control events (Ctrl+C, Ctrl+Break, close, logoff, shutdown) while the
/// guard lives. The console still delivers each event to every process on it, so a child this process started gets it
/// and handles it as usual; only this process ignores it. Used by the Windows launcher, which waits for its engine.
#[cfg(windows)]
#[derive(Debug)]
pub struct ConsoleEventHold;

#[cfg(windows)]
impl ConsoleEventHold {
    /// Takes the hold. Errors when the process has no console to take it on.
    ///
    /// # Errors
    /// `SetConsoleCtrlHandler` fails.
    pub fn take() -> std::io::Result<Self> {
        win::set_console_event_hold(true)?;
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for ConsoleEventHold {
    fn drop(&mut self) {
        let _ = win::set_console_event_hold(false);
    }
}

/// Removes this process's Ctrl+C ignore, so that a shell it starts from now on can interrupt its jobs. Windows hands the
/// ignore down to every child: a spidair started by a program that ignores Ctrl+C, or with `CREATE_NEW_PROCESS_GROUP` (which
/// sets it), gives it to its shell, and the shell and its jobs then never see a `^C`. Unix needs none of this: portable-pty
/// resets the signals of the shell it starts.
///
/// # Errors
/// `SetConsoleCtrlHandler` fails.
#[cfg(windows)]
pub fn allow_ctrl_c() -> std::io::Result<()> {
    win::allow_ctrl_c()
}

/// The process ids of `pid` and of every process it started, as they run now. Found through the parent links: `/proc`
/// on Linux, `ps` on other Unix. Call it while `pid` lives: a process whose parent has exited is no longer found through
/// it. On Windows it is `pid` alone, since [`kill`] reaches the live tree there with `taskkill /T`.
#[cfg(unix)]
pub fn tree_pids(pid: u32) -> Vec<u32> {
    let links = parent_links();
    let mut tree = vec![pid];
    let mut next = 0;
    while let Some(&parent) = tree.get(next) {
        next += 1;
        let children: Vec<u32> = links
            .iter()
            .filter(|(_, ppid)| *ppid == parent)
            .map(|(child, _)| *child)
            .collect();
        for child in children {
            if !tree.contains(&child) {
                tree.push(child);
            }
        }
    }
    tree
}

/// `(pid, parent pid)` of every process that can be read.
#[cfg(target_os = "linux")]
fn parent_links() -> Vec<(u32, u32)> {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    procs
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let proc_id: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // `pid (comm) state ppid ...`: the command name may hold spaces and parentheses, so the fields follow the last `)`.
            let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()?;
            Some((proc_id, parent))
        })
        .collect()
}

/// `(pid, parent pid)` of every process `ps` lists.
#[cfg(all(unix, not(target_os = "linux")))]
fn parent_links() -> Vec<(u32, u32)> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

/// Ends each of `pids` now (SIGKILL on Unix; `taskkill /T` and the job on Windows, where each one takes its tree).
/// Errors are ignored: a process that already ended is the goal.
#[cfg(unix)]
pub fn kill(pids: &[u32]) {
    use nix::sys::signal::{Signal, kill as send};
    use nix::unistd::Pid;
    for pid in pids {
        // Pid 0 and negative values would signal a process group, so only positive ids are sent.
        if let Some(pid) = i32::try_from(*pid).ok().filter(|p| *p > 0) {
            let _ = send(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

/// Windows: only `pid`; [`kill`] ends its tree with `taskkill /T`.
#[cfg(windows)]
pub fn tree_pids(pid: u32) -> Vec<u32> {
    vec![pid]
}

/// Windows: [`ProcessTree::kill`] for each of `pids`.
#[cfg(windows)]
pub fn kill(pids: &[u32]) {
    for pid in pids {
        ProcessTree::assign(Some(*pid)).kill();
    }
}

/// Ends what a terminal's shell started, and its group. `shell` leads its own session. An interactive shell puts each job
/// in a process group of its own, so the shell's group is the shell alone: the groups of the processes under it are killed
/// too, and on Linux those of every process of its session, which finds a job whose parent has exited. A process that left
/// the session and lost its parent (a daemon) stays. `reaped`: the shell has exited and was waited for.
#[cfg(unix)]
pub fn kill_session(shell: u32, reaped: bool) {
    use nix::sys::signal::{Signal, kill as send, killpg};
    use nix::unistd::{Pid, getpgid, getpgrp};
    // Never for pid 0 or 1: the tree of 1 is every process.
    let Some(leader) = i32::try_from(shell).ok().filter(|_| !matches!(shell, 0 | 1)) else {
        return;
    };
    // A reaped shell has given its process id back: a process that has it now is somebody else's.
    if reaped && send(Pid::from_raw(leader), None).is_ok() {
        return;
    }
    // Read before the first kill: a process whose parent is gone is no longer found under the shell.
    let mut found = tree_pids(shell);
    found.extend(session_pids(leader));
    let mut groups: std::collections::BTreeSet<i32> = found
        .into_iter()
        .filter_map(|pid| getpgid(Some(Pid::from_raw(i32::try_from(pid).ok()?))).ok())
        .map(Pid::as_raw)
        .collect();
    groups.insert(leader);
    // Never signalled: the caller's own group (by number and as group 0), and group 1, since `killpg(1)` is `kill(-1)`,
    // every process of the user.
    groups.remove(&getpgrp().as_raw());
    groups.remove(&0);
    groups.remove(&1);
    for group in groups {
        let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
    }
}

/// Windows and other platforms: the shell's Job Object ends its tree (see [`ProcessTree`]).
#[cfg(not(unix))]
pub fn kill_session(_shell: u32, _reaped: bool) {}

/// The processes of session `leader`.
#[cfg(target_os = "linux")]
fn session_pids(leader: i32) -> Vec<u32> {
    use nix::unistd::{Pid, getsid};
    // Sorted by session and then the leader's taken, with no test of "is it the leader's" that could be turned around: a
    // list of every other session's processes here would kill everything the user runs.
    let mut sessions = std::collections::HashMap::<i32, Vec<u32>>::new();
    for (pid, _) in parent_links() {
        let asked = i32::try_from(pid).ok().map(Pid::from_raw);
        if let Some(session) = asked.and_then(|pid| getsid(Some(pid)).ok()) {
            sessions.entry(session.as_raw()).or_default().push(pid);
        }
    }
    sessions.remove(&leader).unwrap_or_default()
}

/// Other Unix: the session of a process is not listed; the process tree alone is used.
#[cfg(all(unix, not(target_os = "linux")))]
fn session_pids(_leader: i32) -> Vec<u32> {
    Vec::new()
}

/// Other platforms: the tree is not known, so only `pid` itself is listed; nothing is killed here.
#[cfg(not(any(unix, windows)))]
pub fn tree_pids(pid: u32) -> Vec<u32> {
    vec![pid]
}

/// Other platforms: nothing to kill with.
#[cfg(not(any(unix, windows)))]
pub fn kill(_pids: &[u32]) {}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    /// The variables of a prefix are taken out of this process (and returned with their values), the others stay, and a
    /// child started after the take sees none of them. The names carry this test's process id, so no other test reads them.
    #[cfg(unix)]
    #[test]
    #[expect(
        unsafe_code,
        reason = "a test sets variables of its own, under names no other test reads"
    )]
    fn take_env_prefix_removes_the_prefixed_variables_and_no_child_sees_them() {
        let prefix = format!("SPIDAIR_TAKE_TEST_{}_", std::process::id());
        let other = format!("SPIDAIR_TAKE_OTHER_{}", std::process::id());
        // SAFETY: no other test of this binary reads or sets these names.
        unsafe {
            std::env::set_var(format!("{prefix}ONE"), "1");
            std::env::set_var(format!("{prefix}TWO"), "2");
            std::env::set_var(&other, "kept");
        }
        let mut taken = take_env_prefix(&prefix);
        taken.sort();
        assert_eq!(
            taken,
            vec![
                (format!("{prefix}ONE").into(), "1".into()),
                (format!("{prefix}TWO").into(), "2".into()),
            ]
        );
        assert!(
            std::env::var_os(format!("{prefix}ONE")).is_none(),
            "removed from this process"
        );
        assert_eq!(std::env::var(&other).as_deref(), Ok("kept"), "another name is kept");
        let child = std::process::Command::new("sh").args(["-c", "env"]).output().unwrap();
        let env = String::from_utf8_lossy(&child.stdout);
        assert!(!env.contains(&prefix), "a child sees none of them: {env}");
        assert!(env.contains(&other), "a child keeps the other name");
        assert!(take_env_prefix(&prefix).is_empty(), "taken once: nothing is left");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_is_alive_until_it_was_waited_for() {
        assert!(pid_alive(std::process::id()));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert!(!pid_alive(child.id()));
        assert!(pid_alive(u32::MAX), "no pid that can be asked about: taken as alive");
    }

    /// Whether `pid` is a live process (a zombie has ended, so it does not count).
    #[cfg(target_os = "linux")]
    fn alive(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|state| state != "Z")
        })
    }

    /// The tree of `pid` once it has `want` processes (the shell and its sleeps start a moment after the spawn), or the
    /// tree of the last look after ten seconds.
    #[cfg(target_os = "linux")]
    fn tree_of_len(pid: u32, want: usize) -> Vec<u32> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let tree = tree_pids(pid);
            if tree.len() == want || std::time::Instant::now() > deadline {
                return tree;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Killing the tree ends the shell and both sleeps it started, and no process is left running.
    #[cfg(target_os = "linux")]
    #[test]
    fn kill_takes_every_descendant_of_the_tree() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 300 & sleep 300 & wait"])
            .spawn()
            .expect("sh");
        let tree = tree_of_len(child.id(), 3);
        kill(&tree);
        let _ = child.wait();
        assert_eq!(tree.len(), 3, "the shell and its two sleeps: {tree:?}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while tree.iter().any(|pid| alive(*pid)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let leftover: Vec<u32> = tree.iter().copied().filter(|pid| alive(*pid)).collect();
        assert!(leftover.is_empty(), "processes left after the kill: {leftover:?}");
    }

    /// A shell's jobs are each in a group of their own: `kill_session` reaches the one under the shell, and the one whose
    /// parent has exited.
    #[cfg(target_os = "linux")]
    #[test]
    fn kill_session_takes_the_jobs_in_their_own_groups() {
        use std::io::BufRead as _;

        // `set -m` puts each job in a process group of its own, as an interactive shell does. The second job's parent is a
        // subshell that exits at once, so only the session still names it. `setsid` execs: the child is no group leader.
        let mut child = std::process::Command::new("setsid")
            .args(["bash", "-c", "set -m; sleep 300 & echo $!; (sleep 300 & echo $!); wait"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("setsid bash");
        let mut lines = std::io::BufReader::new(child.stdout.take().expect("stdout")).lines();
        let mut id = || {
            lines
                .next()
                .expect("a line")
                .expect("text")
                .parse::<u32>()
                .expect("a pid")
        };
        let jobs = [id(), id()];
        // The second job says its id before its parent, the subshell, has exited: until then the tree still finds it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while tree_pids(child.id()).contains(&jobs[1]) {
            assert!(std::time::Instant::now() < deadline, "the subshell never exited");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        kill_session(child.id(), false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while jobs.iter().any(|pid| alive(*pid)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let left: Vec<u32> = jobs.into_iter().filter(|pid| alive(*pid)).collect();
        kill(&left);
        let _ = child.wait();
        assert!(left.is_empty(), "jobs left after the kill: {left:?}");
    }

    /// A process in the caller's own group is no shell of its own: the group, and so the caller, is not signalled. (A fault
    /// here ends this test's process.)
    #[cfg(target_os = "linux")]
    #[test]
    fn kill_session_never_signals_the_callers_own_group() {
        let mut child = std::process::Command::new("sleep").arg("300").spawn().expect("sleep");
        kill_session(child.id(), false);
        let runs = matches!(child.try_wait(), Ok(None));
        let _ = child.kill();
        let _ = child.wait();
        assert!(runs, "the process of the caller's group was killed");
    }

    /// A process that has the id of a reaped shell is not the shell: it is left alone.
    #[cfg(target_os = "linux")]
    #[test]
    fn kill_session_spares_whoever_has_a_reaped_shells_id() {
        use std::os::unix::process::CommandExt as _;

        let mut other = std::process::Command::new("sleep")
            .arg("300")
            .process_group(0)
            .spawn()
            .expect("sleep");
        kill_session(other.id(), true);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let spared = matches!(other.try_wait(), Ok(None));
        kill_session(other.id(), false);
        let _ = other.wait();
        assert!(spared, "the other process was killed");
    }

    /// A pid of 0 is never sent a signal (it would be the caller's whole process group).
    #[cfg(unix)]
    #[test]
    fn kill_ignores_pids_that_are_not_processes() {
        kill(&[0]);
    }
}

/// The process tree of one spawned child. Create it right after the spawn with [`ProcessTree::assign`].
#[cfg(windows)]
#[derive(Debug)]
pub struct ProcessTree {
    pid: Option<u32>,
    /// The job the child was put in. Dropping it closes the job; with `KILL_ON_JOB_CLOSE` that kills everything
    /// still in it, which is how a cancelled future takes its tree down.
    job: Option<std::os::windows::io::OwnedHandle>,
}

#[cfg(windows)]
impl ProcessTree {
    /// Puts process `pid` into a new Job Object with `KILL_ON_JOB_CLOSE`. Call right after spawn, before any await.
    /// Never fails: if the job cannot be made (no pid, `OpenProcess` or `AssignProcessToJobObject` fails, nested job
    /// refused), the tree keeps no job and [`ProcessTree::kill`] still runs the `taskkill` fallback.
    pub fn assign(pid: Option<u32>) -> Self {
        let job = pid.and_then(win::job_with_child);
        Self { pid, job }
    }

    /// Ends the whole tree now (cancel or time limit). First `taskkill /T /F /PID <pid>`, waited, which reaches the
    /// live part of the tree while the child is alive. Then `TerminateJobObject`, which reaches everything in the job,
    /// including grandchildren whose parent already exited. Errors are ignored (best effort).
    pub fn kill(&self) {
        if let Some(pid) = self.pid {
            win::taskkill_tree(pid);
        }
        if let Some(job) = &self.job {
            win::terminate(job);
        }
    }

    /// Whether a process of the tree still runs. Without a job nobody knows: no.
    pub fn is_running(&self) -> bool {
        self.job.as_ref().is_some_and(win::has_processes)
    }

    /// The child ended on its own. Clears `KILL_ON_JOB_CLOSE`, so processes it left behind keep running, as they do
    /// on Unix. Errors are ignored.
    pub fn release(&mut self) {
        if let Some(job) = &self.job {
            win::clear_kill_on_close(job);
        }
    }
}

/// The process tree of one spawned child. On Unix this is a no-op: the callers keep their `killpg`.
#[cfg(unix)]
#[derive(Debug)]
pub struct ProcessTree;

#[cfg(unix)]
impl ProcessTree {
    /// No-op on Unix: the pid is not needed, the callers keep their own process-group kill.
    pub fn assign(_pid: Option<u32>) -> Self {
        Self
    }

    /// No-op on Unix: the callers keep their own `killpg`.
    pub fn kill(&self) {}

    /// No-op on Unix: nothing is left to release.
    pub fn release(&mut self) {}
}

/// The process tree of one spawned child. On a platform with neither unix process groups nor Win32 Job Objects there is
/// nothing to assign: this is a no-op and the callers end the direct child alone.
#[cfg(not(any(unix, windows)))]
#[derive(Debug)]
pub struct ProcessTree;

#[cfg(not(any(unix, windows)))]
impl ProcessTree {
    /// No-op: this platform has no process tree to assign.
    pub fn assign(_pid: Option<u32>) -> Self {
        Self
    }

    /// No-op: nothing here can reach the tree.
    pub fn kill(&self) {}

    /// No-op: nothing was set up to release.
    pub fn release(&mut self) {}
}
