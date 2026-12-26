//! The buffer and the file on disk: the stamp that says whether they still agree, the check that reads the file again,
//! and the save. Nothing here throws away typed text or another program's change on its own: a dirty buffer is never
//! read over, and a save over a file that changed since it was read writes nothing and leaves the question to the app.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use super::jobs::{Reply, Stamp, read_file};
use super::{EditView, Mode, POLL};
use crate::editor::Area;

impl EditView {
    /// Looks at the file once a second: a change reads it again (the marks in the marked view), or, on a dirty buffer,
    /// only says so. True when the pane looks different.
    pub(super) fn check_stamp(&mut self, now: Instant) -> bool {
        if !self.open || self.loading || self.saving {
            return false;
        }
        let Some(due) = self.next_check else {
            return false;
        };
        if now < due {
            return false;
        }
        // A compare or commit tab is no file. With nothing to check there is no next check either: a deadline left in
        // the past would wake the app's loop again at once, for ever.
        let Some(path) = self
            .path
            .clone()
            .filter(|_| !matches!(self.mode, Mode::Compare | Mode::Patch))
        else {
            self.next_check = None;
            return false;
        };
        self.next_check = Some(now + POLL);
        let disk = stamp_of(&path);
        let stale = disk != self.stamp;
        let external = stale && self.dirty;
        let redraw = std::mem::replace(&mut self.external, external) != external;
        if self.mode == Mode::Marked {
            if disk == self.marks_stamp {
                return redraw;
            }
            self.start_marks();
            return true;
        }
        // `seen` is the stamp of the last read, failed or not: a file that cannot be read is tried again only once it
        // changes.
        if !stale || self.dirty || disk == self.seen {
            return redraw;
        }
        self.start_read();
        if self.mode == Mode::Diff {
            self.start_diff();
        }
        true
    }

    /// Before the file view is shown: reads the file when the buffer is not what is on disk (the marked view follows
    /// the file on its own, so the buffer can be older than the marks).
    pub(super) fn refresh_buffer(&mut self) {
        if self.loading || self.saving {
            return;
        }
        let Some(path) = &self.path else {
            return;
        };
        if self.loaded && stamp_of(path) == self.stamp {
            return;
        }
        if self.dirty {
            self.external = true;
        } else {
            self.start_read();
        }
    }

    /// The bytes of a read arrived, taken under `stamp`.
    pub(super) fn adopt_text(&mut self, text: String, stamp: Stamp, now: Instant) {
        self.loading = false;
        self.loaded = true;
        self.error = None;
        self.seen = stamp;
        self.loaded_at = Some(now);
        let same = self.area.as_ref().is_some_and(|area| area.text() == text);
        // Typed while the read ran: the text stays, and the title says the file changed.
        if self.dirty && !same {
            self.external = true;
            return;
        }
        if !same {
            let was = self
                .area
                .as_ref()
                .map(|area| (area.cursor_line(), area.cursor_column(), area.scroll_top()));
            let mut area = Area::with_text(&text);
            area.set_tab_width(super::TAB_WIDTH);
            area.set_language(self.path.as_deref().and_then(crate::highlight::language_of));
            area.set_read_only(self.focus != super::Focus::Edit);
            // A reload keeps the operator's place: the next character must not land on line 1.
            if let Some((line, column, top)) = was {
                area.set_scroll_top(top);
                area.set_cursor(line, column);
            }
            self.area = Some(area);
        }
        if let (Some(line), Some(area)) = (self.goto.take(), self.area.as_mut()) {
            area.goto_line(line);
        }
        self.base = text;
        self.dirty = false;
        self.external = false;
        self.stamp = stamp;
    }

    /// Writes the buffer to the file on a background thread; true when the key is the pane's either way. A file that
    /// changed since the buffer was read is left alone, and the app asks what to do ([`EditView::take_conflict`]).
    pub(super) fn save(&mut self, now: Instant) -> bool {
        self.write_buffer(Some(self.stamp), now)
    }

    /// The operator's answer to a conflict: the buffer goes over whatever the file holds now.
    pub(crate) fn overwrite(&mut self, now: Instant) {
        self.write_buffer(None, now);
    }

    /// The operator's other answer to a conflict: the typed text goes and the file is read again.
    pub(crate) fn reload_dropping(&mut self) {
        self.dirty = false;
        self.external = false;
        self.start_read();
        if self.mode == Mode::Diff {
            self.start_diff();
        }
    }

    /// The file whose save was held back because it changed on disk, once.
    pub(crate) fn take_conflict(&mut self) -> Option<PathBuf> {
        if !std::mem::take(&mut self.conflict) {
            return None;
        }
        self.path.clone()
    }

    fn write_buffer(&mut self, read_under: Option<Stamp>, now: Instant) -> bool {
        let Some(path) = self.path.clone() else {
            return false;
        };
        if self.saving {
            return true;
        }
        let Some(text) = self.area.as_ref().map(Area::text) else {
            return true;
        };
        if !self.dirty {
            return true;
        }
        self.saving = true;
        self.saved_at = None;
        self.next_check = Some(now + POLL);
        let id = self.job;
        let jobs = self.tx.clone();
        let spawned = std::thread::Builder::new().name("edit-save".to_owned()).spawn(move || {
            let reply = if read_under.is_some_and(|stamp| stamp_of(&path) != stamp) {
                Reply::Conflict { id }
            } else {
                match write_atomic(&path, &text) {
                    Ok(stamp) => Reply::Saved { id, text, stamp },
                    Err(err) => Reply::SaveFailed {
                        id,
                        error: err.to_string(),
                    },
                }
            };
            let _ = jobs.send(reply);
        });
        if spawned.is_err() {
            self.saving = false;
        }
        true
    }
}

/// The stamp of `path`: its modified time and length; `None` when the file is not there (or has no readable time).
pub(super) fn stamp_of(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// `read`'s answer for `path` with the stamp it was read under. The stamp is taken first: a write that lands during the
/// read then shows as a change, where a stamp taken afterwards would call the old text current.
pub(super) fn read_stamped<T>(path: &Path, read: impl FnOnce(&Path) -> T) -> (Stamp, T) {
    let stamp = stamp_of(path);
    (stamp, read(path))
}

/// The bytes of the file at `path` and the stamp they were read under (see [`read_file`] for what is refused).
pub(super) fn read_file_stamped(path: &Path) -> (Stamp, Result<Vec<u8>, String>) {
    read_stamped(path, read_file)
}

/// The file a save of `path` writes: the end of its chain of symlinks, so a link stays a link.
fn link_target(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    // The kernel gives up after 40 links, too.
    for _ in 0..40 {
        let Ok(next) = fs::read_link(&at) else {
            break;
        };
        at = at.parent().map_or_else(|| next.clone(), |dir| dir.join(&next));
    }
    at
}

/// Writes `text` to `path` atomically: a temp file in the same directory, then a rename over the file, so a reader
/// sees either the old file or the new one and never half of either. The file keeps its permissions, and a symlink
/// stays one. Returns the stamp of what was written.
pub(super) fn write_atomic(path: &Path, text: &str) -> io::Result<Stamp> {
    let target = link_target(path);
    let name = target
        .file_name()
        .map_or_else(|| "edit".to_owned(), |name| name.to_string_lossy().into_owned());
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = target.with_file_name(format!(".{name}.spidair-{}-{nanos}", std::process::id()));
    let written = write_temp(&temp, &target, text).and_then(|stamp| {
        fs::rename(&temp, &target)?;
        Ok(stamp)
    });
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// The new file beside `target`, with `target`'s permissions when it exists. The stamp is the temp file's own, which
/// the rename keeps: one taken from `target` afterwards could be another program's write.
fn write_temp(temp: &Path, target: &Path, text: &str) -> io::Result<Stamp> {
    // Windows has only the read-only bit, and a rename over a read-only file fails there anyway.
    let keep = fs::metadata(target)
        .ok()
        .map(|meta| meta.permissions())
        .filter(|_| cfg!(unix));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // Private until it has the old file's permissions: the text of a 600 file is never readable by others.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, if keep.is_some() { 0o600 } else { 0o666 });
    let mut file = options.open(temp)?;
    file.write_all(text.as_bytes())?;
    if let Some(keep) = keep {
        file.set_permissions(keep)?;
    }
    let meta = file.metadata()?;
    Ok(meta.modified().ok().map(|modified| (modified, meta.len())))
}
