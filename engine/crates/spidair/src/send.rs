//! `spidair send --to <session> <text>`: a message from a program (an alarm, a bridge, a script) to a session that runs in a
//! terminal. It is not typed into the pane, so it is not taken for the operator: it does not end away mode, it is no sign that
//! somebody is there, and it cannot answer or fill a question that is open.
//!
//! Each session of the terminal UI has a mailbox, `<agent dir>/send/<session id>/`: a lock file it holds while it runs, what
//! it is (`session.json`), and one file per message, which the session deletes as it takes the message. A message stays there
//! while the session is busy with a question or restarts.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, IsTerminal as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use spidair::config::AgentDir;
use spidair_types::ids::{new_entry_id, now_ms};
use spidair_types::{open_shared, replace_file, temp_beside};

use crate::args::SendArgs;
use crate::ext_host::log_line;

/// The mailboxes' folder in the agent dir.
const DIR: &str = "send";
const LOCK: &str = "lock";
const ABOUT: &str = "session.json";
/// The extension of a message's file; a file being written has another one.
const LETTER: &str = "letter";
/// How long a restarting session may take to open its mailbox again before it counts as not running.
const RESTART: Duration = Duration::from_secs(10);
/// How long the command waits to say that the message was taken.
const TAKEN: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(100);
/// The shortest start of a session id that names one.
const MIN_PREFIX: usize = 6;

/// What a running session says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct About {
    id: String,
    file: PathBuf,
    cwd: PathBuf,
    /// The herdr pane it runs in.
    #[serde(default)]
    pane: Option<String>,
}

impl About {
    /// The session `id` of this process, saved in `file`, working in `cwd`.
    pub(crate) fn here(id: String, file: PathBuf, cwd: PathBuf) -> Self {
        let pane = std::env::var("HERDR_PANE_ID").ok().filter(|pane| !pane.is_empty());
        Self { id, file, cwd, pane }
    }

    /// Whether `to` names this session: its id or the start of it, its file, or its herdr pane.
    fn is(&self, to: &str) -> bool {
        self.id == to
            || (to.len() >= MIN_PREFIX && self.id.starts_with(to))
            || self.pane.as_deref() == Some(to)
            || fs::canonicalize(to).is_ok_and(|path| fs::canonicalize(&self.file).is_ok_and(|file| file == path))
    }

    /// One line for a list: the id, the pane and the folder.
    fn line(&self) -> String {
        let pane = self
            .pane
            .as_ref()
            .map_or(String::new(), |pane| format!("pane {pane}  "));
        format!("{}  {pane}{}", self.id, self.cwd.display())
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Letter {
    from: String,
    text: String,
}

impl Letter {
    /// The message as the agent reads it: who it is from comes first, so it is not taken for the operator's words.
    fn message(&self) -> String {
        format!("[{}, a program, not the operator] {}", self.from, self.text)
    }
}

/// The mailbox of a session this process runs. Dropping it closes it; messages not taken yet stay for the next start.
pub(crate) struct Mailbox {
    dir: PathBuf,
    /// Held while the session runs: the system frees it however the process ends. `None` once it is being closed.
    lock: Option<File>,
}

impl Mailbox {
    /// Opens the mailbox of the session `about`. `None` when another process has it: that one gets the messages.
    pub(crate) fn open(agent_dir: &Path, about: &About) -> io::Result<Option<Self>> {
        let dir = agent_dir.join(DIR).join(&about.id);
        make_private_dir(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK))?;
        if !take(&lock)? {
            return Ok(None);
        }
        // Whole at every moment: `spidair send` reads it while a session restarts, and one it cannot read is no session to it.
        // Not flushed to the disk: it only describes a session that runs, and a start does not wait for a busy disk.
        let new = temp_beside(&dir.join(ABOUT));
        fs::write(&new, serde_json::to_vec(about)?)?;
        replace_file(&new, &dir.join(ABOUT))?;
        Ok(Some(Self { dir, lock: Some(lock) }))
    }

    /// Whether a message waits.
    pub(crate) fn has_mail(&self) -> bool {
        !letters(&self.dir).is_empty()
    }

    /// Takes the oldest message out. One that cannot be read is dropped, with a line in the log.
    pub(crate) fn take(&self) -> Option<String> {
        for path in letters(&self.dir) {
            let read = fs::read(&path).and_then(|bytes| Ok(serde_json::from_slice::<Letter>(&bytes)?));
            // A message that stays would be sent again and again.
            if let Err(e) = fs::remove_file(&path) {
                log_line(&format!("spidair send: {} was not taken: {e}", path.display()));
                return None;
            }
            match read {
                Ok(letter) => return Some(letter.message()),
                Err(e) => log_line(&format!("spidair send: {} is no message: {e}", path.display())),
            }
        }
        None
    }
}

impl Drop for Mailbox {
    fn drop(&mut self) {
        // Windows removes a file only once it is closed.
        drop(self.lock.take());
        for name in [ABOUT, LOCK] {
            let _ = fs::remove_file(self.dir.join(name));
        }
        // Only an empty one goes.
        let _ = fs::remove_dir(&self.dir);
    }
}

/// The messages in the mailbox `dir`, oldest first (their names start with the time).
fn letters(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = entries(dir)
        .into_iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == LETTER))
        .collect();
    found.sort();
    found
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |read| read.filter_map(|entry| Some(entry.ok()?.path())).collect(),
    )
}

fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// The sessions that have a mailbox under `agent_dir`, with whether each one runs now.
fn sessions(agent_dir: &Path) -> Vec<(PathBuf, About, bool)> {
    entries(&agent_dir.join(DIR))
        .into_iter()
        .filter_map(|dir| {
            let about = described(&dir)?;
            let runs = held(&dir);
            Some((dir, about, runs))
        })
        .collect()
}

/// The first answer of `ask`, which is asked again every 5 ms for up to 0.2 s: for what is only in the way for a moment.
fn soon<T>(mut ask: impl FnMut() -> Option<T>) -> Option<T> {
    ask().or_else(|| {
        (0..40).find_map(|_| {
            thread::sleep(Duration::from_millis(5));
            ask()
        })
    })
}

/// What the session of the mailbox `dir` says about itself; `None` for one that was closed. A starting session replaces that file,
/// and Windows refuses to open it for a moment meanwhile.
fn described(dir: &Path) -> Option<About> {
    fs::metadata(dir.join(LOCK)).ok()?;
    let text = soon(|| open_shared(&dir.join(ABOUT)).and_then(io::read_to_string).ok())?;
    serde_json::from_str(&text).ok()
}

/// Locks a mailbox for the session of this process; false when another process has it. A `spidair send` that looks whether the
/// session runs (see [`held`]) has the lock for a moment too.
fn take(lock: &File) -> io::Result<bool> {
    let taken = soon(|| match lock.try_lock() {
        Ok(()) => Some(Ok(true)),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(e)) => Some(Err(e)),
    });
    taken.unwrap_or(Ok(false))
}

/// Whether a session holds the mailbox `dir` open.
fn held(dir: &Path) -> bool {
    let Ok(lock) = OpenOptions::new().write(true).open(dir.join(LOCK)) else {
        return false;
    };
    matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock))
}

/// The mailbox of the running session `to` names. One that is there but not held may be restarting, so it is waited for up
/// to `restart`.
fn find(agent_dir: &Path, to: &str, restart: Duration) -> Result<(PathBuf, About), String> {
    let until = Instant::now() + restart;
    loop {
        let all = sessions(agent_dir);
        let named: Vec<_> = all.iter().filter(|(_, about, _)| about.is(to)).collect();
        let running: Vec<_> = named.iter().filter(|(_, _, runs)| *runs).collect();
        match running.as_slice() {
            [(dir, about, _)] => return Ok((dir.clone(), about.clone())),
            [] if !named.is_empty() && until.checked_duration_since(Instant::now()).is_some() => thread::sleep(POLL),
            found => {
                let problem = if found.is_empty() {
                    format!("no running session is {to}")
                } else {
                    format!("{to} names several running sessions")
                };
                let lines: Vec<String> = all
                    .iter()
                    .filter(|(_, _, runs)| *runs)
                    .map(|(_, about, _)| format!("  {}", about.line()))
                    .collect();
                return Err(if lines.is_empty() {
                    format!("{problem}: none runs in a terminal now")
                } else {
                    format!("{problem}. Running now:\n{}", lines.join("\n"))
                });
            }
        }
    }
}

/// Puts `letter` into the mailbox `dir`; its file. It is written under another name first, so a half of it is never taken.
fn post(dir: &Path, letter: &Letter) -> io::Result<PathBuf> {
    let name = format!("{:015}-{}", now_ms(), new_entry_id());
    let written = dir.join(format!("{name}.part"));
    let path = dir.join(format!("{name}.{LETTER}"));
    fs::write(&written, serde_json::to_vec(letter)?)?;
    fs::rename(&written, &path)?;
    Ok(path)
}

/// Whether the session took the message `path` within `wait`.
fn taken(path: &Path, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while path.exists() {
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

/// `spidair send`: exit code 0 when the message is in the session's mailbox, 1 when it is not, 2 without a text.
pub(crate) fn run(args: &SendArgs) -> ExitCode {
    let mut text = args.text.join(" ");
    if text.is_empty() && !io::stdin().is_terminal() {
        io::stdin().read_to_string(&mut text).ok();
    }
    let text = text.trim();
    if text.is_empty() {
        eprintln!("spidair send: no text (give it as words, or on stdin)");
        return ExitCode::from(2);
    }
    let letter = Letter {
        from: args.from.clone(),
        text: text.to_owned(),
    };
    let sent = AgentDir::locate()
        .map_err(|e| e.to_string())
        .and_then(|agent_dir| find(agent_dir.path(), &args.to, RESTART))
        .and_then(|(dir, about)| {
            let path = post(&dir, &letter).map_err(|e| e.to_string())?;
            Ok((path, about))
        });
    match sent {
        Ok((path, about)) => {
            if taken(&path, TAKEN) {
                println!("sent to {}", about.line());
            } else {
                println!(
                    "waits for {}: the session is busy (a question may be open) and takes it next",
                    about.line()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spidair send: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "bab93cd6-b154-4459-b17b-282e9638f758";
    const NOW: Duration = Duration::ZERO;

    fn about(id: &str, pane: Option<&str>) -> About {
        About {
            id: id.into(),
            file: PathBuf::from("/nowhere/s.jsonl"),
            cwd: PathBuf::from("/work"),
            pane: pane.map(str::to_owned),
        }
    }

    fn letter(text: &str) -> Letter {
        Letter {
            from: "wake".into(),
            text: text.into(),
        }
    }

    #[test]
    fn messages_are_taken_once_oldest_first_and_say_that_a_program_sent_them() {
        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        assert!(!mailbox.has_mail());
        let (dir, _) = find(agent.path(), &ID[..8], NOW).unwrap();
        let first = post(&dir, &letter("one")).unwrap();
        thread::sleep(Duration::from_millis(2));
        post(&dir, &letter("two\nlines")).unwrap();
        fs::write(dir.join("0.letter"), "not json").unwrap();
        assert!(mailbox.has_mail());
        assert!(!taken(&first, NOW));
        assert_eq!(
            mailbox.take().as_deref(),
            Some("[wake, a program, not the operator] one"),
            "a file that is no message is passed over"
        );
        assert!(taken(&first, NOW));
        assert_eq!(
            mailbox.take().as_deref(),
            Some("[wake, a program, not the operator] two\nlines")
        );
        assert_eq!(mailbox.take(), None);
    }

    #[test]
    fn a_session_is_named_by_its_id_the_start_of_it_its_file_or_its_pane() {
        let agent = tempfile::tempdir().unwrap();
        let file = agent.path().join("s.jsonl");
        fs::write(&file, "").unwrap();
        let about = About {
            file: file.clone(),
            ..about(ID, Some("w5:p3K"))
        };
        for to in [ID, &ID[..6], "w5:p3K", file.to_str().unwrap()] {
            assert!(about.is(to), "{to}");
        }
        for to in [&ID[..5], "w5:p3", "/nowhere/s.jsonl", ""] {
            assert!(!about.is(to), "{to}");
        }
    }

    #[test]
    fn a_session_that_does_not_run_is_refused_and_the_running_ones_are_listed() {
        let agent = tempfile::tempdir().unwrap();
        assert_eq!(
            find(agent.path(), "w1:p1", NOW).unwrap_err(),
            "no running session is w1:p1: none runs in a terminal now"
        );
        let one = Mailbox::open(agent.path(), &about("aaaaaa-1", Some("w1:p1"))).unwrap();
        let two = Mailbox::open(agent.path(), &about("aaaaaa-2", None)).unwrap();
        let several = find(agent.path(), "aaaaaa", NOW).unwrap_err();
        assert!(
            several.starts_with("aaaaaa names several running sessions. Running now:"),
            "{several}"
        );
        assert!(several.contains("  aaaaaa-1  pane w1:p1  /work"), "{several}");
        drop(one);
        assert!(find(agent.path(), "aaaaaa-1", NOW).is_err(), "it ended");
        assert_eq!(find(agent.path(), "aaaaaa", NOW).unwrap().1.id, "aaaaaa-2");
        drop(two);
        assert!(
            entries(&agent.path().join(DIR)).is_empty(),
            "a closed mailbox leaves nothing"
        );
    }

    #[test]
    fn a_message_not_taken_waits_for_the_session_to_open_its_mailbox_again() {
        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        assert!(
            Mailbox::open(agent.path(), &about(ID, None)).unwrap().is_none(),
            "a second process on the session does not take its mail"
        );
        post(&mailbox.dir, &letter("later")).unwrap();
        drop(mailbox);
        let again = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        assert!(again.take().is_some_and(|text| text.ends_with("later")));
    }

    #[test]
    fn a_session_that_restarts_is_waited_for_and_an_unknown_one_is_not() {
        let agent = tempfile::tempdir().unwrap();
        // What the engine before the restart left: its mailbox, held by nobody.
        let dir = agent.path().join(DIR).join(ID);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(LOCK), "").unwrap();
        fs::write(dir.join(ABOUT), serde_json::to_vec(&about(ID, None)).unwrap()).unwrap();
        let gone = find(agent.path(), ID, NOW).unwrap_err();
        assert!(gone.contains("none runs in a terminal now"), "{gone}");

        let long = Duration::from_secs(20);
        let asked = Instant::now();
        find(agent.path(), "another", long).unwrap_err();
        assert!(asked.elapsed() < long / 4, "nothing of that name restarts");

        let path = agent.path().to_owned();
        let restarts = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            Mailbox::open(&path, &about(ID, None)).unwrap().unwrap()
        });
        assert_eq!(find(agent.path(), ID, long).unwrap().1.id, ID);
        drop(restarts.join().unwrap());
    }

    #[test]
    fn what_is_in_the_way_for_a_moment_is_asked_again_and_not_for_ever() {
        let mut asked = 0;
        let answer = soon(|| {
            asked += 1;
            (asked == 5).then_some("free")
        });
        assert_eq!((answer, asked), (Some("free"), 5));
        let mut asked = 0;
        let never: Option<()> = soon(|| {
            asked += 1;
            None
        });
        assert_eq!((never, asked), (None, 41));
    }

    /// A session starts again and again in the place of one that was killed, while programs look for it: it is always found, and
    /// it always gets its mailbox.
    #[test]
    fn a_session_that_starts_is_found_at_every_moment_and_gets_its_mail() {
        let agent = tempfile::tempdir().unwrap();
        let path = agent.path();
        let killed = |mailbox: Mailbox| {
            let mut mailbox = std::mem::ManuallyDrop::new(mailbox);
            drop(mailbox.lock.take());
        };
        killed(Mailbox::open(path, &about(ID, None)).unwrap().unwrap());
        let ended = &std::sync::atomic::AtomicBool::new(false);
        let look = || {
            let mut missed = 0;
            while !ended.load(std::sync::atomic::Ordering::SeqCst) {
                missed += usize::from(sessions(path).is_empty());
            }
            missed
        };
        thread::scope(|scope| {
            let looks = [scope.spawn(look), scope.spawn(look)];
            let opened = (0..100).filter_map(|_| Mailbox::open(path, &about(ID, None)).unwrap());
            let opened = opened.map(killed).count();
            ended.store(true, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(looks.map(|look| look.join().unwrap()), [0, 0], "not found");
            assert_eq!(opened, 100, "opened");
        });
    }
}
