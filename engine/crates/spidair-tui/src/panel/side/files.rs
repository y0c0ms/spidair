//! The Files tab of the side panel: a browser of the whole filesystem, with the session's changed paths still marked.
//!
//! Body, top to bottom: the **path bar** (`p` chip and the folder, shortened from the left with `…`), the **search
//! row** (`name` or `contents` chip, the query, and the sort chip), a rule, the **list**, and two hint rows at the
//! foot (the visible range counter takes the first one while the list is scrolled).
//!
//! A row is `mark · name` — a folder as `▸ name/`, a file by its name, and a file the session changed by its changed
//! path, cut from the left with `…` so the file name stays, with its `+N -M` counts at the right. The marks are
//! [`crate::panel::changes`]'s, unchanged: `~` modified, `+` added, `-` deleted, `>` renamed, `?` untracked, `!`
//! conflicted; a folder holding a changed file shows a dim `•`. The list still answers "what did the agent touch".
//!
//! Keys (focused; `Esc` with no bar open is the panel's): `↑`/`↓` or `k`/`j` move, `g`/`G` go to the ends,
//! `PageUp`/`PageDown` by a window, `Enter`/`l`/`→` goes into a folder or opens the file in the edit view (`←`, `h`
//! and `Backspace` go up), `[`/`]` walk the folder history, `~` is home, `\` the root, `.` the session folder, `p`
//! edits the path, `r` reads the folder again, `s` cycles the sort in place, `/` focuses the search bar. The wheel
//! scrolls 3 rows.
//!
//! The path bar (`p`) takes a typed path — `~`, `/` and `.` included, `Tab` completes the name under the cursor,
//! `Enter` goes, `Esc` cancels — and a path that is not there leaves the bar open with the error beside it.
//!
//! The search bar (`/`) matches names as it is typed: instant, local, case-insensitive. `Tab` (or a second word after
//! a space) flips the chip to `contents`, which searches inside the files of the folder — the `rg` child when ripgrep
//! is on `PATH`, else the in-process `ignore` + `grep-searcher` pair (see [`crate::panel::files::search`]). Results
//! stream in as `path:line` rows with the matching line under them; `esc` cancels a running search, `esc` again keeps
//! the first word and goes back to `name`, `esc` once more closes the bar. `Enter` on a result opens its file in the
//! edit view at that line.
//!
//! **Nothing here blocks the draw.** The folder read ([`crate::panel::files::walk::read`]), the name filter over a
//! long list and every contents search run on `std::thread::spawn` and come back over `std::sync::mpsc` channels the
//! view owns; [`SideView::render`] and [`SideView::on_key`] drain them first. Reading one folder with `fs::read_dir`
//! on the caller's thread stays allowed, which is why the app's [`FilesView::refresh`] (the git scan) can stay
//! synchronous.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

use super::icons::ViewIcon;
use super::{Badge, RenderCtx, SideView, ViewRequest};
use crate::panel::changes::{self, Baseline, Change};
use crate::panel::changes_local::{self, EditBaselines};
use crate::panel::files::render::{Edit, Marks, Slots, home_dir, short_path};
use crate::panel::files::search;
use crate::panel::files::walk;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::text::slice_or_empty;

mod query;

/// Rows the body needs for the path bar, the search row, a rule, one list row and the two hints.
pub(crate) const MIN_ROWS: u16 = 6;
/// A list this long filters on a thread; a shorter one filters where the key arrives, which is instant.
const FILTER_INLINE: usize = 400;
/// Messages one pump takes before it gives the frame back (the channels are the workers' to fill).
const DRAIN_MAX: usize = 256;
/// How often an undrawn view looks for a folder read in flight (see [`FilesView::next_deadline`]).
const LOADING_POLL: Duration = Duration::from_millis(100);
/// Columns between the chips of a row.
pub(crate) const GAP: u16 = 1;

/// Where the changed files come from: git (the session's baseline of the repository) or, outside a repository, the
/// content the edit and write calls replaced (see [`changes_local`]).
enum Source {
    Git(Baseline),
    Local(EditBaselines),
}

/// One folder read, sent from the thread that read it: a late answer is dropped by its ticket, so a quick walk of
/// two folders never shows the older one.
struct Read {
    /// Which read this is.
    ticket: u64,
    /// The folder it read.
    path: PathBuf,
    /// What it found (empty on a failure).
    listing: Box<walk::Listing>,
    /// Why it failed, if it did.
    error: Option<String>,
}

/// Which bar has the keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    /// No bar: the list has them.
    None,
    /// The path bar (`p`).
    Path,
    /// The search bar (`/`).
    Search,
}

/// What the search bar matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Names, as it is typed: instant, local.
    Name,
    /// Inside the files of the folder: the streaming search.
    Contents,
}

/// What `Enter` does on the selected row, decided before the row's borrow ends.
enum Pick {
    /// Go up a folder.
    Up,
    /// Go into this folder.
    Dir(PathBuf),
    /// Open this file in the edit view.
    File(PathBuf),
}

/// The Files view. See the [module docs](self).
pub struct FilesView {
    /// The session's folder: what the git scan reads, and what a typed relative path is relative to.
    session: PathBuf,
    /// The folder the change paths are relative to (the repository, else the session folder).
    pub(crate) root: PathBuf,
    source: Source,
    pub(crate) changes: Vec<Change>,
    /// The folder shown and the listing last read from it.
    pub(crate) dir: PathBuf,
    pub(crate) listing: walk::Listing,
    /// The folders the tree has expanded (absolute paths): the open set survives a reload and a walk out and back.
    pub(crate) open: HashSet<PathBuf>,
    /// The icon set of the type glyphs (the app's icon mode).
    pub(crate) icons: IconMode,
    /// The rows the search bar lets through (indices into the listing's rows), and what the filter holds.
    pub(crate) rows: Vec<usize>,
    pub(crate) marks: Marks,
    /// The selection and the first visible row; `follow` reveals the selection at the next render.
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
    pub(crate) follow: bool,
    /// The window of the last render, and how many rows it showed.
    pub(crate) window: walk::Window,
    pub(crate) page: usize,
    /// The body's row layout of the last render (the mouse maps into it).
    pub(crate) slots: Slots,
    /// The clock of the last frame, and the view's creation: what the search's spinner counts from.
    clock: Instant,
    pub(crate) epoch: Instant,
    pub(crate) focus: Focus,
    /// The path bar's text, and the search bar's.
    pub(crate) edit: Edit,
    pub(crate) query: Edit,
    pub(crate) mode: Mode,
    /// The contents search's rows and its own selection.
    pub(crate) hits: Vec<search::Hit>,
    pub(crate) hit_at: usize,
    pub(crate) hit_scroll: usize,
    pub(crate) live: Option<search::Running>,
    /// The folders visited, and where in them the browser is.
    history: Vec<PathBuf>,
    at: usize,
    /// Why the last read or the last search failed, shown in the body.
    pub(crate) error: Option<String>,
    /// The folder reads' channel and the ticket of the last one asked for, and the name filter of a long list.
    rx: Receiver<Read>,
    tx: Sender<Read>,
    list_gen: u64,
    filter: Option<walk::Filter>,
    /// A folder read is in flight.
    loading: bool,
    /// The row of the last left press, which selected it: a second press on the same row opens it.
    pressed: Option<usize>,
    /// The paths of the edit and write calls in flight, by call id, until each call ends.
    edits: HashMap<String, PathBuf>,
    /// What the last key press asked the app to do (opening the edit view), taken once.
    request: Option<ViewRequest>,
}

impl FilesView {
    /// A Files view browsing from `session`, marking the changes made there since `baseline`. The folder is read on a
    /// thread of its own, so this returns before the rows arrive.
    #[must_use]
    pub fn new(session: PathBuf, baseline: Baseline) -> Self {
        Self::with(session, Source::Git(baseline))
    }

    /// A Files view browsing from `cwd`, marking the files edit and write calls change there — a folder outside any
    /// git repository.
    #[must_use]
    pub fn local(cwd: PathBuf, baselines: EditBaselines) -> Self {
        Self::with(cwd, Source::Local(baselines))
    }

    /// The view of `source`, starting in `session`.
    fn with(session: PathBuf, source: Source) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        // A git view's paths are relative to the repository the session sits in; a local one's to the session folder.
        let root = match source {
            Source::Local(_) => session.clone(),
            Source::Git(_) => repo_root(&session),
        };
        let mut view = Self {
            root,
            dir: session.clone(),
            session,
            source,
            changes: Vec::new(),
            listing: walk::Listing::default(),
            open: HashSet::new(),
            icons: IconMode::Unicode,
            rows: Vec::new(),
            marks: Marks::default(),
            selected: 0,
            scroll: 0,
            follow: true,
            window: walk::Window::of(0, 1, 0),
            page: 1,
            slots: Slots::default(),
            clock: Instant::now(),
            epoch: Instant::now(),
            focus: Focus::None,
            edit: Edit::default(),
            query: Edit::default(),
            mode: Mode::Name,
            hits: Vec::new(),
            hit_at: 0,
            hit_scroll: 0,
            live: None,
            history: Vec::new(),
            at: 0,
            error: None,
            rx,
            tx,
            list_gen: 0,
            filter: None,
            loading: false,
            pressed: None,
            edits: HashMap::new(),
            request: None,
        };
        view.history.push(view.dir.clone());
        view.reload();
        view
    }

    /// Whether the view marks edit and write calls only (no git repository).
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self.source, Source::Local(_))
    }

    /// The folder shown.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Sets the glyph set of the tree's type icons (the app's icon mode).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// Replaces the baselines of a local view (nothing for a git view).
    pub fn set_baselines(&mut self, baselines: EditBaselines) {
        if let Source::Local(own) = &mut self.source {
            *own = baselines;
        }
    }

    /// Replaces the change list, and so the marks. The selection stays on the same child when it is still listed.
    pub fn set_changes(&mut self, changes: Vec<Change>) {
        self.changes = changes;
        self.rebuild_marks();
    }

    /// Scans the repository again ([`changes::scan`] against the baseline) and reads the shown folder again. Returns
    /// whether the change list changed; on a failure (not a repository, git failed) the list is kept and the error is
    /// returned.
    ///
    /// # Errors
    ///
    /// Whatever [`changes::scan`] returns. The folder is read again either way.
    pub fn refresh(&mut self) -> Result<bool, String> {
        let listed = self.rescan();
        self.reload();
        listed
    }

    /// Scans the repository and replaces the change list if it changed.
    fn rescan(&mut self) -> Result<bool, String> {
        let next = match &self.source {
            Source::Git(baseline) => changes::scan(&self.session, baseline)?,
            Source::Local(baselines) => baselines.scan(&self.session),
        };
        if next == self.changes {
            return Ok(false);
        }
        self.set_changes(next);
        Ok(true)
    }

    /// A tool call started. An `edit` or `write` call's `path` is kept until the call ends, because the end does not
    /// carry the arguments; other tools are not kept.
    pub fn tool_started(&mut self, call_id: &str, tool_name: &str, args: &Value) {
        if !matches!(tool_name, "edit" | "write") {
            return;
        }
        if let Some(path) = args.get("path").and_then(Value::as_str) {
            if let Source::Local(baselines) = &self.source {
                // The host's hook records before the edit; this is the same call again (a no-op) or the only one.
                baselines.record(&self.session, path);
            }
            self.edits.insert(call_id.to_owned(), PathBuf::from(path));
        }
    }

    /// The path an `edit` or `write` call named, taken when the call ends (`None` for other calls).
    pub fn take_edited_path(&mut self, call_id: &str) -> Option<PathBuf> {
        self.edits.remove(call_id)
    }

    /// The transcript reported an edit to `path` (as the tool named it): the change list is scanned again, so its
    /// counts and the marks follow, and the shown folder is read again (the file may be new or gone). Returns whether
    /// the change list changed.
    ///
    /// # Errors
    ///
    /// Whatever [`changes::scan`] returns; the folder is read again either way.
    pub fn file_edited(&mut self, path: &Path) -> Result<bool, String> {
        let listed = self.rescan();
        self.reload();
        let _ = path;
        listed
    }

    /// A bash call ended: a command can write any file, so the change list is scanned again and the folder is read
    /// again whatever it holds. Returns whether the change list changed.
    ///
    /// # Errors
    ///
    /// Whatever [`changes::scan`] returns; the folder is read again either way.
    pub fn command_ended(&mut self) -> Result<bool, String> {
        let listed = self.rescan();
        self.reload();
        listed
    }

    /// How many files are changed (the app wants the column only with some, and the tab's dot says they moved).
    #[must_use]
    pub fn count(&self) -> usize {
        self.changes.len()
    }

    /// The changed files, as [`changes`] lists them: the edit pane and `/edit` read them to open the first changed
    /// file and to know which paths have a diff.
    #[must_use]
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// How many rows the list draws, the `..` row included (0 while a filter is in flight).
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the list has no row to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Reads the shown folder again on a thread. The answer is dropped when a newer read started in the meantime.
    fn reload(&mut self) {
        if self.dir.as_os_str().is_empty() || self.dir.is_file() {
            self.listing = walk::Listing::default();
            self.rebuild_marks();
            self.refilter();
            return;
        }
        self.list_gen += 1;
        self.loading = true;
        let ticket = self.list_gen;
        let dir = self.dir.clone();
        let tx = self.tx.clone();
        let sort = self.listing.sort_mode();
        let up = self.dir.parent().is_some();
        let open = self.open.clone();
        std::thread::spawn(move || {
            let (listing, error) = match walk::read(&dir, sort, up, &open) {
                Ok(listing) => (listing, None),
                Err(err) => (walk::Listing::default(), Some(err)),
            };
            let _ = tx.send(Read {
                ticket,
                path: dir,
                listing: Box::new(listing),
                error,
            });
        });
    }

    /// Shows `dir`: the start of a visit, so the selection and the filter go and the folder is read on a thread.
    fn show(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.selected = 0;
        self.scroll = 0;
        self.follow = true;
        self.error = None;
        self.focus = Focus::None;
        self.close_search();
        self.rows.clear();
        self.marks = Marks::default();
        self.reload();
    }

    /// Goes to the folder `path`, adding it to the history. False when it is not a folder (nothing moves then).
    pub fn go(&mut self, path: impl Into<PathBuf>) -> bool {
        let path = path.into();
        if !path.is_dir() {
            return false;
        }
        if self.history.get(self.at) == Some(&path) {
            return true;
        }
        self.history.truncate(self.at + 1);
        self.history.push(path.clone());
        self.at = self.history.len() - 1;
        self.show(path);
        true
    }

    /// The parent folder, when there is one.
    fn up(&mut self) -> bool {
        let Some(parent) = self.dir.parent() else {
            return false;
        };
        if parent.as_os_str().is_empty() {
            return false;
        }
        let parent = parent.to_path_buf();
        self.go(parent)
    }

    /// Back in the history. False at its start.
    fn back(&mut self) -> bool {
        if self.at == 0 {
            return false;
        }
        self.at -= 1;
        let dir = self.history[self.at].clone();
        self.show(dir);
        true
    }

    /// Forward in the history. False at its end.
    fn forward(&mut self) -> bool {
        if self.at + 1 >= self.history.len() {
            return false;
        }
        self.at += 1;
        let dir = self.history[self.at].clone();
        self.show(dir);
        true
    }
}

/// The folder the change paths are relative to: the repository the session folder sits in (the nearest ancestor with
/// a `.git`), else the session folder itself — outside a repository the view marks edit and write calls, whose paths
/// are relative to it.
fn repo_root(session: &Path) -> PathBuf {
    if session.as_os_str().is_empty() {
        return PathBuf::new();
    }
    session
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map_or_else(|| session.to_path_buf(), Path::to_path_buf)
}

impl FilesView {
    /// The index of the row under `at`, in the listing's own row numbering.
    pub(crate) fn row_at(&self, at: usize) -> Option<usize> {
        self.rows.get(at).copied()
    }

    /// The row selected in the list.
    fn selected_row(&self) -> Option<walk::Row<'_>> {
        self.listing.row(self.row_at(self.selected)?)
    }

    /// The path of the selected child, when the selection is on one.
    fn selected_path(&self) -> Option<PathBuf> {
        match self.selected_row()? {
            walk::Row::Entry(entry) => Some(entry.path.clone()),
            walk::Row::Up => None,
        }
    }

    /// The rows the name query lets through. A long list filters on a thread; the rows it has stay until that answer
    /// arrives, and a stale answer is dropped by its generation.
    fn refilter(&mut self) {
        let query = self.query.text.clone();
        if !query.trim().is_empty() && self.listing.len() > FILTER_INLINE {
            self.filter = Some(walk::Filter::start(&self.listing, &query));
            return;
        }
        self.filter = None;
        self.apply_rows(self.listing.matching(&query));
    }

    /// The rows the list shows now, with the selection kept as close as it can be.
    fn apply_rows(&mut self, rows: Vec<usize>) {
        self.rows = rows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.follow = true;
    }

    /// Cycles the sort in place: the rows are re-ordered, the disk is not read again.
    fn cycle_sort(&mut self) {
        let keep = self.selected_path();
        self.listing.sort(self.listing.sort_mode().next());
        self.filter = None;
        let query = self.query.text.clone();
        self.rows = self.listing.matching(&query);
        self.reselect(keep);
    }

    /// Puts the selection back on `path` after the rows were re-ordered or re-read.
    fn reselect(&mut self, path: Option<PathBuf>) {
        if let Some(at) = path.and_then(|path| {
            self.rows
                .iter()
                .position(|&row| matches!(self.listing.row(row), Some(walk::Row::Entry(entry)) if entry.path == path))
        }) {
            self.selected = at;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.follow = true;
    }

    /// Steps `at` by `delta` rows inside a list of `len` rows, without leaving it.
    fn step(at: usize, len: usize, delta: isize) -> usize {
        at.saturating_add_signed(delta).min(len.saturating_sub(1))
    }

    /// Whether the body shows the contents search's results.
    pub(crate) fn in_contents(&self) -> bool {
        self.mode == Mode::Contents && self.focus == Focus::Search
    }

    /// How many rows the body can move over: the hits of a contents search, else the folder's rows.
    pub(crate) fn seen(&self) -> usize {
        if self.in_contents() {
            self.hits.len()
        } else {
            self.rows.len()
        }
    }

    /// Where the selection is: in the hits of a contents search, else in the folder's rows.
    fn index(&self) -> usize {
        if self.in_contents() { self.hit_at } else { self.selected }
    }

    /// Puts the selection on row `at`.
    fn select_row(&mut self, at: usize) {
        if self.in_contents() {
            self.hit_at = at;
        } else {
            self.selected = at;
            self.follow = true;
        }
        self.pressed = None;
    }

    /// Moves the selection by `delta` rows.
    fn move_by(&mut self, delta: isize) {
        let to = Self::step(self.index(), self.seen(), delta);
        self.select_row(to);
    }

    /// Moves the selection by a page: the rows of the last render, which for the hits is two rows a match.
    fn page_by(&mut self, dir: isize) {
        let page = isize::try_from(self.page.max(1)).unwrap_or(1);
        self.move_by(dir * page);
    }

    /// A wheel event: `rows` rows.
    fn wheel(&mut self, rows: isize) -> bool {
        if self.seen() == 0 {
            return false;
        }
        self.move_by(rows);
        true
    }

    /// `Enter` on the selected row: toggles a folder, goes up on `..`, or opens the file in the edit view.
    fn open(&mut self) -> bool {
        if self.in_contents() {
            return self.open_hit();
        }
        match self.pick() {
            Some(Pick::Up) => self.up(),
            Some(Pick::Dir(path)) => self.toggle(path),
            Some(Pick::File(path)) => {
                self.request = Some(ViewRequest::OpenEditView { path, line: None });
                true
            }
            None => false,
        }
    }

    /// Toggles the folder `path` in place: opens it (its children are read on the next walk) or closes it. The open
    /// set is the view's state, so the choice survives the reload this starts and any later walk.
    fn toggle(&mut self, path: PathBuf) -> bool {
        if !self.open.remove(&path) {
            self.open.insert(path);
        }
        self.reload();
        true
    }

    /// `space` on the selected row: a folder folds open or closed, anything else is left to `enter`.
    fn fold(&mut self) -> bool {
        match self.pick() {
            Some(Pick::Dir(path)) => self.toggle(path),
            // A file's `space` does nothing and stays the tab's: `enter` is what opens a file.
            _ => true,
        }
    }

    /// `h` on an open folder collapses it; otherwise the key goes up a folder.
    fn up_or_collapse(&mut self) -> bool {
        if let Some(walk::Row::Entry(entry)) = self.selected_row()
            && entry.dir
            && self.open.contains(&entry.path)
        {
            return self.toggle(entry.path.clone());
        }
        self.up()
    }

    /// What the selected row is, decided before the borrow of the listing ends.
    fn pick(&self) -> Option<Pick> {
        match self.selected_row()? {
            walk::Row::Up => Some(Pick::Up),
            walk::Row::Entry(entry) if entry.dir => Some(Pick::Dir(entry.path.clone())),
            walk::Row::Entry(entry) => Some(Pick::File(entry.path.clone())),
        }
    }

    /// `Enter` on a contents result: the file it names, at the line it matched.
    fn open_hit(&mut self) -> bool {
        let (path, line) = match self.hits.get(self.hit_at) {
            Some(hit) => (self.dir.join(&hit.path), hit.line),
            None => return false,
        };
        self.request = Some(ViewRequest::OpenEditView { path, line: Some(line) });
        true
    }

    /// `p`: the path bar opens on the shown folder.
    fn start_path(&mut self) {
        self.focus = Focus::Path;
        self.edit = Edit::new(short_path(&self.dir));
        self.error = None;
        self.close_search();
        self.pressed = None;
    }

    /// A key in the path bar: typing, moving, completing, going.
    fn path_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => self.focus = Focus::None,
            KeyCode::Enter => return self.jump(),
            KeyCode::Tab => self.complete(),
            KeyCode::Backspace => {
                self.edit.backspace();
            }
            KeyCode::Delete => {
                self.edit.delete();
            }
            KeyCode::Left => {
                self.edit.left();
            }
            KeyCode::Right => {
                self.edit.right();
            }
            KeyCode::Home => self.edit.at = 0,
            KeyCode::End => self.edit.at = self.edit.text.len(),
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => self.edit.insert(c),
            _ => return false,
        }
        self.error = None;
        true
    }

    /// `Enter` in the path bar: goes to what was typed. A path that is not there keeps the bar open with the reason
    /// beside it, so the typing is not lost.
    fn jump(&mut self) -> bool {
        let typed = self.edit.text.trim().to_owned();
        let path = self.resolve(&typed).filter(|path| path.exists());
        let Some(path) = path else {
            self.error = Some(format!("no such path: {typed}"));
            return true;
        };
        self.focus = Focus::None;
        self.error = None;
        if path.is_dir() {
            self.go(path);
            return true;
        }
        self.request = Some(ViewRequest::OpenEditView { path, line: None });
        true
    }

    /// The path a typed one names: `~` is home, the rest is resolved against the session folder (absolute paths
    /// stay as they are). Nothing is read from the disk.
    fn resolve(&self, typed: &str) -> Option<PathBuf> {
        let typed = typed.trim();
        if typed.is_empty() {
            return None;
        }
        if let Some(rest) = typed.strip_prefix('~') {
            let home = home_dir()?;
            let rest = rest.trim_start_matches(['/', '\\']);
            return Some(if rest.is_empty() { home } else { home.join(rest) });
        }
        Some(changes_local::resolve(&self.session, typed))
    }

    /// `Tab` in the path bar: the name under the cursor completes against the folder it names, to the longest common
    /// prefix of its matches; a folder that is the only match completes with its `/`.
    fn complete(&mut self) {
        let head = slice_or_empty(&self.edit.text, ..self.edit.at);
        let cut = head.rfind(['/', '\\']).map_or(0, |at| at + 1);
        let Some(segment) = head.get(cut..) else { return };
        if segment.is_empty() {
            return;
        }
        let parent = slice_or_empty(head, ..cut);
        let Some(folder) = self.resolve(parent) else { return };
        let Ok(reader) = std::fs::read_dir(&folder) else { return };
        let mut matches: Vec<(String, bool)> = reader
            .filter_map(Result::ok)
            .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
            .filter(|(name, _)| name.to_lowercase().starts_with(&segment.to_lowercase()))
            .map(|(name, path)| {
                let dir = path.is_dir();
                (name, dir)
            })
            .collect();
        matches.sort();
        let Some((first, only_dir)) = matches.first() else {
            return;
        };
        let mut fill = first.clone();
        for (name, _) in &matches[1..] {
            let common = fill.chars().zip(name.chars()).take_while(|(a, b)| a == b).count();
            fill = fill.chars().take(common).collect();
        }
        let keep = segment.chars().count();
        if fill.chars().count() <= keep {
            return;
        }
        let rest: String = fill.chars().skip(keep).collect();
        for c in rest.chars() {
            self.edit.insert(c);
        }
        if matches.len() == 1 && *only_dir {
            self.edit.insert('/');
        }
    }

    /// Advances the view to `now`, drawn or not: takes what the workers sent, so a listing that arrived with
    /// the column collapsed ends the loading state (the rail's shimmer under the Files icon stayed until a click drew
    /// the view). True when the loading state changed, so the rail is drawn again.
    pub fn tick(&mut self, now: Instant) -> bool {
        let was = self.loading;
        self.pump(now);
        was != self.loading
    }

    /// When the view next needs a [`FilesView::tick`]: soon while a folder read is in flight, `None` otherwise.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.loading.then(|| now + LOADING_POLL)
    }

    /// Takes what the workers sent since the last frame. Called first by [`SideView::render`] and
    /// [`SideView::on_key`], and never waits: a channel that is empty is done for this frame.
    fn pump(&mut self, now: Instant) {
        self.clock = now;
        for _ in 0..DRAIN_MAX {
            let Ok(read) = self.rx.try_recv() else { break };
            if read.ticket == self.list_gen {
                self.apply_listing(read.path, *read.listing, read.error);
            }
        }
        let ready = self.filter.as_mut().and_then(walk::Filter::take);
        if let Some(rows) = ready {
            self.filter = None;
            self.apply_rows(rows);
        }
        self.pump_search();
    }

    /// A folder read arrived: the rows replace the list, the marks follow the changes, and the selection stays on the
    /// same child when it is still there. The read sorted the entries with the mode it was given, so they are only
    /// sorted again when the operator changed the mode while it was in flight.
    fn apply_listing(&mut self, path: PathBuf, mut listing: walk::Listing, error: Option<String>) {
        let keep = self.selected_path();
        // The first listing of a visit (the rows were cleared by `show`) starts on the first real entry, not on `..`.
        let fresh = self.rows.is_empty() && keep.is_none();
        if listing.sort_mode() != self.listing.sort_mode() {
            listing.sort(self.listing.sort_mode());
        }
        self.listing = listing;
        self.dir = path;
        self.loading = false;
        self.error = error;
        self.rebuild_marks();
        self.refilter();
        self.reselect(keep);
        if fresh && self.listing.has_up() {
            self.selected = self.selected.max(1).min(self.rows.len().saturating_sub(1));
        }
    }
}

impl SideView for FilesView {
    fn id(&self) -> &'static str {
        "files"
    }

    fn title(&self) -> &'static str {
        "Files"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Files
    }

    /// How much there is: the folder's entries, or the files and matches of a contents search.
    fn meta(&self) -> String {
        self.count_label()
    }

    /// A dot while the change list moved and the tab is not current (the panel shows it only then).
    fn badge(&self) -> Badge {
        Badge::Dot
    }

    /// A folder is being read on its thread: the icon shimmers until the rows arrive.
    fn loading(&self) -> bool {
        self.loading
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.pump(cx.now);
        self.draw(area, buf, cx);
    }

    fn pane(&self) -> Option<&'static str> {
        Some(match self.focus {
            Focus::None => "list",
            Focus::Path => "path",
            Focus::Search => "search",
        })
    }

    /// Tab (and Shift+Tab) goes list → path → search → list; Shift+Tab the other way. The path bar and the search bar
    /// keep Tab for their own use (completion, name or contents), so there Shift+Tab is the one that moves on.
    fn cycle_pane(&mut self, forward: bool) -> bool {
        match (self.focus, forward) {
            (Focus::None, true) | (Focus::Search, false) => self.start_path(),
            (Focus::Path, true) | (Focus::None, false) => self.start_search(),
            (Focus::Search, true) | (Focus::Path, false) => self.focus = Focus::None,
        }
        true
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.pump(self.clock);
        match self.focus {
            Focus::Path => return self.path_key(key),
            Focus::Search => return self.search_key(key),
            Focus::None => {}
        }
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let letter = |c: char| plain && key.code == KeyCode::Char(c);
        match key.code {
            _ if key.code == KeyCode::Up || letter('k') => self.move_by(-1),
            _ if key.code == KeyCode::Down || letter('j') => self.move_by(1),
            _ if key.code == KeyCode::PageUp => self.page_by(-1),
            _ if key.code == KeyCode::PageDown => self.page_by(1),
            KeyCode::Char('g') if plain => self.select_row(0),
            KeyCode::Char('G') if plain => self.select_row(self.seen().saturating_sub(1)),
            KeyCode::Enter => return self.open(),
            KeyCode::Char('l') | KeyCode::Right if plain => return self.open(),
            // `space` folds a folder open or closed like `enter`, but never opens a file: only folders fold.
            KeyCode::Char(' ') => return self.fold(),
            // The moves stay the tab's own keys even where they cannot move any more: at the root there is nothing
            // above, and at the start of the history nothing behind. `h` collapses an open folder first.
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace if plain => {
                self.up_or_collapse();
            }
            KeyCode::Char('[') => {
                self.back();
            }
            KeyCode::Char(']') => {
                self.forward();
            }
            KeyCode::Char('~') => {
                if let Some(home) = home_dir() {
                    self.go(home);
                }
            }
            KeyCode::Char('\\') => {
                let root = self.dir.ancestors().last().map(Path::to_path_buf);
                if let Some(root) = root.filter(|root| !root.as_os_str().is_empty()) {
                    self.go(root);
                }
            }
            KeyCode::Char('.') => {
                let session = self.session.clone();
                self.go(session);
            }
            KeyCode::Char('p') => self.start_path(),
            KeyCode::Char('/') => self.start_search(),
            KeyCode::Char('s') => self.cycle_sort(),
            KeyCode::Char('r') => self.reload(),
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        self.pump(self.clock);
        let rows = isize::from(wheel.rows);
        match ev.kind {
            MouseEventKind::ScrollUp => return self.wheel(-rows),
            MouseEventKind::ScrollDown => return self.wheel(rows),
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return false,
        }
        let Some(at) = self.row_at_point(ev.row) else {
            return false;
        };
        let again = self.pressed == Some(at) && self.index() == at;
        self.select_row(at);
        if again {
            return self.open();
        }
        self.pressed = Some(at);
        true
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    /// While a bar has the keys it keeps every one of them, `Esc` and `alt+0` included: the panel only acts on what
    /// the bar did not use.
    fn modal(&self) -> bool {
        self.focus != Focus::None
    }

    fn slash_filters(&self) -> bool {
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::panel::changes::ChangeKind;
    use crate::panel::files::icons;
    use crate::panel::files::render::{fit_left, sanitize};
    use crate::theme::Theme;
    use ratatui::style::{Color, Modifier};
    use unicode_width::UnicodeWidthStr;

    /// A temp folder with `files` (path, content) written under it; the folders are made as needed.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, content) in files {
            let p = dir.path().join(path);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("mkdir");
            }
            fs::write(p, content).expect("write");
        }
        dir
    }

    fn ch(path: &str, kind: ChangeKind, added: Option<u32>, removed: Option<u32>) -> Change {
        Change {
            path: path.into(),
            kind,
            added,
            removed,
        }
    }

    /// A view on `dir` whose folder is read here, not on a thread: the render and the keys drain no channel and every
    /// assertion below is deterministic.
    fn view_at(dir: &Path, changes: Vec<Change>) -> FilesView {
        // A local view: its change paths are relative to the session folder itself, so the fixture means the same
        // thing whatever repository the temp folder happens to sit in.
        let mut view = FilesView::local(dir.to_path_buf(), EditBaselines::default());
        view.set_icon_mode(IconMode::Nerd);
        view.set_changes(changes);
        read_here(&mut view);
        view
    }

    /// Points the path bar at a fixed folder for a snapshot, and drops any folder read still in flight: a temp path
    /// changes every run, and a late listing would put it back.
    fn freeze(view: &mut FilesView, shown: &str) {
        view.list_gen += 1;
        view.dir = PathBuf::from(shown);
    }

    /// Applies a folder read synchronously (the walk the view would have done on its thread). The generation is bumped
    /// too, so the read the view started itself (in `with`, in `go`) is stale and cannot replace what the test set up
    /// with an `open` set of its own.
    fn read_here(view: &mut FilesView) {
        let dir = view.dir.clone();
        let open = view.open.clone();
        let listing = walk::read(&dir, view.listing.sort_mode(), dir.parent().is_some(), &open).expect("read");
        view.apply_listing(dir, listing, None);
        view.list_gen += 1;
    }

    fn render(view: &mut FilesView, w: u16, h: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Unicode,
        };
        view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
        buf
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    fn screen(buf: &Buffer) -> String {
        (0..buf.area.height).map(|y| row(buf, y)).collect::<Vec<_>>().join("\n")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_listing_that_lands_while_the_view_is_not_drawn_ends_the_loading_state() {
        // The collapsed rail draws no view: the shimmer under the Files icon must stop on a tick, not on a click.
        let dir = tree(&[("a.txt", "a")]);
        let mut view = FilesView::local(dir.path().to_path_buf(), EditBaselines::default());
        assert!(SideView::loading(&view), "the first read is in flight");
        assert!(
            view.next_deadline(Instant::now()).is_some(),
            "a read in flight asks for a tick"
        );
        let until = Instant::now() + Duration::from_secs(10);
        let mut changed = false;
        while SideView::loading(&view) && Instant::now() < until {
            changed |= view.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!SideView::loading(&view), "the listing landed without a render");
        assert!(changed, "the tick reported the change, so the rail is drawn again");
        assert_eq!(view.next_deadline(Instant::now()), None, "nothing in flight, no tick");
    }

    fn typed(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// The state of a contents search that found `hits`, still running with `files` files read.
    fn searching(view: &mut FilesView, query: &str, files: usize, hits: Vec<search::Hit>) -> Sender<search::Msg> {
        // The sender stays alive in the caller, so the render sees a running search and not a dead channel.
        let (running, tx) = search::Running::stub(Some(files), false);
        view.focus = Focus::Search;
        view.mode = Mode::Contents;
        view.query = Edit::new(query);
        view.hits = hits;
        view.live = Some(running);
        tx
    }

    fn hit(path: &str, line: u32, text: &str) -> search::Hit {
        search::Hit {
            path: path.into(),
            line,
            text: text.into(),
        }
    }

    #[test]
    fn identity_meta_and_badge() {
        let d = tree(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
        let mut v = view_at(d.path(), vec![ch("a.txt", ChangeKind::Modified, Some(2), Some(1))]);
        assert_eq!(v.id(), "files");
        assert_eq!(v.title(), "Files");
        assert_eq!(v.icon(), ViewIcon::Files);
        assert_eq!(v.badge(), Badge::Dot, "a dot the panel shows only while unseen");
        assert_eq!(v.count(), 1, "the changed files, which the app counts");
        assert_eq!(v.meta(), "2 entries");
        assert!(v.is_local(), "the fixture marks edit and write calls, not git");
        assert!(!FilesView::new(d.path().to_path_buf(), Baseline::default()).is_local());
        assert_eq!(v.changes().len(), 1);
        assert!(!v.modal(), "no bar, so the panel's keys are the panel's");
        assert_eq!(v.take_request(), None);
    }

    #[test]
    fn the_kept_hooks_keep_their_meaning() {
        let d = tree(&[("a.txt", "a\n")]);
        let mut v = view_at(d.path(), vec![ch("a.txt", ChangeKind::Modified, Some(1), Some(0))]);
        v.tool_started("c1", "edit", &serde_json::json!({"path": "a.txt"}));
        assert_eq!(v.take_edited_path("c1"), Some(PathBuf::from("a.txt")));
        assert_eq!(v.take_edited_path("c1"), None, "taken once");
        v.tool_started("c2", "bash", &serde_json::json!({"path": "a.txt"}));
        assert_eq!(v.take_edited_path("c2"), None, "only edit and write are kept");
        v.set_baselines(EditBaselines::default());
        // A local view rescans the files edit and write calls changed, and says whether the list moved: the fixture's
        // change is not one of them, so the scan drops it and the next scans find nothing more.
        assert_eq!(v.file_edited(Path::new("a.txt")), Ok(true));
        assert_eq!(v.count(), 0);
        assert_eq!(v.command_ended(), Ok(false));
        assert_eq!(v.refresh(), Ok(false));
        assert_eq!(v.dir(), d.path(), "and the folder stays");
        // A git view outside a repository fails the scan, and keeps its list through the failure.
        let mut missing = FilesView::new(PathBuf::from("/nonexistent/spidair-files-w2"), Baseline::default());
        missing.set_changes(vec![ch("a.txt", ChangeKind::Modified, Some(1), Some(0))]);
        assert!(missing.file_edited(Path::new("a.txt")).is_err());
        assert!(missing.command_ended().is_err());
        assert!(missing.refresh().is_err());
        assert_eq!(missing.count(), 1, "a failed scan keeps the list");
    }

    #[test]
    fn marks_follow_the_change_list_and_a_folder_holding_one_shows_a_dim_mark() {
        let d = tree(&[
            ("src/a.rs", "fn a() {}\n"),
            ("README.md", "r\n"),
            ("keep.txt", "k\n"),
            ("img.png", ""),
        ]);
        let mut v = view_at(
            d.path(),
            vec![
                ch("src/a.rs", ChangeKind::Modified, Some(12), Some(3)),
                ch("README.md", ChangeKind::Added, Some(10), Some(0)),
                ch("gone.rs", ChangeKind::Deleted, Some(0), Some(41)),
            ],
        );
        let folder = icons::folder_glyph(IconMode::Nerd, false);
        let chevron = icons::chevron(false, IconMode::Nerd);
        let buf = render(&mut v, 44, 10);
        assert_eq!(row(&buf, 3), "  ..");
        assert!(
            row(&buf, 4).starts_with(&format!("{chevron} {folder} src")),
            "{:?}",
            row(&buf, 4)
        );
        assert!(
            row(&buf, 4).ends_with("●"),
            "a folder holding a change: {:?}",
            row(&buf, 4)
        );
        assert_eq!(
            row(&buf, 5),
            format!("  {} img.png", icons::glyph(icons::Kind::Image, IconMode::Nerd)),
            "an unchanged file has no mark and no git letter"
        );
        let readme = row(&buf, 7);
        assert!(
            readme.starts_with(&format!(
                "+ {} README.md",
                icons::glyph(icons::Kind::Markdown, IconMode::Nerd)
            )),
            "{readme:?}"
        );
        assert!(readme.ends_with('A'), "{readme:?}");
        // Inside the folder, the changed file keeps its name and its modified letter.
        v.go(d.path().join("src"));
        read_here(&mut v);
        let buf = render(&mut v, 44, 10);
        let changed = row(&buf, 4);
        assert!(
            changed.starts_with(&format!("~ {} a.rs", icons::glyph(icons::Kind::Rust, IconMode::Nerd))),
            "{changed:?}"
        );
        assert!(changed.ends_with('M'), "{changed:?}");
        // A change outside the shown folder marks nothing.
        v.go(d.path());
        read_here(&mut v);
        v.set_changes(vec![ch("keep.txt", ChangeKind::Untracked, None, None)]);
        let buf = render(&mut v, 44, 10);
        let keep = row(&buf, 6);
        assert!(
            keep.starts_with(&format!(
                "? {} keep.txt",
                icons::glyph(icons::Kind::Plain, IconMode::Nerd)
            )),
            "{keep:?}"
        );
        assert!(keep.ends_with('U'), "untracked files carry the U letter: {keep:?}");
    }

    /// A visit starts on the first real entry, not on `..`, and `..` is not an entry: the header and the footer range
    /// count the same 60 files.
    #[test]
    fn the_visit_starts_on_the_first_entry_and_the_count_leaves_up_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..60 {
            fs::write(dir.path().join(format!("f{i:02}.txt")), "").expect("write");
        }
        let mut v = view_at(dir.path(), vec![]);
        assert_eq!(v.selected, 1, "row 0 is `..`; the cursor starts on f00");
        assert!(matches!(v.pick(), Some(Pick::File(_))), "enter opens the first entry");
        assert_eq!(v.meta(), "60 entries");
        let buf = render(&mut v, 44, 14);
        let text = screen(&buf);
        assert!(
            text.contains("1–") && text.contains("/ 60") && !text.contains("/ 61"),
            "{text}"
        );
    }

    #[test]
    fn the_path_bar_is_a_framed_field_with_the_caret_while_it_is_edited() {
        let d = tree(&[("one/a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        assert!(v.on_key(typed('p')));
        let buf = render(&mut v, 44, 8);
        let bar = row(&buf, 0);
        assert!(bar.contains('[') && bar.contains(']'), "framed: {bar:?}");
        let caret_cell = (0..buf.area.width)
            .find(|&x| buf[(x, 0)].modifier.contains(Modifier::REVERSED) || buf[(x, 0)].bg != Color::Reset);
        assert!(caret_cell.is_some(), "a visible caret in the field: {bar:?}");
    }

    #[test]
    fn a_path_that_does_not_exist_shows_the_reason_and_stays() {
        let d = tree(&[("one/a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        assert!(v.on_key(typed('p')));
        assert_eq!(v.focus, Focus::Path);
        assert_eq!(v.edit.text, short_path(d.path()));
        v.edit = Edit::new("nope");
        assert!(v.on_key(key(KeyCode::Enter)));
        assert_eq!(v.focus, Focus::Path, "the bar stays open");
        assert_eq!(v.error.as_deref(), Some("no such path: nope"));
        assert_eq!(v.dir, d.path(), "and the folder does not move");
        let buf = render(&mut v, 44, 8);
        assert!(screen(&buf).contains("no such path: nope"), "{}", screen(&buf));
        assert!(v.on_key(key(KeyCode::Esc)), "esc cancels");
        assert_eq!(v.focus, Focus::None);
        assert_eq!(v.error, None);
    }

    #[test]
    fn the_path_bar_goes_to_a_relative_home_and_session_path() {
        let d = tree(&[("one/a.txt", ""), ("two/b.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        v.on_key(typed('p'));
        v.edit = Edit::new("two");
        assert!(v.on_key(key(KeyCode::Enter)));
        assert_eq!(v.focus, Focus::None);
        assert_eq!(
            v.dir,
            d.path().join("two"),
            "a relative path is relative to the session"
        );
        assert!(v.on_key(typed('.')));
        assert_eq!(v.dir, d.path(), "`.` is the session folder");
        if let Some(home) = home_dir() {
            assert!(v.on_key(typed('~')));
            assert_eq!(v.dir, home, "`~` is home");
        }
        assert!(v.on_key(typed('\\')));
        assert_eq!(v.dir.parent(), None, "`\\` is the root");
    }

    #[test]
    fn tab_completes_the_name_under_the_cursor() {
        let d = tree(&[("alpha.txt", ""), ("beta.txt", ""), ("sub/x.txt", "")]);
        let root = d.path().display().to_string();
        let mut v = view_at(d.path(), vec![]);
        v.on_key(typed('p'));
        v.edit = Edit::new(format!("{root}/al"));
        assert!(v.on_key(key(KeyCode::Tab)));
        assert_eq!(v.edit.text, format!("{root}/alpha.txt"), "the one match completes");
        v.edit = Edit::new(format!("{root}/su"));
        v.on_key(key(KeyCode::Tab));
        assert_eq!(
            v.edit.text,
            format!("{root}/sub/"),
            "a folder completes with its separator"
        );
        v.edit = Edit::new(format!("{root}/zz"));
        v.on_key(key(KeyCode::Tab));
        assert_eq!(v.edit.text, format!("{root}/zz"), "nothing matches: nothing changes");
    }

    /// Presses `c` and returns the folder the view is in afterwards.
    fn press(v: &mut FilesView, c: char) -> PathBuf {
        assert!(v.on_key(typed(c)), "`{c}` is the tab's key");
        v.dir.clone()
    }

    #[test]
    fn history_walks_back_and_forward() {
        let d = tree(&[("one/a.txt", ""), ("two/b.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        assert!(v.go(d.path().join("one")));
        assert!(v.go(d.path().join("two")));
        assert!(!v.go(d.path().join("missing")), "not a folder: nothing moves");
        assert_eq!(v.dir, d.path().join("two"));
        assert_eq!(press(&mut v, '['), d.path().join("one"), "back");
        assert_eq!(press(&mut v, '['), d.path(), "back to the start");
        assert_eq!(press(&mut v, '['), d.path(), "the start keeps the key and stays");
        assert_eq!(press(&mut v, ']'), d.path().join("one"), "forward");
        assert_eq!(press(&mut v, ']'), d.path().join("two"));
        // A new folder after going back drops the forward entries.
        press(&mut v, '[');
        v.go(d.path());
        assert_eq!(v.history.len(), 3, "the forward entry is gone");
        let before = v.at;
        assert!(v.on_key(typed(']')), "the key is still the tab's");
        assert_eq!(v.at, before, "and the history does not move");
    }

    #[test]
    fn h_and_backspace_go_up_and_the_root_stops_them() {
        let d = tree(&[("one/a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        v.go(d.path().join("one"));
        assert!(v.on_key(typed('h')));
        assert_eq!(v.dir, d.path());
        assert!(v.on_key(key(KeyCode::Backspace)));
        assert!(v.on_key(key(KeyCode::Left)));
        assert!(v.on_key(typed('\\')));
        assert!(v.on_key(typed('h')), "the root is the tab's key too");
        assert_eq!(v.dir.parent(), None);
    }

    #[test]
    fn enter_toggles_a_folder_and_opens_a_file_in_the_edit_view() {
        let d = tree(&[("one/a.txt", ""), ("b.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        // Rows: `..`, `▸ one`, `b.txt`. The cursor starts on `one`; `enter` on the folder toggles it open in place.
        assert!(v.on_key(key(KeyCode::Enter)));
        assert!(v.open.contains(&d.path().join("one")));
        read_here(&mut v);
        assert_eq!(v.len(), 4, "`..`, `one`, its child `a.txt`, and `b.txt`");
        // `l` toggles it closed again.
        assert!(v.on_key(typed('l')));
        assert!(!v.open.contains(&d.path().join("one")));
        read_here(&mut v);
        assert_eq!(v.len(), 3, "the child is hidden again");
        // `space` folds a folder too, and leaves a file to `enter`.
        assert!(v.on_key(typed(' ')));
        assert!(v.open.contains(&d.path().join("one")));
        // `enter` on the file still opens the edit pane.
        v.on_key(key(KeyCode::Down));
        v.on_key(key(KeyCode::Down));
        assert!(v.on_key(key(KeyCode::Enter)));
        assert_eq!(
            v.take_request(),
            Some(ViewRequest::OpenEditView {
                path: d.path().join("b.txt"),
                line: None
            })
        );
    }

    #[test]
    fn h_collapses_an_open_folder_before_it_goes_up() {
        let d = tree(&[("one/a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        // Rows: `..`, `one`. Open `one`, keep it selected, then `h` collapses it instead of going up.
        v.on_key(key(KeyCode::Down));
        assert!(v.on_key(key(KeyCode::Enter)));
        read_here(&mut v);
        assert!(v.open.contains(&d.path().join("one")));
        assert!(v.on_key(typed('h')));
        assert!(!v.open.contains(&d.path().join("one")));
        assert_eq!(
            v.dir,
            d.path(),
            "`h` stayed in place: the folder collapsed, it did not go up"
        );
        // Now the folder is closed, so `h` goes up to the parent.
        assert!(v.on_key(typed('h')));
        assert_ne!(v.dir, d.path());
    }

    #[test]
    fn the_name_search_filters_as_it_is_typed() {
        let d = tree(&[("alpha.txt", ""), ("beta.txt", ""), ("sub/x.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        assert!(v.on_key(typed('/')));
        assert_eq!(v.focus, Focus::Search);
        assert!(v.modal(), "the bar keeps every key, esc included");
        assert_eq!(v.len(), 4, "`..`, the folder and two files");
        for c in "BET".chars() {
            v.on_key(typed(c));
        }
        assert_eq!(v.len(), 2, "the `..` row and beta.txt");
        assert_eq!(v.mode, Mode::Name, "one word stays a name search");
        let buf = render(&mut v, 44, 8);
        assert!(screen(&buf).contains("name"), "{}", screen(&buf));
        // Esc keeps the bar's first word back in name mode and the second closes it.
        assert!(v.on_key(key(KeyCode::Esc)));
        assert_eq!(v.focus, Focus::None);
        assert_eq!(v.len(), 4, "closing the bar clears the filter");
    }

    #[test]
    fn a_second_word_flips_to_contents_and_esc_cancels_the_search() {
        let d = tree(&[("a.txt", "needs_approval\n")]);
        let mut v = view_at(d.path(), vec![]);
        v.on_key(typed('/'));
        for c in "needs content".chars() {
            v.on_key(typed(c));
        }
        assert_eq!(v.mode, Mode::Contents, "the second word searches inside");
        assert_eq!(v.term(), "needs");
        assert!(v.live.is_some(), "a search is running");
        let _keep = searching(&mut v, "needs", 4, vec![hit("a.txt", 1, "needs_approval")]);
        assert!(v.on_key(key(KeyCode::Esc)), "esc cancels a running search");
        assert!(v.live.is_none());
        assert_eq!(v.mode, Mode::Contents, "and stays in contents");
        assert!(v.on_key(key(KeyCode::Esc)), "esc again goes back to names");
        assert_eq!(v.mode, Mode::Name);
        assert_eq!(v.query.text, "needs", "keeping the first word");
        assert!(v.on_key(key(KeyCode::Esc)), "and the third closes the bar");
        assert_eq!(v.focus, Focus::None);
        assert_eq!(v.query.text, "");
    }

    #[test]
    fn a_contents_result_opens_its_file_at_the_matching_line() {
        let d = tree(&[("a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        let _keep = searching(
            &mut v,
            "hit",
            3,
            vec![hit("a.txt", 4, "a hit"), hit("b.txt", 42, "hit too")],
        );
        assert!(v.on_key(key(KeyCode::Down)));
        assert_eq!(v.hit_at, 1);
        assert!(v.on_key(key(KeyCode::Enter)));
        assert_eq!(
            v.take_request(),
            Some(ViewRequest::OpenEditView {
                path: d.path().join("b.txt"),
                line: Some(42)
            })
        );
    }

    #[test]
    fn the_empty_folder_keeps_its_row() {
        let d = tree(&[]);
        let mut v = view_at(d.path(), vec![]);
        assert_eq!(v.len(), 0, "no rows, and no `..` row either");
        assert!(v.is_empty());
        assert_eq!(v.meta(), "0 entries");
        let buf = render(&mut v, 44, 9);
        assert!(screen(&buf).contains("(empty folder)"), "{}", screen(&buf));
        assert!(!screen(&buf).contains(".."), "the state row is not the way up");
    }

    #[test]
    fn a_long_folder_windows_and_counts_the_visible_range() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..200 {
            fs::write(dir.path().join(format!("f{i:03}.txt")), "").expect("write");
        }
        let mut v = view_at(dir.path(), vec![]);
        v.selected = 120;
        let buf = render(&mut v, 44, 14);
        assert_eq!(v.window.start, 120 - 8, "the selection is revealed");
        // The `..` row is not an entry: the range and the total count the 200 files (the header says 200 entries).
        assert_eq!(v.window.counter_below(1), "112–120 / 200");
        assert!(screen(&buf).contains("112–120 / 200"), "{}", screen(&buf));
        let column: Vec<&str> = (3..12)
            .filter_map(|y| buf.cell((43, y)).map(ratatui::buffer::Cell::symbol))
            .collect();
        assert_eq!(column.iter().filter(|s| **s == "█").count(), 1, "one thumb: {column:?}");
        assert!(column.contains(&"░"), "and a track: {column:?}");
        assert!(v.on_key(typed('G')));
        assert_eq!(v.selected, 200);
        assert!(v.on_key(typed('g')));
        assert_eq!(v.selected, 0);
    }

    #[test]
    fn the_wheel_moves_one_row_and_the_sort_cycles_in_place() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            fs::write(dir.path().join(name), "x").expect("write");
        }
        let mut v = view_at(dir.path(), vec![]);
        render(&mut v, 44, 12);
        let area = Rect::new(0, 0, 44, 12);
        let wheel = |kind| MouseEvent {
            kind,
            column: 1,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown), area, Wheel::default()));
        assert_eq!(
            v.selected, 2,
            "one wheel event is one row: from the first file to the second, not three rows"
        );
        let rows = Wheel { lines: 1, rows: 3 };
        assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown), area, rows));
        assert_eq!(v.selected, 4, "the `panel.wheelRows` setting is the step");
        assert!(v.on_key(typed('s')));
        assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime);
        assert_eq!(v.rows.len(), 5, "the sort re-ordered, it did not re-read");
        assert!(v.on_key(typed('s')));
        assert!(v.on_key(typed('s')));
        assert_eq!(v.listing.sort_mode(), walk::Sort::Name);
    }

    #[test]
    fn a_click_selects_and_a_second_click_opens() {
        let d = tree(&[("one/a.txt", ""), ("b.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        render(&mut v, 44, 12);
        let area = Rect::new(0, 0, 44, 12);
        let at = |row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row,
            modifiers: KeyModifiers::NONE,
        };
        // Row 5 of the body is the third list row (`b.txt`): path, chips, rule, `..`, `▸ one/`, `b.txt`.
        assert!(v.on_mouse(at(5), area, Wheel::default()));
        assert_eq!(v.selected, 2);
        assert_eq!(v.take_request(), None);
        assert!(v.on_mouse(at(5), area, Wheel::default()));
        assert_eq!(
            v.take_request(),
            Some(ViewRequest::OpenEditView {
                path: d.path().join("b.txt"),
                line: None
            })
        );
    }

    #[test]
    fn a_click_on_a_contents_hit_selects_the_hit_that_is_drawn_there() {
        let d = tree(&[("a.txt", "hit\n"), ("b.txt", "hit\n")]);
        let mut v = view_at(d.path(), vec![]);
        let _tx = searching(
            &mut v,
            "hit",
            2,
            vec![hit("a.txt", 3, "hit one"), hit("b.txt", 9, "hit two")],
        );
        // The frame the click lands on: the path bar, the chips, the rule, then the search's own rows.
        render(&mut v, 44, 12);
        let area = Rect::new(0, 0, 44, 12);
        let at = |row| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row,
            modifiers: KeyModifiers::NONE,
        };
        // The two status rows above the hits select nothing.
        assert!(
            !v.on_mouse(at(3), area, Wheel::default()),
            "the counts row is not a hit"
        );
        assert!(!v.on_mouse(at(4), area, Wheel::default()), "nor the row under it");
        assert_eq!(v.hit_at, 0, "the selection did not move");

        // The first drawn hit is two rows under the status, and the row under it is its own line.
        assert!(v.on_mouse(at(5), area, Wheel::default()));
        assert_eq!(v.hit_at, 0, "the row the first hit is drawn on is the first hit");
        assert!(v.on_mouse(at(7), area, Wheel::default()));
        assert_eq!(v.hit_at, 1, "and the second one is the second");

        // Past the last hit there is nothing to select.
        assert!(
            !v.on_mouse(at(9), area, Wheel::default()),
            "an empty row under the hits is not a hit"
        );
        assert_eq!(v.hit_at, 1);

        // A second click on the row of the selected hit opens that hit's file at its line.
        assert!(v.on_mouse(at(7), area, Wheel::default()));
        assert_eq!(
            v.take_request(),
            Some(ViewRequest::OpenEditView {
                path: d.path().join("b.txt"),
                line: Some(9)
            })
        );
    }

    #[test]
    fn a_folder_read_is_sorted_again_only_when_the_sort_moved_meanwhile() {
        let d = tree(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
        // `a.txt` older than `b.txt`, so the mtime sort puts them in the order the name sort does not.
        let old = fs::OpenOptions::new()
            .write(true)
            .open(d.path().join("a.txt"))
            .expect("open");
        old.set_modified(SystemTime::now() - Duration::from_mins(1))
            .expect("set mtime");
        let mut v = view_at(d.path(), vec![]);
        let up = d.path().parent().is_some();
        let open = v.open.clone();
        let first = |v: &mut FilesView| row(&render(v, 44, 12), 4);
        assert!(first(&mut v).contains("a.txt"), "the name sort puts `a.txt` first");

        // The operator pressed `s` while the read was in flight: the read answered with the old order and the rows are
        // sorted to the mode the tab holds now.
        assert!(v.on_key(typed('s')));
        assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime);
        let stale = walk::read(d.path(), walk::Sort::Name, up, &open).expect("read");
        assert_eq!(
            stale.sort_mode(),
            walk::Sort::Name,
            "the read sorted with the mode it was given"
        );
        v.apply_listing(d.path().to_path_buf(), stale, None);
        assert_eq!(
            v.listing.sort_mode(),
            walk::Sort::Mtime,
            "the tab keeps the mode it shows"
        );
        assert!(first(&mut v).contains("b.txt"), "and the rows follow it");

        // A read of the mode in force is already in that order and replaces the rows as it is.
        let current = walk::read(d.path(), walk::Sort::Mtime, up, &open).expect("read");
        v.apply_listing(d.path().to_path_buf(), current, None);
        assert!(first(&mut v).contains("b.txt"));
        assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime);
    }

    #[test]
    fn slots_keep_the_bars_and_the_foot_and_give_the_list_up_first() {
        let tall = Slots::of(Rect::new(0, 0, 40, 14));
        assert_eq!((tall.path.y, tall.chips.y, tall.rule.y), (0, 1, 2));
        assert_eq!((tall.list.y, tall.list.height), (3, 9));
        assert_eq!((tall.foot[0].y, tall.foot[1].y), (12, 13));
        let short = Slots::of(Rect::new(0, 0, 40, 4));
        assert_eq!(short.list.height, 1);
        assert_eq!(short.foot[0].height, 0, "no hints without the rows for them");
        let tiny = Slots::of(Rect::new(0, 0, 40, 2));
        assert_eq!(tiny.chips.height, 1);
        assert_eq!(tiny.rule.height, 0);
        assert_eq!(tiny.list.height, 0);
    }

    #[test]
    fn fit_left_and_sanitize_keep_the_end_and_the_cursor() {
        assert_eq!(fit_left("abcdef", 6), "abcdef");
        assert_eq!(fit_left("abcdef", 4), "…def");
        assert_eq!(fit_left("abc", 0), "");
        assert_eq!(fit_left("ab中文", 4), "…文", "a wide character is never split");
        let (text, at) = sanitize("a\tb\u{7}c", 2);
        assert_eq!(text, "a    bc");
        assert_eq!(at, 5, "the cursor follows the tab it widened");
        let (text, at) = sanitize("abc", 9);
        assert_eq!((text.as_str(), at), ("abc", 3), "a cursor past the end clamps");
    }

    #[test]
    fn the_type_glyph_is_one_cell_and_the_name_starts_at_the_expected_column() {
        let d = tree(&[("main.rs", "fn main() {}\n")]);
        let mut v = view_at(d.path(), vec![]);
        let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);
        assert_eq!(rust.width(), 1, "the type glyph is exactly one cell");
        for cols in [44, 30] {
            let buf = render(&mut v, cols, 8);
            // The list starts at y=3; row 0 is `..`, row 1 is main.rs at y=4.
            let y = 4;
            // At depth 0 the name starts at column 4 (mark, space, glyph, space), never later.
            assert_eq!(
                buf.cell((4, y)).map(ratatui::buffer::Cell::symbol),
                Some("m"),
                "name at column 4 at {cols}"
            );
            assert_eq!(
                buf.cell((2, y)).map(ratatui::buffer::Cell::symbol),
                Some(rust),
                "type glyph at column 2 at {cols}"
            );
        }
    }

    #[test]
    fn a_deep_tree_stops_indenting_at_30_columns_rather_than_losing_the_name() {
        // Ten folders deep: two cells a level would be twenty, and the name would start at column 24 of 30.
        let deep: String = (0..10).fold(String::new(), |mut path, i| {
            path.push('d');
            path.push(char::from(b'0' + u8::try_from(i).expect("0..10")));
            path.push('/');
            path
        });
        let d = tree(&[(format!("{deep}leaf.rs").as_str(), "fn main() {}\n")]);
        let mut v = view_at(d.path(), vec![]);
        let mut folder = d.path().to_path_buf();
        for i in 0..10 {
            folder = folder.join(format!("d{i}"));
            v.open.insert(folder.clone());
        }
        read_here(&mut v);
        assert_eq!(v.len(), 12, "`..`, ten folders and the file: nothing is dropped");

        let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);

        // 44 columns: the indent is the full twenty cells (depth 10), the name starts at 24.
        let wide = render(&mut v, 44, 19);
        assert_eq!(wide.cell((22, 14)).map(ratatui::buffer::Cell::symbol), Some(rust));
        assert_eq!(wide.cell((24, 14)).map(ratatui::buffer::Cell::symbol), Some("l"));

        // 30 columns: the indent stops at 15 cells, so the glyph keeps its column and the name keeps ten.
        let narrow = render(&mut v, 30, 19);
        assert_eq!(
            narrow.cell((17, 14)).map(ratatui::buffer::Cell::symbol),
            Some(rust),
            "the type glyph is still drawn at the cap"
        );
        assert_eq!(narrow.cell((19, 14)).map(ratatui::buffer::Cell::symbol), Some("l"));
        assert!(row(&narrow, 14).contains("leaf.rs"), "{:?}", row(&narrow, 14));
        // The last folder is one level up, and at the cap it lines up with its child: the indent stopped growing.
        assert_eq!(
            narrow.cell((17, 13)).map(ratatui::buffer::Cell::symbol),
            Some(icons::folder_glyph(IconMode::Nerd, true)),
            "depth 9 and depth 10 share the capped indent"
        );
    }

    #[test]
    fn a_long_name_is_cut_from_the_left_and_the_type_glyph_and_git_letter_stay() {
        let d = tree(&[("a-very-long-file-name-that-does-not-fit.rs", "")]);
        let mut v = view_at(
            d.path(),
            vec![ch(
                "a-very-long-file-name-that-does-not-fit.rs",
                ChangeKind::Modified,
                Some(1),
                Some(1),
            )],
        );
        let buf = render(&mut v, 30, 8);
        let y = 4;
        let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);
        assert_eq!(
            buf.cell((2, y)).map(ratatui::buffer::Cell::symbol),
            Some(rust),
            "the type glyph is never dropped"
        );
        assert_eq!(
            buf.cell((29, y)).map(ratatui::buffer::Cell::symbol),
            Some("M"),
            "the git letter keeps its column"
        );
        // The name is cut from the left: it ends with the file name and starts with the ellipsis.
        assert_eq!(
            buf.cell((4, y)).map(ratatui::buffer::Cell::symbol),
            Some("…"),
            "cut from the left"
        );
    }

    #[test]
    fn a_narrow_row_gives_its_room_to_the_search_rather_than_printing_the_sort_over_it() {
        let d = tree(&[("a.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        // 21 columns is narrower than the 30 the tab promises, and still the row stays readable.
        let buf = render(&mut v, 21, 8);
        let chips = row(&buf, 1);
        assert!(chips.contains("search"), "{chips:?}");
        assert!(!chips.contains("sort"), "the sort label waits for room: {chips:?}");
        // At 30 columns both are there, the search before the sort.
        let buf = render(&mut v, 30, 8);
        let chips = row(&buf, 1);
        let (search, sort) = (
            chips.find("search").expect("the placeholder"),
            chips.find("sort").expect("the sort label"),
        );
        assert!(search < sort, "{chips:?}");
    }

    #[test]
    fn an_unknown_extension_gets_the_plain_file_glyph() {
        let d = tree(&[("mystery.zzz", "")]);
        let mut v = view_at(d.path(), vec![]);
        let buf = render(&mut v, 44, 8);
        assert_eq!(
            buf.cell((2, 4)).map(ratatui::buffer::Cell::symbol),
            Some(icons::glyph(icons::Kind::Plain, IconMode::Nerd)),
        );
    }

    #[test]
    fn a_folders_open_state_survives_a_reload_and_a_walk() {
        let d = tree(&[("src/a.txt", ""), ("docs/b.txt", "")]);
        let mut v = view_at(d.path(), vec![]);
        v.on_key(key(KeyCode::Down)); // `docs`
        v.on_key(key(KeyCode::Down)); // `src`
        assert!(v.on_key(key(KeyCode::Enter)));
        read_here(&mut v);
        assert_eq!(v.len(), 4, "`..`, `docs`, `src` and its child `a.txt`");
        assert!(v.open.contains(&d.path().join("src")));
        // `r` reloads the folder: the open set is the view's state and stays.
        assert!(v.on_key(typed('r')));
        read_here(&mut v);
        assert_eq!(v.len(), 4, "the reload kept `src` open");
        assert!(v.open.contains(&d.path().join("src")));
        // Walk out and back: the open set survives the walk, not just the listing.
        v.go(d.path().join("docs"));
        read_here(&mut v);
        assert_eq!(v.len(), 2, "`..`, `b.txt`");
        v.go(d.path());
        read_here(&mut v);
        assert_eq!(v.len(), 4, "`src` is still open after walking out and back");
        assert!(v.open.contains(&d.path().join("src")));
    }

    #[test]
    fn snapshot_the_tree_at_44_and_30_columns() {
        let d = tree(&[
            ("src/main.rs", "fn main() {}\n"),
            ("src/lib.go", "package main\n"),
            ("src/app.ts", "export {}\n"),
            ("src/button.jsx", "export default () => <button/>;\n"),
            ("src/script.py", "print('hi')\n"),
            ("docs/README.md", "# readme\n"),
            ("Cargo.toml", "[package]\n"),
            ("config.yaml", "a: 1\n"),
            ("Dockerfile", "FROM scratch\n"),
            ("schema.sql", "SELECT 1;\n"),
            ("photo.png", ""),
            ("LICENSE", "MIT\n"),
        ]);
        let mut v = view_at(d.path(), vec![ch("Cargo.toml", ChangeKind::Modified, Some(2), Some(2))]);
        v.open.insert(d.path().join("src"));
        read_here(&mut v);
        v.selected = v.listing.row_of(&d.path().join("Cargo.toml")).expect("Cargo.toml");
        freeze(&mut v, "/work/spidair-dev");
        insta::assert_snapshot!("files_tree_44", screen(&render(&mut v, 44, 19)));
        insta::assert_snapshot!("files_tree_30", screen(&render(&mut v, 30, 19)));
    }

    #[test]
    fn snapshot_a_folder_with_marks_at_56_columns() {
        let d = tree(&[
            ("crates/spidair-tui/src/panel/side/files.rs", ""),
            ("crates/spidair-tui/src/panel/git/mod.rs", ""),
            ("themes/spidair-minimal.json", ""),
            ("Cargo.toml", ""),
            ("README.md", ""),
        ]);
        let mut v = view_at(
            d.path(),
            vec![
                ch(
                    "crates/spidair-tui/src/panel/side/files.rs",
                    ChangeKind::Modified,
                    Some(12),
                    Some(3),
                ),
                ch(
                    "crates/spidair-tui/src/panel/git/mod.rs",
                    ChangeKind::Added,
                    Some(86),
                    None,
                ),
                ch("themes/spidair-minimal.json", ChangeKind::Modified, Some(2), Some(2)),
                ch("Cargo.toml", ChangeKind::Modified, Some(2), Some(2)),
            ],
        );
        // The selected row is the marked file at the top of the folder: a mark, its counts and the selection.
        v.selected = 4;
        freeze(&mut v, "/work/spidair-dev/engine");
        insta::assert_snapshot!("files_marks_56", screen(&render(&mut v, 56, 12)));
    }

    #[test]
    fn snapshot_an_empty_folder_at_40_columns() {
        let d = tree(&[]);
        let mut v = view_at(d.path(), vec![]);
        freeze(&mut v, "/work/spidair-dev/engine/empty");
        insta::assert_snapshot!("files_empty_40", screen(&render(&mut v, 40, 9)));
    }

    #[test]
    fn snapshot_a_contents_search_at_56_columns() {
        let d = tree(&[]);
        let mut v = view_at(d.path(), vec![]);
        let _keep = searching(
            &mut v,
            "needs_approval",
            312,
            vec![
                hit(
                    "src/app/approval.rs",
                    118,
                    "pub fn needs_approval(call: &ToolCall) -> bool {",
                ),
                hit(
                    "src/app/approval.rs",
                    204,
                    "if needs_approval(call) && !self.allow_all {",
                ),
                hit("src/panel/git/act.rs", 61, "// push is a write gate on needs_approval"),
            ],
        );
        freeze(&mut v, "/work/spidair-dev/engine");
        insta::assert_snapshot!("files_contents_56", screen(&render(&mut v, 56, 15)));
    }
}
