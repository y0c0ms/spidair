//! The git processes that read for the screen, so that none outlives the app. A git that reads a repository on a network drive
//! that is not connected never ends, and it holds the system's look at that path: a thread of this process that looks there
//! too cannot be ended while that git lives, so the process does not exit and a restart does not start the new build.
//! [`stop_reads`] ends them all, before the app exits or hands over.
//!
//! Only reads are here. A git that writes (a commit, a stash) is left to finish: cut off, it would leave its lock behind.
//! A write that outlives its time limit is asked to end ([`end_tree`]).

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::Duration;

/// The git commands that change nothing.
const READS: [&str; 9] = [
    "diff",
    "for-each-ref",
    "log",
    "ls-files",
    "merge-base",
    "rev-list",
    "rev-parse",
    "show",
    "status",
];
/// How often a git that was asked to end is looked at, [`POLL`] apart, before it is killed with what it started: 5 s.
#[cfg(unix)]
const GRACE_LOOKS: u32 = 1000;
/// How often a git that has closed its output is looked at until it has exited.
const POLL: Duration = Duration::from_millis(5);

/// How often one that was killed and is still there is looked at, at the least.
const SLOWEST_POLL: Duration = Duration::from_secs(1);

static RUNNING: Mutex<Reads> = Mutex::new(Reads::new());

/// A started git, shared with [`stop_reads`].
pub(crate) type Shared = Arc<Mutex<Child>>;

/// Whether `git <verb>` only reads, as the callers here use it.
pub(crate) fn is_read(verb: &str) -> bool {
    READS.contains(&verb)
}

pub(crate) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The reads that run.
#[derive(Debug)]
struct Reads {
    children: Vec<Weak<Mutex<Child>>>,
    /// The app ends: a read that starts now is ended at once.
    stopped: bool,
}

impl Reads {
    const fn new() -> Self {
        Self {
            children: Vec::new(),
            stopped: false,
        }
    }

    fn add(&mut self, child: Child) -> io::Result<Shared> {
        let child = Arc::new(Mutex::new(child));
        if self.stopped {
            lock(&child).kill().ok();
            return Err(io::Error::other("the app ends"));
        }
        self.children.retain(|child| child.strong_count() > 0);
        self.children.push(Arc::downgrade(&child));
        Ok(child)
    }

    fn stop(&mut self) {
        self.stopped = true;
        for child in self.children.drain(..).filter_map(|child| child.upgrade()) {
            // One that has exited already is no error worth a word.
            lock(&child).kill().ok();
        }
    }
}

/// The settings a read runs with. It happens without the operator asking, so it must not run the program a
/// repository's `core.fsmonitor` names, and must not take `.git/index.lock` (`git status` and `git diff` rewrite the
/// index for files whose time changed; a read that is killed then leaves the lock, and one that is running makes the
/// agent's `git add` fail). `at` is the count of settings the environment already hands to git: these come after them.
fn read_settings(at: usize) -> Vec<(String, String)> {
    let settings = [("core.fsmonitor", "false"), ("diff.autoRefreshIndex", "false")];
    let mut env = vec![
        ("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned()),
        ("GIT_CONFIG_COUNT".to_owned(), (at + settings.len()).to_string()),
    ];
    for (offset, (key, value)) in settings.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{}", at + offset), key.to_owned()));
        env.push((format!("GIT_CONFIG_VALUE_{}", at + offset), value.to_owned()));
    }
    env
}

/// Starts the read `command`. Nobody may hold the lock of the result while waiting for the child.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Shared> {
    let inherited = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|count| count.parse().ok());
    command.envs(read_settings(inherited.unwrap_or(0)));
    // Not under the lock: a start in a folder that does not answer waits there.
    let child = command.spawn()?;
    lock(&RUNNING).add(child)
}

/// [`Command::output`] of the read `command`.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = spawn(command)?;
    finish(&child)
}

/// Kills `child` and takes it off the process table. A git that waits for a share which does not answer can outlive its kill, so
/// this looks at it now and then, and never holds the lock meanwhile: [`stop_reads`] would wait for it, and the app with that.
pub(crate) fn end(child: &Shared) {
    lock(child).kill().ok();
    let mut pause = POLL;
    while let Ok(None) = exited(child) {
        thread::sleep(pause);
        pause = (pause * 2).min(SLOWEST_POLL);
    }
}

/// Ends a git that took too long, with what it started (a hook). Each is asked first: git removes its lock files when
/// it is asked to end, and leaves them when it is killed.
pub(crate) fn end_tree(child: &Shared) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let pids = spidair_proctree::tree_pids(lock(child).id());
        for pid in pids.iter().filter_map(|&pid| i32::try_from(pid).ok()) {
            kill(Pid::from_raw(pid), Signal::SIGTERM).ok();
        }
        for _ in 0..GRACE_LOOKS {
            if !matches!(exited(child), Ok(None)) {
                break;
            }
            thread::sleep(POLL);
        }
        spidair_proctree::kill(&pids);
    }
    end(child);
}

/// The exit status of `child` when it has one. The lock is free again when this returns.
fn exited(child: &Shared) -> io::Result<Option<ExitStatus>> {
    lock(child).try_wait()
}

fn finish(child: &Shared) -> io::Result<Output> {
    let (stdout, stderr) = {
        let mut child = lock(child);
        (child.stdout.take(), child.stderr.take())
    };
    let errors = thread::spawn(move || read_all(stderr));
    let stdout = read_all(stdout);
    let stderr = errors.join().unwrap_or_default();
    loop {
        if let Some(status) = exited(child)? {
            return Ok(Output { status, stdout, stderr });
        }
        thread::sleep(POLL);
    }
}

fn read_all(stream: Option<impl Read>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut stream) = stream {
        // What was read until an error is what there is.
        stream.read_to_end(&mut bytes).ok();
    }
    bytes
}

/// Ends every read, and each one that would start after this. For the end of the app.
pub(crate) fn stop_reads() {
    lock(&RUNNING).stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_what_git_said() {
        // A hook's environment must not point a test's git at another repository.
        let git = |arg: &str| {
            output(
                Command::new("git")
                    .env_remove("GIT_DIR")
                    .env_remove("GIT_WORK_TREE")
                    .env_remove("GIT_INDEX_FILE")
                    .arg(arg),
            )
            .unwrap()
        };
        let out = git("--version");
        assert!(out.status.success());
        assert!(out.stdout.starts_with(b"git version"), "{out:?}");
        let failed = git("no-such-subcommand-xyz");
        assert!(!failed.status.success() && !failed.stderr.is_empty(), "{failed:?}");
    }

    #[test]
    fn the_read_settings_come_after_the_ones_the_environment_hands_to_git() {
        let env = read_settings(2);
        let value = |name: &str| env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        assert_eq!(value("GIT_CONFIG_COUNT"), Some("4"));
        assert_eq!(value("GIT_CONFIG_KEY_2"), Some("core.fsmonitor"));
        assert_eq!(value("GIT_CONFIG_KEY_3"), Some("diff.autoRefreshIndex"));
        assert_eq!(value("GIT_CONFIG_VALUE_3"), Some("false"));
        assert_eq!(value("GIT_OPTIONAL_LOCKS"), Some("0"));
    }

    #[test]
    fn a_commit_is_no_read() {
        assert!(is_read("status") && is_read("rev-parse"));
        assert!(!is_read("commit") && !is_read("stash") && !is_read("config") && !is_read("worktree"));
    }

    #[cfg(unix)]
    #[test]
    fn the_end_of_the_app_ends_a_read_that_never_answers_and_the_ones_after_it() {
        let sleep = || {
            let mut command = Command::new("sleep");
            command.arg("600").stdout(Stdio::piped()).stderr(Stdio::piped());
            command.spawn().unwrap()
        };
        let mut reads = Reads::new();
        let child = reads.add(sleep()).unwrap();
        let waits = thread::spawn(move || finish(&child));
        let begun = std::time::Instant::now();
        reads.stop();
        let ended = waits.join().unwrap().unwrap();
        assert!(!ended.status.success());
        assert!(begun.elapsed() < Duration::from_secs(20), "{:?}", begun.elapsed());
        assert!(reads.add(sleep()).is_err(), "no read starts at the end");
    }
}
