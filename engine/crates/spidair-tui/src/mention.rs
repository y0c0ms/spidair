//! The `@` list above the editor: the files and folders of the run's folder that match what is typed after an `@`, best first.
//!
//! It is open while the cursor is in an `@` token: an `@` at the start of the text, after whitespace or after an opening
//! bracket or quote, with no whitespace behind it (`@"` takes a name with spaces). An `@` inside a word (`me@home`) opens
//! nothing, and neither does a path outside the folder (`@/etc`, `@~/x`, `@../x`).
//!
//! The paths come from the Files tab's walk ([`Walk`]) and are ranked as its name search ranks them ([`Ranking`]): what git
//! ignores is left out. The walk reads the disk on threads of its own, and here every step takes a few milliseconds at most
//! and goes on at the next tick, so typing waits neither for a big folder nor for a drive that does not answer. The walk of
//! a folder is kept, read again behind the list when an `@` is typed later, and freed once none was typed for 10 minutes.
//!
//! Keys: Up and Down move (wrapping), Tab takes the highlighted row, and so does Enter. Enter is the prompt's when the name was
//! typed whole, or when a folder was just taken and nothing chosen in it. Esc closes the list until the text changes.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::commands::complete::{ListRow, draw_list, list_height, list_lines, list_window};
use crate::component::{Component, Handled};
use crate::panel::files::fuzzy::{Ranking, Tier};
use crate::panel::files::index::{Entry, Index, Walk};
use crate::text::{self, slice_or_empty};
use crate::theme::{Theme, Token};

/// The longest one step works on the paths: a fraction of a frame, so the key that caused it is drawn at once.
const SLICE: Duration = Duration::from_millis(3);
/// How long Tab or Enter may finish the search first, so it takes the best match and not the best one so far.
const FINISH: Duration = Duration::from_millis(40);
/// How often an open list looks for what the walk has found.
const POLL: Duration = Duration::from_millis(30);
/// A walk this old is read again when an `@` is typed: the agent, or the user, may have made the file a moment ago.
const STALE: Duration = Duration::from_secs(2);
/// The paths of a list nobody opened for this long are freed (rule R3 of docs/engine/design/lazy-quiet.md).
const UNUSED: Duration = Duration::from_mins(10);
/// The longest text after an `@` that is looked for.
const MAX_QUERY: usize = 300;
/// What may stand right in front of an `@`, and what ends a name behind it.
const OPENERS: &[char] = &['(', '[', '{', '<', '"', '\'', '`'];
const CLOSERS: &[char] = &[')', ']', '}', '>', '"', '\'', '`', ',', ';'];

/// What Tab or Enter takes: the text to put in place of the bytes `token` of the editor's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Take {
    /// The `@` and what was typed behind it.
    pub token: Range<usize>,
    /// The file or folder, with its full path.
    pub path: PathBuf,
    /// What is written for it: `@src/main.rs`, a folder with a `/` at its end, a name with spaces in quotes.
    pub text: String,
    /// It is a folder: the list goes on inside it.
    pub dir: bool,
}

/// An `@` token of a text: its bytes, and what is looked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Typed {
    token: Range<usize>,
    query: String,
}

/// One search over the paths, which may still be coming in.
#[derive(Debug, Default)]
struct Search {
    /// The folder typed in front of the last `/`, with that `/` (empty for none).
    base: String,
    /// What is typed behind it.
    name: String,
    /// The matches of `name` inside `base`.
    inside: Ranking,
    /// The matches of the whole query anywhere: used when there are none inside `base` (`app/input` for
    /// `crates/tui/src/app/input.rs`).
    anywhere: Ranking,
    /// With no `name`: what is directly in `base`, and how many of the paths were looked at.
    listed: Vec<usize>,
    looked: usize,
}

impl Search {
    fn new(query: &str) -> Self {
        let cut = query.rfind('/').map_or(0, |at| at + 1);
        let (base, name) = (slice_or_empty(query, ..cut), slice_or_empty(query, cut..));
        Self {
            base: base.to_owned(),
            name: name.to_owned(),
            inside: Ranking::new(name),
            // Without a folder in front both searches are the same one.
            anywhere: Ranking::new(if base.is_empty() { "" } else { query }),
            listed: Vec::new(),
            looked: 0,
        }
    }

    fn done(&self, entries: &[Entry]) -> bool {
        self.inside.done(entries)
            && self.anywhere.done(entries)
            && (!self.name.is_empty() || self.looked >= entries.len())
    }

    /// Goes on through `entries` until `until` or their end.
    fn advance(&mut self, entries: &[Entry], until: Instant) {
        let base = self.base.as_str();
        self.inside
            .advance(entries, |rel| below(rel, base).is_some(), Some(until));
        self.anywhere.advance(entries, |_| true, Some(until));
        while self.name.is_empty() && self.looked < entries.len() {
            let end = (self.looked + 4096).min(entries.len());
            let found = (self.looked..end).filter(|&at| {
                entries
                    .get(at)
                    .and_then(|entry| below(&entry.rel, base))
                    .is_some_and(|name| !name.is_empty() && !name.contains('/'))
            });
            self.listed.extend(found);
            self.looked = end;
            if Instant::now() >= until {
                break;
            }
        }
    }

    /// The matches so far, best first, and how many there are in all.
    fn found(&self, entries: &[Entry]) -> (Vec<usize>, usize) {
        if self.name.is_empty() && !self.listed.is_empty() {
            let mut listed = self.listed.clone();
            // Folders first, then by name; the hidden ones last in each.
            listed.sort_by_cached_key(|&at| {
                let entry = &entries[at];
                let name = file_name(&entry.rel);
                (!entry.dir, name.starts_with('.'), name.to_lowercase())
            });
            let total = listed.len();
            return (listed, total);
        }
        let ranking = if self.inside.total() > 0 {
            &self.inside
        } else {
            &self.anywhere
        };
        let found = ranking.found(entries);
        // Letters scattered over a path are a match only when nothing holds what was typed.
        let close = found.iter().take_while(|found| found.tier != Tier::Loose).count();
        if close > 0 && close < found.len() {
            return (found[..close].iter().map(|found| found.at).collect(), close);
        }
        (found.into_iter().map(|found| found.at).collect(), ranking.total())
    }
}

/// What of the path `rel` is below the folder `base` (written with a `/` at its end, or empty), in any case of its letters.
fn below<'a>(rel: &'a str, base: &str) -> Option<&'a str> {
    let head = rel.get(..base.len())?;
    head.eq_ignore_ascii_case(base)
        .then(|| slice_or_empty(rel, base.len()..))
}

fn file_name(rel: &str) -> &str {
    slice_or_empty(rel, rel.rfind('/').map_or(0, |at| at + 1)..)
}

/// The `@` list. The app calls [`Mentions::set_text`] after each event that may have changed the text, and
/// [`Mentions::tick`] at [`Mentions::next_deadline`].
#[derive(Default)]
pub struct Mentions {
    /// The text and the cursor the list was computed for.
    text: String,
    cursor: usize,
    typed: Option<Typed>,
    search: Search,
    /// The paths the list looks through.
    index: Index,
    /// The walk that reads the folder, and the paths of a repeated one: they take the place of `index` once it is whole.
    walk: Option<Walk>,
    again: Option<Index>,
    /// The rows: indices into `index`, best first. `total` counts the matches past them too.
    rows: Vec<usize>,
    total: usize,
    selected: usize,
    /// Up or Down moved the highlight: the row was chosen.
    chosen: bool,
    /// Esc closed the list for this text.
    hidden: bool,
    take: Option<Take>,
    /// When the list was last in use.
    used: Option<Instant>,
}

impl Mentions {
    /// Follows the editor's `text` with the cursor at byte `cursor`. `root` is the folder looked through; `None` closes the
    /// list (no folder, or a text in which an `@` means nothing: a `!command`).
    pub fn set_text(&mut self, text: &str, cursor: usize, root: Option<&Path>) {
        let same_root = match root {
            Some(root) => root == self.index.root,
            None => self.typed.is_none(),
        };
        if text == self.text && cursor == self.cursor && same_root {
            return;
        }
        if text != self.text {
            self.hidden = false;
        }
        text.clone_into(&mut self.text);
        self.cursor = cursor;
        let was_open = self.typed.is_some();
        self.typed = root.and_then(|_| at_token(text, cursor));
        let (Some(root), Some(typed)) = (root, &self.typed) else {
            self.rows.clear();
            return;
        };
        self.search = Search::new(&typed.query);
        (self.selected, self.chosen) = (0, false);
        self.used = Some(Instant::now());
        self.read(root, !was_open);
        self.step(Instant::now() + SLICE);
        self.refresh();
    }

    /// Sees to it that the paths of `root` are there or being read. `opened`: the list opens now, so an old walk is repeated.
    fn read(&mut self, root: &Path, opened: bool) {
        if self.index.root != root {
            self.index = Index::of(root.to_path_buf());
            (self.walk, self.again) = (None, None);
        }
        // One walk at a time: a drive that does not answer holds its threads, and only those.
        if self.walk.is_some() {
            return;
        }
        let keep = STALE.max(self.index.took * 10);
        match self.index.read_at {
            None => self.walk = Some(Walk::start(root.to_path_buf())),
            Some(at) if opened && at.elapsed() >= keep => {
                self.walk = Some(Walk::start(root.to_path_buf()));
                self.again = Some(Index::of(root.to_path_buf()));
            }
            Some(_) => {}
        }
    }

    /// Takes in what the walk found, until `until`. True when the paths the list looks through changed, or their walk ended.
    fn drain(&mut self, until: Instant) -> bool {
        let Some(walk) = &self.walk else {
            return false;
        };
        let into = self.again.as_mut().unwrap_or(&mut self.index);
        let before = into.entries.len();
        let ended = walk.drain(into, until);
        let found = into.entries.len() != before;
        if !ended {
            return found && self.again.is_none();
        }
        self.walk = None;
        if let Some(again) = self.again.take() {
            self.replace(again);
        }
        true
    }

    /// Takes in what the walk found and goes on with the search, until `until`. True when there was something to do.
    fn step(&mut self, until: Instant) -> bool {
        let mut moved = self.drain(until);
        if !self.search.done(&self.index.entries) {
            self.search.advance(&self.index.entries, until);
            moved = true;
        }
        moved
    }

    /// The folder was read again: the search starts over in the new paths, and a chosen row stays chosen.
    fn replace(&mut self, again: Index) {
        let chosen = self.highlighted().filter(|_| self.chosen).cloned();
        self.index = again;
        if let Some(typed) = &self.typed {
            self.search = Search::new(&typed.query);
            self.search.advance(&self.index.entries, Instant::now() + SLICE);
        }
        let entries = &self.index.entries;
        self.rows = chosen
            .and_then(|entry| entries.iter().position(|other| *other == entry))
            .into_iter()
            .collect();
        (self.selected, self.chosen) = (0, !self.rows.is_empty());
    }

    /// Reads the rows off the search. The highlight stays on a row the user chose, else it is on the best one.
    fn refresh(&mut self) {
        let old_rows = std::mem::take(&mut self.rows);
        let _ = self.recompute(&old_rows);
    }

    /// [`Mentions::refresh`] against the rows `old` it had: says whether what is shown changed.
    fn recompute(&mut self, old: &[usize]) -> bool {
        let chosen = old.get(self.selected).copied().filter(|_| self.chosen);
        let (before_total, before_selected) = (self.total, self.selected);
        (self.rows, self.total) = self.search.found(&self.index.entries);
        let at = chosen.and_then(|at| self.rows.iter().position(|&row| row == at));
        (self.selected, self.chosen) = (at.unwrap_or(0), at.is_some());
        old != self.rows.as_slice() || before_total != self.total || before_selected != self.selected
    }

    fn highlighted(&self) -> Option<&Entry> {
        self.index.entries.get(*self.rows.get(self.selected)?)
    }

    /// Whether paths may still come: the first walk of the folder is not over, or the search has not seen them all.
    fn searching(&self) -> bool {
        (self.walk.is_some() && self.again.is_none()) || !self.search.done(&self.index.entries)
    }

    /// True while the list is shown: it has rows, or it is still looking for the first one.
    pub fn is_open(&self) -> bool {
        self.typed.is_some() && !self.hidden && (!self.rows.is_empty() || self.searching())
    }

    /// Closes the list until the text changes, as Esc does.
    pub fn hide(&mut self) {
        self.hidden = true;
    }

    /// What Tab or Enter took, once.
    pub fn take(&mut self) -> Option<Take> {
        self.take.take()
    }

    /// Whether the list follows a text (and is not closed for it).
    fn in_use(&self) -> bool {
        self.typed.is_some() && !self.hidden
    }

    /// When the paths of a closed list are freed; `None` without any. A walk that is not over is kept: another one of a drive
    /// that does not answer would hold more threads.
    fn freed_at(&self) -> Option<Instant> {
        let kept = !self.in_use() && self.walk.is_none() && !self.index.entries.is_empty();
        self.used.filter(|_| kept).map(|used| used + UNUSED)
    }

    /// When [`Mentions::tick`] has work: now while a search is under way, soon while a walk is. A closed list has none but to free
    /// its paths.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.in_use() {
            return self.freed_at();
        }
        if !self.search.done(&self.index.entries) {
            return Some(now);
        }
        self.walk.is_some().then(|| now + POLL)
    }

    /// Goes on with the walk and the search for a moment. True when the list changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.freed_at().is_some_and(|at| now >= at) {
            self.index = Index::default();
            self.search = Search::default();
            self.rows.clear();
        }
        if !self.in_use() || !self.step(Instant::now() + SLICE) {
            return false;
        }
        let old_rows = std::mem::take(&mut self.rows);
        let changed = self.recompute(&old_rows);
        changed || !self.searching()
    }

    /// Takes the highlighted row, once the search has seen the paths there are.
    fn accept(&mut self) {
        if self.searching() {
            self.step(Instant::now() + FINISH);
            self.refresh();
        }
        let (Some(entry), Some(typed)) = (self.highlighted(), &self.typed) else {
            return;
        };
        self.take = Some(Take {
            token: typed.token.clone(),
            path: self.index.root.join(&entry.rel),
            text: written(entry),
            dir: entry.dir,
        });
    }

    /// Whether Enter is the list's: a row was chosen, or part of a name is typed. A name typed whole needs nothing of the list, and
    /// behind a folder's `/` nothing is meant yet: Enter sends the prompt then.
    fn takes_enter(&self) -> bool {
        let Some(typed) = &self.typed else {
            return false;
        };
        let whole = self
            .highlighted()
            .is_some_and(|entry| entry.rel == typed.query.trim_end_matches('/'));
        self.chosen || !(whole || typed.query.ends_with('/'))
    }

    fn rows_shown(&self) -> Vec<ListRow> {
        let (start, end) = list_window(self.selected, self.rows.len());
        self.rows[start..end]
            .iter()
            .filter_map(|&at| self.index.entries.get(at))
            .map(|entry| {
                let name = file_name(&entry.rel);
                let folder = slice_or_empty(&entry.rel, ..entry.rel.len() - name.len());
                ListRow {
                    name: if entry.dir { format!("{name}/") } else { name.to_owned() },
                    detail: folder.trim_end_matches('/').to_owned(),
                }
            })
            .collect()
    }

    fn lines(&self, width: u16, theme: &Theme) -> Vec<Line<'static>> {
        if self.rows.is_empty() {
            return vec![Line::styled("  reading the folder…", theme.fg(Token::Muted))];
        }
        let mut rows = self.rows_shown();
        fit_rows(&mut rows, usize::from(width));
        list_lines(&rows, self.selected, (self.rows.len(), self.total), theme)
    }
}

/// Cuts the rows to `width` columns: a long name keeps its start and its end (the type), a long folder its end, which tells
/// two files of one name apart.
fn fit_rows(rows: &mut [ListRow], width: usize) {
    const MARK: usize = 2;
    let room = width.saturating_sub(MARK);
    let longest = rows.iter().map(|row| text::width(&row.name)).max().unwrap_or(0);
    // Next to a folder the name gets two thirds at most.
    let names = if rows.iter().all(|row| row.detail.is_empty()) {
        room
    } else {
        longest.min(room * 2 / 3)
    };
    for row in rows {
        if text::width(&row.name) > names {
            let end = names / 3;
            let head = keep(row.name.chars(), names.saturating_sub(end + 1));
            row.name = format!("{head}…{}", tail(&row.name, end));
        }
        let left = room.saturating_sub(names + 2);
        if text::width(&row.detail) > left {
            row.detail = format!("…{}", tail(&row.detail, left.saturating_sub(1)));
        }
    }
}

/// The characters of `from` that fit in `cols` columns.
fn keep(from: impl Iterator<Item = char>, cols: usize) -> String {
    let mut used = 0;
    from.take_while(|c| {
        used += text::width(c.encode_utf8(&mut [0; 4]));
        used <= cols
    })
    .collect()
}

/// The end of `text`, `cols` columns of it.
fn tail(text: &str, cols: usize) -> String {
    keep(text.chars().rev(), cols).chars().rev().collect()
}

/// What stands in the prompt for `entry`: its path behind the `@` that was typed, in quotes when it has a space.
fn written(entry: &Entry) -> String {
    let slash = if entry.dir { "/" } else { "" };
    if entry.rel.contains(char::is_whitespace) {
        format!("@\"{}{slash}\"", entry.rel)
    } else {
        format!("@{}{slash}", entry.rel)
    }
}

/// The `@` token the cursor is in: behind its `@`, in a text `text`.
fn at_token(text: &str, cursor: usize) -> Option<Typed> {
    let before = slice_or_empty(text, ..cursor);
    let last_line = before.rsplit('\n').next().unwrap_or_default();
    let line = before.len() - last_line.len();
    let need = line.max(cursor.saturating_sub(MAX_QUERY));
    // No byte limit may cut a character in half: the first character boundary at or after it.
    let from = before
        .char_indices()
        .map(|(at, _)| at)
        .chain(std::iter::once(cursor))
        .find(|&at| at >= need)
        .unwrap_or(cursor);
    let head = slice_or_empty(text, from..cursor);
    let rest = slice_or_empty(text, cursor..);
    // A quoted name runs from its `@"` to the closing quote, spaces and all.
    let quoted = head
        .rfind("@\"")
        .filter(|&at| !slice_or_empty(head, at + 2..).contains('"'));
    let (at, open) = if let Some(at) = quoted {
        (at, at + 2)
    } else {
        let word = head
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8());
        let word_text = slice_or_empty(head, word..);
        let at = word + (word_text.len() - word_text.trim_start_matches(OPENERS).len());
        if !slice_or_empty(head, at..).starts_with('@') {
            return None;
        }
        (at, at + 1)
    };
    let ends = |c: char| match quoted {
        Some(_) => matches!(c, '"' | '\n'),
        None => c.is_whitespace() || CLOSERS.contains(&c),
    };
    let before = slice_or_empty(text, ..from + at).chars().next_back();
    if !before.is_none_or(|c| c.is_whitespace() || OPENERS.contains(&c)) {
        return None;
    }
    let more = rest.find(ends).unwrap_or(rest.len());
    let query = format!("{}{}", slice_or_empty(head, open..), slice_or_empty(rest, ..more));
    let closing = usize::from(quoted.is_some() && slice_or_empty(rest, more..).starts_with('"'));
    let query = if cfg!(windows) { query.replace('\\', "/") } else { query };
    let query = query.strip_prefix("./").unwrap_or(&query).to_owned();
    let outside = query.starts_with(['/', '~']) || query == ".." || query.starts_with("../") || query.contains(":/");
    if outside || query.len() > MAX_QUERY || (quoted.is_none() && query.contains(CLOSERS)) {
        return None;
    }
    Some(Typed {
        token: from + at..cursor + more + closing,
        query,
    })
}

impl Component for Mentions {
    fn height(&mut self, _width: u16) -> u16 {
        if !self.is_open() {
            return 0;
        }
        if self.rows.is_empty() {
            return 1;
        }
        list_height(self.rows.len(), self.total)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        if self.is_open() {
            draw_list(&self.lines(area.width, theme), area, buf);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        if !self.is_open() {
            return Handled::Ignored;
        }
        let len = self.rows.len();
        match key.code {
            KeyCode::Up if len > 0 => {
                self.selected = if self.selected == 0 { len - 1 } else { self.selected - 1 };
                self.chosen = true;
            }
            KeyCode::Down if len > 0 => {
                self.selected = (self.selected + 1) % len;
                self.chosen = true;
            }
            KeyCode::Tab
                if !(key.modifiers.intersects(KeyModifiers::CONTROL)
                    || key.modifiers.intersects(KeyModifiers::ALT)) =>
            {
                self.accept();
            }
            // Enter alone: Shift+Enter is the editor's newline, with the list open too.
            KeyCode::Enter if key.modifiers.is_empty() && len > 0 && self.takes_enter() => self.accept(),
            KeyCode::Esc => self.hidden = true,
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }
}

#[cfg(test)]
mod tests;
