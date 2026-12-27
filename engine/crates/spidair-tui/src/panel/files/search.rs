//! The Files tab's contents search: the searching half of the search bar's `contents` chip.
//!
//! Two backends, one contract. When `rg` is on `PATH` the search is that child process
//! (`rg --hidden --line-number --no-heading --with-filename --null --color never -e <term>`, run in the folder), and its
//! stdout is read on a thread of its own, which starts it too; the view can kill it ([`Stop`]). When
//! ripgrep is not installed the search is the in-process pair `spidair-tools/src/grep.rs` uses — the `ignore` walk
//! (hidden files, `.gitignore`, `.ignore`, `.rgignore`) and `grep-searcher` — on a thread that stops between files
//! when its [`std::sync::atomic::AtomicBool`] is set. Nothing else is ever spawned.
//!
//! Both backends match the same way: **literally and without case**, so typing `(` searches for a bracket instead of
//! failing to compile a regular expression, and the two paths cannot disagree about what a match is. Results stream
//! over a [`std::sync::mpsc`] channel as [`Msg`]s: one per match, a running count of the files read (only the
//! in-process backend can know one while it runs — `rg` reports its total at the end), the totals at the end, or the
//! reason the search could not run. The search stops itself at [`MAX_HITS`] matches.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};

/// The most matches one search keeps: past this the tab stops the child (or the walk) and says it did.
pub const MAX_HITS: usize = 400;
/// The characters of a matched line a [`Hit`] keeps: a row shows the start of it, and a minified file is one line of
/// megabytes that every frame would go through again.
const TEXT_MAX: usize = 1000;
/// Files between two running counts of the in-process walk.
const PROGRESS_EVERY: usize = 32;
/// Messages one [`Running::drain`] takes before it gives the frame back.
const DRAIN: usize = 256;

/// One match inside a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The file, relative to the searched folder, with `/` separators.
    pub path: String,
    /// The 1-based number of the line.
    pub line: u32,
    /// The text of the line, without its terminator, cut to its first [`TEXT_MAX`] characters.
    pub text: String,
}

/// The text of a matched line as a [`Hit`] keeps it: bytes that are not UTF-8 are replaced, the line end goes and only
/// the first [`TEXT_MAX`] characters stay.
fn hit_text(line: &[u8]) -> String {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    // A character is at most four bytes, so the rest of a long line is not even decoded.
    let head = line.get(..TEXT_MAX * 4).unwrap_or(line);
    String::from_utf8_lossy(head).chars().take(TEXT_MAX).collect()
}

/// What a running search sends over its channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// One match, as soon as it is found.
    Hit(Hit),
    /// How many files the search has read so far.
    Files(usize),
    /// The search is over.
    Done {
        /// How many matches it found.
        matches: usize,
        /// [`MAX_HITS`] cut it off.
        capped: bool,
    },
    /// The search could not run at all (no such folder, a bad pattern): the bar shows this instead of results.
    Failed(String),
}

/// What stops a running search, shared by the view and the thread that searches: the flag the in-process walk reads between
/// files, and the `rg` child to kill.
#[derive(Debug, Default)]
pub struct Stop {
    /// Set to stop the in-process walk, and a child that is still being started.
    cancel: AtomicBool,
    /// The `rg` child while it runs. The thread that searches puts it here and takes it back to wait for its end.
    child: Mutex<Option<Child>>,
}

impl Stop {
    fn child(&self) -> MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the search, without waiting for it: the child is killed, and the thread that reads it waits for its end.
    fn stop(&self) {
        // Under the lock, so a child that is being started is seen here or sees the flag there.
        let mut child = self.child();
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
        }
    }

    /// Keeps the `child` that was just started; one that was stopped meanwhile is killed.
    fn keep(&self, mut child: Child) {
        let mut kept = self.child();
        if self.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
        }
        *kept = Some(child);
    }

    /// Kills the child and waits for its end, so nothing is left behind. For the thread that searches.
    /// Waits for the child to end by itself and says how it went; `None` when there is none.
    fn wait(&self) -> Option<std::process::ExitStatus> {
        let child = self.child().take();
        child.and_then(|mut child| child.wait().ok())
    }

    fn reap(&self) {
        let child = self.child().take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A search that is running: the channel its matches stream over, and what stopping it takes. The view holds one
/// while its search bar shows `contents` and calls [`Running::drain`] once a frame.
#[derive(Debug)]
pub struct Running {
    /// The messages the backend streams.
    rx: Receiver<Msg>,
    /// Stops the search when this is dropped.
    stop: Arc<Stop>,
    /// Files read so far, when the backend can say (the in-process one can; `rg` does only at the end).
    files: Option<usize>,
    /// The backend is still streaming (the name is not `running`: that is the method).
    streaming: bool,
    /// `esc` stopped it.
    stopped: bool,
    /// The match cap stopped it.
    capped: bool,
}

/// What a search streamed since the last drain.
#[derive(Debug, Default)]
pub struct Streamed {
    /// The matches found since then.
    pub hits: Vec<Hit>,
    /// Why the search could not run at all (no such folder, a pattern that does not compile).
    pub error: Option<String>,
}

impl Streamed {
    /// Keeps one more match, while the cap allows it.
    fn push(&mut self, hit: Hit) {
        if self.hits.len() < MAX_HITS {
            self.hits.push(hit);
        }
    }
}

impl Running {
    /// Starts the search of `term` inside `folder`: the `rg` child when ripgrep is on `PATH`, else the in-process
    /// walk. It starts on a thread of its own, so a folder that does not answer holds that thread only.
    #[must_use]
    pub fn start(folder: &Path, term: &str) -> Self {
        let (tx, rx) = channel();
        Self {
            rx,
            stop: start(folder, term, tx),
            files: None,
            streaming: true,
            stopped: false,
            capped: false,
        }
    }

    /// A search that never ran, and the sender that keeps it "running" (the tests render the state with it).
    #[cfg(test)]
    pub(crate) fn stub(files: Option<usize>, capped: bool) -> (Self, Sender<Msg>) {
        let (tx, rx) = channel();
        let running = Self {
            rx,
            stop: Arc::default(),
            files,
            streaming: true,
            stopped: false,
            capped,
        };
        (running, tx)
    }

    /// The files read so far, when the backend can say.
    #[must_use]
    pub fn files(&self) -> Option<usize> {
        self.files
    }

    /// Whether the backend is still streaming.
    #[must_use]
    pub fn running(&self) -> bool {
        self.streaming
    }

    /// Whether `esc` stopped it: what it found stays.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Stops the search where it is: the child or the walk ends, and nothing more is taken from it.
    pub fn halt(&mut self) {
        self.stop.stop();
        self.streaming = false;
        self.stopped = true;
        let (_, closed) = channel();
        self.rx = closed;
    }

    /// Whether [`MAX_HITS`] stopped it.
    #[must_use]
    pub fn capped(&self) -> bool {
        self.capped
    }

    /// Takes what the search streamed since the last drain, without waiting.
    pub fn drain(&mut self) -> Streamed {
        let mut streamed = Streamed::default();
        for _ in 0..DRAIN {
            match self.rx.try_recv() {
                Ok(Msg::Hit(hit)) => streamed.push(hit),
                Ok(Msg::Files(files)) => self.files = Some(files),
                Ok(Msg::Done { capped, .. }) => {
                    self.capped = capped;
                    self.ended();
                    break;
                }
                Ok(Msg::Failed(err)) => {
                    streamed.error = Some(err);
                    self.ended();
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.ended();
                    break;
                }
            }
        }
        streamed
    }

    /// The backend has sent its last message.
    fn ended(&mut self) {
        self.streaming = false;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// The program a search looks for on `PATH`.
const RG: &str = if cfg!(windows) { "rg.exe" } else { "rg" };

/// The first `rg` on `PATH`, if ripgrep is installed.
#[must_use]
pub fn rg_on_path() -> Option<PathBuf> {
    spidair_types::path_dirs()
        .iter()
        .map(|dir| dir.join(RG))
        .find(|candidate| candidate.is_file())
}

/// The arguments a search runs `rg` with: every match, no colour, literal, without case, and the folder as the
/// working directory (so the paths it prints are relative to it). The path ends with a zero byte, so a `:12:` in a file
/// name is not read as the line number. The operator's ripgrep config is left out (an option in it changes the output
/// this module reads), and the ignore files count outside a git repository too, as in the in-process walk.
#[must_use]
pub fn rg_args(term: &str) -> Vec<String> {
    [
        "--no-config",
        "--no-require-git",
        "--hidden",
        // Hidden files are searched, git's own data is not: its messages and logs are no file of the project (#96).
        "--glob",
        "!.git",
        "--null",
        "--line-number",
        "--no-heading",
        "--with-filename",
        "--color",
        "never",
        "--fixed-strings",
        "--ignore-case",
        "-e",
        term,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Reads one `rg --null` output line (the path, a zero byte, `line:text`) into a [`Hit`]. A line of another shape (a
/// warning, a binary file's notice, a blank line) is not a hit.
#[must_use]
pub fn parse_line(line: &[u8]) -> Option<Hit> {
    let zero = line.iter().position(|&byte| byte == 0)?;
    let (path, rest) = (line.get(..zero)?, line.get(zero + 1..)?);
    let colon = rest.iter().position(|&byte| byte == b':')?;
    let number = std::str::from_utf8(rest.get(..colon)?).ok()?.parse::<u32>().ok()?;
    Some(Hit {
        path: String::from_utf8_lossy(path).into_owned(),
        line: number,
        text: hit_text(rest.get(colon + 1..)?),
    })
}

/// Starts the search of `term` inside `folder` on a thread of its own, sending what it finds to `tx`: with `rg` as a child
/// when it is on `PATH`, else (and also when it cannot be started) with the in-process walk. The caller draws the screen, and
/// a folder on a share that does not answer holds whoever looks at it, or starts a child in it, for good.
#[must_use]
pub fn start(folder: &Path, term: &str, tx: Sender<Msg>) -> Arc<Stop> {
    start_with(rg_on_path, folder, term, tx)
}

/// [`start`] with the `rg` that `find_rg` names.
fn start_with(
    find_rg: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    folder: &Path,
    term: &str,
    tx: Sender<Msg>,
) -> Arc<Stop> {
    let stop = Arc::new(Stop::default());
    let (folder, term, theirs) = (folder.to_path_buf(), term.to_owned(), Arc::clone(&stop));
    std::thread::spawn(move || search(find_rg, &folder, &term, &tx, &theirs));
    stop
}

/// The search itself, from the first look at `folder` to the message that ends it.
fn search(find_rg: impl FnOnce() -> Option<PathBuf>, folder: &Path, term: &str, tx: &Sender<Msg>, stop: &Stop) {
    // Before the child is started: a child that waits for its folder cannot be stopped, and outlives the app.
    let _ = folder.metadata();
    if stop.cancel.load(Ordering::Relaxed) {
        return;
    }
    let read = find_rg().and_then(|rg| read_rg(&rg, folder, term, tx, stop).ok());
    let end = read.unwrap_or_else(|| walk(folder, term, tx, &stop.cancel));
    let _ = tx.send(end);
}

/// Runs `rg` in `folder` and reads its stdout to the end: one [`Msg::Hit`] per match, and the [`Msg::Done`] to send last.
fn read_rg(rg: &Path, folder: &Path, term: &str, tx: &Sender<Msg>, stop: &Stop) -> std::io::Result<Msg> {
    let mut child = Command::new(rg)
        .args(rg_args(term))
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take();
    stop.keep(child);
    let Some(stdout) = stdout else {
        stop.reap();
        return Err(std::io::Error::other("rg gave no stdout to read"));
    };
    let mut matches = 0;
    let mut capped = false;
    // Split on bytes: a matched line that is not UTF-8 (a Latin-1 file) must not end the search.
    for line in BufReader::new(stdout).split(b'\n') {
        let Ok(line) = line else { break };
        let Some(hit) = parse_line(&line) else { continue };
        matches += 1;
        capped = matches >= MAX_HITS;
        if tx.send(Msg::Hit(hit)).is_err() || capped {
            break;
        }
    }
    // At the cap `rg` would go on through the rest of the tree; else its output ended and it says how it went.
    let status = if capped { None } else { stop.wait() };
    stop.reap();
    // 2 is an `rg` that failed (an option it does not know, a folder it cannot read). With nothing found, that is no
    // answer of "0 matches": the walk in process searches instead. What it did find is kept.
    if matches == 0 && status.and_then(|status| status.code()) == Some(2) {
        return Err(std::io::Error::other("rg failed"));
    }
    Ok(Msg::Done { matches, capped })
}

/// Searches `folder` in process and returns the message that ends the search.
fn walk(folder: &Path, term: &str, tx: &Sender<Msg>, cancel: &AtomicBool) -> Msg {
    let matcher = match RegexMatcherBuilder::new()
        .case_insensitive(true)
        .fixed_strings(true)
        .line_terminator(Some(b'\n'))
        .build(term)
    {
        Ok(matcher) => matcher,
        Err(err) => return Msg::Failed(err.to_string()),
    };
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(0))
        .build();
    let mut sink = Collect {
        tx: tx.clone(),
        file: String::new(),
        hits: 0,
        left: MAX_HITS,
        closed: false,
    };
    let mut files = 0;
    let mut found = 0;
    for entry in ignore::WalkBuilder::new(folder)
        .hidden(false)
        // A folder's `.gitignore` is honoured whether or not the folder is a git repository: the walker's default
        // reads it only inside one, so the same folder searched differently depending on where it sat (the test
        // passed only on a machine whose temp dir lies inside a repository).
        .require_git(false)
        .add_custom_ignore_filename(".rgignore")
        // As `rg` is told above: git's own data is left out, as the name search leaves it out.
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git")
        // Hits in name order, the same on every filesystem: the raw directory order is hashed on ext4 and tmpfs,
        // so the list (and its test) changed from one machine to another.
        .sort_by_file_name(Ord::cmp)
        .build()
    {
        if cancel.load(Ordering::Relaxed) || sink.closed {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        files += 1;
        if files % PROGRESS_EVERY == 0 && tx.send(Msg::Files(files)).is_err() {
            break;
        }
        sink.file = relative(folder, entry.path());
        sink.hits = 0;
        // An unreadable or binary file is skipped, as `rg` does.
        let _ = searcher.search_path(&matcher, entry.path(), &mut sink);
        found += sink.hits;
        sink.left = MAX_HITS.saturating_sub(found);
        if found >= MAX_HITS {
            let _ = tx.send(Msg::Files(files));
            return Msg::Done {
                matches: found,
                capped: true,
            };
        }
    }
    let _ = tx.send(Msg::Files(files));
    Msg::Done {
        matches: found,
        capped: false,
    }
}

/// The match collector of the in-process backend: every matched line becomes a [`Msg::Hit`] straight away.
struct Collect {
    /// Where the hits go.
    tx: Sender<Msg>,
    /// The file being searched, as the tab names it.
    file: String,
    /// Matches found in that file so far.
    hits: usize,
    /// Matches this file may still add before [`MAX_HITS`]: one log file can hold a match on each of its million lines.
    left: usize,
    /// The receiver is gone (the view cancelled): stop.
    closed: bool,
}

impl Sink for Collect {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, line: &SinkMatch<'_>) -> std::io::Result<bool> {
        let number = u32::try_from(line.line_number().unwrap_or(0)).unwrap_or(u32::MAX);
        let hit = Hit {
            path: self.file.clone(),
            line: number,
            text: hit_text(line.bytes()),
        };
        self.hits += 1;
        if self.tx.send(Msg::Hit(hit)).is_err() {
            self.closed = true;
            return Ok(false);
        }
        Ok(self.hits < self.left)
    }
}

/// `path` as the tab names it under `folder`: relative, with `/` separators.
fn relative(folder: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(folder).unwrap_or(path);
    let parts: Vec<_> = rel
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        return path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::{Receiver, channel};

    use super::*;

    /// A temp folder with `files` (path, content) written under it.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, content) in files {
            let p = dir.path().join(path);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(p, content).expect("write");
        }
        dir
    }

    /// Runs the in-process backend to the end and returns its hits and its end message.
    fn in_process(folder: &Path, term: &str) -> (Vec<Hit>, Msg) {
        let (tx, rx) = channel();
        let cancel = AtomicBool::new(false);
        let end = walk(folder, term, &tx, &cancel);
        drop(tx);
        let mut hits = Vec::new();
        for msg in rx {
            if let Msg::Hit(hit) = msg {
                hits.push(hit);
            }
        }
        (hits, end)
    }

    /// Every message of a search that started, waiting until it ends (`rg` finishes or the walk reports).
    fn run(folder: &Path, term: &str) -> Vec<Msg> {
        let (tx, rx) = channel();
        let _stop = start(folder, term, tx);
        let mut msgs: Vec<Msg> = rx.iter().collect();
        msgs.retain(|msg| !matches!(msg, Msg::Files(_)));
        msgs
    }

    #[test]
    fn the_in_process_search_finds_literal_matches_without_case() {
        let d = tree(&[
            ("a.txt", "one\nNeeds_Approval(x)\ntwo\n"),
            ("sub/b.txt", "needs_approval again\n"),
            ("c.txt", "nothing here\n"),
        ]);
        let (hits, end) = in_process(d.path(), "needs_approval");
        let files: Vec<(String, u32)> = hits.iter().map(|h| (h.path.clone(), h.line)).collect();
        assert_eq!(
            files,
            [("a.txt".to_owned(), 2), ("sub/b.txt".to_owned(), 1)],
            "relative paths, 1-based lines, folder order"
        );
        assert_eq!(hits[0].text, "Needs_Approval(x)");
        assert_eq!(
            end,
            Msg::Done {
                matches: 2,
                capped: false
            }
        );
        let (hits, end) = in_process(d.path(), "zzz");
        assert_eq!(hits.len(), 0);
        assert_eq!(
            end,
            Msg::Done {
                matches: 0,
                capped: false
            }
        );
    }

    #[test]
    fn the_in_process_search_reads_a_pattern_literally() {
        let d = tree(&[("f", "a(b)\naxb\n")]);
        let (hits, _) = in_process(d.path(), "a(b)");
        assert_eq!(hits.len(), 1, "a bracket is a bracket, not a group");
        assert_eq!(hits[0].text, "a(b)");
    }

    #[test]
    fn the_in_process_search_respects_the_ignore_files_and_skips_binaries() {
        let d = tree(&[
            (".gitignore", "ignored.txt\n"),
            ("ignored.txt", "needle\n"),
            ("bin", "needle\0\x01"),
            ("kept.txt", "needle\n"),
        ]);
        let (hits, _) = in_process(d.path(), "needle");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].path, "kept.txt");
    }

    #[test]
    fn the_in_process_search_stops_when_cancelled() {
        let d = tree(&[("a.txt", "hit\n"), ("b.txt", "hit\n")]);
        let (tx, rx) = channel();
        let cancel = AtomicBool::new(true);
        let end = walk(d.path(), "hit", &tx, &cancel);
        drop(tx);
        let hits = rx.iter().filter(|msg| matches!(msg, Msg::Hit(_))).count();
        assert_eq!(hits, 0, "cancelled before the first file");
        assert!(matches!(end, Msg::Done { .. }));
    }

    #[test]
    fn an_rg_output_line_parses_into_a_hit() {
        let hit = parse_line(b"src/app/approval.rs\x00118:pub fn needs_approval(call: &ToolCall) -> bool {");
        assert_eq!(
            hit,
            Some(Hit {
                path: "src/app/approval.rs".into(),
                line: 118,
                text: "pub fn needs_approval(call: &ToolCall) -> bool {".into(),
            })
        );
        assert_eq!(
            parse_line(b"C:/work/a.rs:12:b.rs\x007:x:9:y").map(|h| (h.path, h.line, h.text)),
            Some(("C:/work/a.rs:12:b.rs".to_owned(), 7, "x:9:y".to_owned())),
            "a number between colons in the path or the text does not fool the parse"
        );
        assert_eq!(parse_line(b"a.rs\x009:hit\r").map(|h| h.text), Some("hit".to_owned()));
        assert_eq!(parse_line(b"a.rs\x009"), None, "no text after the number");
        assert_eq!(parse_line(b"bin: binary file matches"), None);
        assert_eq!(parse_line(b""), None);
        assert_eq!(parse_line(b"a.rs\x00:x"), None);
    }

    /// A search whose `rg` is the shell script `body`, so what the child does is the test's to say.
    #[cfg(unix)]
    fn scripted(dir: &Path, body: &str) -> Running {
        use std::os::unix::fs::PermissionsExt;

        let script = dir.join("rg.sh");
        fs::write(&script, format!("#!/bin/sh\n{body}\n")).expect("write");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        let (tx, rx) = channel();
        Running {
            rx,
            stop: start_with(move || Some(script), dir, "needle", tx),
            files: None,
            streaming: true,
            stopped: false,
            capped: false,
        }
    }

    /// Drains `search` until it ends: its hits and the longest one drain took.
    #[cfg(unix)]
    fn drain_all(search: &mut Running) -> (Vec<Hit>, std::time::Duration) {
        let mut hits = Vec::new();
        let mut longest = std::time::Duration::ZERO;
        let start = std::time::Instant::now();
        while search.running() {
            let at = std::time::Instant::now();
            hits.extend(search.drain().hits);
            longest = longest.max(at.elapsed());
            assert!(start.elapsed().as_secs() < 20, "the search never ended");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        (hits, longest)
    }

    #[cfg(unix)]
    #[test]
    fn a_matched_line_that_is_not_utf8_does_not_end_the_search() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut search = scripted(
            dir.path(),
            r"printf 'a.txt\0001:needle\nb.txt\0002:caf\351 needle\nc.txt\0003:needle\n'",
        );
        let (hits, _) = drain_all(&mut search);
        let found: Vec<(&str, u32, &str)> = hits
            .iter()
            .map(|h| (h.path.as_str(), h.line, h.text.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("a.txt", 1, "needle"),
                ("b.txt", 2, "caf\u{FFFD} needle"),
                ("c.txt", 3, "needle")
            ]
        );
    }

    /// `rg` sits silent in a big tree: only the kill ends it, and the thread that reads it waits for its end.
    #[cfg(unix)]
    #[test]
    fn a_search_that_is_left_kills_its_child() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut search = scripted(dir.path(), r"printf 'a.txt\0001:needle\n'; exec sleep 600");
        let begun = std::time::Instant::now();
        while search.drain().hits.is_empty() {
            assert!(begun.elapsed().as_secs() < 20, "the child never started");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let stop = Arc::clone(&search.stop);
        assert!(stop.child().is_some(), "it runs");
        drop(search);
        while stop.child().is_some() {
            assert!(begun.elapsed().as_secs() < 20, "the child was not ended");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn a_search_left_while_its_folder_is_silent_starts_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stop = Stop::default();
        stop.stop();
        let (tx, _rx) = channel();
        let asked = AtomicBool::new(false);
        let find = || {
            asked.store(true, Ordering::Relaxed);
            None
        };
        search(find, dir.path(), "needle", &tx, &stop);
        assert!(!asked.load(Ordering::Relaxed), "no program was looked for");
    }

    /// At the cap `rg` still has the rest of the tree to read: the view stops it and does not wait for it.
    #[cfg(unix)]
    #[test]
    fn a_search_stopped_at_the_cap_does_not_wait_for_the_child() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut search = scripted(
            dir.path(),
            r"i=0; while [ $i -lt 400 ]; do printf 'a.txt\0001:needle\n'; i=$((i+1)); done; exec sleep 60",
        );
        let (hits, longest) = drain_all(&mut search);
        assert_eq!(hits.len(), MAX_HITS);
        assert!(search.capped());
        assert!(
            longest.as_secs() < 5,
            "the screen's thread waited {longest:?} for the child"
        );
    }

    #[test]
    fn one_file_with_a_match_on_every_line_stops_at_the_cap() {
        let d = tree(&[
            ("a.log", "needle\n".repeat(MAX_HITS * 5).as_str()),
            ("b.txt", "needle\n"),
        ]);
        let (hits, end) = in_process(d.path(), "needle");
        assert_eq!(hits.len(), MAX_HITS);
        assert_eq!(
            end,
            Msg::Done {
                matches: MAX_HITS,
                capped: true
            }
        );
    }

    #[test]
    fn a_hit_keeps_the_start_of_a_line_of_megabytes() {
        let line = format!("needle {}\n", "é".repeat(1 << 20));
        let d = tree(&[("bundle.min.js", line.as_str())]);
        let (hits, _) = in_process(d.path(), "needle");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text.chars().count(), TEXT_MAX);
        assert!(hits[0].text.starts_with("needle éé") && hits[0].text.ends_with('é'));
    }

    #[test]
    fn the_rg_arguments_ask_for_every_match_literally() {
        let args = rg_args("needs_approval");
        assert!(args.contains(&"--hidden".to_owned()));
        assert!(args.contains(&"--fixed-strings".to_owned()));
        assert!(args.contains(&"--ignore-case".to_owned()));
        assert!(
            args.contains(&"--no-config".to_owned()),
            "a ripgreprc cannot change the output"
        );
        assert_eq!(args.last().map(String::as_str), Some("needs_approval"));
        assert_eq!(args.iter().filter(|a| *a == "-e").count(), 1);
    }

    /// The child backend: skipped when ripgrep is not installed, which is a supported state of the tab.
    #[test]
    fn the_child_backend_streams_the_same_matches() {
        if rg_on_path().is_none() {
            return;
        }
        let d = tree(&[("a.txt", "one\nNeeds_Approval\n"), ("sub/b.txt", "needs_approval\n")]);
        let msgs = run(d.path(), "needs_approval");
        let mut hits: Vec<(String, u32)> = msgs
            .iter()
            .filter_map(|msg| match msg {
                Msg::Hit(hit) => Some((hit.path.clone(), hit.line)),
                _ => None,
            })
            .collect();
        // `rg` walks in parallel, so its matches arrive in no set order: the set is what both backends share.
        hits.sort();
        assert_eq!(hits, [("a.txt".to_owned(), 2), ("sub/b.txt".to_owned(), 1)], "{msgs:?}");
        assert!(matches!(
            msgs.last(),
            Some(Msg::Done {
                matches: 2,
                capped: false
            })
        ));
    }

    /// The backend a search of a folder that is not there reports is a failure or an empty end, never a panic.
    #[test]
    fn a_missing_folder_does_not_panic() {
        let (tx, rx): (Sender<Msg>, Receiver<Msg>) = channel();
        let _stop = start(Path::new("/nonexistent/spidair-files-search"), "x", tx);
        let msgs: Vec<Msg> = rx.iter().collect();
        assert!(msgs.iter().all(|msg| !matches!(msg, Msg::Hit(_))));
        // A search that panicked sends no end.
        assert!(
            matches!(msgs.last(), Some(Msg::Done { .. } | Msg::Failed(_))),
            "{msgs:?}"
        );
    }

    #[test]
    fn neither_search_of_contents_lists_what_is_in_git() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git/logs")).expect("git");
        fs::write(dir.path().join(".git/logs/HEAD"), "zebra crossing\n").expect("log");
        fs::write(dir.path().join("a.txt"), "zebra\n").expect("file");
        fs::write(dir.path().join(".env.example"), "zebra=1\n").expect("hidden file");
        let args = rg_args("zebra");
        let at = args.iter().position(|arg| arg == "--glob").expect("a glob");
        assert_eq!(args.get(at + 1).map(String::as_str), Some("!.git"));
        let names = |hits: Vec<Hit>| {
            let mut names: Vec<String> = hits.into_iter().map(|hit| hit.path).collect();
            names.sort();
            names.dedup();
            names
        };
        let (walked, _) = in_process(dir.path(), "zebra");
        assert_eq!(names(walked), [".env.example", "a.txt"], "without rg");
        let started = run(dir.path(), "zebra").into_iter().filter_map(|msg| match msg {
            Msg::Hit(hit) => Some(hit),
            _ => None,
        });
        assert_eq!(
            names(started.collect()),
            [".env.example", "a.txt"],
            "with rg when it is here"
        );
    }

    /// An `rg` that fails (an old one that does not know an option) is no answer of "0 matches": the walk in process
    /// searches instead. What a failing one did print is kept.
    #[cfg(unix)]
    #[test]
    fn a_failing_rg_is_not_no_matches() {
        let d = tree(&[("a.txt", "a needle\n")]);
        let mut search = scripted(d.path(), "echo bad >&2; exit 2");
        let (hits, _) = drain_all(&mut search);
        assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        let d = tree(&[("b.txt", "needle\n")]);
        let mut search = scripted(d.path(), r"printf 'x.txt\0001:needle\n'; exit 2");
        let (hits, _) = drain_all(&mut search);
        assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), ["x.txt"]);
        let d = tree(&[("c.txt", "needle\n")]);
        let mut search = scripted(d.path(), "exit 1");
        assert_eq!(drain_all(&mut search).0.len(), 0, "1 is rg's own answer of no match");
    }
}
