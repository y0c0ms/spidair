//! The agent's proposed changes to a LaTeX or Markdown source (documents written together): each is an old and a new
//! text, kept beside the file (`<name>.proposals.json`) and drawn over the file's lines, old red and new green. Nothing
//! is written until the operator's `y`, and only while the file on disk still holds the old text exactly once. Unsaved
//! typing wins: `y` waits for it to be saved.

#![expect(
    clippy::string_slice,
    reason = "every cut is where a match or a newline starts or ends"
)]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthChar;

use super::disk::{stamp_of, write_atomic};
use super::{EditView, Focus, Mode};
use crate::theme::{Theme, Token};
use crate::widgets::Level;

/// A `y`, `n` or `e` this soon after a proposal appeared was typed for something else.
const TOO_SOON: Duration = Duration::from_millis(500);
/// How long a LaTeX build may run.
const BUILD_WITHIN: Duration = Duration::from_mins(3);
/// The foot while a proposal is on screen.
pub(super) const KEYS_PROPOSAL: &str =
    "y accept · n refuse · e edit here · ] next · [ previous · i type · esc to prompt";

/// One change the agent proposes: `old`, which the file holds once, becomes `new`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Proposal {
    /// The text to replace.
    pub old: String,
    /// What it becomes.
    pub new: String,
}

/// How an accept or a build ended.
type Outcome = Result<(), String>;

/// What a `y` set out to write, kept until the write answers.
#[derive(Debug)]
struct Accepting {
    answer: Receiver<Outcome>,
    path: PathBuf,
    proposal: Proposal,
    root: Option<PathBuf>,
}

/// The pane's proposals and the accept or build that runs for them.
#[derive(Debug, Default)]
pub(super) struct Review {
    pub(super) list: Vec<Proposal>,
    /// The file `list` was made for.
    path: Option<PathBuf>,
    current: usize,
    /// Rows scrolled from the current change.
    scroll: isize,
    /// A line (from 0) gone to from the page: shown in place of the current change.
    look: Option<usize>,
    /// The proposal whose change is in the rows last drawn, until a key moves them: `y`, `n` and `e` answer it only.
    drawn: Option<usize>,
    /// The scroll that brings the current change back on screen.
    back: isize,
    /// When the last proposal arrived.
    pub(super) arrived: Option<Instant>,
    /// One arrived while the operator typed: it is new to him when he stops.
    pub(super) queued: bool,
    /// The `.tex` a LaTeX build starts from, when there is one.
    pub(super) build_root: Option<PathBuf>,
    /// What the operator decided, for the agent's next call.
    pub(super) decisions: Vec<String>,
    accepting: Option<Accepting>,
    building: Option<Receiver<Outcome>>,
}

/// What is kept beside a source: the open proposals and the document to build.
#[derive(serde::Serialize, serde::Deserialize)]
struct Kept {
    root: Option<PathBuf>,
    proposals: Vec<Proposal>,
}

/// What is kept beside `path`. A plain file only: a folder's link or pipe under this name is neither read nor written
/// through.
fn kept(path: &Path) -> Option<Kept> {
    let file = sidecar(path);
    let text = plain(&file).then(|| fs::read_to_string(file).ok()).flatten()?;
    serde_json::from_str(&text).ok()
}

/// Keeps `list` beside `path`, or removes what was kept when it is empty.
fn keep(path: &Path, root: Option<&Path>, list: &[Proposal]) -> Result<(), String> {
    let file = sidecar(path);
    if fs::symlink_metadata(&file).is_ok() && !plain(&file) {
        return Err("its file is not a plain file".into());
    }
    if list.is_empty() {
        let _ = fs::remove_file(file);
        return Ok(());
    }
    let all = Kept {
        root: root.map(Path::to_path_buf),
        proposals: list.to_vec(),
    };
    let text = serde_json::to_string(&all).map_err(|e| e.to_string())?;
    write_atomic(&file, &text).map(drop).map_err(|e| e.to_string())
}

/// The files `tex` names with `\input`, `\include`, `\subfile` or `\import`, as written.
fn inputs(tex: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in tex.lines() {
        // A comment starts at a `%` that no backslash escapes.
        let end = line
            .match_indices('%')
            .map(|(at, _)| at)
            .find(|&at| !line[..at].ends_with('\\'));
        let code = &line[..end.unwrap_or(line.len())];
        for command in ["\\input{", "\\include{", "\\subfile{", "\\import{", "\\subimport{"] {
            for (at, _) in code.match_indices(command) {
                let mut parts = code[at + command.len()..].split('}');
                let first = parts.next().unwrap_or_default();
                // `\import{folder}{file}` names it in two parts.
                let second = parts.next().filter(|_| command.ends_with("import{"));
                let second = second.and_then(|p| p.strip_prefix('{')).unwrap_or_default();
                let name = format!("{first}{second}");
                found.push(name);
            }
        }
    }
    found
}

/// Whether the document that starts at `root` takes in `file`, itself or through the files it includes.
pub(crate) fn includes(root: &Path, file: &Path) -> bool {
    let Some(dir) = root.parent() else {
        return false;
    };
    let mut left = vec![root.to_path_buf()];
    let mut seen = Vec::new();
    while let Some(tex) = left.pop() {
        if tex == file {
            return true;
        }
        if seen.len() >= 200 || seen.contains(&tex) || !plain(&tex) {
            continue;
        }
        for mut name in inputs(&fs::read_to_string(&tex).unwrap_or_default()) {
            if !name.to_ascii_lowercase().ends_with(".tex") {
                name.push_str(".tex");
            }
            left.push(spidair_types::path::resolve(&name, dir, dir));
        }
        seen.push(tex);
    }
    false
}

/// How many folders above a `.tex` file are searched for the main file that includes it.
const ROOT_LEVELS: usize = 5;

/// The main `.tex` file of `file`: `file` itself when it is a whole document, else the file of its folder or of one above
/// that has a `\begin{document}` or a `\documentclass` (the class may stand in a preamble it includes) and includes it. The nearest folder wins; in one folder a document that is built, then
/// `main.tex`. A file with a PDF of its own name that nothing includes is its own.
#[must_use]
pub(crate) fn tex_root(file: &Path) -> Option<PathBuf> {
    tex_root_for(file, std::env::home_dir().as_deref())
}

/// [`tex_root`] for the operator whose home folder is `home`.
fn tex_root_for(file: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if starts_a_line(file, "\\begin{document}") {
        return Some(file.to_path_buf());
    }
    for (level, dir) in file.ancestors().skip(1).take(ROOT_LEVELS).enumerate() {
        // The home folder and what is above it are searched only for a file that lies there.
        if level > 0 && home.is_some_and(|home| home.starts_with(dir)) {
            break;
        }
        let mut roots: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")))
            .filter(|path| {
                let main = starts_a_line(path, "\\begin{document}") || starts_a_line(path, "\\documentclass");
                main && path != file && includes(path, file)
            })
            .collect();
        roots.sort_by_key(|root| {
            let main = root.file_name().is_some_and(|name| name == "main.tex");
            (!root.with_extension("pdf").is_file(), !main, root.clone())
        });
        if let Some(root) = roots.into_iter().next() {
            return Some(root);
        }
    }
    // A class file with no text of its own, or a plain TeX file that was built.
    (starts_a_line(file, "\\documentclass") || file.with_extension("pdf").is_file()).then(|| file.to_path_buf())
}

/// Whether a line of the file `tex`, not a comment, starts with `command`.
fn starts_a_line(tex: &Path, command: &str) -> bool {
    plain(tex)
        && fs::read_to_string(tex).is_ok_and(|text| text.lines().any(|line| line.trim_start().starts_with(command)))
}

/// Who waits for the next build of each root that is being built.
static BUILDS: Mutex<BTreeMap<PathBuf, Vec<Sender<Outcome>>>> = Mutex::new(BTreeMap::new());

/// Who waits for the build of `root` that starts now; `None`, and the root is free again, when nobody does.
fn next_in_turn(root: &Path) -> Option<Vec<Sender<Outcome>>> {
    let mut builds = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
    let waiting = builds.get_mut(root).map(std::mem::take).unwrap_or_default();
    if waiting.is_empty() {
        builds.remove(root);
        return None;
    }
    Some(waiting)
}

/// Runs `build` on `root`, one at a time for a root across all panes: a call while one runs gets the answer of one more
/// build after it, shared with every other such call.
fn build_in_turn(root: PathBuf, build: impl Fn(&Path) -> Outcome + Send + 'static) -> Receiver<Outcome> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut builds = BUILDS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(waiting) = builds.get_mut(&root) {
        waiting.push(tx);
        return rx;
    }
    builds.insert(root.clone(), vec![tx]);
    drop(builds);
    std::thread::spawn(move || {
        while let Some(waiting) = next_in_turn(&root) {
            let outcome = build(&root);
            for tx in waiting {
                let _ = tx.send(outcome.clone());
            }
        }
    });
    rx
}

/// How many times `old` stands in `text`, and where first.
#[must_use]
pub fn occurrences(text: &str, old: &str) -> (usize, Option<usize>) {
    let mut found = text.match_indices(old);
    let first = found.next().map(|(at, _)| at);
    (first.map_or(0, |_| 1 + found.count()), first)
}

/// `proposal` as it reads in `text`: a file with CRLF line ends takes the model's `\n` as `\r\n`.
fn fitted(text: &str, proposal: &Proposal) -> Proposal {
    if !text.contains("\r\n") || proposal.old.contains('\r') {
        return proposal.clone();
    }
    Proposal {
        old: proposal.old.replace('\n', "\r\n"),
        new: proposal.new.replace('\n', "\r\n"),
    }
}

/// `text` with `proposal` applied; `None` when the old text is not there exactly once.
#[must_use]
pub fn applied(text: &str, proposal: &Proposal) -> Option<String> {
    let fit = fitted(text, proposal);
    match occurrences(text, &fit.old) {
        (1, Some(at)) => Some(format!("{}{}{}", &text[..at], fit.new, &text[at + fit.old.len()..])),
        _ => None,
    }
}

fn sidecar(path: &Path) -> PathBuf {
    let mut name: OsString = path.file_name().unwrap_or_default().to_owned();
    name.push(".proposals.json");
    path.with_file_name(name)
}

fn plain(file: &Path) -> bool {
    fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file() && meta.len() < 4 * 1024 * 1024)
}

/// Writes `proposal` into the file at `path`, if it still holds what the proposal was made against.
fn accept_on_disk(path: &Path, proposal: &Proposal) -> Result<(), String> {
    // The screen names the link and the write would reach what it points at.
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()) {
        let target = fs::canonicalize(path).map_err(|e| e.to_string())?;
        return Err(format!("it is a link: open {} itself", target.display()));
    }
    let before = stamp_of(path);
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let next = applied(&text, proposal).ok_or("the text it was made for is not in the file (or is there twice)")?;
    if stamp_of(path) != before {
        return Err("the file changed just now: press y again".into());
    }
    write_atomic(path, &next).map(drop).map_err(|e| e.to_string())
}

/// The program `name` in an absolute folder of `PATH`, and that `PATH` without its relative folders: a program lying
/// in the document's folder is never run.
fn on_path(name: &str, search: &OsStr) -> Option<(PathBuf, OsString)> {
    let dirs: Vec<PathBuf> = std::env::split_paths(search).filter(|dir| dir.is_absolute()).collect();
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let found = dirs.iter().map(|dir| dir.join(&exe)).find(|file| file.is_file())?;
    Some((found, std::env::join_paths(dirs).ok()?))
}

/// Builds `root` with `latexmk`, or with two passes of `pdflatex` where there is none. Nothing the document's folder
/// holds says what runs: no rc file (`-norc`; a `latexmkrc` is Perl code) and no shell escape.
pub fn build_latex(root: &Path) -> Result<(), String> {
    build_latex_on(root, &std::env::var_os("PATH").unwrap_or_default(), BUILD_WITHIN)
}

/// [`build_latex`] with the programs of `search`, a `PATH`, each command for `within` at most.
fn build_latex_on(root: &Path, search: &OsStr, within: Duration) -> Result<(), String> {
    let name = root.file_name().and_then(|n| n.to_str()).ok_or("an unreadable name")?;
    if name.contains(['"', '\'', '`', '$', '\\', '\n']) {
        return Err(format!("not built: {name} has a character a shell would read"));
    }
    let flags = ["-synctex=1", "-interaction=nonstopmode", "-halt-on-error"];
    let file = format!("./{name}");
    if let Some((latexmk, path)) = on_path("latexmk", search) {
        let mut command = Command::new(latexmk);
        command
            .args(["-norc", "-pdf"])
            .args(flags)
            .arg("-pdflatex=pdflatex -no-shell-escape %O %S")
            .arg(file);
        return run(command, path, root, within);
    }
    let (pdflatex, path) = on_path("pdflatex", search).ok_or("neither latexmk nor pdflatex is installed")?;
    // The second pass fills in the references the first one wrote down.
    for _ in 0..2 {
        let mut command = Command::new(&pdflatex);
        command.arg("-no-shell-escape").args(flags).arg(&file);
        run(command, path.clone(), root, within)?;
    }
    Ok(())
}

/// Runs one build command in the folder of `root`, for `within` at most.
fn run(mut command: Command, path: OsString, root: &Path, within: Duration) -> Result<(), String> {
    command
        .current_dir(root.parent().ok_or("no folder")?)
        .env("PATH", path)
        .env("shell_escape", "f")
        .env("openout_any", "p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let started = Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(_) => return Err(format!("see {}", root.with_extension("log").display())),
            None if started.elapsed() > within => {
                // The engines latexmk started go with it.
                #[cfg(unix)]
                if let Ok(id) = i32::try_from(child.id()) {
                    let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(id), nix::sys::signal::Signal::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err("stopped after three minutes".into());
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn on_thread(work: impl FnOnce() -> Result<(), String> + Send + 'static) -> Receiver<Outcome> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(work()));
    rx
}

/// `c` as it may be drawn: controls and the marks that reorder a line show as a dot, so what is accepted is what is read.
fn drawn(c: char) -> char {
    match c {
        '\t' => ' ',
        // Marks that reorder a line, and characters with no width of their own.
        '\u{ad}'
        | '\u{61c}'
        | '\u{180e}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206f}'
        | '\u{feff}'
        | '\u{e0000}'..='\u{e007f}' => '·',
        c if c.is_control() => '·',
        c => c,
    }
}

/// `line` cut into rows of at most `width` columns.
fn wrapped(line: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in line.trim_end_matches('\r').chars().map(drawn) {
        let w = c.width().unwrap_or(0);
        if used + w > width && used > 0 {
            rows.push(String::new());
            used = 0;
        }
        used += w;
        if let Some(row) = rows.last_mut() {
            row.push(c);
        }
    }
    rows
}

impl EditView {
    /// The proposals of the open file.
    #[must_use]
    pub fn proposals(&self) -> &[Proposal] {
        &self.review.list
    }

    /// Puts `line` (from 1) on show with the cursor on it: a click on the page asked for it.
    pub(crate) fn show_line(&mut self, line: u32) {
        let line = usize::try_from(line.saturating_sub(1)).unwrap_or(0);
        if !self.editing() {
            self.set_mode(Mode::File);
        }
        self.review.look = Some(line);
        self.review.drawn = None;
        match &mut self.area {
            Some(area) => area.goto_line(line),
            None => self.goto = Some(line),
        }
    }

    /// Whether the open file is LaTeX, whose lines `SyncTeX` places on the page.
    pub(super) fn is_tex(&self) -> bool {
        let tex = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex"));
        self.path.as_ref().is_some_and(tex)
    }

    /// The line (from 1) on show: the change under review, else the cursor's line, or a line of the window when the
    /// text was scrolled away from the cursor.
    fn line_on_show(&self) -> Option<u32> {
        let area = self.area.as_ref()?;
        let proposed = self.review.list.get(self.review.current).filter(|_| self.reviewing());
        let line = if let (true, Some(line)) = (proposed.is_some(), self.review.look) {
            line
        } else if let Some((start, _)) = proposed.and_then(|p| lines_of(&area.text(), p)) {
            area.text()[..start].matches('\n').count()
        } else {
            let (cursor, top) = (area.cursor_line(), area.scroll_top());
            if cursor >= top && cursor < top + self.page.max(1) {
                cursor
            } else {
                top + self.page / 3
            }
        };
        u32::try_from(line + 1).ok()
    }

    /// `p`: asks the app to show the page of the line on show.
    pub(super) fn ask_page(&mut self) -> bool {
        let placed = self.mode == Mode::File && self.is_tex();
        if placed {
            self.page_wanted = self.path.clone().zip(self.line_on_show());
        }
        placed
    }

    /// The file and line whose page was asked for, once.
    pub(crate) fn take_page_wanted(&mut self) -> Option<(PathBuf, u32)> {
        self.page_wanted.take()
    }

    /// Takes a proposal of the agent: it is shown, and kept beside the file until the operator decides. While he types in
    /// the file it waits, and his keys stay text; while the pane has his keys, the one he looks at stays in front.
    pub fn propose(&mut self, proposal: Proposal, build_root: Option<PathBuf>, now: Instant) {
        let looked_at = self.is_focused() && !self.review.list.is_empty();
        if build_root.is_some() {
            self.review.build_root = build_root;
        }
        let list = &mut self.review.list;
        let at = if let Some(at) = list.iter().position(|p| p.old == proposal.old) {
            list[at] = proposal;
            at
        } else {
            list.push(proposal);
            list.len() - 1
        };
        self.review.arrived = Some(now);
        self.review.drawn = None;
        if self.editing() {
            self.review.queued = true;
            let notice = "the agent proposes a change to this file: esc shows it";
            self.notice = Some((notice.to_owned(), Level::Info));
        } else {
            if !looked_at {
                self.review.current = at;
                self.review.scroll = 0;
                self.review.look = None;
            }
            self.set_mode(Mode::File);
        }
        self.keep_proposals();
    }

    /// Whether the operator types in the buffer.
    pub(crate) fn editing(&self) -> bool {
        self.focus == Focus::Edit
    }

    /// Whether the body draws a proposal (the file view, not typing).
    pub(super) fn reviewing(&self) -> bool {
        self.mode == Mode::File && self.focus == Focus::Nav && !self.review.list.is_empty()
    }

    /// The proposals kept beside the file, read when it opens. An accept or a build that runs is kept, and for the file
    /// that was open already so is the place in the list.
    pub(super) fn load_proposals(&mut self) {
        let old = std::mem::take(&mut self.review);
        let same = old.path == self.path;
        self.review = Review {
            path: self.path.clone(),
            decisions: old.decisions,
            accepting: old.accepting,
            building: old.building,
            ..Review::default()
        };
        if same {
            self.review.current = old.current;
            self.review.arrived = old.arrived;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        self.review.build_root = Some(path.as_path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")))
            .and_then(tex_root)
            .filter(|root| root.with_extension("pdf").is_file());
        if let Some(kept) = kept(&path) {
            self.review.list = kept.proposals;
            // Only a document in a folder above the file, as the one it was proposed for was.
            let above = |root: &PathBuf| {
                root.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex"))
                    && root.parent().is_some_and(|dir| path.starts_with(dir))
                    && plain(root)
            };
            if let Some(root) = kept.root.filter(above) {
                self.review.build_root = Some(root);
            }
        }
        self.review.current = self.review.current.min(self.review.list.len().saturating_sub(1));
    }

    fn keep_proposals(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(e) = keep(path, self.review.build_root.as_deref(), &self.review.list) {
            self.notice = Some((format!("the proposal is not kept: {e}"), Level::Warning));
        }
    }

    /// Notes for the agent what the operator decided about `proposal` of the file at `path`.
    fn record(&mut self, what: &str, path: &Path, proposal: &Proposal) {
        let name = path.file_name().unwrap_or_default();
        let words: Vec<&str> = proposal.new.split_whitespace().take(5).collect();
        let said = format!("{what} in {}: \"{}\"", name.to_string_lossy(), words.join(" "));
        self.review.decisions.push(said);
    }

    /// Takes the proposal at `at` off the list; the one on show stays on show.
    fn drop_proposal(&mut self, at: usize) {
        self.review.list.remove(at);
        if at < self.review.current {
            self.review.current -= 1;
        }
        self.review.current = self.review.current.min(self.review.list.len().saturating_sub(1));
        self.review.scroll = 0;
        self.review.drawn = None;
        self.keep_proposals();
    }

    fn decide(&mut self, what: &str) {
        let at = self.review.current;
        let (Some(path), Some(gone)) = (self.path.clone(), self.review.list.get(at).cloned()) else {
            return;
        };
        self.record(what, &path, &gone);
        self.drop_proposal(at);
    }

    /// A key while a proposal is on screen; `None` for the pane's ordinary keys.
    pub(super) fn review_key(&mut self, key: KeyEvent, now: Instant) -> Option<bool> {
        if !self.reviewing() || key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return None;
        }
        let count = self.review.list.len();
        if matches!(key.code, KeyCode::Char('y' | 'n' | 'e')) {
            if self.review.arrived.is_some_and(|at| now < at + TOO_SOON) {
                return Some(true);
            }
            // Away at a line of the page: the first press comes back to the change it answers.
            if self.review.look.take().is_some() {
                self.review.drawn = None;
                return Some(true);
            }
            // Scrolled off the change the keys would answer: the first press comes back to it.
            if self.review.drawn != Some(self.review.current) {
                self.review.scroll = self.review.back;
                return Some(true);
            }
        }
        if matches!(key.code, KeyCode::Char('[' | ']')) {
            self.review.look = None;
        }
        match key.code {
            KeyCode::Char('y') => self.accept(),
            KeyCode::Char('n') => self.decide("refused"),
            KeyCode::Char('e') => self.edit_proposal(),
            KeyCode::Char(']') => {
                self.review.current = (self.review.current + 1) % count;
                self.review.scroll = 0;
            }
            KeyCode::Char('[') => {
                self.review.current = (self.review.current + count - 1) % count;
                self.review.scroll = 0;
            }
            KeyCode::Char('j') | KeyCode::Down => self.review.scroll += 1,
            KeyCode::Char('k') | KeyCode::Up => self.review.scroll -= 1,
            KeyCode::PageDown => self.review.scroll += isize::try_from(self.page).unwrap_or(1),
            KeyCode::PageUp => self.review.scroll -= isize::try_from(self.page).unwrap_or(1),
            _ => return None,
        }
        // The rows moved: what they hold is known when they are drawn again.
        if !matches!(key.code, KeyCode::Char('y' | 'n' | 'e')) {
            self.review.drawn = None;
        }
        Some(true)
    }

    fn accept(&mut self) {
        if self.review.accepting.is_some() {
            return;
        }
        if self.dirty || self.saving {
            self.notice = Some(("you have unsaved text: ctrl+s first, then y".to_owned(), Level::Warning));
            return;
        }
        let (Some(path), Some(proposal)) = (self.path.clone(), self.review.list.get(self.review.current).cloned())
        else {
            return;
        };
        let (file, change) = (path.clone(), proposal.clone());
        self.review.accepting = Some(Accepting {
            answer: on_thread(move || accept_on_disk(&file, &change)),
            path,
            proposal,
            root: self.review.build_root.clone(),
        });
    }

    /// The write of `done` succeeded: its proposal goes, and its document is built.
    fn accepted(&mut self, done: Accepting) {
        self.record("accepted", &done.path, &done.proposal);
        if self.path.as_deref() == Some(done.path.as_path()) {
            if let Some(at) = self.review.list.iter().position(|p| *p == done.proposal) {
                self.drop_proposal(at);
            }
            self.start_read();
        } else if let Some(mut other) = kept(&done.path) {
            other.proposals.retain(|p| *p != done.proposal);
            if let Err(e) = keep(&done.path, other.root.as_deref(), &other.proposals) {
                self.notice = Some((format!("the proposal is not dropped: {e}"), Level::Warning));
            }
        }
        if let Some(root) = done.root {
            self.build(root);
        } else if done.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tex")) {
            let notice = "written, not built: no PDF of it is known";
            self.notice = Some((notice.to_owned(), Level::Warning));
        }
    }

    /// `e`: the new text goes into the buffer, unsaved, for the operator to change.
    fn edit_proposal(&mut self) {
        let Some(proposal) = self.review.list.get(self.review.current).cloned() else {
            return;
        };
        let Some(area) = &mut self.area else {
            return;
        };
        let text = area.text();
        let Some(next) = applied(&text, &proposal) else {
            self.notice = Some((
                "its text is not in the file any more: n drops it".to_owned(),
                Level::Warning,
            ));
            return;
        };
        let line = occurrences(&text, &fitted(&text, &proposal).old)
            .1
            .map_or(0, |at| text[..at].matches('\n').count());
        area.set_text(&next);
        area.goto_line(line);
        self.refresh_dirty();
        self.decide("being edited by the operator");
        self.begin_edit();
    }

    /// Starts the LaTeX build of the file's document, after it was written.
    pub(super) fn build_after_write(&mut self) {
        if let Some(root) = self.review.build_root.clone() {
            self.build(root);
        }
    }

    fn build(&mut self, root: PathBuf) {
        self.notice = Some(("building the PDF…".to_owned(), Level::Info));
        self.review.building = Some(build_in_turn(root, build_latex));
    }

    /// Takes what the accept and the build have answered; true when the pane looks different.
    pub(super) fn drain_review(&mut self) -> bool {
        let mut moved = false;
        let answered = self.review.accepting.as_ref().and_then(|a| a.answer.try_recv().ok());
        if let Some(result) = answered
            && let Some(done) = self.review.accepting.take()
        {
            moved = true;
            match result {
                Ok(()) => self.accepted(done),
                Err(e) => self.notice = Some((format!("not applied: {e}"), Level::Warning)),
            }
        }
        if let Some(result) = self.review.building.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.review.building = None;
            moved = true;
            self.notice = Some(match result {
                Ok(()) => ("PDF built".to_owned(), Level::Info),
                Err(e) => (format!("PDF not built: {e}"), Level::Error),
            });
        }
        moved
    }

    /// Whether an accept or a build runs.
    pub(super) fn review_busy(&self) -> bool {
        self.review.accepting.is_some() || self.review.building.is_some()
    }

    /// The file's lines with the proposals drawn in them, the current one near the top.
    pub(super) fn draw_review(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let Some(text) = self.area.as_ref().map(crate::editor::Area::text) else {
            return;
        };
        let gutter = 6;
        let width = usize::from(rect.width).saturating_sub(gutter).max(1);
        let (rows, change) = review_rows(&text, &self.review.list, self.review.current, width);
        let (height, len) = (usize::from(rect.height), change.len());
        let gone_to = self
            .review
            .look
            .and_then(|line| rows.iter().position(|row| row.number.is_some_and(|n| n > line)));
        // A quarter of the window above it, less where the change would not fit under that.
        let lead = match gone_to {
            Some(_) => height / 4,
            None => (height / 4).min(height.saturating_sub(len)),
        };
        let top = gone_to.unwrap_or(change.start).saturating_sub(lead);
        let max = rows.len().saturating_sub(1);
        let top = top.saturating_add_signed(self.review.scroll).min(max);
        // All of the change, or for one taller than the window its end, where the keys are written.
        let on_screen = if len <= height {
            change.start >= top && change.end <= top + height
        } else {
            (top..top + height).contains(&(change.end - 1))
        };
        self.review.drawn = on_screen.then_some(self.review.current);
        self.review.back = isize::try_from(len.saturating_sub(height)).unwrap_or(0);
        for (y, row) in (rect.y..rect.bottom()).zip(rows.into_iter().skip(top)) {
            if let Some(number) = row.number {
                buf.set_stringn(rect.x, y, format!("{number:>4} "), gutter, theme.fg(Token::Dim));
            }
            buf.set_stringn(rect.x + 5, y, row.text, width, theme.fg(row.token));
        }
    }
}

/// One row of the proposal view.
struct Row {
    number: Option<usize>,
    /// Its sign and text.
    text: String,
    token: Token,
}

/// The rows of a file with proposals in it, and the line the next one is.
struct Rows {
    done: Vec<Row>,
    number: usize,
    width: usize,
}

impl Rows {
    /// Rows without a line number.
    fn note(&mut self, text: &str, token: Token) {
        let number = None;
        self.done.extend(
            wrapped(text, self.width)
                .into_iter()
                .map(|text| Row { number, text, token }),
        );
    }

    /// The lines of `part`, each behind `sign`; `numbered` ones are lines of the file.
    fn lines(&mut self, part: &str, sign: char, token: Token, numbered: bool) {
        for line in part.split_inclusive('\n') {
            let mut number = numbered.then_some(self.number);
            let cut = wrapped(line.trim_end_matches('\n'), self.width.saturating_sub(1).max(1));
            self.done.extend(cut.into_iter().map(|row| Row {
                number: number.take(),
                text: format!("{sign}{row}"),
                token,
            }));
            self.number += usize::from(numbered);
        }
    }
}

/// The lines of `text` that hold the one place of `proposal`'s old text, as byte offsets.
fn lines_of(text: &str, proposal: &Proposal) -> Option<(usize, usize)> {
    let fit = fitted(text, proposal);
    let (1, Some(at)) = occurrences(text, &fit.old) else {
        return None;
    };
    let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
    let after = at + fit.old.len();
    if fit.old.ends_with('\n') {
        return Some((start, after));
    }
    let end = text[after..].find('\n').map_or(text.len(), |n| after + n + 1);
    Some((start, end))
}

/// The rows of `text` with the proposals of `list` in it, and the rows of the `current` one, which alone names the keys.
fn review_rows(text: &str, list: &[Proposal], current: usize, width: usize) -> (Vec<Row>, Range<usize>) {
    let mut out = Rows {
        done: Vec::new(),
        number: 1,
        width,
    };
    let mut focus = 0..0;
    // The proposals by the lines they stand on, in the file's order; one whose text is gone leads.
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    for (i, proposal) in list.iter().enumerate() {
        if let Some((start, end)) = lines_of(text, proposal) {
            spans.push((start, end, i));
            continue;
        }
        let start = out.done.len();
        let keys = if i == current { " · n drops it" } else { "" };
        let gone = format!("its text is not in the file any more (or is there twice){keys}");
        out.note(&gone, Token::Warning);
        out.lines(&proposal.new, ' ', Token::Dim, false);
        if i == current {
            focus = start..out.done.len();
        }
    }
    // The current one first, so it is always drawn; of the others on the same lines, one shows when that is decided.
    spans.sort_unstable_by_key(|&(start, end, i)| (i != current, start, end, i));
    let mut chosen: Vec<(usize, usize, usize)> = Vec::new();
    for span in spans {
        if chosen.iter().all(|&(start, end, _)| span.1 <= start || end <= span.0) {
            chosen.push(span);
        }
    }
    chosen.sort_unstable();
    let mut at = 0;
    for (start, end, i) in chosen {
        out.lines(&text[at..start], ' ', Token::Text, true);
        let first = out.done.len();
        let old = &text[start..end];
        out.lines(old, '-', Token::ToolDiffRemoved, true);
        if let Some(new) = applied(old, &list[i]) {
            out.lines(&new, '+', Token::ToolDiffAdded, false);
        }
        let keys = if i == current {
            "y accept · n refuse · e edit"
        } else {
            "[ ] to answer it"
        };
        let ask = format!(" agent proposes ({} of {}) · {keys}", i + 1, list.len());
        out.note(&ask, Token::Warning);
        if i == current {
            focus = first..out.done.len();
        }
        at = end;
    }
    out.lines(&text[at..], ' ', Token::Text, true);
    (out.done, focus)
}

#[cfg(test)]
#[path = "proposal_tests.rs"]
mod tests;
