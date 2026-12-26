//! The verify run: one program with no shell, its stdout and stderr in arrival order, a time limit, and a kill of the whole
//! process group at the limit or on abort (Node's `runProcess`). Unix has process groups; Windows ends the tree with a
//! Job Object (spidair-proctree); any other platform ends only the direct child (`kill_on_drop`).

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use spidair_proctree::ProcessTree;
use spidair_types::{BoxFuture, CancelToken};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinHandle;

use crate::report::{RunResult, RunStatus};

/// Output kept per run, in bytes; the rest is dropped (Node's cap).
pub const MAX_OUTPUT: usize = 1_000_000;
/// After the process exits, output pipes held open by a leftover process are given this long, then the readers end.
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);

/// Runs one verify command: the seam between the hook and the process. The real one is [`Process`]; tests use a fake.
pub trait Exec: Send + Sync {
    /// Runs `program` with `args` in `cwd` until it ends, `timeout` passes, or `cancel` fires.
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        cwd: &'a Path,
        timeout: Duration,
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, RunResult>;
}

/// The real runner: a child process (see the module docs).
#[derive(Debug, Default, Clone, Copy)]
pub struct Process;

impl Exec for Process {
    fn run<'a>(
        &'a self,
        program: &'a str,
        args: &'a [String],
        cwd: &'a Path,
        timeout: Duration,
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, RunResult> {
        Box::pin(run(program, args, cwd, timeout, cancel))
    }
}

fn pump<R>(mut reader: R, sink: Arc<Mutex<Vec<u8>>>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = reader.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            let mut out = sink.lock().unwrap_or_else(PoisonError::into_inner);
            let room = MAX_OUTPUT.saturating_sub(out.len());
            out.extend_from_slice(&chunk[..n.min(room)]);
        }
    })
}

/// Ends the process tree led by `pid`: the group on unix (the tree is unused there; the caller keeps killpg).
#[cfg(unix)]
fn kill_tree(pid: Option<u32>, _tree: &ProcessTree) {
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
}

/// Windows has no process groups: the tree (a Job Object) ends the child and everything it started, including a
/// grandchild whose parent already exited, and is waited for, so the tree is gone when the run returns.
#[cfg(windows)]
fn kill_tree(_pid: Option<u32>, tree: &ProcessTree) {
    tree.kill();
}

/// Other platforms: only the direct child is ended (the caller's `kill_on_drop`).
#[cfg(not(any(unix, windows)))]
fn kill_tree(_pid: Option<u32>, _tree: &ProcessTree) {}

/// Runs `program args` in `cwd` with stdin closed. Returns when the process ends and its output is closed, or at the
/// time limit or abort (the group is killed then, and the output so far is returned).
pub(crate) async fn run(
    program: &str,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
    cancel: &CancelToken,
) -> RunResult {
    if cancel.is_cancelled() {
        return RunResult {
            status: RunStatus::Aborted,
            output: String::new(),
        };
    }
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    spidair_proctree::new_session(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return RunResult {
                status: RunStatus::Error(e.to_string()),
                output: String::new(),
            };
        }
    };
    let pid = child.id();
    let mut tree = ProcessTree::assign(pid);
    let output = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::with_capacity(2);
    if let Some(out) = child.stdout.take() {
        pumps.push(pump(out, Arc::clone(&output)));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(pump(err, Arc::clone(&output)));
    }
    let snapshot = |output: &Arc<Mutex<Vec<u8>>>| {
        String::from_utf8_lossy(&output.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    };
    // The process has ended once it is reaped and its output is closed; a leftover process that keeps the pipes open
    // gets a short grace after the exit, then the readers are ended and the known exit status is kept.
    let finished = async {
        let status = child.wait().await;
        let drained = async {
            for pump in &mut pumps {
                let _ = (&mut *pump).await;
            }
        };
        let _ = tokio::time::timeout(EXIT_STDIO_GRACE, drained).await;
        for pump in &pumps {
            pump.abort();
        }
        status
    };
    let (status, killed) = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            kill_tree(pid, &tree);
            (RunStatus::Aborted, true)
        }
        ended = tokio::time::timeout(timeout, finished) => match ended {
            Err(_) => {
                kill_tree(pid, &tree);
                (RunStatus::Timeout, true)
            }
            Ok(Ok(status)) => (RunStatus::Exit(status.code()), false),
            Ok(Err(e)) => (RunStatus::Error(e.to_string()), false),
        },
    };
    for pump in &pumps {
        pump.abort();
    }
    // The run ended on its own: let whatever it left behind keep running, exactly as the unix killpg path never fires.
    if !killed {
        tree.release();
    }
    RunResult {
        status,
        output: snapshot(&output),
    }
}

/// The kill path on every platform: unix kills the group (`killpg`), Windows runs `taskkill /F /T`. The run is cut at the
/// time limit; the shell would write a marker after a pause, so the marker must never appear.
#[cfg(test)]
mod kill_tests {
    use super::*;

    #[cfg(unix)]
    fn sleep_then_mark() -> (String, Vec<String>) {
        (
            "sh".to_owned(),
            vec!["-c".to_owned(), "sleep 3; echo done > marker.txt".to_owned()],
        )
    }

    #[cfg(windows)]
    fn sleep_then_mark() -> (String, Vec<String>) {
        (
            "cmd".to_owned(),
            vec![
                "/C".to_owned(),
                "ping -n 4 127.0.0.1 >nul & echo done > marker.txt".to_owned(),
            ],
        )
    }

    /// A grandchild outlives the shell: the shell (the direct child) starts a second cmd (the grandchild), which pings
    /// about 4 s and then writes the marker, while the shell waits on a ping. Windows does not end children when their
    /// parent is killed, so without `taskkill /T` the grandchild would survive and write the marker.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_time_limit_ends_the_grandchild_too() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            dir.path().join("grand.cmd"),
            "echo started > started.txt\r\nping -n 5 127.0.0.1 >nul\r\necho done > marker.txt\r\n",
        )
        .expect("batch file");
        // The shell starts a second cmd (the grandchild); a batch file run by the shell itself would be no process of
        // its own.
        let args = vec![
            "/C".to_owned(),
            "cmd /C grand.cmd & ping -n 30 127.0.0.1 >nul".to_owned(),
        ];
        let cancel = CancelToken::new();
        let r = run("cmd", &args, dir.path(), Duration::from_secs(1), &cancel).await;
        assert_eq!(r.status, RunStatus::Timeout);
        // The grandchild was running when the limit hit (so the kill had something to reach).
        assert!(dir.path().join("started.txt").exists(), "the grandchild never started");
        // Past the grandchild's pause: a surviving batch file would have written the marker by now.
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            !dir.path().join("marker.txt").exists(),
            "the grandchild survived the time limit"
        );
    }

    #[tokio::test]
    async fn the_time_limit_ends_the_process_tree_before_it_writes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (program, args) = sleep_then_mark();
        let cancel = CancelToken::new();
        let r = run(&program, &args, dir.path(), Duration::from_millis(500), &cancel).await;
        assert_eq!(r.status, RunStatus::Timeout);
        // Past the shell's pause: a surviving shell would have written the marker by now.
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(
            !dir.path().join("marker.txt").exists(),
            "the process survived the time limit"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> (String, Vec<String>) {
        ("sh".to_owned(), vec!["-c".to_owned(), script.to_owned()])
    }

    async fn go(script: &str, timeout: Duration, cancel: &CancelToken) -> RunResult {
        let (program, args) = sh(script);
        run(&program, &args, Path::new("."), timeout, cancel).await
    }

    #[tokio::test]
    async fn exit_code_and_both_streams_are_captured() {
        let cancel = CancelToken::new();
        let r = go("echo out; echo err >&2; exit 3", Duration::from_secs(10), &cancel).await;
        assert_eq!(r.status, RunStatus::Exit(Some(3)));
        assert!(r.output.contains("out") && r.output.contains("err"), "{:?}", r.output);
    }

    #[tokio::test]
    async fn a_missing_program_is_an_error_not_an_exit() {
        let cancel = CancelToken::new();
        let args: Vec<String> = Vec::new();
        let r = run(
            "/no/such/spidair-verify-program",
            &args,
            Path::new("."),
            Duration::from_secs(5),
            &cancel,
        )
        .await;
        assert!(matches!(r.status, RunStatus::Error(_)), "{:?}", r.status);
    }

    #[tokio::test]
    async fn the_time_limit_kills_the_run_and_the_grandchildren() {
        let cancel = CancelToken::new();
        let started = std::time::Instant::now();
        // The background sleep is a member of the group; it must die with the leader.
        let r = go(
            "echo start; sleep 30 & echo $!; sleep 30",
            Duration::from_millis(300),
            &cancel,
        )
        .await;
        assert_eq!(r.status, RunStatus::Timeout);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(r.output.contains("start"), "{:?}", r.output);
        let grandchild: i32 = r
            .output
            .lines()
            .find_map(|l| l.trim().parse().ok())
            .expect("the grandchild pid is printed");
        // Reaped by init once killed; poll briefly.
        let mut polls = 0;
        while nix::sys::signal::kill(nix::unistd::Pid::from_raw(grandchild), None).is_ok() {
            polls += 1;
            assert!(polls < 50, "grandchild {grandchild} survived the group kill");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn an_abort_ends_the_run_at_once() {
        let cancel = CancelToken::new();
        let stop = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.cancel();
        });
        let started = std::time::Instant::now();
        let r = go("sleep 30", Duration::from_mins(1), &cancel).await;
        assert_eq!(r.status, RunStatus::Aborted);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_run_started_after_the_abort_does_not_start() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = go("echo should-not-run", Duration::from_secs(5), &cancel).await;
        assert_eq!(r.status, RunStatus::Aborted);
        assert_eq!(r.output, "");
    }

    #[tokio::test]
    async fn a_leftover_process_holding_the_output_does_not_turn_a_finished_run_into_a_timeout() {
        let cancel = CancelToken::new();
        let started = std::time::Instant::now();
        let r = go("sleep 30 & exit 0", Duration::from_secs(5), &cancel).await;
        assert_eq!(r.status, RunStatus::Exit(Some(0)));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waited {:?}",
            started.elapsed()
        );
    }

    // `ps -o sid=` is Linux's; macOS `ps` has no `sid` column.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_run_gets_its_own_session_without_the_terminal() {
        let sid = |pid: u32| {
            let out = std::process::Command::new("ps")
                .args(["-o", "sid=", "-p", &pid.to_string()])
                .output()
                .expect("ps");
            String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().ok()
        };
        let mine = sid(std::process::id()).expect("our session");
        let cancel = CancelToken::new();
        let r = go("ps -o sid= -p $$", Duration::from_secs(5), &cancel).await;
        let child: u32 = r.output.trim().parse().expect("the child's session id");
        assert_ne!(child, mine, "the child left our session");
    }

    #[tokio::test]
    async fn a_signal_exit_has_no_code() {
        let cancel = CancelToken::new();
        let r = go("kill -9 $$", Duration::from_secs(10), &cancel).await;
        assert_eq!(r.status, RunStatus::Exit(None));
    }
}
