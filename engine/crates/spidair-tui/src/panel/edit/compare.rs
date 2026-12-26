//! The compare view and the commit view of the edit pane: read-only tabs that are not files.
//!
//! The compare view ([`Mode::Compare`]) lists what a branch has and the checked-out one lacks, what the checked-out one
//! has and the branch lacks, and the files the two differ in (see [`crate::panel::git::compare`]). `enter` on a commit
//! opens that commit's diff in a [`Mode::Patch`] tab; `enter` on a file opens the whole file marked against the
//! branch's version ([`Mode::Marked`] with a base). The tab is keyed by a path that names it (`compare <branch>` under
//! the repository), which no file has, so the tabs keep their own state and nothing reads that path from disk.
//!
//! The compare is read on a thread like every read of the pane, and its reply carries the job id it was asked under.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use super::jobs::{Reply, diff_rows};
use super::{EditView, Mode};
use crate::panel::git::act;
use crate::panel::git::compare::{self, Compare, FileStat, Listed};
use crate::panel::git::status;
use crate::theme::{Theme, Token};
use crate::widgets::Level;

/// Most commit lines a side of the compare draws in its list: the rest are on the command line.
const COMMIT_LIMIT: usize = 200;

/// Which side of the compare a commit is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    /// The branch has the commit and the checked-out branch lacks it.
    Ahead,
    /// The checked-out branch has the commit and the branch lacks it.
    Behind,
}

/// One row of the compare view, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Line {
    /// A heading with its count (`ahead of current (3)`).
    Heading(Side, usize),
    /// A side with no commits.
    NoCommits(Side),
    /// A commit of a side, by index in that side's list.
    Commit(Side, usize),
    /// The combined diff stat's heading.
    FilesHeading(usize),
    /// A file of the combined diff stat, by index.
    File(usize),
    /// A blank row between the sections.
    Blank,
}

impl Line {
    /// Whether the cursor may stand on the row: the commits and the files.
    fn selectable(self) -> bool {
        matches!(self, Self::Commit(..) | Self::File(_))
    }
}

/// The compare view's state: the two branch names, the read (`None` while it runs) and the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct State {
    /// The repository both branches are in: the one the Git tab showed, which may not be the session's.
    pub(super) repo: PathBuf,
    /// The branch the view is about.
    pub(super) branch: String,
    /// The checked-out branch it is compared with.
    pub(super) current: String,
    /// The compare, or why it could not be read; `None` while the read runs.
    pub(super) read: Option<Result<Compare, String>>,
    /// The index in [`State::lines`] the cursor is on.
    pub(super) cursor: usize,
    /// The first visible row.
    pub(super) scroll: usize,
    /// A merge or rebase waiting for the operator's `y` (or `n`): the notice names it.
    pub(super) ask: Option<act::Act>,
}

impl State {
    /// The rows of the view, from the read (empty while it runs or failed).
    pub(super) fn lines(&self) -> Vec<Line> {
        let Some(Ok(compare)) = &self.read else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for (side, commits) in [(Side::Ahead, &compare.ahead), (Side::Behind, &compare.behind)] {
            lines.push(Line::Heading(side, commits.len()));
            if commits.is_empty() {
                lines.push(Line::NoCommits(side));
            }
            lines.extend((0..commits.len().min(COMMIT_LIMIT)).map(|index| Line::Commit(side, index)));
            lines.push(Line::Blank);
        }
        lines.push(Line::FilesHeading(compare.files.len()));
        lines.extend((0..compare.files.len()).map(Line::File));
        lines
    }

    /// The commit or file under the cursor, as the view opens it.
    fn target(&self) -> Option<Open> {
        let Some(Ok(compare)) = &self.read else {
            return None;
        };
        match *self.lines().get(self.cursor)? {
            Line::Commit(side, index) => {
                let commit = match side {
                    Side::Ahead => compare.ahead.get(index),
                    Side::Behind => compare.behind.get(index),
                }?;
                Some(Open::Commit {
                    repo: self.repo.clone(),
                    hash: commit.hash.clone(),
                    subject: commit.subject.clone(),
                })
            }
            Line::File(index) => compare.files.get(index).map(|file| Open::File {
                path: compare.top.join(&file.path),
                branch: self.branch.clone(),
            }),
            _ => None,
        }
    }
}

/// What a compare row asks the app to open in its own tab: a commit's diff, or a file marked against the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Open {
    /// A commit's diff (`git show`).
    Commit {
        /// The repository the commit is in.
        repo: PathBuf,
        /// The abbreviated hash.
        hash: String,
        /// The subject, for the tab's title.
        subject: String,
    },
    /// A file of the compare, marked against the branch's version.
    File {
        /// The file's absolute path.
        path: PathBuf,
        /// The branch the file is marked against.
        branch: String,
    },
}

impl EditView {
    /// Opens the compare view of `branch` with `current` under `key` (its tab's path): the view takes the keys, the
    /// compare is read on a thread, and nothing reads `key` from disk.
    pub(crate) fn open_compare_view(&mut self, key: PathBuf, repo: PathBuf, branch: String, current: String) {
        self.job = self.job.wrapping_add(1);
        self.open_tab(key, Mode::Compare);
        self.title_override = Some(format!("compare {branch} with {current}"));
        self.compare = Some(State {
            repo,
            branch,
            current,
            read: None,
            cursor: 0,
            scroll: 0,
            ask: None,
        });
        self.start_compare();
    }

    /// Opens a commit's diff under `key` (its tab's path), in [`Mode::Patch`].
    pub(crate) fn open_patch_view(&mut self, key: PathBuf, repo: PathBuf, hash: &str, subject: &str) {
        self.job = self.job.wrapping_add(1);
        self.open_tab(key, Mode::Patch);
        self.title_override = Some(format!("commit {hash} {subject}"));
        self.start_patch(repo, hash.to_owned());
    }

    /// The shared part of the two read-only tabs: shown, focused on Nav, the file state cleared, the mode set.
    fn open_tab(&mut self, key: PathBuf, mode: Mode) {
        self.title_override = None;
        self.last = Some(key.clone());
        self.path = Some(key);
        self.index = None;
        self.open = true;
        self.keys.take(super::KeyOwner::File);
        self.focus = super::Focus::Nav;
        self.reset_file();
        self.mode = mode;
    }

    /// Starts the compare's read on a thread; its reply carries the current job id.
    pub(super) fn start_compare(&mut self) {
        let Some(state) = self.compare.as_ref() else {
            return;
        };
        let (repo, branch, current) = (state.repo.clone(), state.branch.clone(), state.current.clone());
        let (id, jobs) = (self.job, self.tx.clone());
        let _ = std::thread::Builder::new()
            .name("edit-compare".to_owned())
            .spawn(move || {
                let result = compare::read(&repo, &branch, &current);
                let _ = jobs.send(Reply::Compared { id, result });
            });
    }

    /// Stores the compare's read (a reply that landed for the view on show).
    pub(super) fn set_compare_read(&mut self, result: Result<Compare, String>) {
        if let Some(state) = &mut self.compare {
            state.read = Some(result);
            state.cursor = state.lines().iter().position(|line| line.selectable()).unwrap_or(0);
        }
    }

    /// Starts a commit's diff on a thread: `git show` of the commit, drawn as the diff rows of [`Mode::Patch`].
    fn start_patch(&mut self, repo: PathBuf, hash: String) {
        let (id, jobs) = (self.job, self.tx.clone());
        let _ = std::thread::Builder::new()
            .name("edit-patch".to_owned())
            .spawn(move || {
                let args = [
                    "show",
                    "--no-color",
                    "--no-ext-diff",
                    "--format=commit %H%nAuthor: %an%nDate: %ad%n%n%s%n%b",
                    hash.as_str(),
                ];
                let lines: Vec<String> = status::git(&repo, &args, status::TIMEOUT).map_or_else(
                    |error| vec![format!("could not read the commit: {error}")],
                    |text| text.lines().map(str::to_owned).collect(),
                );
                let _ = jobs.send(Reply::Diffed {
                    id,
                    rows: diff_rows(lines),
                });
            });
    }

    /// The compare view's key: `j`/`k` move the cursor, `enter` opens the commit or the file under it. `esc` is not
    /// taken here (the app puts the cursor back in the prompt).
    pub(super) fn compare_key(&mut self, key: KeyEvent) -> bool {
        let Some(state) = &mut self.compare else {
            return false;
        };
        if let Some(write) = state.ask.take() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.run_compare_write(write),
                KeyCode::Char('n') | KeyCode::Esc => self.notice = Some(("cancelled".to_owned(), Level::Info)),
                _ => state.ask = Some(write),
            }
            return true;
        }
        let lines = state.lines();
        let step = |from: usize, forward: bool| -> Option<usize> {
            if forward {
                (from + 1..lines.len()).find(|&at| lines[at].selectable())
            } else {
                (0..from).rev().find(|&at| lines[at].selectable())
            }
        };
        match key.code {
            KeyCode::Down | KeyCode::Char('j') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(at) = step(state.cursor, true) {
                    state.cursor = at;
                }
                true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(at) = step(state.cursor, false) {
                    state.cursor = at;
                }
                true
            }
            KeyCode::Enter => {
                let target = state.target();
                if let Some(open) = target {
                    self.opened = Some(open);
                }
                true
            }
            KeyCode::Char('m') => {
                let (branch, current) = (state.branch.clone(), state.current.clone());
                self.ask_write(
                    act::Act::Merge(branch.clone()),
                    &format!("merge {branch} into {current}"),
                );
                true
            }
            KeyCode::Char('r') => {
                let (branch, current) = (state.branch.clone(), state.current.clone());
                self.ask_write(
                    act::Act::Rebase(branch.clone()),
                    &format!("rebase {current} onto {branch}"),
                );
                true
            }
            _ => false,
        }
    }

    /// Asks before a write: the notice carries the question and the keys that answer it.
    fn ask_write(&mut self, write: act::Act, question: &str) {
        if let Some(state) = &mut self.compare {
            state.ask = Some(write);
        }
        self.notice = Some((format!("{question}? y / n"), Level::Info));
    }

    /// Runs a branch write on a thread of its own; its reply lands in [`Reply::Wrote`] and refreshes the compare.
    fn run_compare_write(&mut self, write: act::Act) {
        let Some(state) = &self.compare else {
            return;
        };
        if self.writing {
            self.notice = Some(("a write is still running".to_owned(), Level::Warning));
            return;
        }
        let (repo, current) = (state.repo.clone(), state.current.clone());
        let (id, jobs) = (self.job, self.tx.clone());
        self.writing = std::thread::Builder::new()
            .name("edit-write".to_owned())
            .spawn(move || {
                let verb = write.name();
                let result = write_on(&repo, &current, &write);
                let _ = jobs.send(Reply::Wrote { id, verb, result });
            })
            .is_ok();
    }

    /// The keys of the read-only tabs in Nav: the compare view's cursor, the commit's scroll. Nothing else reaches the
    /// file's own keys (`t` would read the tab's key as a file), so an unknown key goes to the app.
    pub(super) fn tab_key(&mut self, key: KeyEvent) -> bool {
        match self.mode {
            Mode::Compare => self.compare_key(key),
            Mode::Patch => {
                let last = self.lines().saturating_sub(1);
                let page = self.page.max(1);
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => self.scroll = (self.scroll + 1).min(last),
                    KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                    KeyCode::PageDown => self.scroll = (self.scroll + page).min(last),
                    KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
                    KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => self.scroll = last,
                    _ => return false,
                }
                true
            }
            _ => false,
        }
    }

    /// Takes the commit or file an `enter` in the compare view asked the app to open, until taken.
    pub(crate) fn take_compare_open(&mut self) -> Option<Open> {
        self.opened.take()
    }

    /// Draws the compare view into `rect`: the headings, the commits with their age, and the files with their counts.
    pub(super) fn draw_compare(&mut self, rect: Rect, buf: &mut Buffer, theme: &Theme) {
        let Some(state) = self.compare.as_mut() else {
            return;
        };
        let body = usize::from(rect.height);
        match &state.read {
            None => {
                buf.set_stringn(
                    rect.x,
                    rect.y,
                    "reading the compare…",
                    usize::from(rect.width),
                    theme.fg(Token::Dim),
                );
                return;
            }
            Some(Err(error)) => {
                buf.set_stringn(rect.x, rect.y, error, usize::from(rect.width), theme.fg(Token::Error));
                return;
            }
            Some(Ok(_)) => {}
        }
        let lines = state.lines();
        if state.cursor >= lines.len() {
            state.cursor = lines.len().saturating_sub(1);
        }
        if state.cursor < state.scroll {
            state.scroll = state.cursor;
        } else if body > 0 && state.cursor >= state.scroll + body {
            state.scroll = state.cursor + 1 - body;
        }
        let Some(Ok(compare)) = &state.read else {
            return;
        };
        for (row, index) in (state.scroll..lines.len()).take(body).enumerate() {
            let y = rect.y + u16::try_from(row).unwrap_or(0);
            let line_rect = Rect::new(rect.x, y, rect.width, 1);
            let selected = index == state.cursor && lines[index].selectable();
            if selected {
                buf.set_style(line_rect, theme.bg(Token::SelectedBg));
            }
            draw_line(lines[index], compare, line_rect, buf, theme, selected);
        }
    }
}

/// Runs `write` while `current`, the branch its question named, is still checked out: the agent may have switched
/// since the view opened, and the write would then go into another branch.
fn write_on(repo: &Path, current: &str, write: &act::Act) -> Result<String, String> {
    let head = status::git(repo, &["rev-parse", "--abbrev-ref", "HEAD"], status::TIMEOUT)?;
    let head = head.trim();
    if head != current {
        return Err(format!("the branch is now {head}: nothing was done"));
    }
    act::run(repo, write)
}

/// Draws one row of the compare view.
fn draw_line(line: Line, compare: &Compare, rect: Rect, buf: &mut Buffer, theme: &Theme, selected: bool) {
    let base = if selected {
        theme.bg(Token::SelectedBg)
    } else {
        ratatui::style::Style::default()
    };
    let width = usize::from(rect.width);
    match line {
        Line::Heading(side, count) => {
            let text = format!("{} ({count})", heading(side));
            buf.set_stringn(rect.x, rect.y, &text, width, base.patch(theme.fg(Token::Accent)));
        }
        Line::NoCommits(_) => {
            buf.set_stringn(rect.x, rect.y, "  (none)", width, base.patch(theme.fg(Token::Dim)));
        }
        Line::Commit(side, index) => {
            let commits = match side {
                Side::Ahead => &compare.ahead,
                Side::Behind => &compare.behind,
            };
            if let Some(commit) = commits.get(index) {
                draw_commit(&commit_row(commit, status::now_secs()), rect, buf, base, theme);
            }
        }
        Line::FilesHeading(count) => {
            let text = if count == 0 {
                "combined diff stat (no changes)".to_owned()
            } else {
                format!("combined diff stat ({count})")
            };
            buf.set_stringn(rect.x, rect.y, &text, width, base.patch(theme.fg(Token::Accent)));
        }
        Line::File(index) => {
            if let Some(file) = compare.files.get(index) {
                draw_file(file, rect, buf, base, theme);
            }
        }
        Line::Blank => {}
    }
}

/// The heading of a side.
fn heading(side: Side) -> &'static str {
    match side {
        Side::Ahead => "ahead of current",
        Side::Behind => "behind current",
    }
}

/// A commit's hash, subject and age, as the row shows them.
fn commit_row(commit: &Listed, now: i64) -> (String, String, String) {
    (
        commit.hash.clone(),
        commit.subject.clone(),
        status::age_label(commit.when, now),
    )
}

/// Draws a commit row: the hash, the subject, and the age at the right edge.
fn draw_commit(
    row: &(String, String, String),
    rect: Rect,
    buf: &mut Buffer,
    base: ratatui::style::Style,
    theme: &Theme,
) {
    let (hash, subject, age) = row;
    let width = usize::from(rect.width);
    let age_width = age.width();
    buf.set_stringn(
        rect.x,
        rect.y,
        format!("  {hash}"),
        width,
        base.patch(theme.fg(Token::Accent)),
    );
    let subject_x = rect.x.saturating_add(u16::try_from(hash.width() + 4).unwrap_or(0));
    let room = width.saturating_sub(hash.width() + 4 + age_width + 2);
    buf.set_stringn(subject_x, rect.y, subject, room, base.patch(theme.fg(Token::Text)));
    let x = rect.right().saturating_sub(u16::try_from(age_width + 1).unwrap_or(0));
    buf.set_stringn(x, rect.y, age, age_width, base.patch(theme.fg(Token::Dim)));
}

/// Draws a file row: its path, and its counts at the right edge (`+3 −1`, `binary` for a binary file).
fn draw_file(file: &FileStat, rect: Rect, buf: &mut Buffer, base: ratatui::style::Style, theme: &Theme) {
    let counts = match (file.added, file.removed) {
        (Some(added), Some(removed)) => format!("+{added} −{removed}"),
        _ => "binary".to_owned(),
    };
    let width = usize::from(rect.width);
    let room = width.saturating_sub(counts.width() + 3);
    buf.set_stringn(
        rect.x,
        rect.y,
        format!("  {}", file.path),
        room + 2,
        base.patch(theme.fg(Token::Text)),
    );
    let x = rect
        .right()
        .saturating_sub(u16::try_from(counts.width() + 1).unwrap_or(0));
    buf.set_stringn(x, rect.y, &counts, counts.width(), base.patch(theme.fg(Token::Dim)));
}
