//! `spidair send --to <session> <text>`: a message from a program (an alarm, a bridge, a script) to a session that runs in a
//! terminal. It is not typed into the pane, so it is not taken for the operator: it does not end away mode, it is no sign that
//! somebody is there, and it cannot answer or fill a question that is open.
//!
//! Each session of the terminal UI has a mailbox, `<agent dir>/send/<session id>/`: a lock file it holds while it runs, what
//! it is (`session.json`), and one file per message, which the session deletes as it takes the message. A message stays there
//! while the session is busy with a question or restarts.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, IsTerminal as _, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};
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
/// Most text one message may carry (64 KiB): longer input is refused and an oversize letter is dropped.
const MAX_TEXT: usize = 64 * 1024;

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
    /// Message files that cannot be removed or set aside: passed over for the life of this mailbox, told once.
    skipped: Mutex<HashSet<PathBuf>>,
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
        Ok(Some(Self {
            dir,
            lock: Some(lock),
            skipped: Mutex::new(HashSet::new()),
        }))
    }

    /// Whether a message waits.
    pub(crate) fn has_mail(&self) -> bool {
        letters(&self.dir).into_iter().any(|path| !self.is_skipped(&path))
    }

    fn is_skipped(&self, path: &Path) -> bool {
        self.skipped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(path)
    }

    /// Sets the file at `path` aside so it is never read again: the name gets `.bad` when the directory allows the
    /// rename, else the file is passed over for the life of this mailbox.
    fn set_aside(&self, path: &Path) {
        if fs::rename(path, path.with_extension("bad")).is_err() {
            self.skipped
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(path.to_path_buf());
        }
    }

    /// Takes the oldest message out. One that cannot be read or is too long is dropped, with a line in the log. A file
    /// that cannot be removed never holds up the messages behind it: it is set aside, or passed over here, and the
    /// message in it is still told once.
    pub(crate) fn take(&self) -> Option<String> {
        for path in letters(&self.dir) {
            if !self.is_skipped(&path)
                && let Some(text) = self.take_one(&path)
            {
                return Some(text);
            }
        }
        None
    }

    /// Takes the message in `path`: its text, or `None` when it is dropped. A message that cannot be removed does not
    /// hold up the ones behind it, and is still told once: once set aside or passed over it is never read again.
    fn take_one(&self, path: &Path) -> Option<String> {
        self.take_one_with(path, &|path| fs::remove_file(path))
    }

    /// [`Mailbox::take_one`] with the remove it uses (`remove` fails where the mail folder refuses an unlink).
    fn take_one_with(&self, path: &Path, remove: &dyn Fn(&Path) -> io::Result<()>) -> Option<String> {
        let read = fs::read(path).and_then(|bytes| Ok(serde_json::from_slice::<Letter>(&bytes)?));
        if read.as_ref().is_ok_and(|letter| letter.text.len() > MAX_TEXT) {
            log_line(&format!(
                "spidair send: {} is too long ({} bytes; at most {MAX_TEXT} bytes): dropped",
                path.display(),
                read.as_ref().map_or(0, |letter| letter.text.len())
            ));
            if remove(path).is_err() {
                self.set_aside(path);
            }
            return None;
        }
        // A message that stays would be sent again and again.
        if let Err(e) = remove(path) {
            log_line(&format!("spidair send: {} was not taken: {e}", path.display()));
            self.set_aside(path);
            // Set aside under another name where the folder allows a rename, else passed over here: either way it is
            // never read again, so this is the one time its text can be told.
            return read.ok().map(|letter| letter.message());
        }
        match read {
            Ok(letter) => Some(letter.message()),
            Err(e) => {
                log_line(&format!("spidair send: {} is no message: {e}", path.display()));
                None
            }
        }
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

/// What a refusal of a text that is too long says to do instead.
const TOO_LONG_HINT: &str = "write it to a file and send the file's path instead";

/// The text of a message: the words given, else what comes on stdin when `from_stdin` (stdin is no terminal), at most
/// [`MAX_TEXT`] bytes; trimmed.
fn message_text(words: &[String], from_stdin: bool, stdin: &mut impl Read) -> Result<String, String> {
    let mut text = words.join(" ");
    if text.is_empty() && from_stdin {
        // The bytes are bounded before they are decoded: a limit that falls inside a multi-byte character is a text that
        // is too long, not one that could not be read.
        let mut bytes = Vec::new();
        stdin
            .by_ref()
            .take(MAX_TEXT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("stdin could not be read: {e}"))?;
        if bytes.len() > MAX_TEXT {
            return Err(format!(
                "the text is too long (more than {MAX_TEXT} bytes): {TOO_LONG_HINT}"
            ));
        }
        text = String::from_utf8(bytes).map_err(|e| format!("stdin is not UTF-8 text: {e}"))?;
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("no text (give it as words, or on stdin)".to_owned());
    }
    if text.len() > MAX_TEXT {
        return Err(format!(
            "the text is too long (more than {MAX_TEXT} bytes): {TOO_LONG_HINT}"
        ));
    }
    Ok(text.to_owned())
}

/// `spidair send`: exit code 0 when the message is in the session's mailbox, 1 when it is not, 2 without a text or with
/// one that is too long.
pub(crate) fn run(args: &SendArgs) -> ExitCode {
    let text = match message_text(&args.text, !io::stdin().is_terminal(), &mut io::stdin()) {
        Ok(text) => text,
        Err(why) => {
            eprintln!("spidair send: {why}");
            return ExitCode::from(2);
        }
    };
    let letter = Letter {
        from: args.from.clone(),
        text,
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
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_does_not_hold_up_the_messages_behind_it() {
        use std::os::unix::fs::PermissionsExt;
        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        let (dir, _) = find(agent.path(), ID, NOW).unwrap();
        post(&dir, &letter("one")).unwrap();
        thread::sleep(Duration::from_millis(2));
        post(&dir, &letter("two")).unwrap();
        // Nothing in the folder can be removed now (a permission change, a lock): each message is told once, in order,
        // and nothing waits behind the one that stays.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(
            mailbox.take().as_deref(),
            Some("[wake, a program, not the operator] one")
        );
        assert_eq!(
            mailbox.take().as_deref(),
            Some("[wake, a program, not the operator] two")
        );
        assert_eq!(mailbox.take(), None);
        assert!(!mailbox.has_mail(), "the files still there are passed over");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_message_that_is_too_long_is_refused_and_an_oversize_letter_is_dropped() {
        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        let (dir, _) = find(agent.path(), ID, NOW).unwrap();
        let long = "x".repeat(MAX_TEXT + 1);
        let mut nothing: &[u8] = b"";
        let refused = message_text(std::slice::from_ref(&long), false, &mut nothing).unwrap_err();
        assert!(
            refused.contains("too long") && refused.contains(&MAX_TEXT.to_string()),
            "{refused}"
        );
        let ten_mb = vec![b'z'; 10 * 1024 * 1024];
        let mut stdin: &[u8] = &ten_mb;
        let refused = message_text(&[], true, &mut stdin).unwrap_err();
        assert!(
            refused.contains("too long") && refused.contains(&MAX_TEXT.to_string()),
            "{refused}"
        );
        assert!(
            refused.contains("write it to a file and send the file's path"),
            "the refusal says what to do instead: {refused}"
        );
        // A limit that falls inside a multi-byte character is text that is too long, not a text that cannot be read.
        let wide = "ã".repeat(MAX_TEXT);
        let mut stdin: &[u8] = wide.as_bytes();
        let refused = message_text(&[], true, &mut stdin).unwrap_err();
        assert!(refused.contains("too long") && !refused.contains("UTF-8"), "{refused}");
        let mut stdin: &[u8] = b"  from stdin\n";
        assert_eq!(message_text(&[], true, &mut stdin).unwrap(), "from stdin");
        let mut stdin: &[u8] = b"x";
        assert!(
            message_text(&[], false, &mut stdin).is_err(),
            "a terminal's stdin is not read"
        );
        post(&dir, &letter(&long)).unwrap();
        thread::sleep(Duration::from_millis(2));
        post(&dir, &letter("after")).unwrap();
        assert_eq!(
            mailbox.take().as_deref(),
            Some("[wake, a program, not the operator] after"),
            "the oversize letter is dropped, not delivered"
        );
        assert_eq!(mailbox.take(), None);
    }

    /// Where the folder refuses an unlink but allows a rename, the message file is set aside under `.bad` and its text is
    /// still told once (before, it was dropped: the rename made it vanish without an answer).
    #[test]
    fn a_message_set_aside_is_still_told_once() {
        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        let (dir, _) = find(agent.path(), ID, NOW).unwrap();
        let path = post(&dir, &letter("one")).unwrap();
        let refuses = |_: &Path| Err(io::Error::other("the folder refuses an unlink"));
        assert_eq!(
            mailbox.take_one_with(&path, &refuses).as_deref(),
            Some("[wake, a program, not the operator] one")
        );
        assert!(!path.exists(), "set aside under another name");
        assert!(dir.join(path.with_extension("bad").file_name().unwrap()).exists());
        assert!(!mailbox.has_mail());
        assert_eq!(mailbox.take(), None, "told once");
    }
    /// The limit to the byte: 64 KiB exactly is sent, one byte more is refused; and a letter at the limit is told,
    /// one byte over is dropped.
    #[test]
    fn the_limit_is_64_kib_to_the_byte() {
        assert_eq!(MAX_TEXT, 65_536, "64 KiB");
        let exact = "x".repeat(65_536);
        let one_more = "x".repeat(65_537);
        let mut nothing: &[u8] = b"";
        assert_eq!(
            message_text(std::slice::from_ref(&exact), false, &mut nothing)
                .unwrap()
                .len(),
            65_536
        );
        assert!(message_text(std::slice::from_ref(&one_more), false, &mut nothing).is_err());
        let mut stdin: &[u8] = exact.as_bytes();
        assert_eq!(message_text(&[], true, &mut stdin).unwrap().len(), 65_536);
        let mut stdin: &[u8] = one_more.as_bytes();
        assert!(message_text(&[], true, &mut stdin).is_err());

        let agent = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::open(agent.path(), &about(ID, None)).unwrap().unwrap();
        let (dir, _) = find(agent.path(), ID, NOW).unwrap();
        let refuses = |_: &Path| Err(io::Error::other("busy"));
        let over = post(&dir, &letter(&one_more)).unwrap();
        assert_eq!(mailbox.take_one_with(&over, &refuses), None, "one byte over is dropped");
        let at = post(&dir, &letter(&exact)).unwrap();
        let told = mailbox.take_one_with(&at, &refuses).expect("exactly 64 KiB is told");
        assert!(told.ends_with(&exact), "{}", told.len());
    }
}
