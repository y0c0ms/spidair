//! Ends a process that was started here when this program is gone, also when it was killed or its terminal was closed.

use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

/// Waits for the end of its input, which is this program's end, then for `$2` seconds; asks the process group `$1` to end and
/// kills what is left of it.
const SCRIPT: &str = "read -r _; sleep $2; kill -TERM -$1 && sleep 3 && kill -KILL -$1";

/// Watches over one process group. Dropped, it leaves the group alone: whoever stops the group himself drops it.
#[derive(Debug)]
pub struct Watch(Child);

impl Watch {
    /// Ends the process group `group` this many seconds after this program is gone.
    ///
    /// # Errors
    /// The shell that watches does not start.
    pub fn over(group: u32, after: u32) -> io::Result<Self> {
        Command::new("/bin/sh")
            .args(["-c", SCRIPT, "spidair-watch", &group.to_string(), &after.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(Self)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sleeper() -> Child {
        Command::new("sleep").arg("30").process_group(0).spawn().unwrap()
    }

    #[test]
    fn a_closed_pipe_ends_the_group() {
        let mut child = sleeper();
        let mut watch = Watch::over(child.id(), 0).unwrap();
        // What the end of this program does to the pipe.
        drop(watch.0.stdin.take());
        let end = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "still there");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_dropped_watch_leaves_the_group_alone() {
        let mut child = sleeper();
        drop(Watch::over(child.id(), 0).unwrap());
        std::thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
