//! Integration tests for `spidair_proctree::ProcessTree`. The Windows tests are compiled out elsewhere.

#[cfg(unix)]
use std::process::{Command, Stdio};

use spidair_proctree::ProcessTree;

/// A child that sleeps; on Unix the tree does nothing, so the test ends the child itself.
#[cfg(unix)]
fn sleeping_child() -> std::io::Result<std::process::Child> {
    Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

#[test]
fn assign_none_then_kill_release_drop_do_not_panic() {
    let mut tree = ProcessTree::assign(None);
    tree.kill();
    tree.release();
}

// The callers end a cancelled command with `killpg`: that reaches the child only when `new_session` made it the
// leader of its own process group. Without setsid it stays in the test runner's group, and killpg would hit the wrong
// processes (or nothing).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn new_session_makes_the_child_lead_its_own_process_group() {
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spidair_proctree::new_session(&mut cmd);
    let mut child = cmd.spawn().expect("spawn the sleeping child");
    let pid = child.id().expect("a child pid");
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read the child's stat");
    let after = stat.rsplit_once(')').expect("a stat line has a command name").1;
    let pgrp: u32 = after
        .split_whitespace()
        .nth(2)
        .expect("the stat line has a process group")
        .parse()
        .expect("a process group id");
    // End the child before the assertion, so a failure leaves no 30 s sleep behind.
    child.kill().await.expect("kill the child");
    child.wait().await.expect("reap the child");
    assert_eq!(pgrp, pid, "the child must lead its own process group");
}

#[cfg(unix)]
#[test]
fn unix_tree_is_a_no_op_and_the_callers_kill_the_child() -> std::io::Result<()> {
    let mut child = sleeping_child()?;
    let mut tree = ProcessTree::assign(Some(child.id()));
    tree.kill();
    tree.release();
    child.kill()?;
    child.wait()?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn new_session_makes_the_child_its_own_group_leader() -> std::io::Result<()> {
    // The test spawns and ends only its own child (by the handle it holds): the group check reads that child's pgid.
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spidair_proctree::new_session(&mut cmd);
    let mut child = cmd.spawn()?;
    let pid = child.id().expect("a spawned child has a pid");
    let raw = i32::try_from(pid).unwrap();
    let group = nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(raw)))?;
    child.start_kill()?;
    child.wait().await?;
    assert_eq!(group.as_raw(), raw, "the child leads its own process group");
    Ok(())
}

#[cfg(windows)]
mod windows {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use spidair_proctree::ProcessTree;

    /// The grandchild: writes `started.txt`, runs about 5 s, then writes `marker.txt`. The marker is the evidence that
    /// the grandchild survived.
    const GRAND: &str =
        "@echo off\r\necho started > started.txt\r\nping -n 6 127.0.0.1 >nul\r\necho done > marker.txt\r\n";

    /// Writes `grand.cmd` into `dir` and starts a shell that starts the grandchild after `assign`, then exits. So the
    /// grandchild is an orphan once the shell is gone.
    fn spawn_orphaning_shell(dir: &Path) -> std::io::Result<Child> {
        fs::write(dir.join("grand.cmd"), GRAND)?;
        let mut cmd = Command::new("cmd");
        cmd.current_dir(dir)
            .raw_arg("/C \"ping -n 2 127.0.0.1 >nul & start /B cmd /C grand.cmd & exit\"")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
    }

    /// Polls until `path` exists or `timeout` passes.
    fn wait_for(path: &Path, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if path.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        path.exists()
    }

    /// Spawns the orphaning shell, assigns it to a tree and waits until the grandchild has started. Then the shell
    /// is waited for, so it has exited and only the orphan remains.
    fn start_orphan(dir: &Path) -> std::io::Result<(ProcessTree, PathBuf, bool)> {
        let mut child = spawn_orphaning_shell(dir)?;
        let tree = ProcessTree::assign(Some(child.id()));
        let started = dir.join("started.txt");
        let seen = wait_for(&started, Duration::from_secs(15));
        child.wait()?;
        Ok((tree, dir.join("marker.txt"), seen))
    }

    #[test]
    fn kill_ends_an_orphaned_grandchild() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tree, marker, seen) = start_orphan(dir.path())?;
        assert!(seen, "the grandchild never started");
        tree.kill();
        std::thread::sleep(Duration::from_secs(8));
        assert!(!marker.exists(), "the orphaned grandchild survived kill()");
        Ok(())
    }

    #[test]
    fn release_leaves_leftovers_running() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut tree, marker, seen) = start_orphan(dir.path())?;
        assert!(seen, "the grandchild never started");
        tree.release();
        drop(tree);
        assert!(
            wait_for(&marker, Duration::from_secs(20)),
            "the leftover grandchild did not finish after release()"
        );
        Ok(())
    }

    #[test]
    fn dropping_without_release_kills_the_tree() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (tree, marker, seen) = start_orphan(dir.path())?;
        assert!(seen, "the grandchild never started");
        drop(tree);
        std::thread::sleep(Duration::from_secs(8));
        assert!(
            !marker.exists(),
            "the orphaned grandchild survived a drop without release()"
        );
        Ok(())
    }
}
