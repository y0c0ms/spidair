//! The Git tab of the side panel, top to bottom: the branch, then one of two exclusive modes. The changes mode says what
//! the repository waits for and offers the one button that does it (the next step, see [`step`]), over the list: the
//! staged, changed and untracked files (`enter` opens a file's changes in the main view), then the commits to push and to
//! pull (`enter` or a click opens a commit's diff). The commit message box is under the list only while there is something
//! to commit or an amend was asked for; `+`/`-` size it and a drag of its top rule does the same with the mouse. The graph mode (`g`) is the commit graph, which
//! takes the whole body, labelled `GRAPH`. The branch list and the stashes are an overlay on `b`, in place of the
//! changes. The push and pull preview is the one box drawn over the screen. Reads go through [`status`] and [`branches`], writes only
//! ever come from the operator's own keypresses ([`act`]); the agent keeps reading through `panel/changes`.
//!
//! Git's two letters are read XY: the index letter is what STAGED lists, the worktree letter what CHANGES lists, so a
//! file staged and modified again is in both, each with its own counts, and an untracked file sits only under
//! UNTRACKED. While a file is changed the STAGED header keeps its row (`STAGED (0) nothing staged`), so the list does
//! not jump.
//!
//! The branch line is never blank: before the first status lands it reads `reading…`, a failed read reads
//! `git failed: <error>` (red), and outside a repository the tab names the folder instead. A read thread that panics
//! answers with its panic as the error ([`guarded_read`]), so the tab never waits on a read that will not land.
//!
//! The rows and the drawing are in `view.rs`, on the same view; this file keeps the state, the keys, the read and write
//! plumbing and the side panel's hooks. Reads run on their own thread (`status::read` then `branches::read`), writes on
//! another one at a time
//! ([`act::spawn`]); [`GitView::tick`] drains both channels, so no keypress and no refresh ever blocks the caller.
//! [`GitView::refresh`] is called when the tab is shown, after any bash call and after each of the tab's own actions;
//! a 2 s poll runs **only** while the tab is on screen — the `shown` flag of [`GitView::tick`] and
//! [`GitView::next_deadline`] is exactly that, and `next_deadline` answers `None` when the tab is not shown.
//!
//! Keys: `j k ↑ ↓ home end` move, `space` stages or unstages the row (on a group header, the whole group), `a`/`u`
//! stage and unstage everything, `x` discards the file, the group or the untracked files after a confirm box (`y` or
//! `enter` runs it, `n` or `esc` drops it), `c` focuses the commit box (`enter` commits, `alt+enter` a new line,
//! `ctrl+enter` commit and push, `alt+a` amend, `alt+s` sign-off, `esc` leaves it; `+`/`-` size the box), `alt+a` in the
//! list amends the last commit, `P` the push box (or the publish box of a branch no remote has) and `p` the pull box
//! (`--ff-only`), `f` fetches, `S` switches to the branch under the cursor, `b` opens the branch overlay (`l`
//! expands the remote, `esc` closes it), `g` opens the graph mode (`g` or `esc` goes back to the changes),
//! `enter` or `o` on a file row opens the whole file in the main view with its changes marked (a double click too), `r`
//! refreshes, `/` filters and `esc` goes back and then unfocuses. `tab` moves the focus between this tab and the main
//! view (in `app::input`). The wheel scrolls, a click selects a row (the button runs its verb, a group header acts like
//! `space`).
//!
//! The commit graph ([`graph`], [`graph_view`]): `g` shows it in place of the changes (`j`/`k` move, `enter` opens the
//! commit's diff in the main view, `m` the commit menu, `F` the filter all/current/mine, `/` a search of the loaded
//! commits), and the wheel scrolls it. A page is 200 commits; scrolling to the last loaded row reads the next.
//!
//! The branch and stash verbs ([`branch_ops`]): `enter` or a click on a branch row opens the compare view of that
//! branch, a double click or `S` checks it out (a dirty tree asks: stash and switch, or carry the changes), `m` or a
//! right click opens the branch menu (checkout, compare, merge, rebase, push, rename, delete), `B` or a click on the
//! branch name in the header opens the branch picker (`enter` checks out, a new-branch row starts the name prompt).
//! The STASHES group lists the stashes: `space` on its header stashes everything, `enter` or `m` on a stash opens its
//! menu (apply, pop, drop).

pub(crate) mod act;
mod branch_ops;
#[cfg(test)]
mod branch_tests;
pub(crate) mod branches;
#[cfg(test)]
mod call_tests;
pub(crate) mod compare;
mod cursor;
pub(crate) mod graph;
mod graph_image;
#[cfg(test)]
mod graph_tests;
pub mod graph_trial;
mod graph_view;
mod keys;
mod menu;
mod outside;
#[cfg(test)]
mod pane_tests;
#[cfg(test)]
mod repo_tests;
pub(crate) mod repos;
mod said;
mod side_view;
pub(crate) mod stash;
pub(crate) mod status;
mod step;
#[cfg(test)]
mod step_tests;
#[cfg(test)]
mod tests;
mod view;
mod waiting;
pub(crate) use view::wrap_words;
#[cfg(test)]
mod error_tests;
#[cfg(test)]
mod keys_tests;
#[cfg(test)]
mod ref_tests;
#[cfg(test)]
mod write_tests;

use std::collections::HashSet;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use crate::overlay::git_commit::GitBox;
use crate::panel::image::ImageView;
use crate::panel::settings::GitGraph;
use crate::panel::side::ViewRequest;
use crate::prompt_frame::icons::IconMode;

/// How often the tab re-reads while it is on screen.
pub(crate) const POLL: Duration = Duration::from_secs(2);
/// How soon the view wants a tick while a read or a write is in flight, so its channel is drained.
const DRAIN: Duration = Duration::from_millis(50);
/// The longest gap between two clicks of a double click (the usual desktop default).
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// Columns a path keeps before the line counts are dropped to make room for it.
const MIN_PATH: usize = 4;
/// The fewest rows the changes list keeps above the commit box and the graph, so the list never vanishes.
const MIN_LIST: u16 = 3;

/// A group of file rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    /// The index side: what a commit would take.
    Staged,
    /// The worktree side.
    Changed,
    /// Files git does not track.
    Untracked,
}

impl Group {
    /// The group header as the tab prints it.
    fn name(self) -> &'static str {
        match self {
            Self::Staged => "STAGED",
            Self::Changed => "CHANGES",
            Self::Untracked => "UNTRACKED",
        }
    }
}

/// One row of the middle list, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// A group header (`STAGED (2)`): a target for `space`, which takes the whole group.
    Header(Group),
    /// A file row of a group.
    File {
        /// The group the row belongs to.
        group: Group,
        /// The row's index in that group's entries.
        index: usize,
    },
    /// The `BRANCHES (n)` header: a label, not a target.
    Branches,
    /// A local branch, by index.
    Branch(usize),
    /// The remote group row (`▸ origin (3)`).
    Origin {
        /// The remote's index.
        remote: usize,
    },
    /// A remote branch, by remote and index.
    Remote {
        /// The remote's index.
        remote: usize,
        /// The branch's index in that remote.
        index: usize,
    },
    /// The `STASHES (n)` header: a label, and `space` stashes everything the tree holds.
    Stashes,
    /// A stash, by index.
    Stash(usize),
    /// The picker's first row: a new branch from the current one (named by the picker's filter).
    NewBranch,
    /// A row of the branch picker: a local branch, by index.
    Pick(usize),
    /// A blank row between the groups and the branch tree.
    Blank,
    /// A row of the repository list: a repository below the active folder, by index.
    Repo(usize),
    /// The heading of the commits that wait on one side (`TO PUSH (2)`): a label.
    Waiting(step::Side),
    /// A commit that waits: `enter` opens its diff.
    Commit {
        /// To push, or to pull.
        side: step::Side,
        /// The commit's index on that side.
        index: usize,
    },
    /// `… 12 more`, under a side with more commits than it lists.
    More(step::Side),
    /// The button of the next step, under the list. The last row, when there is one.
    Step,
}

impl Row {
    /// Whether the cursor may stand on this row.
    fn selectable(self) -> bool {
        !matches!(self, Self::Branches | Self::Blank | Self::Waiting(_) | Self::More(_))
    }

    /// Whether this row belongs to the branch tree.
    fn tree(self) -> bool {
        matches!(self, Self::Branch(_) | Self::Origin { .. } | Self::Remote { .. })
    }
}

/// One finished read of the tab's data.
#[derive(Debug, Clone)]
struct Read {
    status: status::Status,
    branches: branches::Branches,
    /// The stash list, newest first.
    stashes: Vec<stash::Stash>,
    /// The commits that wait for a push or a pull.
    waiting: waiting::Waiting,
    /// The last commit of the branch, for the line under the header.
    last: Option<status::Commit>,
    /// The graph's page, newest first.
    graph: Vec<graph::Commit>,
    /// The commit the page starts at (0 for a fresh read; the commits shown before it for a page on scroll).
    graph_from: usize,
    /// The page is full: more commits may follow it.
    graph_more: bool,
    /// The repositories below the session's folder, when this read scanned them (see [`Scan`]).
    repos: Option<Scan>,
}

/// A write waiting for the operator's answer: the question the confirm box names and the choices it offers. A
/// destructive write has one choice (`y`); a checkout of a dirty tree has two (stash, or carry).
#[derive(Debug)]
struct Confirm {
    /// The question, as the box says it (`discard the changes to a.rs`).
    question: String,
    /// The keys that run a write, in the order the box names them.
    options: Vec<Choice>,
}

/// One answer of the confirm box: the key that gives it, what the box calls it and the write it runs.
#[derive(Debug)]
struct Choice {
    /// The key (`y`, `s`, `c`).
    key: char,
    /// What the box calls the answer (`deletes it`).
    label: &'static str,
    /// The write the answer runs.
    act: act::Act,
}

/// The repositories below the session's folder, with the folder they were found in.
type Scan = (PathBuf, Vec<PathBuf>);

/// What a read thread found: the repository's read, or the active folder outside any repository (with the scan of the
/// session's folder when this read made one).
#[derive(Debug)]
enum Landed {
    Repo(Box<Read>),
    Outside { dir: PathBuf, repos: Option<Scan> },
}

/// What a read thread sends back.
type ReadResult = Result<Landed, String>;

/// The Git tab. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "the tab's flags are independent one-bit states, each named after what it gates"
)]
pub struct GitView {
    /// The folders the repository is resolved from (see [`repos`]); `None` until the session's folder is given.
    sources: Option<repos::Sources>,
    /// The repository the operator picked from the list, remembered for the session: it wins over the folders.
    picked: Option<PathBuf>,
    /// The active folder, when no repository holds it: the empty state names it and `I` makes a repository there.
    outside: Option<PathBuf>,
    /// The repositories below the session's folder, as the last scan found them (the list the picker shows).
    repos: Vec<PathBuf>,
    /// The folder `repos` was scanned in: the scan is kept until `R` or a change of the session's folder.
    repos_of: Option<PathBuf>,
    /// `R` asked for a fresh scan: the next read makes one.
    rescan: bool,
    /// The repository list is open (`R`) in a repository too: its rows replace the tab's.
    repo_list_open: bool,
    /// The last status read, `None` until one lands.
    status: Option<status::Status>,
    /// The last branches read.
    branches: Option<branches::Branches>,
    /// The red row: the last failed read or write, until the next action.
    error: Option<String>,
    /// The failure of the last read, while it is the red row: the next good read takes it away.
    read_error: Option<String>,
    /// What the last successful write wrote to stderr (a CRLF notice): dimmed and wrapped in the foot, until the next
    /// action.
    warning: Option<String>,
    /// The commit that just landed (`✓ committed a1b2c3d subject`), until the next action.
    commit: Option<status::Commit>,
    /// What the last action did.
    news: said::News,
    /// Set when a commit write lands: the next read fills [`GitView::commit`] in.
    pending_commit: bool,
    /// The commits that wait for a push or a pull, as last read.
    waiting: waiting::Waiting,
    /// The stash list as last read.
    stashes: Vec<stash::Stash>,
    /// The button of the next step at the last render, for the mouse; empty when it was not drawn.
    button: Rect,
    /// What the open push or pull box runs.
    boxed_act: Option<act::Act>,
    /// The open push or pull box.
    boxed: Option<GitBox>,
    /// The commit message box, drawn inside the tab under the changes.
    message: GitBox,
    /// The commit message box has the keys (`c`, or a click on it).
    message_focus: bool,
    /// The commit message box's rectangle at the last render, for the mouse.
    message_area: Rect,
    /// The commit box's height in rows, remembered for the session; 0 is the default (see `view::box_height`).
    box_rows: u16,
    /// The box's top rule is being dragged with the mouse.
    dragging: bool,
    /// The panel's foot draws this tab's keys (the column has the focus, no takeover is up): the body draws no key line.
    foot_keys: bool,
    /// The write waiting for the operator's answer, when the confirm box is up.
    confirm: Option<Confirm>,
    /// The branch or stash menu, open under its row.
    menu: Option<menu::Menu<branch_ops::Action>>,
    /// The branch picker, open from the header's branch name.
    picker: Option<branch_ops::Picker>,
    /// The name prompt (a new branch or a rename), open in the foot.
    prompt: Option<branch_ops::Prompt>,
    /// The header's branch chip at the last render, for the mouse.
    chip: Rect,
    /// The commit box was confirmed with `ctrl+enter`: the push that follows its commit.
    push_after_commit: Option<act::Act>,
    /// The filter text, matched against the paths and the branch names.
    filter: String,
    /// The filter row has the keys (`/`), so typing goes there.
    typing: bool,
    /// The cursor's index into [`GitView::rows`].
    cursor: usize,
    /// Where the cursor of the changes was when the branch overlay or the picker took the list.
    rows_cursor: usize,
    /// The row the last left click landed on, and when: a second click on it soon after is a double click.
    last_click: Option<(Row, Instant)>,
    /// The cursor is in the branch tree (`b`).
    branches_focus: bool,
    /// The remote groups that are expanded (`l`/`enter` on the group row), by remote index.
    remote_open: HashSet<usize>,
    /// The first visible middle row.
    scroll: usize,
    /// The cursor must be shown at the next render (set by moves, not by the wheel).
    follow: bool,
    /// The rows the last render drew, with their screen row, for the mouse.
    hits: Vec<(u16, Row)>,
    /// The middle list's rectangle at the last render.
    list: Rect,
    /// The rectangle the open menu was drawn in (the list, or the graph's body): where its clicks are looked up.
    menu_area: Rect,
    /// The commits the graph has read, newest first, as the pages landed.
    graph_commits: Vec<graph::Commit>,
    /// The commits laid out in lanes, one per `graph_commits` entry.
    graph: Vec<graph::Node>,
    /// The graph's filter (`F` cycles it).
    graph_filter: graph::Filter,
    /// The branch whose history the graph lights: a branch click sets it, a second click on it clears it. The commits
    /// outside it are dimmed; the filter still applies.
    graph_lit: Option<String>,
    /// More commits follow the loaded page.
    graph_more: bool,
    /// A page after the loaded commits was asked for and has not landed.
    graph_loading: bool,
    /// The next read asks for the page after the loaded commits (set by the scroll, taken by the read).
    graph_want_more: bool,
    /// The graph has the keys (`g`): its cursor moves, `enter` opens a commit.
    graph_focus: bool,
    /// The search text of the graph, matched against the subject, the author and the hashes.
    graph_search: String,
    /// The search row has the keys (`/` in the graph).
    graph_typing: bool,
    /// The glyph set of the tab's marks (the chip, the graph's dots and rule), from the strip's icon mode.
    icons: IconMode,
    /// The graph's cursor, an index into the shown commits.
    graph_cursor: usize,
    /// The first shown graph row.
    graph_scroll: usize,
    /// The graph block's rectangle at the last render, for the mouse and the wheel.
    graph_area: Rect,
    /// The rows the last render drew for the graph, with their screen row: the index is into the shown commits.
    graph_hits: Vec<(u16, usize)>,
    /// The picture the commit column draws through, when the graph is wanted and the terminal shows kitty or sixel
    /// pictures (see [`GitView::set_graph_images`]).
    graph_image: Option<ImageView>,
    /// What the picture on screen was drawn for (see `graph_image::picture_key`).
    graph_image_key: Option<u64>,
    /// The graph `SPIDAIR_GIT_GRAPH` chooses (`image` or `text`), read once when the view is made; it overrides
    /// `panel.gitGraph`.
    graph_env: Option<GitGraph>,
    /// The request a key left for the app ([`ViewRequest`]).
    request: Option<ViewRequest>,
    read_tx: Sender<ReadResult>,
    read_rx: Receiver<ReadResult>,
    /// A read thread runs.
    reading: bool,
    /// Another read was asked for while one ran.
    again: bool,
    /// A write landed while a read ran: that read may have looked before the write, so what it found is dropped.
    stale_read: bool,
    done_tx: Sender<act::Done>,
    done_rx: Receiver<act::Done>,
    /// The write in flight (one at a time).
    running: Option<act::Act>,
    /// The push or pull summary read of the open box.
    summary: Option<Receiver<Result<status::Summary, String>>>,
    /// When the 2 s poll next fires.
    poll_at: Option<Instant>,
}

impl GitView {
    /// An empty view: nothing read, no folder, no box.
    #[must_use]
    pub fn new() -> Self {
        let (read_tx, read_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        Self {
            sources: None,
            picked: None,
            outside: None,
            repos: Vec::new(),
            repos_of: None,
            rescan: false,
            repo_list_open: false,
            status: None,
            branches: None,
            error: None,
            read_error: None,
            warning: None,
            commit: None,
            news: said::News::default(),
            pending_commit: false,
            waiting: waiting::Waiting::default(),
            stashes: Vec::new(),
            button: Rect::default(),
            boxed_act: None,
            boxed: None,
            message: GitBox::commit(),
            message_focus: false,
            message_area: Rect::default(),
            box_rows: 0,
            dragging: false,
            foot_keys: false,
            confirm: None,
            menu: None,
            picker: None,
            prompt: None,
            chip: Rect::default(),
            push_after_commit: None,
            filter: String::new(),
            typing: false,
            cursor: 0,
            rows_cursor: 0,
            last_click: None,
            branches_focus: false,
            remote_open: HashSet::new(),
            scroll: 0,
            follow: true,
            hits: Vec::new(),
            list: Rect::default(),
            menu_area: Rect::default(),
            graph_commits: Vec::new(),
            graph: Vec::new(),
            graph_filter: graph::Filter::All,
            graph_lit: None,
            graph_more: false,
            graph_loading: false,
            graph_want_more: false,
            graph_focus: false,
            graph_search: String::new(),
            graph_typing: false,
            icons: IconMode::Unicode,
            graph_cursor: 0,
            graph_scroll: 0,
            graph_area: Rect::default(),
            graph_hits: Vec::new(),
            graph_image: None,
            graph_image_key: None,
            graph_env: std::env::var(graph_image::GRAPH_ENV)
                .ok()
                .and_then(|value| GitGraph::parse(&value)),
            request: None,
            read_tx,
            read_rx,
            reading: false,
            again: false,
            stale_read: false,
            done_tx,
            done_rx,
            running: None,
            summary: None,
            poll_at: None,
        }
    }

    /// The folders the repository is resolved from. A change re-reads; a new session folder forgets the picked
    /// repository. The read that lands decides what the tab shows (see [`GitView::apply_read`]).
    pub(crate) fn set_sources(&mut self, sources: repos::Sources) {
        if self.sources.as_ref() == Some(&sources) {
            return;
        }
        if self.sources.as_ref().is_none_or(|old| old.session != sources.session) {
            self.picked = None;
        }
        self.sources = Some(sources);
        // The next poll (or the tab's own refresh when it is shown) reads the new folders.
        self.poll_at = None;
    }

    /// Queues a read of the status and the branches: it runs on a thread and lands in [`GitView::tick`]. Never blocks;
    /// nothing happens without a folder.
    pub fn refresh(&mut self) {
        self.poll_at = None;
        if self.sources.is_none() {
            return;
        }
        if self.reading {
            self.again = true;
        } else {
            self.start_read();
        }
    }

    /// Advances the view to `now`: drains the read and write channels, applies what landed, starts the 2 s poll while
    /// the tab is `shown`, and reports whether the screen must be drawn again.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        let mut redraw = self.drain_reads(now);
        redraw |= self.drain_summary();
        redraw |= self.drain_writes();
        self.start_pending();
        // The graph's picture is decoded on its own thread, and only a draw takes it.
        redraw |= shown && self.picture_due();
        redraw | self.poll(now, shown)
    }

    /// When the view next wants a tick at `now` while its tab is `shown`: the 2 s poll deadline, or a short one while a
    /// read or a write is in flight (its result waits for the next tick). `None` when the tab is not shown.
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        if !shown || self.sources.is_none() {
            return None;
        }
        if self.in_flight() || self.picture_due() {
            return Some(now + DRAIN);
        }
        Some(self.poll_at.unwrap_or(now + POLL).max(now))
    }

    /// How many files are changed (staged, changed or untracked, each counted once): the tab is wanted when it has
    /// content.
    #[must_use]
    pub fn count(&self) -> usize {
        self.status.as_ref().map_or(0, status::Status::changed_files)
    }

    /// Whether a read or a write is in flight.
    fn in_flight(&self) -> bool {
        self.reading || self.again || self.running.is_some() || self.summary.is_some()
    }

    /// Whether the graph is on screen with rows and its picture is still on the way. Without rows no draw takes the
    /// picture, and waiting for it would redraw for ever.
    fn picture_due(&self) -> bool {
        self.graph_focus
            && !self.graph_hits.is_empty()
            && !self.graph_covered()
            && self.graph_image.as_ref().is_some_and(ImageView::pending)
    }

    /// Starts a read of the folders, if there are any.
    fn start_read(&mut self) {
        let Some(sources) = self.sources.clone() else {
            return;
        };
        self.reading = true;
        self.again = false;
        let query = self.graph_query();
        let picked = self.picked.clone();
        let scan_due = self.rescan || self.repos_of.as_ref() != Some(&sources.session);
        let list_open = self.repo_list_open;
        let tx = self.read_tx.clone();
        thread::spawn(move || {
            let _ = tx.send(guarded_read(|| {
                read_all(&sources, picked.as_deref(), scan_due, list_open, &query)
            }));
        });
    }

    /// Starts a read that was asked for while one was in flight.
    fn start_pending(&mut self) {
        if self.again && !self.reading && self.sources.is_some() {
            self.start_read();
        }
    }

    /// Drains the read channel; reports whether anything landed.
    fn drain_reads(&mut self, now: Instant) -> bool {
        let mut redraw = false;
        while let Ok(result) = self.read_rx.try_recv() {
            self.reading = false;
            self.poll_at = Some(now + POLL);
            if std::mem::take(&mut self.stale_read) {
                // The write asked for a read of its own (`again`), which follows at once.
                continue;
            }
            redraw |= match result {
                Ok(landed) => {
                    let cleared = self.clear_read_error();
                    let changed = match landed {
                        Landed::Repo(read) => self.apply_read(*read),
                        Landed::Outside { dir, repos } => self.apply_outside(dir, repos),
                    };
                    changed || cleared
                }
                Err(error) => {
                    let changed = self.error.as_ref() != Some(&error);
                    self.read_error = Some(error.clone());
                    self.error = Some(error);
                    changed
                }
            };
        }
        redraw
    }

    /// A good read: the failure of the one before leaves the red row. True when it did.
    fn clear_read_error(&mut self) -> bool {
        let cleared = self
            .read_error
            .take()
            .is_some_and(|failed| self.error.as_ref() == Some(&failed));
        if cleared {
            self.error = None;
        }
        cleared
    }

    /// Whether the tab shows `read` already: a poll that found the same repository, branches, stashes, last commit and
    /// graph page changes nothing on screen, so it is not drawn again.
    fn shows(&self, read: &Read) -> bool {
        self.outside.is_none()
            && self.status.as_ref() == Some(&read.status)
            && self.branches.as_ref() == Some(&read.branches)
            && self.stashes == read.stashes
            && self.waiting == read.waiting
            && (!self.pending_commit || self.commit == read.last)
            && read.repos.is_none()
            && !self.graph_loading
            && self.graph_more == read.graph_more
            && if read.graph_from == 0 {
                self.graph_commits == read.graph
            } else {
                read.graph.is_empty()
            }
    }

    /// Applies a read of a repository; a failed read keeps what was there. A different repository than the one shown
    /// starts its cursor, graph and scroll afresh. True when the tab must be drawn again.
    fn apply_read(&mut self, read: Read) -> bool {
        let changed = !self.shows(&read);
        // What was said about the last action is old news once something else moves the repository.
        if !std::mem::take(&mut self.news.fresh) && !self.pending_commit && self.status.as_ref() != Some(&read.status) {
            self.commit = None;
            self.news.note = None;
        }
        let last = read.last.as_ref().map(|commit| commit.hash.clone());
        if self.pending_commit {
            self.commit = read.last;
            self.pending_commit = false;
        }
        let moved = self.status.as_ref().map(|status| &status.repo) != Some(&read.status.repo);
        let anchor = self.cursor_anchor().filter(|_| !moved || self.repo_list_open);
        let graph_spot = self.graph_spot().filter(|_| !moved);
        self.outside = None;
        self.adopt_scan(read.repos);
        if moved {
            self.graph_lit = None;
            self.cursor = 0;
            self.scroll = 0;
            self.graph_commits.clear();
            self.graph_cursor = 0;
            self.graph_scroll = 0;
            self.drop_questions();
            self.commit = None;
            self.news = said::News::default();
        }
        self.status = Some(read.status);
        self.waiting = read.waiting;
        self.branches = Some(read.branches);
        self.stashes = read.stashes;
        self.name_arrival(last.as_deref());
        self.restore_cursor(anchor);
        self.leave_labels();
        // A branch that was deleted or renamed lights nothing.
        if let (Some(lit), Some(all)) = (&self.graph_lit, &self.branches)
            && !all.local.iter().any(|branch| &branch.name == lit)
            && !all.remotes.iter().any(|remote| remote.branches.contains(lit))
        {
            self.graph_lit = None;
        }
        // A page on scroll lands after the commits it continues; one that no longer fits the loaded list is stale.
        if read.graph_from == 0 {
            self.graph_commits = read.graph;
        } else if read.graph_from == self.graph_commits.len() {
            self.graph_commits.extend(read.graph);
        }
        self.graph = match self.graph_filter {
            graph::Filter::Mine => graph::layout_listed(&self.graph_commits),
            graph::Filter::All | graph::Filter::Current => graph::layout(&self.graph_commits),
        };
        self.keep_graph_cursor(graph_spot.as_deref());
        self.graph_more = read.graph_more;
        self.graph_loading = false;
        changed
    }

    /// After a switch: says which branch the tab is on now and what waits there. `last` is the commit `HEAD` is on.
    fn name_arrival(&mut self, last: Option<&str>) {
        let Some(stashed) = self.news.arrived.take() else {
            return;
        };
        let on = match (&self.status, self.waiting.head) {
            (_, waiting::Head::Detached) => last.unwrap_or("a commit").to_owned(),
            (Some(status), _) => status.branch.clone(),
            (None, _) => return,
        };
        let stashed = if stashed {
            " · your changes are in the stash"
        } else {
            ""
        };
        self.news.note = Some(format!("On {on}{stashed} · {}", self.state_text()));
    }

    /// Applies a read that found no repository: the empty state names `dir` and lists `repos`. True when the tab must
    /// be drawn again (the empty state was not shown already).
    fn apply_outside(&mut self, dir: PathBuf, repos: Option<Scan>) -> bool {
        let changed = repos.is_some()
            || self.outside.as_ref() != Some(&dir)
            || self.status.is_some()
            || self.branches.is_some()
            || !self.stashes.is_empty()
            || self.commit.is_some()
            || self.news.note.is_some()
            || self.pending_commit
            || !self.graph_commits.is_empty()
            || self.graph_more
            || self.graph_loading;
        let anchor = self.cursor_anchor().filter(|_| self.outside.is_some());
        if let Some(scan) = repos {
            self.adopt_scan(Some(scan));
        }
        if self.outside.as_ref() != Some(&dir) {
            self.drop_questions();
        }
        self.status = None;
        self.branches = None;
        self.stashes.clear();
        self.waiting = waiting::Waiting::default();
        self.commit = None;
        self.news = said::News::default();
        self.pending_commit = false;
        self.graph_commits.clear();
        self.graph.clear();
        self.graph_more = false;
        self.graph_loading = false;
        self.outside = Some(dir);
        self.leave_panes();
        self.restore_cursor(anchor);
        changed
    }

    /// Takes the keys back from the panes of a repository view that is no longer drawn: the graph, the commit box, the
    /// branch overlay and the filter row.
    fn leave_panes(&mut self) {
        self.graph_focus = false;
        self.graph_typing = false;
        self.message_focus = false;
        self.branches_focus = false;
        self.typing = false;
    }

    /// Closes what was asked about the repository shown until now: its answer would run in another one (`y` to
    /// `discard the changes to a.txt` discards the `a.txt` of the repository shown when it is pressed).
    fn drop_questions(&mut self) {
        self.drop_commit_all();
        self.confirm = None;
        self.menu = None;
        self.picker = None;
        self.prompt = None;
        self.boxed = None;
        self.summary = None;
    }

    /// Takes a scan of the session's folder: the picker lists it until the next `R` or folder change.
    fn adopt_scan(&mut self, scan: Option<Scan>) {
        if let Some((folder, repos)) = scan {
            self.repos = repos;
            self.repos_of = Some(folder);
            self.rescan = false;
        }
    }

    /// Drains the box's summary read, if one is open.
    fn drain_summary(&mut self) -> bool {
        let Some(rx) = self.summary.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                if let Some(boxed) = &mut self.boxed {
                    boxed.set_summary(result);
                }
                true
            }
            Err(TryRecvError::Empty) => {
                self.summary = Some(rx);
                false
            }
            Err(TryRecvError::Disconnected) => true,
        }
    }

    /// Drains the write channel; reports whether anything landed.
    fn drain_writes(&mut self) -> bool {
        let mut redraw = false;
        while let Ok(done) = self.done_rx.try_recv() {
            self.running = None;
            redraw = true;
            // A write that failed changed files too: a merge that stopped on a conflict, half a stash pop.
            self.again = true;
            self.stale_read = self.reading;
            self.message.set_working(false);
            // The push or pull box is about this write only when it started it: one opened meanwhile stays as it is.
            let from_box = self.boxed.as_ref().is_some_and(GitBox::is_working);
            if let Some(boxed) = &mut self.boxed {
                boxed.set_working(false);
            }
            if let Err(message) = done.result {
                self.warning = None;
                self.write_failed(&done.act, &message, from_box);
                continue;
            }
            if from_box {
                self.boxed = None;
            }
            self.warning = (!done.warnings.is_empty()).then_some(done.warnings);
            self.write_landed(&done.repo, &done.act, done.said);
        }
        redraw
    }

    /// A write in `repo` succeeded and `said` what it did: the commit box empties after a commit, the next read shows the
    /// new state and the commit that landed, or the branch the tab is on now.
    fn write_landed(&mut self, repo: &Path, act: &act::Act, said: Option<String>) {
        // The tab can show another repository by now: what was done is not said about that one.
        let here = self.status.as_ref().is_none_or(|status| status.repo == repo);
        self.news.fresh = true;
        if here {
            self.news.note = said;
            self.news.arrived = said::moves(act).then_some(matches!(act, act::Act::StashSwitch(_)));
        }
        let (act::Act::Commit { message, .. } | act::Act::CommitAll { message, .. }) = act else {
            return;
        };
        if self.message.committed(message) {
            self.message_focus = false;
        }
        // The tab can show another repository by now: its last commit is not the one that landed.
        self.pending_commit = self.status.as_ref().is_some_and(|status| status.repo == repo);
        if let Some(push) = self.push_after_commit.take() {
            // Where the commit landed, not where the tab is now.
            self.start_in(repo.to_path_buf(), push);
        }
    }

    /// A write failed: the red row carries the message, and so does the box that
    /// started it.
    fn write_failed(&mut self, act: &act::Act, message: &str, from_box: bool) {
        let text = format!("`git {}` failed: {}", act.name(), reason(message));
        self.error = Some(text.clone());
        self.push_after_commit = None;
        if matches!(act, act::Act::Commit { .. } | act::Act::CommitAll { .. }) {
            self.message.set_error(text);
        } else if let Some(boxed) = &mut self.boxed
            && from_box
        {
            boxed.set_error(text);
        }
    }

    /// Starts the 2 s poll when it is due and the tab is `shown` and idle. True only when the screen changes: a read
    /// that starts draws nothing but the first load's shimmer (the landed read says whether anything changed).
    fn poll(&mut self, now: Instant, shown: bool) -> bool {
        if !shown || self.sources.is_none() || self.in_flight() {
            return false;
        }
        if self.poll_at.is_some_and(|at| now < at) {
            return false;
        }
        self.poll_at = Some(now + POLL);
        self.start_read();
        self.status.is_none()
    }
}

/// The line of git's message that says what went wrong. The first one often does not: a rejected push starts with
/// `To <url>`, a conflicted merge with `Auto-merging`, an empty commit with `On branch`.
fn telling_line(message: &str) -> &str {
    const SAYS_WHY: [&str; 6] = ["fatal:", "! [", "CONFLICT", "error:", "nothing ", "no changes added "];
    const SAYS_WHERE: [&str; 6] = ["To ", "From ", "Auto-merging ", "hint: ", "warning: ", "On branch "];
    let lines: Vec<&str> = message.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    SAYS_WHY
        .iter()
        .find_map(|why| lines.iter().find(|line| line.starts_with(why)))
        .or_else(|| {
            lines
                .iter()
                .find(|line| !SAYS_WHERE.iter().any(|start| line.starts_with(start)))
        })
        .or_else(|| lines.first())
        .copied()
        .unwrap_or_default()
}

/// [`telling_line`] as the red row writes it: the row says `failed` already, and a narrow column needs the room.
fn reason(message: &str) -> String {
    let line = telling_line(message);
    let line = ["fatal: ", "error: "]
        .iter()
        .find_map(|word| line.strip_prefix(word))
        .unwrap_or(line);
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Runs a read on its thread and answers it, even when it panics: `reading` clears only when a result lands, so a thread
/// that died without one would leave the tab reading for good. The panic becomes the read's error, which the tab shows.
fn guarded_read(read: impl FnOnce() -> ReadResult) -> ReadResult {
    panic::catch_unwind(AssertUnwindSafe(read)).unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown panic");
        Err(format!("the git read panicked: {message}"))
    })
}

/// Reads everything the tab shows, in the order the calls need: the status names the repository the branches and the
/// last commit are read in. Outside any repository it finds nothing but the folder's repositories.
fn read_all(
    sources: &repos::Sources,
    picked: Option<&Path>,
    scan_due: bool,
    list_open: bool,
    query: &graph::Query,
) -> ReadResult {
    let Some(repo) = repos::resolve(sources, picked)? else {
        return Ok(Landed::Outside {
            dir: sources.active().to_path_buf(),
            repos: scan_due.then(|| scan_of(sources)),
        });
    };
    let status = status::read(&repo)?;
    let branches = branches::read(&status.repo).unwrap_or_default();
    let waiting = waiting::read(&status, &branches);
    let stashes = stash::read(&status.repo).unwrap_or_default();
    let last = status::last_commit(&status.repo);
    let remotes: Vec<String> = branches.remotes.iter().map(|remote| remote.name.clone()).collect();
    let page = graph::read(&status.repo, query, &remotes).unwrap_or_default();
    let graph_more = page.len() == query.count;
    let repos = (scan_due && list_open).then(|| scan_of(sources));
    Ok(Landed::Repo(Box::new(Read {
        status,
        branches,
        waiting,
        stashes,
        last,
        graph: page,
        graph_from: query.skip,
        graph_more,
        repos,
    })))
}

/// The commit graph of the repository at `repo` (its first `rows` commits, all branches) as PNG bytes: one lane of
/// `cell.0` pixels per column and one row of `cell.1` pixels per commit (see [`graph_image`]). The trial's `--png`.
///
/// # Errors
///
/// When git fails to list the commits or the PNG cannot be encoded.
pub fn graph_png(repo: &Path, rows: usize, cell: (u32, u32)) -> Result<Vec<u8>, String> {
    let remotes: Vec<String> = branches::read(repo)
        .unwrap_or_default()
        .remotes
        .iter()
        .map(|remote| remote.name.clone())
        .collect();
    let query = graph::Query {
        filter: graph::Filter::All,
        count: rows,
        skip: 0,
        lit: None,
    };
    let commits = graph::read(repo, &query, &remotes)?;
    let nodes = graph::layout(&commits);
    let rows: Vec<&graph::Node> = nodes.iter().collect();
    graph_image::encode_png(&graph_image::render(
        &rows,
        graph_image::lane_count(&nodes),
        cell.0,
        cell.1,
    ))
}

impl Default for GitView {
    fn default() -> Self {
        Self::new()
    }
}

/// The repositories below the session's folder, as a scan of it.
fn scan_of(sources: &repos::Sources) -> Scan {
    (sources.session.clone(), repos::child_repos(&sources.session))
}

#[cfg(test)]
mod shows_tests {
    use super::tests::{repo, view_of};
    use super::*;

    fn read_of(view: &GitView) -> Read {
        Read {
            status: view.status.clone().expect("status"),
            branches: view.branches.clone().expect("branches"),
            stashes: view.stashes.clone(),
            waiting: view.waiting.clone(),
            last: view.commit.clone(),
            graph: view.graph_commits.clone(),
            graph_from: 0,
            graph_more: view.graph_more,
            repos: None,
        }
    }

    #[test]
    fn a_read_that_differs_in_status_or_waiting_is_not_the_same_screen() {
        let dir = repo();
        let mut view = view_of(dir.path());
        let base = read_of(&view);
        assert!(view.shows(&base), "the same read is not drawn again");
        let mut waiting = base;
        waiting.waiting.push.count = 1;
        assert!(!view.shows(&waiting), "different commits waiting are a new screen");
        let before = read_of(&view);
        assert!(view.shows(&before));
        view.status.as_mut().expect("status").branch = "other".into();
        assert!(
            !view.shows(&before),
            "a different status is a new screen even with the same commits waiting"
        );
    }

    #[test]
    fn a_news_note_alone_makes_the_empty_state_change() {
        let dir = repo();
        let mut view = view_of(dir.path());
        let at = dir.path().to_path_buf();
        view.status = None;
        view.branches = None;
        view.stashes.clear();
        view.commit = None;
        view.pending_commit = false;
        view.graph_commits.clear();
        view.graph_more = false;
        view.graph_loading = false;
        view.outside = Some(at.clone());
        view.news.note = Some("Pulled 1 commit from origin/main".into());
        assert!(
            view.apply_outside(at, None),
            "the note is cleared, so the empty state is drawn again"
        );
        assert!(view.news.note.is_none());
    }
}
