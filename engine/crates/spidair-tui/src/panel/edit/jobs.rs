//! The edit pane's background jobs: the file's read, the marked file's read, the diff, the save, the marked view's
//! writes and the stamp check, and the replies they send back. Each job runs on its own thread (see the module docs of
//! [`super`]); the replies come back over the pane's channel and are applied in [`EditView::drain`] on the UI thread.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{Instant, SystemTime};

use super::disk::{read_file_stamped, read_stamped, stamp_of};
use super::{EditView, marks};
use crate::panel::git::act;
use crate::widgets::Level;

// The types the jobs send and the writes are named by.
/// The stamp of a file: its modified time and length; `None` when the file is not there (or has no readable time).
pub(super) type Stamp = Option<(SystemTime, u64)>;

/// One drawable diff line: the line number in the new file, when the line has one, and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffRow {
    /// The line's number in the file after the change (`+` and context lines only).
    pub(super) number: Option<u32>,
    /// The line as it is drawn: tabs as spaces, control characters gone.
    pub(super) text: String,
}

/// What a background job answers, with the id of the job that asked.
#[derive(Debug)]
pub(super) enum Reply {
    /// The file's bytes, with the stamp they were read under.
    Loaded { id: u64, text: String, stamp: Stamp },
    /// The file could not be read as text; `stamp` is the one the read was tried under.
    LoadFailed { id: u64, error: String, stamp: Stamp },
    /// The file changed since the buffer was read: the save wrote nothing.
    Conflict { id: u64 },
    /// The buffer was written to the file, which now stamps as `stamp`.
    Saved { id: u64, text: String, stamp: Stamp },
    /// The write failed and the file is unchanged.
    SaveFailed { id: u64, error: String },
    /// The diff's lines, numbered and made safe to draw.
    Diffed { id: u64, rows: Vec<DiffRow> },
    /// The diff bases of the file's repository (`None` outside one), read on a thread when the file opens.
    Bases { id: u64, bases: Option<super::base::Bases> },
    /// The marked file, or why it could not be read, with the stamp it was read under.
    Marks {
        id: u64,
        stamp: Stamp,
        result: Result<marks::Marks, String>,
    },
    /// A branch write the compare view started (`m` merge, `r` rebase) finished: its verb and what git said.
    Wrote {
        id: u64,
        verb: &'static str,
        result: Result<String, String>,
    },
    /// The compare of the compare view's branch with the current one, or why it could not be read.
    Compared {
        id: u64,
        result: Result<crate::panel::git::compare::Compare, String>,
    },
    /// A write on the marked file finished: what it was and what git (or the file system) said.
    Written {
        id: u64,
        write: Write,
        result: Result<String, String>,
    },
}

/// A write the marked view makes on the operator's key: one hunk into the index or out of the worktree, or the whole
/// file of an untracked one (staged, or deleted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Write {
    /// `s` on a changed hunk: `git apply --cached`.
    StageHunk,
    /// `x` on a changed hunk: `git apply -R` into the worktree (confirmed first).
    DiscardHunk,
    /// `s` on an untracked file: `git add`.
    StageFile,
    /// `x` on an untracked file: the file is deleted (confirmed first).
    DeleteFile,
}

impl Write {
    /// The verb as the notice names it.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::StageHunk | Self::StageFile => "stage",
            Self::DiscardHunk => "discard",
            Self::DeleteFile => "delete",
        }
    }
}

impl EditView {
    /// Starts a background read of the open file; its reply carries the current job id.
    pub(super) fn start_read(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let id = self.job;
        let jobs = self.tx.clone();
        self.loading = true;
        self.error = None;
        let spawned = std::thread::Builder::new().name("edit-read".to_owned()).spawn(move || {
            let (stamp, bytes) = read_file_stamped(&path);
            let text = bytes.and_then(|bytes| {
                String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))
            });
            let reply = match text {
                Ok(text) => Reply::Loaded { id, text, stamp },
                Err(error) => Reply::LoadFailed { id, error, stamp },
            };
            let _ = jobs.send(reply);
        });
        if spawned.is_err() {
            self.loading = false;
        }
    }

    /// Starts a background read of the marked file: its rows and changes, or why it could not be read.
    pub(super) fn start_marks(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let id = self.job;
        let jobs = self.tx.clone();
        self.loading = true;
        self.error = None;
        let base = self.marks_base.clone();
        let spawned = std::thread::Builder::new()
            .name("edit-marks".to_owned())
            .spawn(move || {
                let (stamp, result) = read_stamped(&path, |path| marks::read(path, base.as_deref()));
                let _ = jobs.send(Reply::Marks { id, stamp, result });
            });
        if spawned.is_err() {
            self.loading = false;
        }
    }

    /// Runs `write` on its own thread. One write runs at a time: a second one is refused with a notice.
    pub(super) fn run_write(&mut self, write: Write) {
        if self.writing {
            self.notice = Some(("a write is still running".to_owned(), Level::Warning));
            return;
        }
        let Some(marks) = self.marks.as_ref() else {
            return;
        };
        let patch = if matches!(write, Write::StageHunk | Write::DiscardHunk) {
            let Some(patch) = marks.patch(self.change).zip(marks.span(self.change)) else {
                self.notice = Some(("no unstaged change to act on".to_owned(), Level::Info));
                return;
            };
            Some(patch)
        } else {
            None
        };
        let repo = marks.repo.clone();
        let rel = marks.rel.clone();
        let Some(file) = self.path.clone() else {
            return;
        };
        let read_under = self.marks_stamp;
        let id = self.job;
        let jobs = self.tx.clone();
        self.writing = true;
        let spawned = std::thread::Builder::new()
            .name("edit-write".to_owned())
            .spawn(move || {
                // The patch names lines by number: a file written since the marks were read would be changed elsewhere.
                let result = if stamp_of(&file) == read_under {
                    let patch = patch.as_ref().map(|(patch, span)| (patch.as_slice(), *span));
                    run_write(&repo, &rel, write, patch)
                } else {
                    Err("the file changed: check the change and try again".to_owned())
                };
                let _ = jobs.send(Reply::Written { id, write, result });
            });
        if spawned.is_err() {
            self.writing = false;
        }
    }

    /// Applies every reply that has arrived, without waiting; true when one of them changed the pane.
    pub(super) fn drain(&mut self, now: Instant) -> bool {
        let mut redraw = false;
        while let Ok(reply) = self.jobs.try_recv() {
            redraw |= self.apply(reply, now);
        }
        redraw
    }

    /// Takes the rows of a diff that landed.
    fn adopt_diff(&mut self, rows: Vec<DiffRow>) -> bool {
        self.diff = Some(rows);
        true
    }

    /// Applies one reply; one that names another job is stale (the pane opened another file meanwhile) and dropped.
    pub(super) fn apply(&mut self, reply: Reply, now: Instant) -> bool {
        match reply {
            Reply::Loaded { id, text, stamp } if id == self.job => {
                self.adopt_text(text, stamp, now);
                true
            }
            Reply::LoadFailed { id, error, stamp } if id == self.job => {
                self.loading = false;
                self.loaded = false;
                self.seen = stamp;
                self.notice = Some((error.clone(), Level::Error));
                self.error = Some(error);
                true
            }
            Reply::Saved { id, text, stamp } if id == self.job => {
                self.saving = false;
                self.base = text;
                self.stamp = stamp;
                self.seen = stamp;
                self.saved_at = Some(now);
                self.loaded_at = Some(now);
                self.external = false;
                self.refresh_dirty();
                true
            }
            Reply::SaveFailed { id, error } if id == self.job => {
                self.saving = false;
                self.notice = Some((format!("save failed: {error}"), Level::Error));
                true
            }
            Reply::Conflict { id } if id == self.job => {
                self.saving = false;
                self.external = true;
                self.conflict = true;
                true
            }
            Reply::Bases { id, bases } if id == self.job => self.adopt_bases(bases),
            Reply::Diffed { id, rows } if id == self.job => self.adopt_diff(rows),
            // The result of a merge or rebase is told even when the view was read again meanwhile.
            Reply::Wrote { id, verb, result } => {
                self.finish_compare_write(id, verb, result);
                true
            }
            Reply::Compared { id, result } if id == self.job => {
                self.set_compare_read(result);
                true
            }
            Reply::Marks { id, stamp, result } if id == self.job => {
                self.loading = false;
                self.marks_stamp = stamp;
                self.loaded_at = Some(now);
                match result {
                    Ok(marks) => self.adopt_marks(marks),
                    Err(error) => {
                        self.marks = None;
                        self.notice = Some((error.clone(), Level::Error));
                        self.error = Some(error);
                    }
                }
                true
            }
            Reply::Written { id, write, result } => {
                self.finish_write(id, write, result);
                true
            }
            _ => false,
        }
    }

    /// Takes a read of the marked file: the cursor stays on its change, or goes to the first one after a fresh open.
    pub(super) fn adopt_marks(&mut self, marks: marks::Marks) {
        self.error = None;
        if marks.changes.is_empty() && !marks.untracked {
            self.notice = Some(("no unstaged changes in this file".to_owned(), Level::Info));
        }
        // The question counted the change by its place in the old marks: after a new read it may be another change.
        if self.confirm.is_some() && self.marks.as_ref() != Some(&marks) {
            self.confirm = None;
            self.notice = Some(("the file changed: press x again to discard".to_owned(), Level::Warning));
        }
        let last = marks.changes.len().saturating_sub(1);
        self.marks = Some(marks);
        self.change = self.change.min(last);
        if std::mem::take(&mut self.marks_jump) {
            self.change = 0;
            self.scroll_to_change();
        }
    }

    /// A merge or rebase finished: its notice, and the compare read again when the view that asked is still on it.
    fn finish_compare_write(&mut self, id: u64, verb: &str, result: Result<String, String>) {
        self.writing = false;
        match result {
            Ok(_) => {
                self.notice = Some((format!("{verb} done"), Level::Info));
                if id == self.job {
                    self.start_compare();
                }
            }
            Err(error) => self.notice = Some((format!("{verb} failed: {error}"), Level::Error)),
        }
    }

    /// A write finished: its notice, and a fresh read of the marks when the operator still has this file open.
    pub(super) fn finish_write(&mut self, id: u64, write: Write, result: Result<String, String>) {
        self.writing = false;
        match result {
            Ok(_) => {
                let done = match write {
                    Write::StageHunk | Write::StageFile => "staged",
                    Write::DiscardHunk => "discarded the change",
                    Write::DeleteFile => "deleted the file",
                };
                self.notice = Some((done.to_owned(), Level::Info));
                if id == self.job {
                    self.start_marks();
                }
            }
            Err(error) => {
                self.notice = Some((format!("{} failed: {error}", write.name()), Level::Error));
            }
        }
    }

    /// Recomputes `dirty` from the buffer's text: true while it differs from the text read or written last.
    pub(super) fn refresh_dirty(&mut self) {
        self.dirty = self.area.as_ref().is_some_and(|area| area.text() != self.base);
    }
}

/// One write of the marked view, on the job thread: a hunk into the index or out of the worktree, or the file itself.
pub(super) fn run_write(
    repo: &Path,
    rel: &str,
    write: Write,
    patch: Option<(&[u8], act::Span)>,
) -> Result<String, String> {
    match (write, patch) {
        (Write::StageHunk, Some((patch, _))) => act::stage_hunk(repo, patch),
        (Write::DiscardHunk, Some((patch, span))) => act::discard_hunk(repo, rel, patch, span),
        (Write::StageFile, _) => act::run(repo, &act::Act::Stage(vec![rel.to_owned()])),
        (Write::DeleteFile, _) => {
            let abs = repo.join(rel);
            fs::remove_file(&abs)
                .map(|()| String::new())
                .map_err(|err| format!("{}: {err}", abs.display()))
        }
        (Write::StageHunk | Write::DiscardHunk, None) => Err("no change to act on".to_owned()),
    }
}

/// Largest file the pane opens: 256 MiB. The buffer takes about five times the file, so a disk image or a model file
/// would take the memory of the machine with it.
pub(super) const MAX_OPEN: u64 = 256 * 1024 * 1024;

/// The bytes of the file at `path`, or why the pane does not show it: a pipe or a device is not opened (its read waits
/// for a writer for ever, or never ends), and neither is a file over [`MAX_OPEN`]. The reason names the file without its
/// folder (the pane's title has it), so a narrow pane does not cut the reason off.
pub(super) fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |err: io::Error| format!("{}: {err}", path.display());
    let meta = fs::metadata(path).map_err(failed)?;
    refused(path, &meta)?;
    fs::read(path).map_err(failed)
}

/// Why the pane does not open the file at `path`, going by what `meta` says of it.
fn refused(path: &Path, meta: &fs::Metadata) -> Result<(), String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    if !meta.is_file() && !meta.is_dir() {
        return Err(format!("{name}: a pipe or a device, not a file"));
    }
    if meta.is_file() && meta.len() > MAX_OPEN {
        let mib = |bytes: u64| bytes / (1024 * 1024);
        return Err(format!(
            "{name}: too large to open ({} MiB, limit {} MiB)",
            mib(meta.len()),
            mib(MAX_OPEN)
        ));
    }
    Ok(())
}

/// How much of a file says whether it is text.
const HEAD: u64 = 8 * 1024;

/// Why the pane would not show the file at `path`, without reading it whole: its kind, its size, or that it does not begin
/// as text.
pub(crate) fn unshowable(path: &Path) -> Result<(), String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
    let failed = |err: io::Error| format!("{name}: {err}");
    refused(path, &fs::metadata(path).map_err(failed)?)?;
    let mut head = Vec::new();
    let file = fs::File::open(path).map_err(failed)?;
    io::Read::read_to_end(&mut io::Read::take(file, HEAD), &mut head).map_err(failed)?;
    // A character cut by the end of the head is no fault.
    let broken = std::str::from_utf8(&head).is_err_and(|err| err.error_len().is_some());
    if head.contains(&0) || broken {
        return Err(format!("{name}: a binary file, not text"));
    }
    Ok(())
}

/// The diff's lines, numbered for the gutter: every hunk header gives the number its `+` and context lines follow.
pub(super) fn diff_rows(lines: Vec<String>) -> Vec<DiffRow> {
    let mut next = 1u32;
    let mut rows = Vec::with_capacity(lines.len());
    for line in lines {
        if let Some(start) = hunk_start(&line) {
            next = start;
            rows.push(DiffRow {
                number: None,
                text: clean_line(&line),
            });
            continue;
        }
        let number = if numbered(&line) {
            let number = next;
            next = next.saturating_add(1);
            Some(number)
        } else {
            None
        };
        rows.push(DiffRow {
            number,
            text: clean_line(&line),
        });
    }
    rows
}

/// Whether a diff line counts into the new file: a context or an added line, not a header.
pub(super) fn numbered(line: &str) -> bool {
    line.is_empty() || line.starts_with(' ') || (line.starts_with('+') && !line.starts_with("+++"))
}

/// The first line of the new file a hunk header names: `@@ -412,7 +415,12 @@` is 415.
pub(super) fn hunk_start(line: &str) -> Option<u32> {
    let rest = line.strip_prefix("@@")?;
    let at = rest.find('+')?;
    let digits: String = rest.get(at + 1..)?.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// A diff line made safe to draw: tabs become spaces, other control characters go.
pub(super) fn clean_line(line: &str) -> String {
    line.chars()
        .filter_map(|c| match c {
            '\t' => Some("    ".to_owned()),
            c if c.is_control() => None,
            c => Some(c.to_string()),
        })
        .collect()
}
