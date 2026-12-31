//! The paths of the conversation as links: they are drawn over the transcript in the style of its web links, and a click or
//! [`Action::StepLinks`] opens them in the Files tab and the main area.
//!
//! What a text leads to comes from [`Resolver`], which asks the disk on threads of its own and only about what is on the
//! screen. Before a link opens, its path is looked at once more, on a thread: it may be gone, or its drive may be.
//! The transcript's text does not change, so a selection over a link and its copy are what they were.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;

use super::App;
use crate::keys::Action;
use crate::links::resolve::{Resolver, Target};
use crate::panel::changes_local::display_of;
use crate::panel::edit::{fit_left, unshowable};
use crate::panel::side::agents::AgentsView;
use crate::panel::side::files::FilesView;
use crate::panel::side::{ViewRequest, open_request};
use crate::panel::tabs::Current;
use crate::theme::{Theme, Token};
use crate::transcript::PathText;
use crate::widgets::Level;

/// How long a path may take to answer after a click, before the click is given up.
const ANSWER: Duration = Duration::from_secs(3);
/// How often the links look again while a path or a part of one is being looked up.
const POLL: Duration = Duration::from_millis(50);
/// What the prompt frame's `keys: links …` takes besides the text itself: the frame's cells, `keys: ` and its hint.
const OWNER_ROOM: u16 = 30;

/// Where a link begins: the block of the transcript, its row in it, and the column. What it is known by from one frame to
/// the next.
type Id = (usize, usize, u16);

/// A link on the screen.
#[derive(Debug, Clone)]
struct Shown {
    id: Id,
    cells: Vec<Rect>,
    target: Target,
}

/// A link that was asked to open, until its path has answered.
#[derive(Debug)]
struct Opening {
    path: PathBuf,
    line: Option<u32>,
    until: Instant,
    ticket: u64,
}

/// What is at the path of a link now.
#[derive(Debug, PartialEq, Eq)]
enum Look {
    Folder,
    File,
    /// A file the main area cannot show, and why.
    Unshowable(String),
    Gone,
}

/// The links of the last frame, and what the mouse and the keys are on.
pub(super) struct Links {
    resolver: Resolver,
    shown: Vec<Shown>,
    /// The link the keys are on, while they step through the links.
    cursor: Option<Id>,
    /// The prompt as it was when the stepping began: once it is another, the keys are the prompt's again.
    prompt: String,
    /// The link that was pressed, and where: it lights up, and opens when the button goes up there.
    pressed: Option<(Position, Target)>,
    opening: Option<Opening>,
    tickets: u64,
    tx: Sender<(u64, Look)>,
    looks: Receiver<(u64, Look)>,
    /// The resolver was given the app's wake-up: answers wake the UI thread, and nothing is polled.
    woken: bool,
}

impl Default for Links {
    fn default() -> Self {
        let (tx, looks) = channel();
        Self {
            resolver: Resolver::default(),
            shown: Vec::new(),
            cursor: None,
            prompt: String::new(),
            pressed: None,
            opening: None,
            tickets: 0,
            tx,
            looks,
            woken: false,
        }
    }
}

impl Links {
    fn at(&self, pos: Position) -> Option<&Shown> {
        self.shown
            .iter()
            .find(|link| link.cells.iter().any(|cell| cell.contains(pos)))
    }

    fn cursor_at(&self) -> Option<usize> {
        let cursor = self.cursor?;
        self.shown.iter().position(|link| link.id == cursor)
    }

    /// Files may have come or gone (a tool call or a run ended).
    pub(super) fn files_changed(&mut self) {
        self.resolver.files_changed();
    }

    /// When the links need a tick: to give up on a path that does not answer, or to look for an answer nothing wakes the app
    /// for.
    pub(super) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let polled = !self.woken && (self.opening.is_some() || self.resolver.waits());
        let gave_up = self.opening.as_ref().map(|opening| opening.until);
        [polled.then(|| now + POLL), gave_up].into_iter().flatten().min()
    }
}

#[cfg(test)]
impl App {
    /// Seeds the files the part-of-a-path lookup reads (a stand-in for hundreds of thousands on disk).
    pub(super) fn seed_link_names(&mut self, base: &Path, index: crate::panel::files::index::Index) {
        self.links.resolver.set_base(base);
        self.links.resolver.seed_names(index);
    }

    /// Whether a link's lookup is still out.
    pub(super) fn links_waiting(&self) -> bool {
        self.links.resolver.waits()
    }
}

#[cfg(test)]
impl Links {
    /// Which answer the click waits for.
    pub(super) fn ticket_for_test(&self) -> Option<u64> {
        self.opening.as_ref().map(|opening| opening.ticket)
    }

    /// The answer of the path being opened never comes.
    pub(super) fn lose_answer_for_test(&mut self) {
        if let Some(opening) = &mut self.opening {
            opening.ticket += 1;
        }
    }
}

impl App {
    /// Finds the links of the frame just drawn and draws them over it.
    pub(super) fn draw_links(&mut self, buf: &mut Buffer) {
        if !self.links.woken
            && let Some(wake) = &self.browser_wake
        {
            self.links.resolver.wake_with(wake.clone());
            self.links.woken = true;
        }
        self.links.shown.clear();
        if let Some(base) = self.links_base() {
            let pieces = self.shown_transcript().path_text();
            self.links.resolver.set_base(&base);
            for piece in &pieces {
                self.links.find(piece);
            }
        }
        if self.links.cursor.is_some() && !self.on_prompt_as_stepped() {
            self.links.cursor = None;
        }
        self.links.keep_cursor();
        self.links.paint(buf, &self.theme);
        // The frame of the prompt named the link the keys were on before this frame: when it is another now, draw it again.
        if self.prompt.keys_owner() != self.key_owner().as_deref() {
            self.dirty = true;
        }
    }

    /// The folder the paths on show are seen from: the run's in a run's tab, else the session's. `None` while no conversation
    /// is on the screen.
    fn links_base(&self) -> Option<PathBuf> {
        if self.transcript_area.is_empty() || !self.chat_on_show() {
            return None;
        }
        let run = match self.tabs.current() {
            Current::Run(id) => self.side.view::<AgentsView>().and_then(|agents| agents.runs.node(id)),
            _ => None,
        };
        run.map(|run| run.worktree.as_ref().map_or(&run.cwd, |tree| &tree.path).clone())
            .or_else(|| self.session_cwd.clone())
            .filter(|base| !base.as_os_str().is_empty())
    }

    /// A left press: the link under it lights up, and the release there opens it. The press is the selection's too, so a
    /// drag that begins on a link selects text as it does anywhere.
    pub(super) fn press_link(&mut self, m: MouseEvent) {
        let pos = Position::new(m.column, m.row);
        let free = self.dialogs.is_empty();
        self.links.pressed = self
            .links
            .at(pos)
            .filter(|_| free)
            .map(|link| (pos, link.target.clone()));
    }

    /// The mouse is dragged: text is selected, and no link is meant.
    pub(super) fn drag_off_link(&mut self) {
        self.links.pressed = None;
    }

    /// The button went up: the link pressed there opens, unless the mouse was dragged (`clicked` is false).
    pub(super) fn release_link(&mut self, m: MouseEvent, clicked: bool, now: Instant) {
        let pressed = self.links.pressed.take();
        if let Some((_, target)) = pressed.filter(|(pos, _)| clicked && *pos == Position::new(m.column, m.row)) {
            self.open_link(target, now);
        }
    }

    /// [`Action::StepLinks`]: the keys go to the links, on the lowest one on the screen (the newest).
    pub(super) fn step_links(&mut self, now: Instant) {
        self.links.cursor = self.links.shown.last().map(|link| link.id);
        self.links.prompt = self.editor.text();
        if self.links.cursor.is_none() {
            self.widgets
                .notify("No file or folder to open on the screen", Level::Info, now);
        }
        self.dirty = true;
    }

    /// Whether the prompt holds what it held when the stepping began. Text that arrived since (spoken words, a prompt the
    /// engine gives back) is what the next Enter is for.
    fn on_prompt_as_stepped(&self) -> bool {
        self.editor.text() == self.links.prompt
    }

    /// A paste or a press came: the keys leave the links, so that the next Enter is not a link's.
    pub(super) fn end_link_stepping(&mut self) {
        if self.links.cursor.take().is_some() {
            self.dirty = true;
        }
    }

    /// Whether the keys step through the links.
    pub(super) fn on_links(&self) -> bool {
        self.links.cursor_at().is_some()
            && self.dialogs.is_empty()
            && self.find.is_none()
            && self.on_prompt_as_stepped()
    }

    /// A key while the keys step through the links: Up (and the key that began it) goes to the link above, Down to the one
    /// below, both wrap; Enter opens the link and Esc leaves. Any other key leaves too and does what it always does, so
    /// typing goes on in the prompt. True when the key was used.
    pub(super) fn links_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let Some(at) = self.links.cursor_at().filter(|_| self.on_links()) else {
            // Its link was not on the screen yet (see `Links::keep_cursor`): the key is the prompt's, and so are the next ones.
            self.links.cursor = None;
            return false;
        };
        self.dirty = true;
        let again = self.keymap.action(key) == Some(Action::StepLinks);
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let count = self.links.shown.len();
        let to = match key.code {
            _ if again => at + count - 1,
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab if plain => at + count - 1,
            KeyCode::Down | KeyCode::Right | KeyCode::Tab if plain => at + 1,
            _ => return self.leave_links(at, key.code == KeyCode::Enter && plain, now) || key.code == KeyCode::Esc,
        };
        self.links.cursor = self.links.shown.get(to % count).map(|link| link.id);
        true
    }

    /// The keys leave the links; with `open`, link number `at` opens. True when one did.
    fn leave_links(&mut self, at: usize, open: bool, now: Instant) -> bool {
        self.links.cursor = None;
        let target = self
            .links
            .shown
            .get(at)
            .filter(|_| open)
            .map(|link| link.target.clone());
        let opens = target.is_some();
        if let Some(target) = target {
            self.open_link(target, now);
        }
        opens
    }

    /// What the prompt's frame says while the keys step through the links: which one, and where it leads.
    pub(super) fn links_owner(&self) -> Option<String> {
        let at = self.links.cursor_at().filter(|_| self.on_links())?;
        let link = self.links.shown.get(at)?;
        let head = format!("links {}/{}: ", at + 1, self.links.shown.len());
        let label = self.link_label(&link.target);
        let room = usize::from(self.frame_width.saturating_sub(OWNER_ROOM));
        let left = room.saturating_sub(head.chars().count());
        if left == 0 {
            return Some(fit_left(&format!("{head}{label}"), room));
        }
        Some(format!("{head}{}", fit_left(&label, left)))
    }

    /// Where a link leads, in words: `open src/net/client.rs:42`, `open folder src/`, `find mod.rs`.
    fn link_label(&self, target: &Target) -> String {
        match target {
            Target::File { path, line } => {
                let behind = line.map(|n| format!(":{n}")).unwrap_or_default();
                format!("open {}{behind}", self.link_name(path))
            }
            Target::Folder(path) => format!("open folder {}/", self.link_name(path).trim_end_matches('/')),
            Target::Several(text) => format!("find {text}"),
        }
    }

    /// How a link's path is shown: below the session's folder from there, else in full.
    fn link_name(&self, path: &Path) -> String {
        self.session_cwd
            .as_deref()
            .map_or_else(|| path.display().to_string(), |cwd| display_of(cwd, path))
    }

    /// Searches the names below the folder of the conversation for `text`, in the Files tab.
    fn search_files_for(&mut self, text: &str) {
        let Some(base) = self.links_base() else {
            return;
        };
        self.open_files_search();
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.search_for(&base, text);
        }
    }

    /// Opens what a link leads to. A path is looked at first (see [`App::tick_links`]).
    fn open_link(&mut self, target: Target, now: Instant) {
        let (path, line) = match target {
            Target::File { path, line } => (path, line),
            Target::Folder(path) => (path, None),
            Target::Several(text) => return self.search_files_for(&text),
        };
        self.links.tickets += 1;
        let ticket = self.links.tickets;
        let (tx, wake, look) = (self.links.tx.clone(), self.browser_wake.clone(), path.clone());
        // Without a thread nothing answers, and the click is given up like one on a drive that is gone.
        std::thread::Builder::new()
            .name("spidair-link-open".into())
            .spawn(move || {
                tx.send((ticket, look_at(&look))).ok();
                if let Some(wake) = wake {
                    wake();
                }
            })
            .ok();
        self.links.opening = Some(Opening {
            path,
            line,
            until: now + ANSWER,
            ticket,
        });
    }

    /// Takes the answers that arrived: links that came or went, and the path of the link to open. True when the screen
    /// changes.
    pub(super) fn tick_links(&mut self, now: Instant) -> bool {
        let mut changed = self.links.resolver.pump();
        while let Ok((ticket, look)) = self.links.looks.try_recv() {
            if let Some(opening) = self.links.opening.take_if(|opening| opening.ticket == ticket) {
                self.open_looked_at(opening, look, now);
                changed = true;
            }
        }
        if let Some(opening) = self.links.opening.take_if(|opening| now >= opening.until) {
            let what = self.link_name(&opening.path);
            self.widgets.notify(
                format!("{what} does not answer: is its drive there?"),
                Level::Warning,
                now,
            );
            changed = true;
        }
        changed
    }

    /// Shows the path of a link in the Files tab, and a file in the main area too.
    fn open_looked_at(&mut self, opening: Opening, look: Look, now: Instant) {
        let Opening { path, line, .. } = opening;
        match look {
            Look::Gone => {
                let what = self.link_name(&path);
                self.widgets
                    .notify(format!("{what} is no longer there"), Level::Warning, now);
                self.links.files_changed();
            }
            Look::Folder => self.reveal_in_files(&path, true, true),
            Look::Unshowable(why) => {
                self.reveal_in_files(&path, false, true);
                self.widgets.notify(format!("Not shown: {why}"), Level::Info, now);
            }
            Look::File => {
                self.reveal_in_files(&path, false, false);
                match open_request(path) {
                    // A picture or a PDF has a tab of its own.
                    ViewRequest::OpenFile { path } => self.open_tab_file(&path, now),
                    ViewRequest::OpenEditView { path, .. } => self.open_linked_file(path, line, now),
                    _ => {}
                }
            }
        }
    }
}

impl Links {
    /// Adds the links of `piece`. They do not overlap: the first one that leads somewhere has the place.
    fn find(&mut self, piece: &PathText) {
        let mut free = 0;
        for named in &piece.named {
            if named.span.start < free {
                continue;
            }
            let cells = piece.flow.cells(&named.span);
            if cells.is_empty() {
                continue;
            }
            let Some(target) = self.resolver.look(&named.ask) else {
                continue;
            };
            let Some((row, column)) = piece.flow.start(&named.span) else {
                continue;
            };
            free = named.span.end;
            self.shown.push(Shown {
                id: (piece.block, row, column),
                cells,
                target,
            });
        }
    }

    /// The link the keys were on may have scrolled out: they go to the nearest one above it, else below. While the paths of
    /// what scrolled in are still looked up they wait for them.
    fn keep_cursor(&mut self) {
        let Some(cursor) = self.cursor else {
            return;
        };
        if self.shown.is_empty() && self.resolver.waits() {
            return;
        }
        let above = self.shown.iter().rev().find(|link| link.id <= cursor);
        self.cursor = above.or(self.shown.first()).map(|link| link.id);
    }

    /// Draws the links as the transcript draws its web links, and the one pressed or stepped to on a ground.
    fn paint(&self, buf: &mut Buffer, theme: &Theme) {
        let link = theme.fg(Token::MdLink).add_modifier(Modifier::UNDERLINED);
        let on = link.patch(theme.bg(Token::SelectedBg)).add_modifier(Modifier::BOLD);
        let pressed = self
            .pressed
            .as_ref()
            .and_then(|(pos, _)| self.at(*pos))
            .map(|link| link.id);
        let lit = self.cursor.or(pressed);
        let found = theme.color(Token::SearchMatchBg);
        for shown in &self.shown {
            let style = if lit == Some(shown.id) { on } else { link };
            for pos in shown.cells.iter().flat_map(|cells| cells.positions()) {
                // A match of the find bar keeps its colours.
                let cell = buf.cell_mut(pos).filter(|cell| cell.bg != found);
                cell.map(|cell| cell.set_style(style));
            }
        }
    }
}

/// Looks at the path of a link. It is on a thread: the drive may not answer.
fn look_at(path: &Path) -> Look {
    match std::fs::metadata(path) {
        Err(_) => Look::Gone,
        Ok(meta) if meta.is_dir() => Look::Folder,
        // These are shown by a tab that says itself what it cannot read.
        Ok(_) if matches!(open_request(path.to_path_buf()), ViewRequest::OpenFile { .. }) => Look::File,
        Ok(_) => unshowable(path).map_or_else(Look::Unshowable, |()| Look::File),
    }
}
