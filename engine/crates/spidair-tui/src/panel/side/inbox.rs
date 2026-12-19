//! The Inbox view of the side panel: what the agent asked, answered and reported, in three lists under one strip.
//!
//! The strip (S2) names the lists with their unread counts as superscripts; `tab` and `shift+tab` (or `1`, `2`, `3`)
//! switch between them. The lists are the session's inbox items (see `spidair_session::inbox`), handed over as a
//! snapshot with [`InboxView::set_items`]:
//!
//! - Answers (A3): a thread is the operator's messages sent while the agent ran and the agent's replies, one line each
//!   with its time. `enter` attaches the thread to the prompt as a reply, `d` marks it done, `f` shows the done ones.
//! - Questions (Q1): what the agent asked, with its options as buttons. `←` `→` pick one, `enter` sends it, `e` writes
//!   an answer of the operator's own, `d` dismisses the question. The default is shown, and the engine takes it when
//!   the run ends without an answer.
//! - Progress (P1): the milestones, as a dated log of today. Showing the list marks them seen (they dim); `f` shows
//!   every day.
//!
//! The lists take the mouse too: a click on a list's name on the strip switches to it, a click on a row selects it, and
//! a click on a button does what its key does (see [`Action`]).
//!
//! The view never writes the session: an action leaves a [`ViewRequest`] for the app, which sends it to the host.
//! The badge is the unread count of all three lists.

mod render;

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use spidair_session::{InboxItem, Progress, Question, Thread, unread_counts};

use super::{Badge, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::wheel::Wheel;

/// The id of the older group's header in the answers list (no thread has this id).
pub(super) const OLDER: &str = "older";
/// Answers whose last line is older than this many days are grouped under [`OLDER`], collapsed.
const OLDER_AFTER_DAYS: u64 = 7;
const DAY_MS: u64 = 86_400_000;

/// The three lists, in the strip's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    /// The answer threads.
    Answers,
    /// The questions the agent asked.
    Questions,
    /// The progress milestones.
    Progress,
}

impl List {
    /// The lists in strip order.
    pub const ALL: [List; 3] = [List::Answers, List::Questions, List::Progress];

    /// The list's name on the strip.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Answers => "answers",
            Self::Questions => "questions",
            Self::Progress => "progress",
        }
    }

    fn slot(self) -> usize {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }

    /// The next list (`forward`) or the previous one, wrapping.
    fn step(self, forward: bool) -> Self {
        let n = Self::ALL.len();
        let next = if forward {
            (self.slot() + 1) % n
        } else {
            (self.slot() + n - 1) % n
        };
        Self::ALL[next]
    }
}

/// A free-text answer being written to question `question` (`e`, or a question with no options).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Draft {
    question: String,
    text: String,
}

/// What a button does, the same as its key: `enter` sends the picked option, `e` writes, `d` dismisses or marks done,
/// `enter` on a thread replies. `Option` picks the question's option by its index.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Option(usize),
    Send,
    Write,
    Dismiss,
    Reply,
    Done,
}

/// A button of the last render: the body line it is on, its columns, and the block (by id) it belongs to.
#[derive(Debug, Clone)]
struct Hit {
    line: usize,
    cols: Range<usize>,
    id: String,
    action: Action,
}

/// The Inbox tab. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one view state that a key toggles"
)]
pub struct InboxView {
    items: Vec<InboxItem>,
    list: List,
    /// The selected block's id in each list (see [`List::slot`]); the first one when unset or gone.
    selected: [Option<String>; 3],
    /// Whether the done threads and the answered or dismissed questions are listed (`f`).
    show_done: bool,
    /// Whether the progress log lists every day, not only today (`f` on the progress list).
    all_days: bool,
    /// The answers whose lines are shown (`enter` on a thread); the others show one line.
    expanded: HashSet<String>,
    /// Whether the older answers are listed under their group's header (`enter` on it).
    older_open: bool,
    /// Whether the answers list shows the unread threads only (`u`).
    unread_only: bool,
    /// The search text being typed (`/`), and the query the answers are filtered by (applied with `enter`).
    search_draft: Option<String>,
    query: String,
    /// The option each question's buttons point at, by question id (the default's when unset).
    picks: HashMap<String, usize>,
    draft: Option<Draft>,
    /// The first body line on screen.
    scroll: usize,
    /// What the scroll last followed: the list, the selected block's id and lines, and the body height. The body
    /// follows the selection only when this changes, so the wheel can scroll away and a block taller than the body
    /// does not flip between its top and bottom on every frame (the shaking of 2026-12-07).
    followed: Option<(List, String, Range<usize>, usize)>,
    /// The unix time of the snapshot, and the local offset in seconds: "today" and the clock times follow them.
    now_ms: u64,
    offset_secs: i32,
    request: Option<ViewRequest>,
    /// The selectable blocks of the last render: id and the body lines they take.
    blocks: Vec<(String, Range<usize>)>,
    /// The body's lines, built for `body_key` (see [`render::draw`]); `blocks` and `hits` come from the same build.
    body: Vec<Line<'static>>,
    body_key: Option<render::BodyKey>,
    /// Bumped by each change of the items or the picks, the two inputs of the body that are not in its key.
    revision: u64,
    /// How many times the body was built: the tests count them (a frame with no change builds nothing).
    #[cfg(test)]
    body_builds: usize,
    /// The buttons of the last render.
    hits: Vec<Hit>,
}

impl InboxView {
    /// An empty view on the answers list.
    #[must_use]
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            list: List::Answers,
            selected: [None, None, None],
            show_done: false,
            all_days: false,
            expanded: HashSet::new(),
            older_open: false,
            unread_only: false,
            search_draft: None,
            query: String::new(),
            picks: HashMap::new(),
            draft: None,
            scroll: 0,
            followed: None,
            now_ms: 0,
            offset_secs: 0,
            request: None,
            blocks: Vec::new(),
            hits: Vec::new(),
            body: Vec::new(),
            body_key: None,
            revision: 0,
            #[cfg(test)]
            body_builds: 0,
        }
    }

    /// Takes a new snapshot of the session's items. `now_ms` is the unix time it was taken at and `offset_secs` the
    /// local offset then (see [`local_offset_secs`]): "today" and the clock times follow them.
    pub fn set_items(&mut self, items: Vec<InboxItem>, now_ms: u64, offset_secs: i32) {
        self.items = items;
        self.now_ms = now_ms;
        self.offset_secs = offset_secs;
        self.revision += 1;
    }

    /// The list on show.
    #[must_use]
    pub fn list(&self) -> List {
        self.list
    }

    /// The unread items of all three lists: the tab's badge.
    #[must_use]
    pub fn unread(&self) -> usize {
        unread_counts(&self.items).total()
    }

    /// Selects `list` (the strip's `tab`, `shift+tab` and `1`–`3`). A draft is dropped; showing the progress list asks
    /// for its milestones to be marked seen (see [`InboxView::seen_request`]).
    pub fn select_list(&mut self, list: List) {
        if self.list != list {
            self.draft = None;
            self.scroll = 0;
        }
        self.list = list;
        self.request = self.seen_request();
    }

    /// The request that marks the progress milestones on show seen, when the progress list is on show and some of
    /// them are not seen yet. The app sends it (see [`crate::app`]) after a snapshot and after the list changed.
    #[must_use]
    pub fn seen_request(&self) -> Option<ViewRequest> {
        if self.list != List::Progress {
            return None;
        }
        let ids: Vec<String> = self
            .shown_progress()
            .into_iter()
            .filter(|p| !p.seen)
            .map(|p| p.id.clone())
            .collect();
        (!ids.is_empty()).then_some(ViewRequest::SeenInbox { ids })
    }

    /// The threads the answers list shows: open ones, and the done ones with `f`, under the unread filter and the search.
    /// The newest first.
    fn threads(&self) -> Vec<&Thread> {
        let mut out: Vec<&Thread> = self
            .items
            .iter()
            .filter_map(|i| match i {
                InboxItem::Thread(t) if (self.show_done || !t.done) && self.shows_thread(t) => Some(t),
                _ => None,
            })
            .collect();
        out.sort_by_key(|t| std::cmp::Reverse(t.items.last().map_or(0, |l| l.at)));
        out
    }

    /// Whether the answers list is filtered: unread only, or a search on.
    pub(super) fn filtering(&self) -> bool {
        self.unread_only || self.searched()
    }

    /// Whether a search is applied to the answers list (its text, blank when none).
    pub(super) fn searched(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Whether the answers list shows thread `t` under the unread filter and the search (a thread matches when one of its
    /// lines contains the query, ignoring case).
    fn shows_thread(&self, t: &Thread) -> bool {
        let unread = !t.done && t.items.last().is_some_and(|l| l.from == spidair_session::Speaker::Me);
        if self.unread_only && !unread {
            return false;
        }
        let query = self.query.trim().to_lowercase();
        query.is_empty() || t.items.iter().any(|l| l.text.to_lowercase().contains(&query))
    }

    /// The answers the list shows as its recent ones and its older ones (the last line is older than
    /// [`OLDER_AFTER_DAYS`]), each newest first.
    pub(super) fn thread_groups(&self) -> (Vec<&Thread>, Vec<&Thread>) {
        let cutoff = self.now_ms.saturating_sub(OLDER_AFTER_DAYS * DAY_MS);
        self.threads()
            .into_iter()
            .partition(|t| t.items.last().map_or(0, |l| l.at) >= cutoff)
    }

    /// The questions the questions list shows: unanswered ones first, then (with `f`) the answered and dismissed ones.
    fn questions(&self) -> Vec<&Question> {
        let mut out: Vec<&Question> = self
            .items
            .iter()
            .filter_map(|i| match i {
                InboxItem::Question(q) if self.show_done || is_open(q) => Some(q),
                _ => None,
            })
            .collect();
        out.sort_by_key(|q| (!is_open(q), std::cmp::Reverse(q.asked_at)));
        out
    }

    /// Every progress milestone, the newest first.
    fn progress(&self) -> Vec<&Progress> {
        let mut out: Vec<&Progress> = self
            .items
            .iter()
            .filter_map(|i| match i {
                InboxItem::Progress(p) => Some(p),
                _ => None,
            })
            .collect();
        out.sort_by_key(|p| std::cmp::Reverse(p.at));
        out
    }

    /// The milestones the progress log shows: today's, or all of them with `f`.
    fn shown_progress(&self) -> Vec<&Progress> {
        let today = render::day_of(self.now_ms, self.offset_secs);
        self.progress()
            .into_iter()
            .filter(|p| self.all_days || render::day_of(p.at, self.offset_secs) == today)
            .collect()
    }

    /// The ids of the selectable blocks of `list`, in order (progress has none: its rows are only read).
    fn block_ids(&self, list: List) -> Vec<String> {
        match list {
            List::Answers => {
                let (recent, older) = self.thread_groups();
                let mut ids: Vec<String> = recent.iter().map(|t| t.id.clone()).collect();
                if !older.is_empty() {
                    ids.push(OLDER.to_owned());
                    ids.extend(older.iter().filter(|_| self.older_open).map(|t| t.id.clone()));
                }
                ids
            }
            List::Questions => self.questions().iter().map(|q| q.id.clone()).collect(),
            List::Progress => Vec::new(),
        }
    }

    /// The selected block's id in `list`: the one chosen, else the first.
    fn selected_id(&self, list: List) -> Option<String> {
        let ids = self.block_ids(list);
        let chosen = self.selected[list.slot()].as_ref();
        match chosen.filter(|id| ids.contains(id)) {
            Some(id) => Some(id.clone()),
            None => ids.into_iter().next(),
        }
    }

    /// The question's chosen option index: the one picked, else its default's, else the first.
    fn pick_of(&self, q: &Question) -> usize {
        if let Some(&i) = self.picks.get(&q.id) {
            return i;
        }
        q.default
            .as_ref()
            .and_then(|d| q.options.iter().position(|o| o == d))
            .unwrap_or(0)
    }

    /// The selected question, if the questions list shows one.
    fn selected_question(&self) -> Option<&Question> {
        let id = self.selected_id(List::Questions)?;
        self.questions().into_iter().find(|q| q.id == id)
    }

    /// Moves the selection `delta` blocks (clamped at both ends). False when the list has no blocks.
    fn move_selection(&mut self, delta: isize) -> bool {
        let ids = self.block_ids(self.list);
        if ids.is_empty() {
            return false;
        }
        let current = self
            .selected_id(self.list)
            .and_then(|id| ids.iter().position(|i| *i == id))
            .unwrap_or(0);
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current.saturating_add(delta.unsigned_abs()).min(ids.len() - 1)
        };
        self.selected[self.list.slot()] = Some(ids[next].clone());
        true
    }

    /// `←` / `→`: the question's buttons move. False when the selected question has no options.
    fn pick_step(&mut self, delta: isize) -> bool {
        let Some(q) = self.selected_question() else {
            return false;
        };
        let len = q.options.len();
        if len == 0 {
            return false;
        }
        let id = q.id.clone();
        let current = self.pick_of(q);
        let next = if delta < 0 {
            current.saturating_sub(1)
        } else {
            (current + 1).min(len - 1)
        };
        self.picks.insert(id, next);
        self.revision += 1;
        true
    }

    /// `enter` on the answers list: a thread shows its lines, or hides them again; the older group's header opens or
    /// closes the group.
    fn expand_selected(&mut self) -> bool {
        let Some(id) = self.selected_id(List::Answers) else {
            return false;
        };
        if id == OLDER {
            self.older_open = !self.older_open;
        } else if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.revision += 1;
        true
    }

    /// The answers list's `r` (reply), `u` (the unread filter) and `/` (search).
    fn answers_key(&mut self, key: char) -> bool {
        match key {
            'r' => self.reply(),
            'u' => self.toggle_unread(),
            _ => self.start_search(),
        }
    }

    /// `u`: the answers list shows the unread threads only, or all of them again.
    fn toggle_unread(&mut self) -> bool {
        self.unread_only = !self.unread_only;
        self.revision += 1;
        true
    }

    /// `esc` on the answers list with a search applied: the search is dropped (the unread filter stays). False
    /// otherwise, so the next `esc` is the panel's.
    fn clear_search(&mut self) -> bool {
        if self.list != List::Answers || !self.searched() {
            return false;
        }
        self.query.clear();
        self.revision += 1;
        true
    }

    /// `/`: the search text is typed, starting from the current query.
    fn start_search(&mut self) -> bool {
        self.search_draft = Some(self.query.clone());
        self.revision += 1;
        true
    }

    /// The search's key handling: typed text edits it, `enter` applies it (blank shows every thread), `esc` drops it.
    fn search_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut draft) = self.search_draft.take() else {
            return false;
        };
        let keep = match key.code {
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                draft.push(c);
                true
            }
            KeyCode::Backspace => {
                draft.pop();
                true
            }
            KeyCode::Enter => {
                draft.trim().clone_into(&mut self.query);
                false
            }
            KeyCode::Esc => false,
            _ => {
                self.search_draft = Some(draft);
                return false;
            }
        };
        self.search_draft = keep.then_some(draft);
        self.revision += 1;
        true
    }

    /// `r` on the answers list: the thread goes to the prompt as a reply, its question as the chip's label.
    fn reply(&mut self) -> bool {
        let Some(id) = self.selected_id(List::Answers) else {
            return false;
        };
        let Some(thread) = self.threads().into_iter().find(|t| t.id == id) else {
            return false;
        };
        let label = thread
            .items
            .iter()
            .rev()
            .find(|l| l.from == spidair_session::Speaker::You)
            .map_or_else(String::new, |l| l.text.clone());
        self.request = Some(ViewRequest::ReplyThread { id, label });
        true
    }

    /// `enter` on the questions list: the picked option is sent as the answer; a question with no options takes the
    /// operator's own text, which the draft is opened for.
    fn answer_selected(&mut self) -> bool {
        let Some(q) = self.selected_question() else {
            return false;
        };
        if q.options.is_empty() {
            return self.write_answer();
        }
        let id = q.id.clone();
        let answer = q.options[self.pick_of(q)].clone();
        self.request = Some(ViewRequest::AnswerQuestion { id, answer });
        true
    }

    /// `e`: the selected question's answer is written as text.
    fn write_answer(&mut self) -> bool {
        let Some(q) = self.selected_question() else {
            return false;
        };
        self.draft = Some(Draft {
            question: q.id.clone(),
            text: String::new(),
        });
        true
    }

    /// The draft's key handling: typed text edits it, `enter` sends it (blank does nothing), `esc` drops it.
    fn draft_key(&mut self, key: KeyEvent) -> bool {
        let Some(draft) = self.draft.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                draft.text.push(c);
            }
            KeyCode::Backspace => {
                draft.text.pop();
            }
            KeyCode::Enter => {
                let answer = draft.text.trim().to_owned();
                let id = draft.question.clone();
                if !answer.is_empty() {
                    self.draft = None;
                    self.request = Some(ViewRequest::AnswerQuestion { id, answer });
                }
            }
            KeyCode::Esc => self.draft = None,
            _ => return false,
        }
        true
    }

    /// `d`: the selected thread or question is done (it leaves the lists until `f`).
    fn done_selected(&mut self) -> bool {
        let id = match self.list {
            List::Answers | List::Questions => self.selected_id(self.list).filter(|id| id != OLDER),
            List::Progress => None,
        };
        let Some(id) = id else {
            return false;
        };
        self.request = Some(ViewRequest::DoneInbox { id });
        true
    }

    /// `f`: the done ones (threads, questions) or every day (progress).
    fn toggle_more(&mut self) -> bool {
        match self.list {
            List::Progress => self.all_days = !self.all_days,
            List::Answers | List::Questions => self.show_done = !self.show_done,
        }
        true
    }

    /// The block (by id) a click on body line `line` lands on.
    fn block_at(&self, line: usize) -> Option<String> {
        self.blocks
            .iter()
            .find(|(_, range)| range.contains(&line))
            .map(|(id, _)| id.clone())
    }

    /// A click on the strip at column `col`: the list whose name is there is shown. False off the names.
    fn strip_click(&mut self, col: usize, width: usize) -> bool {
        let Some(list) = render::strip_labels(self, width)
            .into_iter()
            .find(|label| label.cols.contains(&col))
            .map(|label| label.list)
        else {
            return false;
        };
        self.select_list(list);
        true
    }

    /// A click on the body at column `col` of body line `line`: a button does its action on its block, which is then
    /// the selected one; any other click on a block selects it. False when nothing is there.
    fn body_click(&mut self, col: usize, line: usize) -> bool {
        if let Some(hit) = self
            .hits
            .iter()
            .find(|h| h.line == line && h.cols.contains(&col))
            .cloned()
        {
            self.selected[self.list.slot()] = Some(hit.id.clone());
            return match hit.action {
                Action::Option(i) => {
                    self.picks.insert(hit.id, i);
                    self.revision += 1;
                    true
                }
                Action::Send => self.answer_selected(),
                Action::Write => self.write_answer(),
                Action::Dismiss | Action::Done => self.done_selected(),
                Action::Reply => self.reply(),
            };
        }
        match self.block_at(line) {
            Some(id) => {
                self.selected[self.list.slot()] = Some(id);
                true
            }
            None => false,
        }
    }
}

/// Whether a question still waits for the operator: unanswered and not dismissed.
pub(super) fn is_open(q: &Question) -> bool {
    !q.done && q.answer.is_none()
}

/// The local offset of `now` in seconds east of UTC (0 when the system does not say).
#[must_use]
pub fn local_offset_secs(now: std::time::SystemTime) -> i32 {
    time::UtcOffset::local_offset_at(time::OffsetDateTime::from(now))
        .unwrap_or(time::UtcOffset::UTC)
        .whole_seconds()
}

impl Default for InboxView {
    fn default() -> Self {
        Self::new()
    }
}

impl SideView for InboxView {
    fn id(&self) -> &'static str {
        "inbox"
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "SideView::title is &str for views with dynamic titles"
    )]
    fn title(&self) -> &str {
        "Inbox"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Inbox
    }

    fn badge(&self) -> Badge {
        match self.unread() {
            0 => Badge::None,
            n => Badge::Count(u32::try_from(n).unwrap_or(u32::MAX)),
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        render::draw(self, area, buf, cx);
    }

    /// Tab and Shift+Tab step the lists in `on_key`; the pane is the list shown.
    fn pane(&self) -> Option<&'static str> {
        Some(match self.list {
            List::Answers => "answers",
            List::Questions => "questions",
            List::Progress => "progress",
        })
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.draft.is_some() && self.draft_key(key) {
            return true;
        }
        if self.search_draft.is_some() && self.search_key(key) {
            return true;
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let used = match key.code {
            KeyCode::Tab if plain => {
                self.select_list(self.list.step(true));
                true
            }
            KeyCode::BackTab => {
                self.select_list(self.list.step(false));
                true
            }
            KeyCode::Char(c @ '1'..='3') if plain => {
                let index = usize::from(u8::try_from(c).unwrap_or(b'1') - b'1');
                self.select_list(List::ALL[index]);
                true
            }
            KeyCode::Up | KeyCode::Char('k') if plain => self.move_or_scroll(-1),
            KeyCode::Down | KeyCode::Char('j') if plain => self.move_or_scroll(1),
            KeyCode::Left if self.list == List::Questions => self.pick_step(-1),
            KeyCode::Right if self.list == List::Questions => self.pick_step(1),
            KeyCode::Enter => match self.list {
                List::Answers => self.expand_selected(),
                List::Questions => self.answer_selected(),
                List::Progress => false,
            },
            KeyCode::Char(c @ ('r' | 'u' | '/')) if plain && self.list == List::Answers => self.answers_key(c),
            KeyCode::Esc => self.clear_search(),
            KeyCode::Char('e') if plain && self.list == List::Questions => self.write_answer(),
            KeyCode::Char('d') if plain => self.done_selected(),
            KeyCode::Char('f') if plain => self.toggle_more(),
            _ => false,
        };
        if used && self.request.is_none() {
            self.request = self.seen_request();
        }
        used
    }

    fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        match ev.kind {
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_sub(usize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_add(usize::from(wheel.rows));
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let (Some(col), Some(row)) = (ev.column.checked_sub(area.x), ev.row.checked_sub(area.y)) else {
                    return false;
                };
                let row = usize::from(row);
                let used = if row < render::STRIP_ROWS {
                    self.strip_click(usize::from(col), usize::from(area.width))
                } else {
                    self.body_click(usize::from(col), self.scroll + row - render::STRIP_ROWS)
                };
                if used && self.request.is_none() {
                    self.request = self.seen_request();
                }
                used
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn takes_text(&self) -> bool {
        self.draft.is_some() || self.search_draft.is_some()
    }

    fn takes_esc(&self) -> bool {
        self.draft.is_some() || self.search_draft.is_some() || (self.list == List::Answers && self.searched())
    }

    fn takes_slash(&self) -> bool {
        self.list == List::Answers
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl InboxView {
    /// `↑` / `↓` on the progress list scroll the log; on the others they move the selection.
    fn move_or_scroll(&mut self, delta: isize) -> bool {
        if self.list == List::Progress {
            self.scroll = if delta < 0 {
                self.scroll.saturating_sub(1)
            } else {
                self.scroll.saturating_add(1)
            };
            return true;
        }
        self.move_selection(delta)
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
