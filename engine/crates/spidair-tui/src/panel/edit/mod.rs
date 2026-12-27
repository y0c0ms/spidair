//! The edit pane: one file in the main area, as its diff against `HEAD` or as its own contents, and the contents are
//! edited in place. It is a self-contained widget: the app gives it a `Rect`, feeds it the session's changed files and
//! routes keys, and this module knows nothing about the app.
//!
//! The title row is the stage's badge first (` VIEW `, ` EDIT `, ` DIFF `), then the path, ` diff file `, `+N -M`
//! and the reload age at the right (`reloaded 2s ago`, `● unsaved`, `saving…`, `saved`, `changed on disk`); the row
//! under it is a rule, the last row is the foot with the line count, the position in percent and the keys of the
//! stage. The pane draws what fits and never panics on a rect smaller than that.
//!
//! **Three stages**, from the two focus levels below: `DIFF` (read-only), `VIEW` (the file, the keys are the pane's
//! own) and `EDIT` (the file, the keys are the buffer's). The badge says which one is on, the rule is drawn in the
//! accent while the pane has the keys and muted while the prompt has them (the app dims the prompt's frame and says
//! `keys: editor · esc to prompt` there), and the foot names what the next keys do in that stage.
//!
//! **Syntax colours.** `VIEW` and `EDIT` colour the file by its extension with the engine the transcript's code blocks
//! use ([`crate::highlight`]): foreground colours only, the pane's own background, selection and cursor styles kept.
//! The buffer keeps one parse tree and follows each edit from it, and a frame colours only the rows it draws, so a
//! keystroke costs a reparse and not a re-highlight of the file. A file whose name has no grammar is plain, and one
//! over 256 KiB stays plain with `plain: large file` in the foot. `DIFF` keeps its own colours and takes none of these.
//!
//! **Two focus levels.** *Nav* is the pane's own keys: `j`/`k`/`↑`/`↓`/`PgUp`/`PgDn`/`g`/`G` scroll, `t` swaps the diff
//! and the file, `[`/`]` walk the changed files, `e` hands the file to `$VISUAL`/`$EDITOR`, `y` copies its path, and
//! `i`/`Enter` enters Edit. *Edit* belongs to the buffer ([`Area`], the crate's facade): every key goes to it but
//! `ctrl+s` (save), `ctrl+t` (diff ⇄ file) and `esc` (back to Nav); `ctrl+z`/`ctrl+y` are the buffer's undo and redo.
//! Diff mode is read-only — `i` there is a notice, not an edit. `esc` in Nav is the app's (it puts the cursor back in
//! the prompt), so [`EditView::on_key`] leaves that one unconsumed.
//!
//! **The threading rule.** Nothing that touches the disk runs on the caller's thread: the file's bytes come from one
//! `std::thread::spawn`, the atomic save from another and the diff of a changed file from a third. Each reply comes
//! back over the pane's own `std::sync::mpsc` channel, which [`EditView::tick`] drains without blocking. A reply
//! carries the id of the job that asked for it, so a read that lands after the pane opened another file is dropped. An
//! [`Area`] is not `Send`: it is built on the UI thread alone, from the bytes a thread hands over.
//!
//! **The save rule.** `ctrl+s` writes the buffer to a temp file beside the file and renames it into place, so a reader
//! never sees half a file; a failed write leaves the old file whole and the buffer dirty. A file that changed since it
//! was read is not written: the app asks first (see `disk`). [`EditView::dirty`] is true
//! while the buffer's text differs from the text last read or written.
//!
//! The file's stamp (its length and modified time, as the Files tab takes it) is checked once a second while the pane
//! is open: a different stamp re-reads the file, and on a dirty buffer it is not applied — the title says
//! `changed on disk` instead.

mod base;
#[cfg(test)]
mod base_tests;
mod changed;
mod chrome;
pub(crate) mod compare;
#[cfg(test)]
mod compare_tests;
mod disk;
#[cfg(test)]
mod disk_tests;
mod find;
mod jobs;
mod marks;
#[cfg(test)]
mod marks_write_tests;
mod pane;
#[cfg(test)]
mod tests;
mod views;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

pub(crate) use self::chrome::fit_left;
use self::jobs::{DiffRow, Reply, Stamp, Write};
use crate::text::slice_or_empty;

pub use self::views::EditViews;
use crate::editor::Area;
use crate::keyboard::{KeyOwner, Keyboard};
use crate::panel::changes::Change;
use crate::panel::changes_local::{self, EditBaselines};
use crate::widgets::Level;

/// Most diff lines the pane shows (the same cap the Files tab takes).
const DIFF_LINES: usize = 2000;
/// How often the file's stamp is checked while the pane is open.
const POLL: Duration = Duration::from_secs(1);
/// How soon a tick asks again while a background job is in flight.
const BUSY_POLL: Duration = Duration::from_millis(25);
/// How long the title says `saved` after a write.
const SAVED_SHOW: Duration = Duration::from_secs(2);
/// Columns a tab occupies in the buffer.
const TAB_WIDTH: usize = 4;
/// Columns between the title row's parts.
const GAP: u16 = 3;
/// Columns the path keeps before the chips are dropped to make room for it.
const MIN_PATH: u16 = 8;
/// The active and inactive chip of the diff, pads included.
const CHIP_DIFF: &str = " diff ";
/// The active and inactive chip of the file, pads included.
const CHIP_FILE: &str = " file ";
/// The dim title text of a file that is not in the session's changes.
const NOT_CHANGED: &str = "not a changed file";
/// The title's stage badges, pads included.
const BADGE_VIEW: &str = " VIEW ";
const BADGE_EDIT: &str = " EDIT ";
const BADGE_DIFF: &str = " DIFF ";
const BADGE_MARKED: &str = " MARKED ";
const BADGE_COMPARE: &str = " COMPARE ";
const BADGE_COMMIT: &str = " COMMIT ";
/// The foot's next actions per stage.
const KEYS_VIEW: &str = "i edit · t diff · [ ] next file · esc to prompt";
const KEYS_EDIT: &str = "ctrl+s save · esc stop editing";
const KEYS_DIFF: &str = "b base · t file · [ ] next file · esc to prompt";
const KEYS_MARKED: &str = "]c [c change · s stage · x discard · d diff only · b base · t file · esc to prompt";
const KEYS_COMPARE: &str = "j k move · enter open commit or file · esc to prompt";
const KEYS_PATCH: &str = "j k scroll · esc to prompt";
/// The body's line when a changed file's diff is empty: a clean file, not a broken pane.
const NO_CHANGES: &str = "(no changes)";
/// The body's line when the file's own contents are empty.
const EMPTY_FILE: &str = "(empty file)";
/// What the pane says when a key would hand the file over while the buffer holds unsaved text.
pub(crate) const UNSAVED: &str = "unsaved changes: ctrl+s to save";

/// Which view of the open file the pane draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The diff of the file against `HEAD` (a changed file only); read-only.
    Diff,
    /// The file's own contents, which `i` makes editable.
    File,
    /// The whole file with its unstaged changes marked in place (the Git tab's `enter`): read-only.
    Marked,
    /// The compare of a branch with the current one (the compare view): read-only, not a file.
    Compare,
    /// One commit's diff (the compare view's `enter` on a commit): read-only, not a file.
    Patch,
}

impl Mode {
    /// The other mode, which `t` and `ctrl+t` switch to.
    fn other(self) -> Self {
        match self {
            Self::Diff | Self::Marked | Self::Compare | Self::Patch => Self::File,
            Self::File => Self::Diff,
        }
    }
}

/// What the pane is doing now: the badge the title leads with and the keys the foot names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The file's contents, the pane's own keys (`i` enters Edit).
    View,
    /// The file's contents, the keys in the buffer.
    Edit,
    /// The diff against `HEAD`: read-only.
    Diff,
    /// The whole file with its changes marked: read-only, `s` stages a change, `x` discards it.
    Marked,
    /// The compare view: read-only, `enter` opens the commit or the file under the cursor.
    Compare,
    /// A commit's diff: read-only.
    Patch,
}

impl Stage {
    /// The title row's badge, pads included.
    fn badge(self) -> &'static str {
        match self {
            Self::View => BADGE_VIEW,
            Self::Edit => BADGE_EDIT,
            Self::Diff => BADGE_DIFF,
            Self::Marked => BADGE_MARKED,
            Self::Compare => BADGE_COMPARE,
            Self::Patch => BADGE_COMMIT,
        }
    }

    /// The next actions, as the foot names them.
    fn keys(self) -> &'static str {
        match self {
            Self::View => KEYS_VIEW,
            Self::Edit => KEYS_EDIT,
            Self::Diff => KEYS_DIFF,
            Self::Marked => KEYS_MARKED,
            Self::Compare => KEYS_COMPARE,
            Self::Patch => KEYS_PATCH,
        }
    }
}

/// Where the keys go in File mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    /// The pane's own keys scroll and toggle; the buffer takes nothing.
    Nav,
    /// The buffer takes every key but `ctrl+s`, `ctrl+t` and `esc`.
    Edit,
}

/// The edit pane. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "the pane's state is independent flags (shown, focused, dirty, read, reading, writing, changed on disk); \
              a state machine would hide exactly the combinations the save and reload rules are about"
)]
pub struct EditView {
    /// The folder diffs are computed in (the session's cwd, from [`EditView::set_repo`]).
    repo: Option<PathBuf>,
    /// The session's changed files, as the app feeds them.
    changes: Vec<Change>,
    /// The folder their paths are relative to, when the app said (else `repo`).
    change_root: Option<PathBuf>,
    /// The recorded contents behind the list, outside a repository.
    baselines: Option<EditBaselines>,
    /// The open file.
    path: Option<PathBuf>,
    /// The last file the pane showed, kept across a close.
    last: Option<PathBuf>,
    /// The open file's index in `changes`, when it is a changed file.
    index: Option<usize>,
    /// The pane is shown.
    open: bool,
    /// Whether the pane on show has the keys is [`KeyOwner::File`] here.
    keys: Keyboard,
    /// Which view of the file is drawn.
    mode: Mode,
    /// Where the keys go in File mode.
    focus: Focus,
    /// The file's text in an editable buffer, once it has been read.
    area: Option<Area>,
    /// The text as last read or written: the base `dirty` compares against.
    base: String,
    /// The buffer's text differs from `base`.
    dirty: bool,
    /// The file's bytes have arrived.
    loaded: bool,
    /// The file's stamp at the last read or write of the buffer: a disk that stamps otherwise holds another text.
    stamp: Stamp,
    /// The file's stamp at the last read of the buffer, a failed one included.
    seen: Stamp,
    /// The file's stamp at the last read of the marked file.
    marks_stamp: Stamp,
    /// A save was held back because the file changed, until the app takes it to ask.
    conflict: bool,
    /// When the bytes last arrived, for `reloaded 2s ago`.
    loaded_at: Option<Instant>,
    /// When the last save finished, for `saved`.
    saved_at: Option<Instant>,
    /// A read is in flight.
    loading: bool,
    /// A write is in flight.
    saving: bool,
    /// The file changed on disk while the buffer was dirty.
    external: bool,
    /// The diff's lines, once computed.
    diff: Option<Vec<DiffRow>>,
    /// First visible diff line, or first visible row of the marked file.
    scroll: usize,
    /// The marked file, once read (Marked mode).
    marks: Option<marks::Marks>,
    /// The cursor's change in [`marks::Marks::changes`]: `s`, `x` and the change counter act on it.
    change: usize,
    /// Marked mode draws only the changed rows (`d`).
    diff_only: bool,
    /// A write (`s` or `x`) waiting for its second key: `x` again confirms a discard.
    confirm: Option<Write>,
    /// A write is in flight (one at a time).
    writing: bool,
    /// The next marked read scrolls to the first change (set when the pane enters Marked mode).
    marks_jump: bool,
    /// Rows the body showed at the last render (at least 1).
    page: usize,
    /// The line the cursor goes to when the read lands (0-based).
    goto: Option<usize>,
    /// Id of the current job: a reply that names another id is stale and dropped.
    job: u64,
    /// When the stamp is checked again.
    next_check: Option<Instant>,
    /// A read or save failure, drawn in the body while there is no text.
    error: Option<String>,
    /// The chips' rectangles at the last render, for the mouse.
    chips: Option<(Rect, Rect)>,
    /// The background jobs' channel: the replies come here.
    jobs: Receiver<Reply>,
    /// The sending end, cloned into every job thread.
    tx: Sender<Reply>,
    /// `e` was pressed: the path and the 1-based line for `$VISUAL`/`$EDITOR`, until taken.
    external_request: Option<(PathBuf, u32)>,
    /// `[`/`]` was pressed: the file for the app to open (after asking, on a dirty buffer), until taken.
    switch: Option<PathBuf>,
    /// `y` was pressed: the path to copy, until taken.
    copy: Option<String>,
    /// A line for `widgets.notify`, until taken.
    notice: Option<(String, Level)>,
    /// The title the pane shows instead of the path: a note's title. `None` for every other file.
    title_override: Option<String>,
    /// The find bar's search of the buffer, while one searches this file (see [`EditView::find`]).
    find: Option<find::Searching>,
    /// The compare view's state, while the tab shows one (see [`compare`]).
    compare: Option<compare::State>,
    /// What an `enter` in the compare view asked the app to open, until taken.
    opened: Option<compare::Open>,
    /// The branch the marked file is marked against (its changes are those from the branch's version), when the tab
    /// was opened from the compare view: read-only, so `s` and `x` do nothing there.
    marks_base: Option<String>,
    /// The diff bases of the open file's repository (`b` cycles them), empty until read.
    bases: Vec<base::Base>,
    /// The base in use: an index into `bases`, 0 for `HEAD`.
    base_index: usize,
}

impl EditView {
    /// A closed, empty pane with no repository, no changed files and no file.
    pub fn new() -> Self {
        let (tx, jobs) = mpsc::channel();
        Self {
            repo: None,
            changes: Vec::new(),
            change_root: None,
            baselines: None,
            path: None,
            last: None,
            index: None,
            open: false,
            keys: Keyboard::default(),
            mode: Mode::Diff,
            focus: Focus::Nav,
            area: None,
            base: String::new(),
            dirty: false,
            loaded: false,
            stamp: None,
            seen: None,
            marks_stamp: None,
            conflict: false,
            loaded_at: None,
            saved_at: None,
            loading: false,
            saving: false,
            external: false,
            diff: None,
            scroll: 0,
            marks: None,
            change: 0,
            diff_only: false,
            confirm: None,
            writing: false,
            marks_jump: false,
            page: 1,
            goto: None,
            job: 0,
            next_check: None,
            error: None,
            chips: None,
            jobs,
            tx,
            external_request: None,
            switch: None,
            copy: None,
            notice: None,
            title_override: None,
            find: None,
            compare: None,
            opened: None,
            marks_base: None,
            bases: Vec::new(),
            base_index: 0,
        }
    }

    /// Whether the pane is shown.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The open file.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The last file the pane showed, whether it is open or closed: what a bare `/edit` and a reopen use.
    pub fn last(&self) -> Option<&Path> {
        self.last.as_deref()
    }

    /// Which view of the file is drawn.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// What the pane is doing: `DIFF`, `VIEW` or `EDIT`.
    pub fn stage(&self) -> Stage {
        match (self.mode, self.focus) {
            (Mode::Diff, _) => Stage::Diff,
            (Mode::Marked, _) => Stage::Marked,
            (Mode::Compare, _) => Stage::Compare,
            (Mode::Patch, _) => Stage::Patch,
            (Mode::File, Focus::Nav) => Stage::View,
            (Mode::File, Focus::Edit) => Stage::Edit,
        }
    }

    /// Switches the view; File mode reads the file when it has not been read yet, Diff mode computes the diff.
    pub fn set_mode(&mut self, mode: Mode) {
        // A compare or commit tab is no file: there is no other view of it to switch to.
        if self.mode == mode || matches!(self.mode, Mode::Compare | Mode::Patch) {
            return;
        }
        self.mode = mode;
        // Only the file view is edited: the keys must not go on into a buffer that is not on screen.
        if mode != Mode::File {
            self.stop_editing();
        }
        self.enter_mode();
    }

    /// Back to the pane's own keys, with the buffer read-only.
    fn stop_editing(&mut self) {
        self.focus = Focus::Nav;
        if let Some(area) = &mut self.area {
            area.set_read_only(true);
        }
    }

    /// Shows the pane again and gives it the keys without reading anything: what a click on its tab does. The buffer,
    /// its text and its scroll stay; unlike re-opening a held buffer it needs no buffer, so a read still in flight lands in
    /// a pane that is on show, as it does for the file just opened.
    pub fn reveal(&mut self) {
        self.open = true;
        self.keys.take(KeyOwner::File);
        self.next_check = Some(Instant::now() + POLL);
    }

    /// The branch the marked file is marked against, or `None` for the index's changes (the compare view's `enter`).
    pub fn set_marks_base(&mut self, base: Option<String>) {
        self.marks_base = base;
    }

    /// Opens `path` (relative to the repository when it is not absolute) with the cursor on `line`, 1-based.
    ///
    /// A changed file shows its diff first (Diff mode) and a file that is not in [`EditView::set_changes`] shows its
    /// contents (File mode). Either way the bytes are read at once, so `t` has the file ready. The pane is shown.
    pub fn open(&mut self, path: PathBuf, line: Option<u32>) {
        let path = self.absolute(path);
        self.job = self.job.wrapping_add(1);
        self.title_override = None;
        self.last = Some(path.clone());
        self.path = Some(path.clone());
        self.index = self.index_of(&path);
        self.open = true;
        self.keys.take(KeyOwner::File);
        self.focus = Focus::Nav;
        self.mode = if self.index.is_some() { Mode::Diff } else { Mode::File };
        self.reset_file();
        self.start_bases();
        self.goto = line.map(|line| usize::try_from(line.saturating_sub(1)).unwrap_or(0));
        self.next_check = Some(Instant::now() + POLL);
        self.start_read();
        self.start_diff();
    }

    /// Hides the pane and keeps `last`, the file and its buffer for the next open.
    pub fn close(&mut self) {
        // The panes share the keys: a hidden one has none to give back.
        if self.open {
            self.keys.give_back(KeyOwner::File);
        }
        self.open = false;
        self.focus = Focus::Nav;
        self.chips = None;
    }

    /// The folder diffs are computed in: the session's cwd, whose repository the changed paths are relative to.
    pub fn set_repo(&mut self, cwd: PathBuf) {
        self.repo = Some(cwd);
        let path = self.path.clone();
        self.index = path.as_deref().and_then(|path| self.index_of(path));
    }

    /// Takes the keys: the app routes them here while the pane is focused.
    pub fn focus(&mut self) {
        self.keys.take(KeyOwner::File);
    }

    /// Gives the keys back to the prompt.
    pub fn blur(&mut self) {
        self.keys.give_back(KeyOwner::File);
    }

    /// Shows `title` in the title row instead of the path: a note opened from the Notes tab. Cleared by the next
    /// [`EditView::open`] of another file.
    pub fn set_title(&mut self, title: Option<String>) {
        self.title_override = title;
    }

    /// Whether the pane is editing a note (a title was given instead of a path).
    pub fn titled(&self) -> bool {
        self.title_override.is_some()
    }

    /// Enters Edit on a File-mode buffer, as if `i` was pressed: what a note opens in, so `space` ticks its boxes at
    /// once. Does nothing in Diff mode. It may run before the bytes arrive, and is meant to: the read that lands
    /// builds the buffer editable because the focus is already Edit.
    pub fn begin_edit(&mut self) {
        if !self.open || self.mode != Mode::File {
            return;
        }
        self.focus = Focus::Edit;
        if let Some(area) = &mut self.area {
            area.set_read_only(false);
        }
    }

    /// `space` while editing a note: flips `- [ ]` and `- [x]` on the line the cursor is on. False when the line is
    /// no checkbox (the buffer then takes the space as text).
    pub fn toggle_checkbox(&mut self) -> bool {
        if !self.open || self.mode != Mode::File || self.focus != Focus::Edit {
            return false;
        }
        let Some(area) = &mut self.area else {
            return false;
        };
        let line = area.cursor_line();
        let toggled = area.edit_line(line, toggle_box);
        if toggled {
            self.refresh_dirty();
        }
        toggled
    }

    /// Whether the pane has the keys.
    pub fn is_focused(&self) -> bool {
        self.open && self.keys.is(KeyOwner::File)
    }

    /// Shares the app's [`Keyboard`], in place of the pane's own.
    pub(crate) fn share_keys(&mut self, keys: Keyboard) {
        self.keys = keys;
    }

    /// Whether the file's bytes have arrived: the buffer and the diff have something to draw.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The buffer's text differs from the text last read or written.
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// Drains the background jobs, checks the file's stamp and expires the title's `saved`; true when the pane looks
    /// different and must be drawn again.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut redraw = self.drain(now);
        redraw |= self.check_stamp(now);
        if self.saved_at.is_some_and(|at| now >= at + SAVED_SHOW) {
            self.saved_at = None;
            redraw = true;
        }
        redraw
    }

    /// When the pane changes by itself: the next stamp check, the end of `saved`, or — while a job is in flight —
    /// the next look at the channel.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.open {
            return None;
        }
        if self.loading || self.saving {
            return Some(now + BUSY_POLL);
        }
        let saved = self.saved_at.map(|at| at + SAVED_SHOW);
        match (self.next_check, saved) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The path and the 1-based line `e` asked for, for `$VISUAL`/`$EDITOR`; once.
    pub fn take_external(&mut self) -> Option<(PathBuf, u32)> {
        self.external_request.take()
    }

    /// The absolute path `y` asked to copy; once.
    pub fn take_copy(&mut self) -> Option<String> {
        self.copy.take()
    }

    /// A line for `widgets.notify`, once.
    pub fn take_notice(&mut self) -> Option<(String, Level)> {
        self.notice.take()
    }

    /// The file `[`/`]` asked for, once.
    ///
    /// The pane knows nothing about tabs or dialogs: it leaves the file here, and the app opens it, asking first on a
    /// dirty buffer (see [`App::switch_edit_view`](crate::app::App)).
    pub fn take_switch(&mut self) -> Option<PathBuf> {
        self.switch.take()
    }

    /// Re-reads the file and returns to Nav: what the app calls once `$VISUAL`/`$EDITOR` is gone. The buffer is
    /// replaced even when it was dirty, since the editor, not the buffer, holds the newest text.
    pub fn reload(&mut self) {
        self.stop_editing();
        if self.mode == Mode::Marked {
            self.start_marks();
            return;
        }
        if self.mode == Mode::Compare {
            self.start_compare();
            return;
        }
        if self.mode == Mode::Patch {
            return;
        }
        self.loaded = false;
        self.start_read();
        if self.mode == Mode::Diff {
            self.start_diff();
        }
    }

    /// The text of the open file as the buffer holds it (nothing before a read lands).
    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.area.as_ref().map(Area::text).unwrap_or_default()
    }

    /// The lines the foot counts: nothing until a read, a diff or a compare has landed.
    #[cfg(test)]
    pub(crate) fn foot_lines(&self) -> usize {
        self.lines()
    }

    /// Whether a write (stage, discard, merge, rebase) is running.
    #[cfg(test)]
    pub(crate) fn writing(&self) -> bool {
        self.writing
    }

    /// Clears everything that belongs to the previous file.
    fn reset_file(&mut self) {
        self.area = None;
        self.base.clear();
        self.dirty = false;
        self.loaded = false;
        self.loading = false;
        self.saving = false;
        self.external = false;
        self.stamp = None;
        self.seen = None;
        self.marks_stamp = None;
        self.conflict = false;
        self.loaded_at = None;
        self.saved_at = None;
        self.diff = None;
        self.scroll = 0;
        self.marks = None;
        self.marks_base = None;
        self.compare = None;
        self.bases.clear();
        self.base_index = 0;
        self.change = 0;
        self.confirm = None;
        self.error = None;
        self.chips = None;
    }

    /// `path` made absolute against the repository (`.` and `..` folded); unchanged without a repository.
    fn absolute(&self, path: PathBuf) -> PathBuf {
        match &self.repo {
            Some(repo) if path.is_relative() => changes_local::resolve(repo, &path.to_string_lossy()),
            _ => path,
        }
    }
}

impl Default for EditView {
    /// An empty closed pane, as [`EditView::new`].
    fn default() -> Self {
        Self::new()
    }
}

impl EditView {
    /// Reads the file when the mode needs it and it has not been read yet.
    fn enter_mode(&mut self) {
        match self.mode {
            Mode::Diff => self.start_diff(),
            Mode::File => self.refresh_buffer(),
            Mode::Compare | Mode::Patch => {}
            Mode::Marked => {
                self.marks_jump = true;
                self.start_marks();
            }
        }
    }

    /// Moves the cursor to the next (`1`) or the previous (`-1`) change, wrapping round the file.
    fn jump(&mut self, dir: isize) -> bool {
        let Some(count) = self
            .marks
            .as_ref()
            .map(|marks| marks.changes.len())
            .filter(|count| *count > 0)
        else {
            self.notice = Some(("no changes to jump to".to_owned(), Level::Info));
            return true;
        };
        let next = self.change.checked_add_signed(dir).unwrap_or(count - 1);
        self.change = next % count;
        self.scroll_to_change();
        true
    }

    /// Scrolls the marked view so the cursor's change is near the top, a third of the page below it.
    fn scroll_to_change(&mut self) {
        let Some(marks) = self.marks.as_ref() else {
            return;
        };
        let Some(&row) = marks.changes.get(self.change) else {
            return;
        };
        self.scroll = marks.position(row, self.diff_only).saturating_sub(self.page.max(1) / 3);
    }

    /// The cursor's change and the number of changes, as the counter says (`change 2/5`); `None` without marks.
    pub fn change_position(&self) -> Option<(usize, usize)> {
        let count = self.marks.as_ref()?.changes.len();
        (count > 0).then_some((self.change + 1, count))
    }

    /// The key's write on the marked file: an untracked file's hunk is the file itself, and a discard (of a hunk or
    /// of the file) opens the confirm box first (`y` or `enter` runs it, `n` or `esc` cancels).
    fn request_write(&mut self, asked: Write) {
        let Some(marks) = self.marks.as_ref() else {
            return;
        };
        let write = match (asked, marks.untracked) {
            (Write::StageHunk, true) => Write::StageFile,
            (Write::DiscardHunk, true) => Write::DeleteFile,
            (other, _) => other,
        };
        if matches!(write, Write::DiscardHunk | Write::DeleteFile) {
            if self.confirm != Some(write) {
                self.ask_confirm(write);
                return;
            }
            self.confirm = None;
        }
        self.run_write(write);
    }

    /// Remembers the discard the confirm box asks about: a yes runs it.
    fn ask_confirm(&mut self, write: Write) {
        self.confirm = Some(write);
    }

    /// The question the confirm box names for a pending discard, `None` when no write waits for a yes.
    pub(super) fn confirm_question(&self) -> Option<String> {
        let write = self.confirm?;
        let marks = self.marks.as_ref()?;
        Some(if write == Write::DeleteFile {
            format!("delete {}", marks.rel)
        } else {
            format!("discard change {}/{}", self.change + 1, marks.changes.len())
        })
    }
}

/// The line's task box flipped: `- [ ]` becomes `- [x]`, `- [x]` and `- [X]` become `- [ ]`, and the rest of the
/// line (title, trailing spaces) and its indentation are kept. `None` for a line that carries no box.
fn toggle_box(line: &str) -> Option<String> {
    let indent = line.len() - line.trim_start().len();
    let rest = line.trim_start().strip_prefix("- [")?;
    let mut chars = rest.chars();
    let boxed = match chars.next()? {
        ' ' => "- [x]",
        'x' | 'X' => "- [ ]",
        _ => return None,
    };
    let tail = chars.as_str().strip_prefix(']')?;
    Some(format!("{}{boxed}{tail}", slice_or_empty(line, ..indent)))
}
