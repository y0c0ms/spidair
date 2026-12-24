//! The extension's side of the helper: starts `spidair-pdf`, sends it one request at a time and waits for its reply with a
//! timeout. A helper that fails is dropped (its process is killed); the next request starts a new one.
//!
//! The [`Worker`] runs the helper on a thread of its own, so a render never blocks the screen. Jobs go in, finished
//! replies come out, each tagged with what the job was for.

use std::cell::Cell;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use spidair_pdf::wire::{Envelope, Reply, Request};

/// Environment variable that names the helper's path (tests, a build outside the install directory).
pub const HELPER_ENV: &str = "SPIDAIR_PDF_HELPER";
/// The longest one request may take before the helper is given up for a fresh one.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Where the helper binary is: `$SPIDAIR_PDF_HELPER`, else `spidair-pdf` next to the running binary.
#[must_use]
pub fn helper_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(HELPER_ENV) {
        return Some(PathBuf::from(path));
    }
    let exe = std::env::current_exe().ok()?;
    let name = format!("spidair-pdf{}", std::env::consts::EXE_SUFFIX);
    let beside = exe.parent()?.join(name);
    beside.is_file().then_some(beside)
}

/// One running helper process.
pub struct Helper {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<io::Result<String>>,
    next: u64,
}

impl Helper {
    /// Starts the helper at `path`.
    pub fn start(path: &Path) -> io::Result<Self> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("the helper has no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("the helper has no stdout"))?;
        let (tx, replies) = mpsc::channel();
        // The thread ends at the helper's end of output (the helper is killed when the `Helper` drops).
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let _ = tx.send(line);
            }
        });
        Ok(Self {
            child,
            stdin,
            replies,
            next: 1,
        })
    }

    /// Sends `request` and waits for its reply. A reply that does not come within `timeout`, or a helper that is gone,
    /// is an error; the caller then drops this helper.
    pub fn call(&mut self, request: Request, timeout: Duration) -> Result<Reply, String> {
        let id = self.next;
        self.next += 1;
        let line = serde_json::to_string(&Envelope { id, request }).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("the PDF helper is not running: {e}"))?;
        loop {
            let text = match self.replies.recv_timeout(timeout) {
                Ok(Ok(text)) => text,
                Ok(Err(e)) => return Err(format!("the PDF helper stopped: {e}")),
                Err(RecvTimeoutError::Timeout) => return Err("the PDF helper took too long".into()),
                Err(RecvTimeoutError::Disconnected) => return Err("the PDF helper stopped".into()),
            };
            let reply: Reply =
                serde_json::from_str(&text).map_err(|e| format!("the PDF helper sent a bad reply: {e}"))?;
            if reply.id == id {
                return Ok(reply);
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A job for the worker: what it is for (`tag`), and the request.
pub struct Job<T> {
    /// What the reply is for; echoed back with it.
    pub tag: T,
    /// The request to send.
    pub request: Request,
}

/// A finished job.
pub struct Done<T> {
    /// The job's tag.
    pub tag: T,
    /// The reply, or why there is none.
    pub reply: Result<Reply, String>,
}

/// A thread that owns the helper and answers jobs in order.
pub struct Worker<T> {
    jobs: Sender<Job<T>>,
    done: Receiver<Done<T>>,
    /// The jobs that are queued or being run, and whose replies were not taken yet.
    out: Cell<usize>,
}

impl<T: Send + 'static> Worker<T> {
    /// Starts a worker that runs the helper at `helper`. The helper starts with the first job.
    #[must_use]
    pub fn spawn(helper: PathBuf) -> Self {
        let (jobs, rx) = mpsc::channel::<Job<T>>();
        let (tx, done) = mpsc::channel::<Done<T>>();
        thread::spawn(move || {
            let mut running: Option<Helper> = None;
            // The loop ends when the worker is dropped (no more jobs), which also drops the helper.
            while let Ok(job) = rx.recv() {
                let reply = run(&helper, &mut running, job.request);
                let _ = tx.send(Done { tag: job.tag, reply });
            }
        });
        Self {
            jobs,
            done,
            out: Cell::new(0),
        }
    }

    /// Queues a job. A worker that has stopped takes no more jobs and the job is dropped.
    pub fn submit(&self, tag: T, request: Request) {
        if self.jobs.send(Job { tag, request }).is_ok() {
            self.out.set(self.out.get() + 1);
        }
    }

    /// The next finished job, if one is done.
    #[must_use]
    pub fn try_next(&self) -> Option<Done<T>> {
        let done = self.done.try_recv().ok()?;
        self.out.set(self.out.get().saturating_sub(1));
        Some(done)
    }

    /// Whether a reply is still to come or to be taken.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.out.get() > 0
    }
}

/// Runs `request` on the helper, starting it when none runs. A helper that fails is dropped; when it had been running
/// since before, the request is tried once more on a fresh one (the helper exits after a while idle).
fn run(path: &Path, running: &mut Option<Helper>, request: Request) -> Result<Reply, String> {
    let fresh = running.is_none();
    if fresh {
        *running = Some(Helper::start(path).map_err(|e| format!("cannot start the PDF helper: {e}"))?);
    }
    let Some(helper) = running.as_mut() else {
        return Err("the PDF helper is not running".into());
    };
    match helper.call(request.clone(), REQUEST_TIMEOUT) {
        Ok(reply) => Ok(reply),
        Err(first) => {
            *running = None;
            if fresh {
                return Err(first);
            }
            let mut again = Helper::start(path).map_err(|e| format!("cannot start the PDF helper: {e}"))?;
            let reply = again.call(request, REQUEST_TIMEOUT);
            // One that failed too may still be busy with the request: the next job gets a helper of its own.
            if reply.is_ok() {
                *running = Some(again);
            }
            reply
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Waits for the worker's next finished job (the worker runs on its own thread).
    fn next<T: Send + 'static>(worker: &Worker<T>) -> Done<T> {
        let start = Instant::now();
        loop {
            if let Some(done) = worker.try_next() {
                return done;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "the worker answers within ten seconds"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn info(path: &str) -> Request {
        Request::Info {
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn a_helper_that_does_not_start_fails_its_job_and_says_so() {
        let worker: Worker<u8> = Worker::spawn(PathBuf::from("/no/such/spidair-pdf-helper"));
        worker.submit(7, info("/t/a.pdf"));
        let done = next(&worker);
        assert_eq!(done.tag, 7);
        assert!(done.reply.is_err_and(|e| e.contains("cannot start the PDF helper")));
    }

    #[cfg(unix)]
    #[test]
    fn a_second_helper_that_fails_too_is_not_kept() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let helper = crate::fake_helper::link_in(dir.path());
        let worker: Worker<u8> = Worker::spawn(helper.clone());
        let ok = |path: &str| {
            worker.submit(0, info(path));
            next(&worker).reply.map(|r| r.ok)
        };
        assert_eq!(ok("/t/a.pdf"), Ok(true));
        assert!(ok("/t/bad.pdf").is_err(), "the running one, then a fresh one");
        assert_eq!(ok("/t/a.pdf"), Ok(true));
        assert_eq!(crate::fake_helper::starts(&helper), 3, "the second one was dropped");
    }

    #[cfg(unix)]
    #[test]
    fn a_worker_is_busy_until_its_reply_is_taken() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let worker: Worker<u8> = Worker::spawn(crate::fake_helper::link_in(dir.path()));
        assert!(!worker.busy());
        worker.submit(1, info("/t/a.pdf"));
        worker.submit(2, info("/t/a.pdf"));
        assert!(worker.busy());
        next(&worker);
        assert!(worker.busy(), "one is still to be taken");
        next(&worker);
        assert!(!worker.busy());
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_answers_with_something_else_than_a_reply_is_a_bad_reply() {
        // `cat` answers each request with the request line itself, which has no `ok`: not a reply.
        let worker: Worker<u8> = Worker::spawn(PathBuf::from("/bin/cat"));
        worker.submit(1, info("/t/a.pdf"));
        let done = next(&worker);
        assert!(done.reply.is_err_and(|e| e.contains("bad reply")));
    }
}
