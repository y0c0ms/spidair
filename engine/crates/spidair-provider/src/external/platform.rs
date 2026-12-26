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

#[cfg(all(test, unix))]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use nix::unistd::{Pid, getpgid};
    use spidair_proctree::ProcessTree;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::process::Command;

    use super::*;

    #[tokio::test]
    async fn a_child_leads_its_own_group_and_kill_tree_ends_the_group() {
        // The shell starts a grandchild in its group and waits for it; the grandchild holds the output pipe too.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo started; wait"])
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        prepare(&mut cmd);
        let mut child = cmd.spawn().expect("sh starts");
        let mut stdout = BufReader::new(child.stdout.take().expect("a pipe"));
        let mut line = String::new();
        stdout.read_line(&mut line).await.expect("the grandchild started");
        let pid = child.id().expect("a pid");
        let own = Pid::from_raw(i32::try_from(pid).expect("pid fits"));
        assert_eq!(
            getpgid(Some(own)).expect("a group"),
            own,
            "the child leads its own process group"
        );
        kill_tree(pid, &ProcessTree::assign(Some(pid))).await;
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("the group was ended")
            .expect("the exit status");
        assert!(!status.success(), "the child was killed, not exited: {status}");
        // The pipe ends only when every process holding it is gone.
        tokio::time::timeout(Duration::from_secs(5), stdout.read_to_string(&mut line))
            .await
            .expect("the grandchild was ended too")
            .expect("the output");
    }
}
