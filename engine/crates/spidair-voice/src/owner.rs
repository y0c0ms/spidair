//! The one-voice-session owner (VM-04, VM-05, VM-155, F8, design section 11.3): one session per machine holds the mic.
//! The owner is one JSON file on disk. A claim reads the file, decides and writes it under an exclusive advisory lock
//! on `<file>.lock` (`File::lock`: flock on Unix, `LockFileEx` on Windows), so the read, the check and the write are one
//! step for every process that uses the file, not only for threads of one process. The lock is released by the OS when
//! its holder exits, so a killed session cannot leave the slot locked. An owner is live when its heartbeat is at most
//! 20 s old and its process is alive (VM-05); a live owner refuses a second claim and the offer names it.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// A heartbeat older than this frees the owner (VM-05, design 11.3).
pub const STALE_HEARTBEAT_MS: u64 = 20_000;

/// The session that holds the mic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The session id.
    pub session_id: String,
    /// The session's name, shown in the takeover offer ("Voice is on in \<name\>").
    pub name: String,
    /// The process id of the session.
    pub pid: u32,
    /// The time of the last heartbeat, in milliseconds.
    pub heartbeat_ms: u64,
    /// The session mutes its mic while another one records by hold to speak (VM-04); an earlier build does not say it.
    pub yields: bool,
}

/// The result of a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The claimant holds the slot now.
    Taken,
    /// Another live session holds it; the offer names it (VM-04).
    Refused {
        /// The other session's name.
        owner: String,
    },
}

/// Whether `owner` still holds the mic at `now_ms`: its process is alive and its heartbeat is at most 20 s old (VM-05).
#[must_use]
pub fn is_live(owner: &Owner, now_ms: u64, process_alive: bool) -> bool {
    process_alive && now_ms.saturating_sub(owner.heartbeat_ms) <= STALE_HEARTBEAT_MS
}

/// Whether a process with this id runs. Linux looks at `/proc/<pid>`; elsewhere the heartbeat alone decides, so a
/// dead owner is freed after at most 20 s (VM-05).
#[must_use]
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

/// The decision on the owner as it is on disk now: taken when there is no live holder, or the holder is this session
/// (a heartbeat refresh); refused, naming the holder, otherwise. The caller writes `me` when the result is `Taken`.
#[must_use]
pub fn decide(current: Option<&Owner>, me: &Owner, now_ms: u64, alive: impl Fn(&Owner) -> bool) -> Claim {
    match current {
        Some(holder) if holder.session_id != me.session_id && is_live(holder, now_ms, alive(holder)) => {
            Claim::Refused {
                owner: holder.name.clone(),
            }
        }
        _ => Claim::Taken,
    }
}

/// The owner file of this machine, with its lock file.
#[derive(Debug, Clone)]
pub struct OwnerFile {
    path: PathBuf,
}

impl OwnerFile {
    /// The owner file at `path`; its lock file is `<path>.lock`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The owner file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Takes the slot for `me` unless another live session holds it. Read, decide and write run under the exclusive
    /// lock, which is held until this function returns.
    pub fn claim(&self, me: &Owner, now_ms: u64, alive: impl Fn(&Owner) -> bool) -> io::Result<Claim> {
        let _lock = self.lock()?;
        let current = read_owner(&self.path)?;
        let claim = decide(current.as_ref(), me, now_ms, alive);
        if claim == Claim::Taken {
            write_owner(&self.path, me)?;
        }
        Ok(claim)
    }

    /// Frees the file when `session_id` holds it (voice off). A non-holder changes nothing.
    pub fn release(&self, session_id: &str) -> io::Result<()> {
        let _lock = self.lock()?;
        match read_owner(&self.path)? {
            Some(holder) if holder.session_id == session_id => match fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// The current holder, if any (a missing or unreadable file has none).
    pub fn holder(&self) -> io::Result<Option<Owner>> {
        let _lock = self.lock()?;
        read_owner(&self.path)
    }

    /// Opens the lock file and holds its exclusive lock; the lock goes with the returned handle.
    fn lock(&self) -> io::Result<File> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut name = self.path.as_os_str().to_owned();
        name.push(".lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(name)?;
        file.lock()?;
        Ok(file)
    }
}

/// The start of a session with `voice.startWithVoice` on (VM-155): the file is not taken when another live session
/// holds it, and the takeover offer names that session. `None` when the setting is off.
pub fn claim_at_start(
    start_with_voice: bool,
    file: &OwnerFile,
    me: &Owner,
    now_ms: u64,
    alive: impl Fn(&Owner) -> bool,
) -> io::Result<Option<Claim>> {
    if start_with_voice {
        file.claim(me, now_ms, alive).map(Some)
    } else {
        Ok(None)
    }
}

/// Reads the owner file. A missing file has no owner; an unreadable or malformed one is treated as no owner (the next
/// claim rewrites it), so a half-written file cannot hold the mic forever.
fn read_owner(path: &Path) -> io::Result<Option<Owner>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(parse_owner(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_owner(text: &str) -> Option<Owner> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(Owner {
        session_id: value.get("session_id")?.as_str()?.to_owned(),
        name: value.get("name")?.as_str()?.to_owned(),
        pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?,
        heartbeat_ms: value.get("heartbeat_ms")?.as_u64()?,
        yields: value
            .get("yields")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

/// Writes the owner through a temporary file and a rename, so a reader never sees half a file.
fn write_owner(path: &Path, owner: &Owner) -> io::Result<()> {
    let text = serde_json::json!({
        "session_id": owner.session_id,
        "name": owner.name,
        "pid": owner.pid,
        "heartbeat_ms": owner.heartbeat_ms,
        "yields": owner.yields,
    })
    .to_string();
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The name of the environment variable that makes a test binary a race child (see the process race test).
    const CHILD_PATH_ENV: &str = "SPIDAIR_VOICE_OWNER_RACE_PATH";
    const CHILD_NAME_ENV: &str = "SPIDAIR_VOICE_OWNER_RACE_NAME";
    const PROCESS_RACE_TEST: &str = "owner::tests::f8_two_processes_race_take_the_slot_once";

    /// A temporary directory removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("spidair-voice-owner-{}-{tag}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            Self(dir)
        }

        fn owner_file(&self) -> OwnerFile {
            OwnerFile::new(self.0.join("voice-owner.json"))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn owner(id: &str, name: &str, heartbeat_ms: u64) -> Owner {
        Owner {
            session_id: id.into(),
            name: name.into(),
            pid: 1,
            heartbeat_ms,
            yields: false,
        }
    }

    #[test]
    fn vm04_second_session_is_refused_and_named() {
        let dir = TempDir::new("vm04");
        let file = dir.owner_file();
        assert_eq!(
            file.claim(&owner("a", "Session A", 1000), 1000, |_| true).unwrap(),
            Claim::Taken
        );
        let refused = file.claim(&owner("b", "Session B", 1000), 1500, |_| true).unwrap();
        assert_eq!(
            refused,
            Claim::Refused {
                owner: "Session A".into()
            },
            "B is refused and the offer names A"
        );
        assert_eq!(
            file.holder().unwrap().map(|o| o.session_id),
            Some("a".into()),
            "A still holds the file"
        );
    }

    #[test]
    fn vm05_stale_heartbeat_frees_the_owner() {
        let dir = TempDir::new("vm05");
        let file = dir.owner_file();
        file.claim(&owner("a", "Session A", 0), 0, |_| true).unwrap();
        // Session A was killed: its heartbeat is 25 s old, so the file is free.
        let taken = file.claim(&owner("b", "Session B", 25_000), 25_000, |_| true).unwrap();
        assert_eq!(taken, Claim::Taken);
    }

    #[test]
    fn vm05_a_missing_process_frees_the_owner_even_with_a_fresh_heartbeat() {
        let dir = TempDir::new("vm05pid");
        let file = dir.owner_file();
        file.claim(&owner("a", "Session A", 1000), 1000, |_| true).unwrap();
        let taken = file.claim(&owner("b", "Session B", 1000), 1000, |_| false).unwrap();
        assert_eq!(taken, Claim::Taken, "a dead process is not an owner");
    }

    #[test]
    fn vm05_heartbeat_at_exactly_twenty_seconds_is_still_live() {
        let holder = owner("a", "A", 0);
        assert!(is_live(&holder, 20_000, true));
        assert!(!is_live(&holder, 20_001, true));
    }

    #[test]
    fn f8_stale_owner_file_is_taken_over_and_release_only_by_its_holder() {
        // F8: the second session refuses while the first is live; once the first's heartbeat is stale the second may
        // take over, and a release by a non-holder changes nothing.
        let dir = TempDir::new("f8");
        let file = dir.owner_file();
        file.claim(&owner("a", "A", 0), 0, |_| true).unwrap();
        assert!(matches!(
            file.claim(&owner("b", "B", 10_000), 10_000, |_| true).unwrap(),
            Claim::Refused { .. }
        ));
        file.release("b").unwrap();
        assert_eq!(
            file.holder().unwrap().map(|o| o.session_id),
            Some("a".into()),
            "a non-holder cannot free it"
        );
        assert_eq!(
            file.claim(&owner("b", "B", 30_000), 30_000, |_| true).unwrap(),
            Claim::Taken
        );
        file.release("b").unwrap();
        assert_eq!(file.holder().unwrap(), None, "the holder's release frees the file");
    }

    #[test]
    fn vm155_start_with_voice_does_not_take_the_slot_when_another_session_holds_it() {
        let dir = TempDir::new("vm155");
        let file = dir.owner_file();
        file.claim(&owner("a", "A", 0), 0, |_| true).unwrap();
        let offer = claim_at_start(true, &file, &owner("b", "B", 0), 0, |_| true).unwrap();
        assert_eq!(offer, Some(Claim::Refused { owner: "A".into() }));
        assert_eq!(
            file.holder().unwrap().map(|o| o.session_id),
            Some("a".into()),
            "B did not take the file"
        );
        assert_eq!(
            claim_at_start(false, &file, &owner("b", "B", 0), 0, |_| true).unwrap(),
            None,
            "no start without the setting"
        );
    }

    #[test]
    fn f8_a_malformed_owner_file_has_no_owner() {
        let dir = TempDir::new("malformed");
        let file = dir.owner_file();
        fs::write(file.path(), "{\"session_id\": \"a\", \"na").unwrap();
        assert_eq!(file.holder().unwrap(), None);
        assert_eq!(file.claim(&owner("b", "B", 0), 0, |_| true).unwrap(), Claim::Taken);
        assert_eq!(file.holder().unwrap().map(|o| o.session_id), Some("b".into()));
    }

    /// Threads, each with its own handle on the owner file: four claims behind a barrier, counting the takes.
    fn race_round(dir: &TempDir, round: u64) -> usize {
        let file = OwnerFile::new(dir.0.join(format!("round-{round}.json")));
        let barrier = Barrier::new(4);
        let taken = AtomicUsize::new(0);
        let claim = |n: usize| {
            let me = owner(&format!("s{n}"), "x", round);
            barrier.wait();
            if file.claim(&me, round, |_| true).unwrap() == Claim::Taken {
                taken.fetch_add(1, Ordering::SeqCst);
            }
        };
        std::thread::scope(|scope| {
            for n in 0..4 {
                let claim = &claim;
                scope.spawn(move || claim(n));
            }
        });
        taken.load(Ordering::SeqCst)
    }

    #[test]
    fn f8_race_two_sessions_claiming_at_once_take_the_slot_once() {
        // Each claimant has its own file handle, so the advisory lock is what makes one of them win.
        let dir = TempDir::new("race");
        for round in 0..200_u64 {
            assert_eq!(
                race_round(&dir, round),
                1,
                "round {round}: exactly one session takes the slot"
            );
        }
    }

    /// The race child: a test binary started by `f8_two_processes_race_take_the_slot_once` with the path in the
    /// environment. It waits for the go file, claims once, writes its result to a file and then stays alive until the
    /// parent writes the done file: liveness is the pid, so an exited claimant would free the slot for a later one.
    /// Outside that run it does nothing.
    fn race_child(path: &str, name: &str) {
        let go = Path::new(path).with_file_name("go");
        fs::write(Path::new(path).with_file_name(format!("ready-{name}")), "").expect("write the ready mark");
        let start = std::time::Instant::now();
        while !go.exists() && start.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let me = Owner {
            session_id: name.into(),
            name: name.into(),
            pid: std::process::id(),
            heartbeat_ms: 0,
            yields: false,
        };
        let now = 1_000;
        let result = OwnerFile::new(path)
            .claim(&me, now, |o| pid_alive(o.pid))
            .expect("claim");
        let word = match result {
            Claim::Taken => "taken",
            Claim::Refused { .. } => "refused",
        };
        fs::write(Path::new(path).with_file_name(format!("result-{name}")), word).expect("write the result");
        let done = Path::new(path).with_file_name("done");
        let start = std::time::Instant::now();
        while !done.exists() && start.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn f8_two_processes_race_take_the_slot_once() {
        if let Ok(path) = std::env::var(CHILD_PATH_ENV) {
            let name = std::env::var(CHILD_NAME_ENV).unwrap_or_default();
            race_child(&path, &name);
            return;
        }
        // Four processes start together, wait for the go file, then claim the same owner file at once.
        let dir = TempDir::new("procs");
        let path = dir.owner_file().path().to_path_buf();
        let exe = std::env::current_exe().expect("test binary");
        let children: Vec<_> = (0..4)
            .map(|n| {
                std::process::Command::new(&exe)
                    .args([PROCESS_RACE_TEST, "--exact", "--nocapture", "--test-threads=1"])
                    .env(CHILD_PATH_ENV, &path)
                    .env(CHILD_NAME_ENV, format!("proc-{n}"))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn a race child")
            })
            .collect();
        let ready: Vec<_> = (0..4).map(|n| dir.0.join(format!("ready-proc-{n}"))).collect();
        let start = std::time::Instant::now();
        while !ready.iter().all(|r| r.exists()) && start.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // The parent holds the lock while the children claim: no claim may finish until it is released. The window only
        // gives a claim that ignores the lock time to show; a correct one cannot fail in it.
        let lock = dir.owner_file().lock().expect("lock the owner file");
        fs::write(dir.0.join("go"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let early = (0..4)
            .filter(|n| dir.0.join(format!("result-proc-{n}")).exists())
            .count();
        drop(lock);
        // Every child writes its result, then holds its pid until the done file: the claimants all stay alive.
        let results: Vec<_> = (0..4).map(|n| dir.0.join(format!("result-proc-{n}"))).collect();
        let start = std::time::Instant::now();
        while !results.iter().all(|r| r.exists()) && start.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let taken = results
            .iter()
            .filter(|r| fs::read_to_string(r).is_ok_and(|word| word == "taken"))
            .count();
        let reported = results.iter().filter(|r| r.exists()).count();
        fs::write(dir.0.join("done"), "").unwrap();
        for child in children {
            let out = child.wait_with_output().expect("wait for a race child");
            assert!(
                out.status.success(),
                "race child failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_eq!(early, 0, "no claim finishes while another process holds the lock");
        assert_eq!(reported, 4, "every child reports a result");
        assert_eq!(taken, 1, "exactly one process takes the owner file");
    }
}
