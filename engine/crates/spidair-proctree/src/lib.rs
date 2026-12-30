//! Process trees for spidair: end a spawned child and every process it started.
//!
//! On Unix the callers keep their own `killpg` (the child leads its own process group), so [`ProcessTree`] does
//! nothing there. On Windows, `taskkill /T` reaches the live part of a tree, but not a grandchild whose parent has
//! already exited. A Job Object with `KILL_ON_JOB_CLOSE` reaches those too. On any other platform it is a no-op.
//!
//! The crate also owns the Win32 process FFI, so `pid_alive` (Windows only) lives here beside it: it tells a live
//! process from a stale pid, which is what keeps a crashed run's worktree lock from being honoured forever.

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
