//! Process trees for spidair: end a spawned child and every process it started.
//!
//! On Unix the callers keep their own `killpg` (the child leads its own process group), so [`ProcessTree`] does
//! nothing there. On Windows, `taskkill /T` reaches the live part of a tree, but not a grandchild whose parent has
//! already exited. A Job Object with `KILL_ON_JOB_CLOSE` reaches those too. On any other platform it is a no-op.
//!
//! The crate also owns the Win32 process FFI, so `pid_alive` (Windows only) lives here beside it: it tells a live
//! process from a stale pid, which is what keeps a crashed run's worktree lock from being honoured forever.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

#[cfg(windows)]
#[expect(unsafe_code, reason = "Win32 Job Object FFI, confined to this module")]
mod win;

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
