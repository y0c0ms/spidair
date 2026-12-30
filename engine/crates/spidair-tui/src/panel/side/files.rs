//! The Files tab of the side panel: a browser of the session's project, with the changed paths still marked.
//!
//! Body, top to bottom: the **roots row** (the folders the tab jumps to, numbered `1`–`9` in the order they are drawn,
//! with a `…` button for the ones that do not fit and `+ pin` for the folder shown,
//! `− unpin` when it is pinned), the **breadcrumb** (every folder of the path is a button, starting at the view root when
//! there is one; `ctrl+l` turns it into a typed path), the **search field** (always there, with the `Names` and `Contents`
//! buttons), the **filters** row (`changed only`, the sort), a rule, the **list**, the act row (`↵ open`,
//! `@ attach`) and two hint rows at the foot.
//!
//! The list shows the folder, unless the search field holds a query: then it shows the matches in the folder shown and
//! everything below it (`Names`: fuzzy over every path, see [`names`]; `Contents`: the lines that contain the query, see
//! [`crate::panel::files::search`]). The roots row, the breadcrumb and the search field are the same whatever the list
//! shows.
//!
//! A row is `mark · glyph · name` — a folder as `▸ name/`, a file by its name, and a file the session changed with its
//! git letter at the right edge. The marks are [`crate::panel::changes`]'s, unchanged.
//!
//! Keys (list focused): `↑`/`↓` or `k`/`j` move, `g`/`G` go to the ends, `PageUp`/`PageDown` by a window, `Enter`/`l`/`→`
//! go into a folder or open the file in the edit view (`←`, `h` and `Backspace` go up), `e` opens the file as `Enter`
//! does, `@` attaches the file to the prompt as `@path`, `[`/`]` walk the folder history, `/` or `ctrl+p` (from anywhere)
//! focus the search field, `1`–`9` open a root, `+` pins the folder shown, `x` unpins it (or the selected
//! folder, or the root the view is in), `alt+←`/`alt+→` move a pinned root, `c` shows the changed paths only, `s` cycles the sort, `r` reads everything again,
//! `ctrl+l` types a path, `~` is home, `\` the filesystem root, `.` the session folder (and clears the view root).
//! `shift+enter` (`alt+enter` in a terminal that sends plain Enter for Shift+Enter) on a folder makes it the **view
//! root**: the view goes to it, the breadcrumb starts at it, and the roots row lists it (not as a pin) and lights it.
//! `enter` on a folder still opens it in the tree. `alt+p` pins the folder shown from anywhere in the tab, the search field
//! included. The wheel scrolls 3 rows.
//!
//! While the search field has the focus it has every key: typed text is the query, `tab` flips `Names`/`Contents`,
//! the arrows move through the results, `enter` opens the selected one (a result still on its way — the walk of the folder
//! or the streamed search has not found one — is opened when it arrives; `shift+enter` makes a folder the view root),
//! `esc` gives the keys back and stops the walk (the query and what was found stay). `alt+p` pins the folder shown; `+` is
//! text there. A paste fills the query; a line end at its end opens the selected result, so a Windows console that reads a
//! typed line and its Enter as one paste does what the keys do.
//!
//! **Nothing here blocks the draw.** The folder read ([`crate::panel::files::walk::read`]), the walk of a name search
//! ([`crate::panel::files::index::Walk`]) and every contents search run on threads and come back over channels the view
//! owns; [`SideView::render`] and [`SideView::on_key`] drain them first.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;

use self::folders::There;
use super::icons::ViewIcon;
use super::{Badge, RenderCtx, SideView, ViewRequest};
use crate::panel::changes::{self, Baseline, Change};
use crate::panel::changes_local::EditBaselines;
use crate::panel::files::bars::Hits;
use crate::panel::files::render::{Edit, Marks, Slots, home_dir, short_path};
use crate::panel::files::{fuzzy, index, search, walk};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::settings::SaveKey;

pub(crate) mod folders;
mod keys;
mod mouse;
mod names;
mod path;
mod query;
mod reveal;
pub mod roots;

/// Messages one pump takes before it gives the frame back (the channels are the workers' to fill).
const DRAIN_MAX: usize = 256;
/// How often an undrawn view looks for a folder read in flight (see [`FilesView::next_deadline`]).
const LOADING_POLL: Duration = Duration::from_millis(100);
/// How often a shown view looks for the listing of a folder that does not answer.
const SILENT_POLL: Duration = Duration::from_secs(1);
/// A folder read that answers sooner says nothing: its sign would only flash.
const SIGN_AFTER: Duration = Duration::from_millis(150);
/// How soon a view with paths left to match looks at the next ones: at once, with room for a key in between.
const RANKING_POLL: Duration = Duration::from_millis(1);
/// How long the view may stay hidden before the paths of its name search are dropped: they are the largest thing the view keeps,
/// and the next search reads the folder again (see [`FilesView::tick`]).
const INDEX_HIDDEN_TTL: Duration = Duration::from_mins(10);

/// Where the changed files come from: git (the session's baseline of the repository) or, outside a repository, the
/// content the edit and write calls replaced (see `changes_local`).
enum Source {
    /// The session just started: git is asked for the baseline on a thread (see [`FilesView::starting`]). The edit
    /// baselines are the ones of a folder that turns out to be outside any repository.
    Starting(Receiver<Start>, EditBaselines),
    Git(Arc<Baseline>),
    Local(EditBaselines),
}

/// What git says of the session's folder at the start.
#[derive(Default)]
struct Start {
    /// The files changed already; `None` outside a repository.
    baseline: Option<Baseline>,
    worktrees: Vec<PathBuf>,
}

/// The scans of the repository for the session's changes. Each runs three git commands and reads every changed file, so it
/// runs on a thread: the screen and the keys do not wait for it.
struct Scans {
    tx: Sender<Result<Vec<Change>, String>>,
    rx: Receiver<Result<Vec<Change>, String>>,
    running: bool,
    /// Something changed while a scan ran, or before the baseline was known: one more scan follows.
    again: bool,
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

/// Which field has the keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Focus {
    /// No field: the list has them.
    None,
    /// The path field (`ctrl+l`).
    Path,
    /// The search field.
    Search,
}

/// What the search field matches in the folder shown and below it: the names and paths, or the lines inside the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Paths, fuzzily, as they are typed (see [`names`]).
    Name,
    /// Lines inside the files: the streaming search.
    Contents,
}

/// A list of roots the row could not show, or the worktrees, which the list then holds in place of the folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Menu {
    /// The worktrees of the repository.
    Worktrees,
    /// The roots that did not fit the roots row.
    Overflow,
}

/// What the list shows, decided from the menu, the query and the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Showing {
    /// The folder's entries.
    Tree,
    /// A menu of roots.
    Menu,
    /// The paths the query matches.
    Names,
    /// The lines the query matches.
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

impl Default for Scans {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            running: false,
            again: false,
        }
    }
}

/// The Files view. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags: follow the selection, changed only, a folder read in flight, a stopped search, an Enter waiting for the search's results"
)]
pub struct FilesView {
    /// The session's folder: what the git scan reads, and what a typed relative path is relative to.
    session: PathBuf,
    /// The project: the repository the session folder sits in, else the session folder. The change paths are relative
    /// to it.
    pub(crate) root: PathBuf,
    source: Source,
    scans: Scans,
    /// The change list changed since the app last asked (see [`FilesView::take_moved`]).
    moved: bool,
    pub(crate) changes: Vec<Change>,
    /// The changed paths by their relative path, to the index of the change: the search's filter and its marks.
    pub(crate) changed: HashMap<String, usize>,
    /// The folder shown and the listing last read from it.
    pub(crate) dir: PathBuf,
    pub(crate) listing: walk::Listing,
    /// The folders the tree has expanded (absolute paths): the open set survives a reload and a walk out and back.
    pub(crate) open: HashSet<PathBuf>,
    /// The icon set of the glyphs (the app's icon mode).
    pub(crate) icons: IconMode,
    /// The tree's rows (indices into the listing), after the changed-only filter.
    pub(crate) rows: Vec<usize>,
    pub(crate) marks: Marks,
    /// The selection and the first visible row; `follow` reveals the selection at the next render.
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
    pub(crate) follow: bool,
    /// An `Enter` on the search results while they were still on their way (see [`FilesView::open`]).
    pub(crate) open_pending: bool,
    /// The window of the last render, and how many rows it showed.
    pub(crate) window: walk::Window,
    pub(crate) page: usize,
    /// The body's row layout of the last render (the mouse maps into it).
    pub(crate) slots: Slots,
    /// The click map of the bars the last render drew.
    pub(crate) bars: Hits,
    /// The clock of the last frame, and the view's creation: what the spinners count from.
    clock: Instant,
    pub(crate) epoch: Instant,
    pub(crate) focus: Focus,
    /// The path field's text, and the search field's.
    pub(crate) edit: Edit,
    /// A `Tab` whose folder had not answered yet: the path field as it was then (text and cursor). It completes when the
    /// answer comes, unless the field was changed meanwhile.
    tab_waits: Option<(String, usize)>,
    pub(crate) query: Edit,
    pub(crate) mode: Mode,
    /// Whether the list shows the changed paths only.
    pub(crate) changed_only: bool,
    /// The paths below the folder searched, the matches of the query among them, best first, and how far the query got
    /// through them (see [`names`]).
    pub(crate) index: index::Index,
    pub(crate) found: Vec<fuzzy::Found>,
    ranking: fuzzy::Ranking,
    /// The walk that is reading the paths, and where it puts them while old ones are still in use.
    pub(crate) walk: Option<index::Walk>,
    refresh: Option<index::Index>,
    /// The paths of the folders searched before this one, the oldest first.
    kept: Vec<Arc<index::Index>>,
    /// `esc` stopped the walk before its end: the matches are the ones found until then.
    pub(crate) search_stopped: bool,
    /// When the view was last seen hidden, while it is hidden (see [`INDEX_HIDDEN_TTL`]).
    hidden_since: Option<Instant>,
    /// The contents search's rows and its own selection.
    pub(crate) hits: Vec<search::Hit>,
    pub(crate) hit_at: usize,
    pub(crate) hit_scroll: usize,
    pub(crate) live: Option<search::Running>,
    /// The folders visited, and where in them the browser is.
    history: Vec<PathBuf>,
    at: usize,
    /// Why the last search failed, or the typed path is not one, shown in the body.
    pub(crate) error: Option<String>,
    /// Why the last read of the folder shown failed: drawn in place of its rows for as long as it is the last read.
    pub(crate) read_error: Option<String>,
    /// The folder reads' channel and the ticket of the last one asked for.
    rx: Receiver<Read>,
    tx: Sender<Read>,
    list_gen: u64,
    /// The last ticket given out. Going back to a folder makes the ticket of its older read the wanted one again, so the next ticket
    /// cannot be counted from [`FilesView::list_gen`]: it would be one that another read still has.
    tickets: u64,
    /// A folder read is in flight, since when, and whether the frame that says so was asked for.
    loading: bool,
    /// The folders a read is in flight for, with its ticket.
    reading: HashMap<PathBuf, u64>,
    /// The folder shown is read again when the read in flight is in.
    read_again: bool,
    loading_since: Instant,
    sign_due: bool,
    /// The same for the frame that says the folder does not answer (see [`FilesView::does_not_answer`]).
    silence_due: bool,
    /// The path to select once its row is there (see [`FilesView::reveal`]).
    wanted: Option<PathBuf>,
    /// The row of the last left press, which selected it: a second press on the same row opens it.
    pressed: Option<usize>,
    /// The paths of the edit and write calls in flight, by call id, until each call ends.
    edits: HashMap<String, PathBuf>,
    /// What the last key press asked the app to do (opening the edit view), taken once.
    request: Option<ViewRequest>,
    /// The roots, in the order the row draws them, and the buttons they make.
    pub(crate) roots: Vec<roots::Root>,
    /// Which of them are there, asked off the screen's thread.
    folders: folders::Folders,
    pub(crate) items: Vec<roots::Item>,
    /// How many of the buttons the last frame drew (the rest are in the `…` menu).
    pub(crate) visible_items: usize,
    /// The root the view is in: the last one chosen, which the row lights.
    pub(crate) lit: Option<PathBuf>,
    /// The folder Shift+Enter made the view root: the breadcrumb starts at it.
    pub(crate) view_root: Option<PathBuf>,
    /// The pinned folders, in the order the settings hold them.
    pins: Vec<PathBuf>,
    /// The last `+` or `alt+p` press found the folder shown pinned already: the foot says so until the next key
    /// or click.
    pub(crate) already_pinned: bool,
    /// The home folder: the roots row's `home` button and the breadcrumb's `~`.
    pub(crate) home: Option<PathBuf>,
    filesystem: Vec<PathBuf>,
    /// The drives being probed (Windows): the filesystem roots arrive here when every drive has answered.
    drives: Option<Receiver<Vec<PathBuf>>>,
    worktrees: Vec<PathBuf>,
    extensions: Vec<roots::ExtensionRoot>,
    /// The menu the list shows instead of the folder, while one is open.
    pub(crate) menu: Option<Menu>,
    /// The selection and the first row of the list under the open menu: `esc` puts them back.
    under_menu: (usize, usize),
    /// The search field was opened from the prompt (see [`FilesView::focus_search_from_prompt`]): its `esc` gives the
    /// keys back there, not to the list.
    search_from_prompt: bool,
}

impl FilesView {
    /// A Files view browsing from `session`, marking the changes made there since `baseline`. The folder is read on a
    /// thread of its own, so this returns before the rows arrive.
    #[must_use]
    pub fn new(session: PathBuf, baseline: Baseline) -> Self {
        Self::with(session, Source::Git(Arc::new(baseline)))
    }

    /// A Files view for a session that starts in `session`: the files changed already are not its changes. Git is asked for
    /// them on a thread, and the folder is listed meanwhile. Outside a repository the view marks what edit and write calls
    /// change, from `baselines` (see [`FilesView::local`]).
    #[must_use]
    pub fn starting(session: PathBuf, baselines: EditBaselines) -> Self {
        let (tx, rx) = channel();
        let (folder, root) = (session.clone(), repo_root(&session));
        std::thread::spawn(move || {
            let start = Start {
                baseline: changes::capture(&folder).ok(),
                worktrees: roots::worktrees(&root),
            };
            tx.send(start).ok();
        });
        Self::with(session, Source::Starting(rx, baselines))
    }

    /// A Files view browsing from `cwd`, marking the files edit and write calls change there — a folder outside any
    /// git repository.
    #[must_use]
    pub fn local(cwd: PathBuf, baselines: EditBaselines) -> Self {
        Self::with(cwd, Source::Local(baselines))
    }

    /// The view of `source`, starting in `session`.
    fn with(session: PathBuf, source: Source) -> Self {
        let root = match source {
            Source::Local(_) => session.clone(),
            Source::Git(_) | Source::Starting(..) => repo_root(&session),
        };
        let mut view = Self::blank(session, source, root);
        view.history.push(view.dir.clone());
        view.rebuild_roots();
        view.reload();
        view
    }

    /// The view with no rows yet, browsing `session` of the project `root`.
    #[expect(clippy::too_many_lines, reason = "one line for each field of the view's state")]
    fn blank(session: PathBuf, source: Source, root: PathBuf) -> Self {
        let (tx, rx) = channel();
        // The placeholder of the side panel (no session folder yet) reads no drives: nothing draws its roots, and a
        // probe would wake the app while it sits idle (the app's idle-frame tests).
        let drives = if session.as_os_str().is_empty() {
            None
        } else {
            roots::probe_drives()
        };
        // A start learns them from git with its baseline.
        let starting = matches!(source, Source::Starting(..));
        let worktrees = if starting { Vec::new() } else { roots::worktrees(&root) };
        Self {
            worktrees,
            root,
            dir: session.clone(),
            lit: Some(session.clone()),
            view_root: None,
            session,
            source,
            scans: Scans::default(),
            moved: false,
            changes: Vec::new(),
            changed: HashMap::new(),
            listing: walk::Listing::default(),
            open: HashSet::new(),
            icons: IconMode::Unicode,
            rows: Vec::new(),
            marks: Marks::default(),
            selected: 0,
            scroll: 0,
            follow: true,
            open_pending: false,
            window: walk::Window::of(0, 1, 0),
            page: 1,
            slots: Slots::default(),
            bars: Hits::default(),
            clock: Instant::now(),
            epoch: Instant::now(),
            focus: Focus::None,
            edit: Edit::default(),
            tab_waits: None,
            query: Edit::default(),
            mode: Mode::Name,
            changed_only: false,
            index: index::Index::default(),
            found: Vec::new(),
            ranking: fuzzy::Ranking::default(),
            walk: None,
            refresh: None,
            kept: Vec::new(),
            search_stopped: false,
            hidden_since: None,
            hits: Vec::new(),
            hit_at: 0,
            hit_scroll: 0,
            live: None,
            history: Vec::new(),
            at: 0,
            error: None,
            read_error: None,
            rx,
            tx,
            list_gen: 0,
            tickets: 0,
            loading: false,
            reading: HashMap::new(),
            read_again: false,
            loading_since: Instant::now(),
            sign_due: false,
            silence_due: false,
            wanted: None,
            pressed: None,
            edits: HashMap::new(),
            request: None,
            roots: Vec::new(),
            folders: folders::Folders::default(),
            items: Vec::new(),
            visible_items: 0,
            pins: Vec::new(),
            already_pinned: false,
            home: home_dir(),
            filesystem: roots::filesystem(),
            drives,
            extensions: Vec::new(),
            menu: None,
            under_menu: (0, 0),
            search_from_prompt: false,
        }
    }

    /// The folder the paths of [`FilesView::changes`] are relative to: the repository's top, or the session's folder
    /// outside a repository.
    #[must_use]
    pub fn changes_root(&self) -> &Path {
        &self.root
    }

    /// The recorded contents the change list is made from, outside a repository.
    pub(crate) fn local_baselines(&self) -> Option<&EditBaselines> {
        match &self.source {
            Source::Local(baselines) => Some(baselines),
            Source::Git(_) | Source::Starting(..) => None,
        }
    }

    /// Whether the view marks edit and write calls only (no git repository).
    #[must_use]
    pub fn is_local(&self) -> bool {
        matches!(self.source, Source::Local(_))
    }

    /// `ctrl+p` from the prompt: the search field takes the keys, and its `esc` gives them back to the prompt (the
    /// operator's focus, not the list's). See [`FilesView::focus_search`].
    pub fn focus_search_from_prompt(&mut self) {
        self.focus_search();
        self.search_from_prompt = true;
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
        if let Source::Local(own) | Source::Starting(_, own) = &mut self.source {
            *own = baselines;
        }
    }

    /// The pinned folders, in the order the settings hold them.
    #[must_use]
    pub fn pins(&self) -> &[PathBuf] {
        &self.pins
    }

    /// The pinned folder the `− unpin` button and `x` unpin: the folder shown when it is pinned, else the folder selected in
    /// the tree when that one is. `None` when neither is, and the button is `+ pin`.
    pub(crate) fn unpins(&self) -> Option<PathBuf> {
        if self.pins.contains(&self.dir) {
            return Some(self.dir.clone());
        }
        match (self.showing(), self.pick()) {
            (Showing::Tree, Some(Pick::Dir(path))) if self.pins.contains(&path) => Some(path),
            _ => None,
        }
    }

    /// Replaces the pinned folders (the settings' `files.pins` at start, and the pins of the session before a switch).
    pub fn set_pins(&mut self, pins: Vec<PathBuf>) {
        self.pins = pins;
        self.rebuild_roots();
    }

    /// Replaces the roots extensions added (the plug buttons of the roots row).
    pub fn set_extension_roots(&mut self, extensions: Vec<roots::ExtensionRoot>) {
        self.extensions = extensions;
        self.rebuild_roots();
    }

    /// Replaces the change list, and so the marks. The selection stays on the same child when it is still listed.
    pub fn set_changes(&mut self, changes: Vec<Change>) {
        let keep = self.selected_path();
        self.changed = changes
            .iter()
            .enumerate()
            .map(|(at, change)| (change.path.clone(), at))
            .collect();
        self.changes = changes;
        self.rebuild_marks();
        if self.changed_only {
            self.refind();
        }
        self.refilter();
        self.reselect(keep);
    }

    /// Scans for the session's changes again and reads the shown folder again. A repository is scanned on a thread; the
    /// list follows when the scan has answered (see [`FilesView::take_moved`]). A scan that fails keeps the list.
    pub fn refresh(&mut self) {
        self.rescan();
        self.reload();
    }

    /// [`FilesView::refresh`] that waits for git: for the one key that needs the list now (opening the edit view).
    pub fn refresh_now(&mut self) {
        self.settle();
        self.refresh();
        self.settle();
    }

    /// Waits until git has answered the start and every scan asked for.
    pub fn settle(&mut self) {
        while self.is_scanning() {
            if let Source::Starting(rx, _) = &self.source {
                // A thread that died without an answer leaves a view with no baseline: a folder outside git.
                let start = rx.recv().unwrap_or_default();
                self.started(start);
            } else if self.scans.running {
                let scan = self.scans.rx.recv();
                self.scanned(scan.unwrap_or_else(|e| Err(e.to_string())));
            }
            self.scan_again();
        }
    }

    /// Whether git was asked for something it has not answered yet.
    #[must_use]
    pub fn is_scanning(&self) -> bool {
        self.scans.running || self.scans.again || matches!(self.source, Source::Starting(..))
    }

    /// Whether the change list changed since the last call: the app marks the tab then.
    pub fn take_moved(&mut self) -> bool {
        std::mem::take(&mut self.moved)
    }

    /// Starts a scan of the repository; a view of edit and write calls is read at once (it holds what it compares with).
    fn rescan(&mut self) {
        let baseline = match &self.source {
            Source::Starting(..) => {
                self.scans.again = true;
                return;
            }
            Source::Local(baselines) => {
                let next = baselines.scan(&self.session);
                self.scans.again = false;
                self.moved |= self.take_scan(next);
                return;
            }
            Source::Git(baseline) => Arc::clone(baseline),
        };
        if self.scans.running {
            self.scans.again = true;
            return;
        }
        self.scans.running = true;
        self.scans.again = false;
        let (session, tx) = (self.session.clone(), self.scans.tx.clone());
        std::thread::spawn(move || tx.send(changes::scan(&session, &baseline)));
    }

    /// The change list a scan found; true when it is another one.
    fn take_scan(&mut self, next: Vec<Change>) -> bool {
        let changed = next != self.changes;
        if changed {
            self.set_changes(next);
        }
        changed
    }

    /// Takes the start's answer and the scan's when they are there. True when what the view shows changed.
    fn pump_scans(&mut self) -> bool {
        let mut changed = false;
        if let Source::Starting(rx, _) = &self.source
            && let Ok(start) = rx.try_recv()
        {
            self.started(start);
            changed = true;
        }
        if let Ok(scan) = self.scans.rx.try_recv() {
            changed |= self.scanned(scan);
        }
        self.scan_again();
        changed
    }

    /// A scan has ended; one that failed keeps the list. True when the list changed.
    fn scanned(&mut self, scan: Result<Vec<Change>, String>) -> bool {
        self.scans.running = false;
        let changed = scan.is_ok_and(|next| self.take_scan(next));
        self.moved |= changed;
        changed
    }

    /// Starts the scan that was asked for while git was busy.
    fn scan_again(&mut self) {
        if self.scans.again && !self.scans.running && !matches!(self.source, Source::Starting(..)) {
            self.rescan();
        }
    }

    /// Git answered the start: the view is the repository's, or that of a folder outside any.
    fn started(&mut self, start: Start) {
        let Source::Starting(_, baselines) = &self.source else {
            return;
        };
        self.source = if let Some(baseline) = start.baseline {
            Source::Git(Arc::new(baseline))
        } else {
            self.root.clone_from(&self.session);
            Source::Local(baselines.clone())
        };
        self.worktrees = start.worktrees;
        self.rebuild_roots();
        self.rebuild_marks();
    }

    /// A tool call started. An `edit` or `write` call's `path` is kept until the call ends, because the end does not
    /// carry the arguments; other tools are not kept.
    pub fn tool_started(&mut self, call_id: &str, tool_name: &str, args: &Value) {
        if !matches!(tool_name, "edit" | "write") {
            return;
        }
        if let Some(path) = args.get("path").and_then(Value::as_str) {
            if let Source::Local(baselines) | Source::Starting(_, baselines) = &self.source {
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

    /// A tool call that can write files ended (an edit, a write, a command): the changes are scanned again, so the counts
    /// and the marks follow, and the shown folder is read again (a file may be new or gone).
    pub fn files_written(&mut self) {
        self.refresh();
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

    /// How many rows the list draws now (the tree's rows, the matches, or the lines of a contents search).
    #[must_use]
    pub fn len(&self) -> usize {
        self.seen()
    }

    /// Whether the list has no row to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seen() == 0
    }

    /// Whether a read of the shown folder is in flight.
    pub(crate) fn is_reading(&self) -> bool {
        self.loading
    }

    /// Whether that read has taken long enough to say so (see [`SIGN_AFTER`]).
    pub(crate) fn reads_slowly(&self) -> bool {
        self.loading && self.clock.saturating_duration_since(self.loading_since) >= SIGN_AFTER
    }

    /// Whether that read has taken so long that the folder is probably not reachable (see [`folders::LIMIT`]).
    pub(crate) fn does_not_answer(&self) -> bool {
        self.loading && self.clock.saturating_duration_since(self.loading_since) >= folders::LIMIT
    }

    /// Reads the shown folder again on a thread. The answer is dropped when a newer read started in the meantime.
    fn reload(&mut self) {
        if self.dir.as_os_str().is_empty() {
            self.listing = walk::Listing::default();
            self.rebuild_marks();
            self.refilter();
            return;
        }
        // One read at a time per folder: on a share that does not answer, every run's end started another thread that
        // could never end. The one in flight is taken, and the folder is read once more after it.
        if let Some(&ticket) = self.reading.get(&self.dir) {
            self.list_gen = ticket;
            self.read_again = true;
            return;
        }
        self.list_gen = self.new_ticket();
        // A read that replaces one still in flight is the same wait to the eye.
        if !self.loading {
            self.loading_since = Instant::now();
            self.sign_due = true;
            self.silence_due = true;
        }
        self.loading = true;
        let ticket = self.list_gen;
        self.reading.insert(self.dir.clone(), ticket);
        let dir = self.dir.clone();
        let tx = self.tx.clone();
        let sort = self.listing.sort_mode();
        let up = self.dir.parent().is_some();
        let open = self.open.clone();
        std::thread::spawn(move || {
            let (listing, error) = match walk::read(&dir, sort, up, &open) {
                Ok(listing) => (listing, None),
                Err(_) if dir.is_file() => (walk::Listing::default(), None),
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

    /// A ticket that no other folder read has.
    fn new_ticket(&mut self) -> u64 {
        self.tickets += 1;
        self.tickets
    }

    /// Shows `dir`: the start of a visit, so the selection goes and the folder is read on a thread.
    fn show(&mut self, dir: PathBuf) {
        self.dir = dir;
        self.selected = 0;
        self.scroll = 0;
        self.follow = true;
        self.open_pending = false;
        self.error = None;
        self.read_error = None;
        self.wanted = None;
        self.focus = Focus::None;
        self.menu = None;
        self.rows.clear();
        self.marks = Marks::default();
        self.reload();
    }

    /// Goes to the folder `path`, adding it to the history. A query is cleared, as it is when a folder is opened from its
    /// matches: they stood in place of the folder, and the breadcrumb was all that moved. False when it is not a folder
    /// (nothing moves then). One that does not answer at once is gone to: the list says that it is being read.
    pub fn go(&mut self, path: impl Into<PathBuf>) -> bool {
        let path = path.into();
        if self.folders.look(&path) == There::No {
            return false;
        }
        self.close_menu();
        self.clear_query();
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
        self.clear_query();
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
        self.clear_query();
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

    /// The row selected in the tree. None while the list shows a menu or a search's results: the selection is a row of
    /// theirs then, and the tree's row of that number is one the operator does not see.
    fn selected_row(&self) -> Option<walk::Row<'_>> {
        if self.showing() != Showing::Tree {
            return None;
        }
        self.listing.row(self.row_at(self.selected)?)
    }

    /// The path of the selected child, when the selection is on one.
    fn selected_path(&self) -> Option<PathBuf> {
        match self.selected_row()? {
            walk::Row::Entry(entry) => Some(entry.path.clone()),
            walk::Row::Up => None,
        }
    }

    /// What the list shows now: the menu while one is open, the query's matches or lines when there is a query, else
    /// the folder.
    pub(crate) fn showing(&self) -> Showing {
        if self.menu.is_some() {
            Showing::Menu
        } else if self.query.text.trim().is_empty() {
            Showing::Tree
        } else if self.mode == Mode::Contents {
            Showing::Contents
        } else {
            Showing::Names
        }
    }

    /// The tree's rows: every row of the folder, or with `changed only` the ones that carry a change (the way up stays).
    /// The selection is clamped to the tree's rows only while the tree shows: the search results' selection is theirs.
    fn refilter(&mut self) {
        let all = self.listing.matching("");
        self.rows = if self.changed_only {
            all.into_iter().filter(|&row| self.is_marked(row)).collect()
        } else {
            all
        };
        if self.showing() == Showing::Tree {
            self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        }
        self.follow = true;
    }

    /// Whether the tree row `row` carries a change: a file the session changed, or a folder holding one.
    fn is_marked(&self, row: usize) -> bool {
        match self.listing.row(row) {
            Some(walk::Row::Entry(entry)) if entry.dir => self.marks.dirs.contains(&entry.path),
            Some(walk::Row::Entry(entry)) => self.marks.files.contains_key(&entry.path),
            _ => true,
        }
    }

    /// Empties the search field and drops its results, so the list shows the folder.
    fn clear_query(&mut self) {
        if self.query.text.is_empty() {
            return;
        }
        self.query = Edit::default();
        self.live = None;
        self.open_pending = false;
        self.hits.clear();
        self.refind();
        self.selected = 0;
        self.scroll = 0;
        self.follow = true;
    }

    /// Cycles the sort in place: the rows are re-ordered, the disk is not read again.
    fn cycle_sort(&mut self) {
        let keep = self.selected_path();
        self.listing.sort(self.listing.sort_mode().next());
        self.refilter();
        self.reselect(keep);
    }

    /// Puts the selection back on `path` after the rows were re-ordered or re-read. Nothing while a menu or a search's
    /// results show: the selection is theirs.
    fn reselect(&mut self, path: Option<PathBuf>) {
        if self.showing() != Showing::Tree {
            return;
        }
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
        self.showing() == Showing::Contents
    }

    /// How many rows the body can move over: the menu's roots, the matches, the hits of a contents search, or the
    /// folder's rows.
    pub(crate) fn seen(&self) -> usize {
        match self.showing() {
            Showing::Tree => self.rows.len(),
            Showing::Menu => self.menu_roots().len(),
            Showing::Names => self.found.len(),
            Showing::Contents => self.hits.len(),
        }
    }

    /// Where the selection is: in the hits of a contents search, else in the list's rows.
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
        self.wanted = None;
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

    /// `Enter` on the selected row: a menu's root opens, a contents hit opens its file at the line, a match opens its
    /// file or folder, and a tree row toggles a folder, goes up on `..`, or opens the file in the edit view. When the
    /// list shows search results that are still being worked out (the walk of the folder for `Names`, the streamed
    /// search for `Contents`), there is nothing to open yet: the `Enter` is kept and the selected result is opened as
    /// soon as it arrives (`open_pending`).
    fn open(&mut self) -> bool {
        self.open_as(false)
    }

    /// [`FilesView::open`], or with `as_root` (Shift+Enter) a folder becomes the view root instead of opening: see
    /// [`FilesView::set_view_root`]. A file opens the same either way. A result still on its way is kept as
    /// [`FilesView::open_pending`] as `open` does.
    pub(super) fn open_as(&mut self, as_root: bool) -> bool {
        let opened = match self.showing() {
            Showing::Menu => self.open_menu_row(),
            Showing::Contents => self.open_hit(),
            Showing::Names => self.open_found(as_root),
            Showing::Tree => match self.pick() {
                Some(Pick::Up) => self.up(),
                Some(Pick::Dir(path)) if as_root => self.set_view_root(path),
                Some(Pick::Dir(path)) => self.toggle(path),
                Some(Pick::File(path)) => {
                    self.request = Some(crate::panel::side::open_request(path));
                    true
                }
                None => false,
            },
        };
        // A search `esc` stopped before it found anything goes on: the `Enter` asks for its result.
        if !opened && self.showing() == Showing::Names && self.search_stopped {
            self.ensure_index();
        }
        self.open_pending =
            !opened && matches!(self.showing(), Showing::Names | Showing::Contents) && self.results_waiting();
        opened
    }

    /// Whether the search's results are still on their way: the folder is being read (`Names`) or the streamed
    /// search is running (`Contents`).
    fn results_waiting(&self) -> bool {
        match self.showing() {
            Showing::Names => self.names_busy(),
            Showing::Contents => self.searching(),
            Showing::Tree | Showing::Menu => false,
        }
    }

    /// An `Enter` remembered while the search's results were still coming: opens the selected result now that they are
    /// in (giving the list the keys if the field had them), or forgets it when the search has answered without one.
    fn flush_open(&mut self) {
        if !self.open_pending {
            return;
        }
        match self.showing() {
            Showing::Names if self.found.is_empty() => {
                if !self.names_busy() {
                    self.open_pending = false;
                }
            }
            // The walk goes on and the best match so far is not in a file name: a better one is likely still to come.
            Showing::Names
                if self.names_busy() && self.found.first().is_some_and(|found| found.tier != fuzzy::Tier::Name) => {}
            Showing::Contents if self.hits.is_empty() => {
                if !self.results_waiting() {
                    self.open_pending = false;
                }
            }
            Showing::Names | Showing::Contents => {
                let opened = self.open();
                self.open_pending = false;
                if opened && self.focus == Focus::Search {
                    self.focus = Focus::None;
                }
            }
            Showing::Tree | Showing::Menu => self.open_pending = false,
        }
    }

    /// `Enter` on a menu row: the root it names opens.
    fn open_menu_row(&mut self) -> bool {
        match self.menu_roots().get(self.selected).copied() {
            Some(at) => self.open_root(at),
            None => false,
        }
    }

    /// `Enter` on a match: a file opens in the edit view (the search stays, so the next one can be opened); a folder
    /// is gone to, and the search is cleared.
    fn open_found(&mut self, as_root: bool) -> bool {
        let Some(found) = self.found.get(self.selected) else {
            return false;
        };
        let Some(entry) = self.index.entries.get(found.at) else {
            return false;
        };
        let path = self.scope().join(&entry.rel);
        if entry.dir {
            self.focus = Focus::None;
            self.clear_query();
            return if as_root {
                self.set_view_root(path)
            } else {
                self.go(path)
            };
        }
        self.request = Some(crate::panel::side::open_request(path));
        true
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

    /// `space` on the selected row: a folder folds open or closed like `enter`, anything else is left to `enter`.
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
            Some(hit) => (self.scope().join(&hit.path), hit.line),
            None => return false,
        };
        self.request = Some(ViewRequest::OpenEditView { path, line: Some(line) });
        true
    }

    /// `@`: the selected file goes into the prompt as `@path`, its absolute path.
    fn attach(&mut self) -> bool {
        let Some(path) = self.selected_file() else {
            return false;
        };
        self.request = Some(ViewRequest::InsertPrompt(format!("@{}", path.display())));
        true
    }

    /// The selected file (a tree row, or a match) as a path, `None` on a folder or a row that is no file.
    pub(crate) fn selected_file(&self) -> Option<PathBuf> {
        match self.showing() {
            Showing::Tree => match self.pick()? {
                Pick::File(path) => Some(path),
                _ => None,
            },
            Showing::Names => {
                let found = self.found.get(self.selected)?;
                let entry = self.index.entries.get(found.at)?;
                (!entry.dir).then(|| self.scope().join(&entry.rel))
            }
            Showing::Menu | Showing::Contents => None,
        }
    }

    /// The roots the open menu lists, as indices into the roots: the worktrees, or the roots that did not fit the row.
    pub(crate) fn menu_roots(&self) -> Vec<usize> {
        match self.menu {
            None => Vec::new(),
            Some(Menu::Worktrees) => self
                .roots
                .iter()
                .enumerate()
                .filter(|(_, root)| root.kind == roots::Kind::Worktree)
                .map(|(at, _)| at)
                .collect(),
            Some(Menu::Overflow) => self
                .items
                .iter()
                .skip(self.visible_items)
                .flat_map(item_roots)
                .collect(),
        }
    }

    /// Chooses the button `item` of the roots row: a root opens its folder, the worktrees' button opens its menu.
    fn choose(&mut self, item: usize) -> bool {
        match self.items.get(item).cloned() {
            Some(roots::Item::Root(at)) => self.open_root(at),
            Some(roots::Item::Worktrees(_)) => self.open_menu(Menu::Worktrees),
            None => false,
        }
    }

    /// Opens the root `at`: its folder is shown and the row lights it. Any menu closes.
    fn open_root(&mut self, at: usize) -> bool {
        let Some(root) = self.roots.get(at) else {
            return false;
        };
        let path = root.path.clone();
        self.close_menu();
        self.lit = Some(path.clone());
        self.go(path)
    }

    /// Opens a menu on the list, with its first row selected.
    fn open_menu(&mut self, menu: Menu) -> bool {
        if self.menu.is_none() {
            self.under_menu = (self.selected, self.scroll);
        }
        self.menu = Some(menu);
        self.selected = 0;
        self.scroll = 0;
        self.follow = true;
        self.pressed = None;
        true
    }

    /// Closes the open menu (`esc`): the list under it is back as it was, on the row it had.
    fn close_menu(&mut self) {
        if self.menu.take().is_none() {
            return;
        }
        let (selected, scroll) = self.under_menu;
        self.selected = selected.min(self.seen().saturating_sub(1));
        self.scroll = scroll;
        self.follow = true;
        self.pressed = None;
    }

    /// The roots row's buttons, as the row draws them now.
    pub(crate) fn rebuild_roots(&mut self) {
        self.build_roots(true);
    }

    /// The roots from what is known of their folders, which are asked about again first (`ask`).
    fn build_roots(&mut self, ask: bool) {
        let repo = (!self.root.as_os_str().is_empty() && self.root != self.session).then_some(self.root.as_path());
        let sources = roots::Sources {
            session: &self.session,
            repo,
            worktrees: &self.worktrees,
            home: self.home.as_deref(),
            filesystem: &self.filesystem,
            pins: &self.pins,
            extensions: &self.extensions,
            view: self.view_root.as_deref(),
        };
        if ask {
            self.folders.ask(sources.folders());
        }
        self.roots = roots::build(&sources, |path| self.folders.is_there(path));
        self.items = roots::items(&self.roots);
    }

    /// A press on the button at the right edge of the roots row: `− unpin` unpins, `+ pin` pins (see
    /// [`FilesView::unpins`]).
    fn press_pin(&mut self) -> bool {
        match self.unpins() {
            Some(path) => self.unpin(&path),
            None => self.pin_current(),
        }
    }

    /// `+`, `alt+p` and the `+ pin` button: the folder shown joins the pinned folders (a folder another root shows is
    /// pinned too, and listed as a pin). A folder pinned already is not pinned twice: the foot says so instead.
    fn pin_current(&mut self) -> bool {
        let dir = self.dir.clone();
        if self.folders.look(&dir) == There::No {
            return false;
        }
        if self.pins.contains(&dir) {
            self.already_pinned = true;
            return true;
        }
        let before = self.pins.clone();
        self.pins.push(dir);
        self.rebuild_roots();
        self.save_pins(&before);
        true
    }

    /// `x`, the `− unpin` button and a right click: unpins the pinned folder `path`, and the root it was lights the session instead.
    fn unpin(&mut self, path: &Path) -> bool {
        let before = self.pins.clone();
        self.pins.retain(|pin| pin.as_path() != path);
        if self.pins.len() == before.len() {
            return false;
        }
        if self.lit.as_deref() == Some(path) {
            self.lit = Some(self.session.clone());
        }
        self.rebuild_roots();
        self.save_pins(&before);
        true
    }

    /// `alt+←` and `alt+→`: the lit pinned folder moves `delta` places in the pins.
    fn move_pin(&mut self, delta: isize) -> bool {
        let Some(at) = self.lit_pin() else {
            return false;
        };
        let Some(to) = at.checked_add_signed(delta) else {
            return false;
        };
        if to >= self.pins.len() {
            return false;
        }
        let before = self.pins.clone();
        self.pins.swap(at, to);
        self.rebuild_roots();
        self.save_pins(&before);
        true
    }

    /// The index in the pins of the root the view is in, when that root is a pinned folder.
    pub(crate) fn lit_pin(&self) -> Option<usize> {
        let lit = self.lit.as_deref()?;
        self.pins.iter().position(|pin| pin.as_path() == lit)
    }

    /// Asks the app to save the pins in the settings (`files.pins`), in their order; they were `before`.
    fn save_pins(&mut self, before: &[PathBuf]) {
        let texts =
            |pins: &[PathBuf]| -> Vec<String> { pins.iter().map(|pin| pin.to_string_lossy().into_owned()).collect() };
        self.request = Some(ViewRequest::SaveSetting {
            save: SaveKey::Pins { before: texts(before) },
            value: texts(&self.pins).into(),
        });
    }

    /// `c`: the list shows the changed paths only, or everything again. The selection stays on its row when it is still
    /// listed.
    fn toggle_changed(&mut self) -> bool {
        let keep = self.selected_path();
        self.changed_only = !self.changed_only;
        self.refilter();
        self.refind();
        self.reselect(keep);
        true
    }

    /// `r`: the roots, the worktrees and the paths of the name search are read again, and the folder with them.
    fn reload_all(&mut self) -> bool {
        self.worktrees = roots::worktrees(&self.root);
        self.drives = roots::probe_drives();
        self.rebuild_roots();
        self.reload();
        self.reload_index();
        true
    }

    /// Shift+Enter on a folder: it becomes the view root. It is listed and lit in the roots row, the breadcrumb starts at
    /// it, and the view goes to it. False when it is not a folder.
    fn set_view_root(&mut self, path: PathBuf) -> bool {
        if self.folders.look(&path) == There::No {
            return false;
        }
        self.view_root = Some(path.clone());
        self.rebuild_roots();
        self.lit = Some(path.clone());
        self.go(path)
    }

    /// `.`: the session folder. The view root, when one is set, is cleared (its roots-row entry goes with it).
    fn go_session(&mut self) -> bool {
        let session = self.session.clone();
        if self.view_root.take().is_some() {
            self.rebuild_roots();
        }
        self.lit = Some(session.clone());
        self.go(session)
    }

    /// `ctrl+l`: the breadcrumb becomes a path field, opened on the folder shown.
    fn start_path(&mut self) -> bool {
        self.open_pending = false;
        self.focus = Focus::Path;
        self.edit = Edit::new(short_path(&self.dir));
        self.error = None;
        self.pressed = None;
        true
    }

    /// `/`, and `ctrl+p` from anywhere: the search field takes the keys, with the query it had.
    pub fn focus_search(&mut self) {
        self.search_from_prompt = false;
        // A roots menu would stay on screen: the typing would go to a list nobody sees, and Enter would open its row.
        self.close_menu();
        self.focus = Focus::Search;
        self.error = None;
        self.pressed = None;
        if self.mode == Mode::Name {
            self.ensure_index();
            if self.names_total() == 0 {
                self.refind();
            }
        }
    }

    /// Advances the view to `now`, drawn or not: takes what the workers sent, so a listing that arrived with the column
    /// collapsed ends the loading state (the rail's shimmer under the Files icon stayed until a click drew the view).
    /// True when the loading state, the matches, the contents search's results or the change list changed, or while that search runs on
    /// screen (its spinner turns), so the screen is drawn again. `shown` says whether the column draws the view now; a view
    /// hidden for [`INDEX_HIDDEN_TTL`] drops the paths of its name search.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        let was = (self.loading, self.hits.len(), self.searching());
        let changed = self.pump(now);
        self.drop_index_when_hidden(now, shown);
        let sign = self.sign_due && self.reads_slowly();
        self.sign_due &= !sign;
        let silence = self.silence_due && self.does_not_answer();
        self.silence_due &= !silence;
        was != (self.loading, self.hits.len(), self.searching())
            || changed
            || sign
            || silence
            || (shown && self.searching())
    }

    /// Whether a contents search is still streaming.
    fn searching(&self) -> bool {
        self.live.as_ref().is_some_and(search::Running::running)
    }

    /// Drops the paths of the name search once the view has been hidden for [`INDEX_HIDDEN_TTL`]. A shown view forgets the time it
    /// was hidden at.
    fn drop_index_when_hidden(&mut self, now: Instant, shown: bool) {
        if shown {
            self.hidden_since = None;
            // The index went while the view was hidden, with a query still in the field: it is read again.
            if self.index.root != self.scope() && self.showing() == Showing::Names {
                self.ensure_index();
            }
            return;
        }
        let since = *self.hidden_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= INDEX_HIDDEN_TTL && self.holds_names() {
            self.forget_names();
        }
    }

    /// When the view next needs a [`FilesView::tick`]: soon while a folder read, the walk of a name search or the contents
    /// search of a shown view is under way, at once while paths wait to be matched, while the drives of a shown view are
    /// being probed, and when a hidden view's paths are due to be dropped; `None` otherwise. The walk and the search send
    /// nothing that wakes the app, so only this poll takes their results (on a quiet screen it would stay on
    /// "searching…"). A hidden view reads its drives at its next draw (see
    /// [`FilesView::pump_drives`]), so it does not poll for them.
    #[must_use]
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        let waiting = self.loading && !self.does_not_answer();
        let loading = (waiting || self.walk.is_some() || self.is_scanning()).then(|| now + LOADING_POLL);
        // A folder that does not answer is looked for slowly, and only while it is shown.
        let silent = (shown && self.loading && !waiting).then(|| now + SILENT_POLL);
        let ranking = self
            .names_unranked()
            .then(|| now + if shown { RANKING_POLL } else { LOADING_POLL });
        let probing = (shown && (self.drives.is_some() || self.folders.waits() || self.tab_waits.is_some()))
            .then(|| now + LOADING_POLL);
        let searching = (shown && self.searching()).then(|| now + LOADING_POLL);
        let dropped =
            (!shown && self.holds_names()).then(|| (self.hidden_since.unwrap_or(now) + INDEX_HIDDEN_TTL).max(now));
        [loading, silent, ranking, probing, searching, dropped]
            .into_iter()
            .flatten()
            .min()
    }

    /// A folder read that came in: shown when it is still the one waited for, and read once more when a change was asked
    /// for meanwhile.
    fn take_read(&mut self, read: Read) {
        self.reading.remove(&read.path);
        if read.ticket == self.list_gen {
            self.apply_listing(read.path, *read.listing, read.error);
            if std::mem::take(&mut self.read_again) {
                self.reload();
            }
        }
    }

    /// Takes what the workers sent since the last frame, the answers that change the roots row included. Called first by
    /// [`SideView::render`] and [`FilesView::tick`]. True when the name search's matches or the change list changed, or the
    /// drives or a root's folder answered and the roots were built again.
    fn pump(&mut self, now: Instant) -> bool {
        let read = self.pump_reads(now);
        let answered = self.folders.pump(now);
        if answered {
            self.build_roots(false);
        }
        // Asked every time: the answer may have been taken by a later question's wait, not by `pump` above.
        let completed = self.complete_waiting();
        self.pump_drives() || read || answered || completed
    }

    /// The part of [`FilesView::pump`] a key or a click calls first. It leaves the roots row as the last frame drew it: the
    /// button a digit or a click means is the one on the screen. Never waits: a channel that is empty is done.
    fn pump_reads(&mut self, now: Instant) -> bool {
        self.clock = now;
        for _ in 0..DRAIN_MAX {
            let Ok(read) = self.rx.try_recv() else { break };
            self.take_read(read);
        }
        let names = self.pump_names();
        self.pump_search();
        let scanned = self.pump_scans();
        names || scanned
    }

    /// The drives the probe read, once they have all answered (see [`roots::probe_drives`]): they become the filesystem
    /// roots of the roots row. True when they arrived now.
    fn pump_drives(&mut self) -> bool {
        let Some(drives) = &self.drives else {
            return false;
        };
        let Ok(list) = drives.try_recv() else {
            return false;
        };
        self.drives = None;
        self.filesystem = list;
        self.rebuild_roots();
        true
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
        self.read_error = error;
        self.rebuild_marks();
        self.refilter();
        self.reselect(keep);
        // The search results' selection is not the tree's: a listing that lands while they show leaves it alone.
        if fresh && self.listing.has_up() && self.showing() == Showing::Tree {
            self.selected = self.selected.max(1).min(self.rows.len().saturating_sub(1));
        }
        self.select_wanted();
    }
}

/// The roots one button of the roots row stands for: the root itself, or the worktrees of a group.
fn item_roots(item: &roots::Item) -> Vec<usize> {
    match item {
        roots::Item::Root(at) => vec![*at],
        roots::Item::Worktrees(group) => group.clone(),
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

    /// How much there is: the folder's entries, or the matches and lines of a search.
    fn meta(&self) -> String {
        self.count_label()
    }

    /// A dot while the change list moved and the tab is not current (the panel shows it only then).
    fn badge(&self) -> Badge {
        Badge::Dot
    }

    /// A folder is being read on its thread: the icon shimmers until the rows arrive.
    fn loading(&self) -> bool {
        // A read that will not come is nothing to animate.
        self.loading && !self.does_not_answer()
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

    /// Tab (and Shift+Tab) the list does not use moves the keys to the search field, and from there back to the list.
    /// The search field keeps Tab for its own use (Names or Contents).
    fn cycle_pane(&mut self, _forward: bool) -> bool {
        match self.focus {
            Focus::None => self.focus_search(),
            Focus::Path | Focus::Search => self.focus = Focus::None,
        }
        true
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.pump_reads(self.clock);
        self.already_pinned = false;
        // `alt+p` pins the folder shown from anywhere in the tab: the search field takes `+` as text, not this.
        if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::ALT {
            self.pin_current();
            return true;
        }
        match self.focus {
            Focus::Path => return self.path_key(key),
            Focus::Search => return self.search_key(key),
            Focus::None => {}
        }
        if self.menu.is_some() && self.menu_key(key) {
            return true;
        }
        self.list_key(key)
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        self.pump_reads(self.clock);
        let rows = isize::from(wheel.rows);
        match ev.kind {
            MouseEventKind::ScrollUp => self.wheel(-rows),
            MouseEventKind::ScrollDown => self.wheel(rows),
            MouseEventKind::Down(MouseButton::Left) => self.click(ev.column, ev.row),
            MouseEventKind::Down(MouseButton::Right) => self.unpin_at(ev.column, ev.row),
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    /// While a field has the keys it keeps every one of them, `Esc` and `alt+0` included: the panel only acts on what
    /// the field did not use.
    fn modal(&self) -> bool {
        self.focus != Focus::None
    }

    /// `Esc` leaves an open menu (and the search field) before the panel gives its keys back.
    fn takes_esc(&self) -> bool {
        self.menu.is_some()
    }

    /// The panel's focus left: the search field gives the keys up with it (its query stays).
    fn lost_focus(&mut self) {
        self.open_pending = false;
        self.focus = Focus::None;
    }

    /// A paste while a field has the keys: the text goes into the query or the typed path, and a line end at its end is the
    /// `Enter` that opens the selected result or goes to the path (see [`FilesView::paste_search`]).
    fn on_paste(&mut self, text: &str) -> bool {
        match self.focus {
            Focus::Search => self.paste_search(text),
            Focus::Path => self.paste_path(text),
            Focus::None => false,
        }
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
mod tests;
