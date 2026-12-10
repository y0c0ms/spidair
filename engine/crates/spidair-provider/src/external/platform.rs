//! Process setup and tree kill: an own process group and `killpg` on Unix, a Job Object on Windows.

use spidair_proctree::ProcessTree;
use tokio::process::Command;

/// Own process group, so the whole tree can be ended.
#[cfg(unix)]
pub(super) fn prepare(cmd: &mut Command) {
    cmd.process_group(0);
}

/// No console window for the child.
#[cfg(windows)]
pub(super) fn prepare(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Kills the process tree of `pid`. A tree that is gone already is fine.
#[cfg(unix)]
#[expect(
    clippy::unused_async,
    reason = "same signature as on Windows, where the tree is ended"
)]
pub(super) async fn kill_tree(pid: u32, _tree: &ProcessTree) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
}

/// Kills the process tree of `pid`: the tree ends the child and everything it started, including a grandchild whose
/// parent already exited.
#[cfg(windows)]
#[expect(clippy::unused_async, reason = "same signature as on unix, where killpg is awaited")]
pub(super) async fn kill_tree(_pid: u32, tree: &ProcessTree) {
    tree.kill();
}
