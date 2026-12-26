//! The side panel as a viewer for Mermaid diagrams: the diagrams the session opened, one shown at a time, scrolled
//! vertically and horizontally.
//!
//! A closed ```` ```mermaid ```` fence is rendered once by [`diagram::render`] into the cache of the thread that lays
//! out the transcript (the UI thread; each test thread has its own), keyed by a hash of its source. The markdown
//! layout asks the cache ([`lookup`]); when the diagram fits the column it shows the [`diagram::placeholder`] line
//! instead of the fence, and the transcript remembers the row. A click on that row
//! gives the id back ([`crate::transcript::Transcript::diagram_at`]) and [`Viewer::show`] opens it.
//!
//! When an assistant message ends ([`Viewer::open_newest`]), the newest closed mermaid fence of its text opens in the
//! viewer by itself; a fence that does not render opens the viewer on its reason instead ([`diagram::failure`]).
//!
//! Each opened diagram keeps its own offsets, rows from the top ([`Viewer::scroll`]) and columns from the left
//! ([`Viewer::hscroll`]); a new one starts at 0, 0. A row is drawn from the column offset, cut by display width (a wide
//! character is never split), and both offsets are clamped to the diagram: `rows - height` and `widest row - width` of
//! the area the last render drew ([`Viewer::scroll_cols`], [`Viewer::hidden_cols`]).
//!
//! The viewer is open or closed. While it is open it takes `]`, `[`, `Esc`, `PgUp`, `PgDn` and the wheel (the app routes
//! them); when closed it takes nothing and the column is not drawn.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Widget};
use unicode_width::UnicodeWidthChar;

use super::diagram::{self, Diagram, DiagramStore, Kind};
use super::settings::PanelSettings;
use super::zoom::{self, ZoomChange};
use crate::theme::{Theme, Token};

/// Columns the border takes (one on each side).
const BORDER_COLS: u16 = 2;

/// Key of a cached diagram: a hash of its fence source.
pub type DiagramId = u64;

/// How the viewer is sized. The cap is a percentage of the terminal width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerConfig {
    max_width_pct: u16,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self { max_width_pct: 60 }
    }
}

impl ViewerConfig {
    /// A config capping the viewer at `max_width_pct` percent of the terminal width; 1 to 100.
    pub fn new(max_width_pct: u16) -> Result<Self, InvalidWidthPct> {
        if (1..=100).contains(&max_width_pct) {
            Ok(Self { max_width_pct })
        } else {
            Err(InvalidWidthPct(max_width_pct))
        }
    }

    /// The cap, in percent of the terminal width.
    pub fn max_width_pct(self) -> u16 {
        self.max_width_pct
    }
}

impl From<&PanelSettings> for ViewerConfig {
    /// The viewer's cap from `panel.maxWidthPct`. Settings are validated when read, so the cap is in range; an
    /// out-of-range value (a hand-built [`PanelSettings`]) falls back to the default 60.
    fn from(s: &PanelSettings) -> Self {
        Self::new(s.max_width_pct).unwrap_or_default()
    }
}

/// A width cap outside 1 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidWidthPct(pub u16);

impl fmt::Display for InvalidWidthPct {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "max_width_pct must be between 1 and 100, got {}", self.0)
    }
}

impl std::error::Error for InvalidWidthPct {}

/// Columns the viewer box may take on a `total`-column terminal: `config`'s share of `total`. It depends on the
/// terminal width only, never on whether the viewer is open.
pub fn box_cap(total: u16, config: ViewerConfig) -> u16 {
    let cap = u32::from(total) * u32::from(config.max_width_pct) / 100;
    u16::try_from(cap).unwrap_or(u16::MAX)
}

/// The widest diagram (its rows, without the border) the viewer shows whole on a `total`-column terminal. A
/// mermaid fence wider than this stays a raw code block in the transcript, in both states of the viewer.
pub fn diagram_cap(total: u16, settings: &PanelSettings) -> u16 {
    box_cap(total, ViewerConfig::from(settings)).saturating_sub(BORDER_COLS)
}

/// Columns the viewer takes on a `total`-column terminal for `d`: its natural width (widest row plus the border),
/// capped at `config`'s share of `total`.
pub fn panel_width(d: &Diagram, total: u16, config: ViewerConfig) -> u16 {
    let natural = d.width.saturating_add(BORDER_COLS);
    natural.min(box_cap(total, config))
}

/// Cache counters of one diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Times the diagram was rendered (once per source).
    pub renders: u32,
    /// Lookups answered from the cache.
    pub hits: u32,
}

/// The bytes of rendered diagrams the cache keeps (their rows and titles). Past this, the least recently used rendered
/// diagram is dropped; its source is kept, so it renders again when it is read. A session's diagrams are small, but a
/// long one with many fences grew this map without end before (2026-12-20 audit, finding 8).
const RENDERED_BUDGET: usize = 8 * 1024 * 1024;

struct Entry {
    source: String,
    /// The rendered diagram: `None` when the source does not render, or when the cache dropped it (see `DiagramCache`).
    diagram: Option<Diagram>,
    /// Why `source` did not render (set exactly when the source does not render).
    error: Option<String>,
    stats: Stats,
    /// The cache's clock at the last lookup of the entry: the least recently used rendered diagram is dropped first.
    used: u64,
}

/// Rendered diagrams by id. A source whose render fails is cached as a failure, so it is not tried again either.
struct DiagramCache {
    entries: HashMap<DiagramId, Entry>,
    /// Ids whose source rendered successfully for the first time, not yet taken by [`take_new`].
    new: Vec<DiagramId>,
    /// Bytes of rendered diagrams to keep; [`RENDERED_BUDGET`] outside the tests.
    budget: usize,
    /// Counts the lookups; an entry's `used` is its last value.
    clock: u64,
}

impl Default for DiagramCache {
    fn default() -> Self {
        Self::with_budget(RENDERED_BUDGET)
    }
}

impl DiagramCache {
    fn with_budget(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            new: Vec::new(),
            budget,
            clock: 0,
        }
    }

    fn tick_clock(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The id of `source`, rendering it on the first lookup. A successful render queues the id for [`take_new`];
    /// a failed one does not.
    fn touch(&mut self, source: &str) -> DiagramId {
        let id = id_of(source);
        let used = self.tick_clock();
        let cached = self.entries.get(&id).is_some_and(|e| e.source == source);
        if cached {
            if let Some(e) = self.entries.get_mut(&id) {
                e.stats.hits += 1;
                e.used = used;
            }
        } else {
            // A new source, or a hash collision with another one: render this one.
            let entry = fresh(source, used);
            if entry.diagram.is_some() {
                self.new.push(id);
            }
            self.entries.insert(id, entry);
            self.enforce_budget(id);
        }
        id
    }

    /// The id and diagram of `source`, rendering it on the first lookup. `None` when it does not render.
    fn lookup(&mut self, source: &str) -> Option<(DiagramId, Diagram)> {
        let id = self.touch(source);
        let diagram = self.rendered(id)?;
        Some((id, diagram))
    }

    /// The diagram of `id`; a source that does not render gives the panel's error view of it.
    fn get(&mut self, id: DiagramId) -> Option<Diagram> {
        let e = self.entries.get(&id)?;
        if let Some(reason) = e.error.as_deref() {
            return Some(diagram::failure(reason));
        }
        self.rendered(id)
    }

    /// The rendered diagram of a source that renders, rendering it again when the budget dropped it.
    fn rendered(&mut self, id: DiagramId) -> Option<Diagram> {
        let used = self.tick_clock();
        let e = self.entries.get_mut(&id)?;
        e.used = used;
        if e.diagram.is_none() && e.error.is_none() {
            e.diagram = diagram::render(&e.source);
            if e.diagram.is_none() {
                e.error = Some(diagram::error(&e.source));
            }
            if e.diagram.is_some() {
                self.enforce_budget(id);
            }
        }
        self.entries.get(&id)?.diagram.clone()
    }

    /// Drops the least recently used rendered diagrams, but not `keep`, until the rendered bytes fit the budget.
    fn enforce_budget(&mut self, keep: DiagramId) {
        loop {
            let total: usize = self
                .entries
                .values()
                .filter_map(|e| e.diagram.as_ref())
                .map(diagram_bytes)
                .sum();
            if total <= self.budget {
                return;
            }
            let victim = self
                .entries
                .iter()
                .filter(|(id, e)| **id != keep && e.diagram.is_some())
                .min_by_key(|(_, e)| e.used)
                .map(|(id, _)| *id);
            let Some(victim) = victim else {
                return;
            };
            if let Some(e) = self.entries.get_mut(&victim) {
                e.diagram = None;
            }
        }
    }

    fn stats(&self, id: DiagramId) -> Option<Stats> {
        self.entries.get(&id).map(|e| e.stats)
    }

    /// The source the diagram `id` was rendered from.
    fn source(&self, id: DiagramId) -> Option<String> {
        self.entries.get(&id).map(|e| e.source.clone())
    }
}

/// The bytes a rendered diagram keeps: its title and its rows.
fn diagram_bytes(d: &Diagram) -> usize {
    d.title.len() + d.lines.iter().map(String::len).sum::<usize>()
}

fn fresh(source: &str, used: u64) -> Entry {
    let diagram = diagram::render(source);
    let error = diagram.is_none().then(|| diagram::error(source));
    Entry {
        source: source.to_owned(),
        diagram,
        error,
        stats: Stats { renders: 1, hits: 0 },
        used,
    }
}

fn id_of(source: &str) -> DiagramId {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

thread_local! {
    /// Per thread, not process-wide: the transcript is laid out on the UI thread only, and a process-wide queue of first
    /// renders let one test's diagrams open another test's Diagrams tab when they ran in parallel.
    static CACHE: RefCell<DiagramCache> = RefCell::new(DiagramCache::default());
}

fn with_cache<T>(f: impl FnOnce(&mut DiagramCache) -> T) -> T {
    CACHE.with(|cache| f(&mut cache.borrow_mut()))
}

/// The id and diagram of a closed mermaid fence's `source`, rendered once per source.
pub(crate) fn lookup(source: &str) -> Option<(DiagramId, Diagram)> {
    with_cache(|cache| cache.lookup(source))
}

/// The id of `source`, rendered once per source; a source that does not render has an id too (its error view).
fn touch(source: &str) -> DiagramId {
    with_cache(|cache| cache.touch(source))
}

/// The ids of the diagrams that rendered successfully for the first time since the last call, oldest first, and
/// clears the queue. A source counts once per thread, at its first successful render: a session replayed on the same
/// thread renders its fences again, so its diagrams are queued too, and the app opens the Diagrams tab for them. A
/// failed render is not queued.
pub fn take_new() -> Vec<DiagramId> {
    with_cache(|cache| std::mem::take(&mut cache.new))
}

/// True when [`take_new`] would return something: a diagram rendered for the first time and not yet taken. The app
/// asks this before it waits, so a diagram the transcript drew after the last tick opens its tab without an input.
pub fn has_new() -> bool {
    with_cache(|cache| !cache.new.is_empty())
}

/// Cache counters of diagram `id`; `None` for an id never looked up.
pub fn stats(id: DiagramId) -> Option<Stats> {
    with_cache(|cache| cache.stats(id))
}

/// The diagram viewer state: open flag, the opened diagrams (in the order they were opened) and the scroll.
pub struct Viewer {
    config: ViewerConfig,
    open: bool,
    store: DiagramStore,
    /// Id of each diagram in `store`, same order.
    ids: Vec<DiagramId>,
    /// Index of the shown diagram (the store's current one).
    current: usize,
    /// Rows scrolled off the top of each diagram, same order as `ids`: each keeps its own position.
    scrolls: Vec<usize>,
    /// Columns scrolled off the left of each diagram, same order as `ids`: each keeps its own position.
    hscrolls: Vec<usize>,
    /// The zoom level of each diagram (an index into [`zoom::STEPS`]), same order as `ids`: each keeps its own level.
    zooms: Vec<usize>,
    /// Rows the last render showed.
    height: usize,
    /// Columns the last render showed.
    cols: usize,
}

impl Viewer {
    /// A closed viewer with no diagrams.
    pub fn new(config: ViewerConfig) -> Self {
        Self {
            config,
            open: false,
            store: DiagramStore::new(),
            ids: Vec::new(),
            current: 0,
            scrolls: Vec::new(),
            hscrolls: Vec::new(),
            zooms: Vec::new(),
            height: 0,
            cols: 0,
        }
    }

    /// True while the viewer is shown (and takes its keys).
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Id of the shown diagram.
    pub fn current_id(&self) -> Option<DiagramId> {
        self.ids.get(self.current).copied()
    }

    /// The shown diagram.
    pub fn diagram(&self) -> Option<&Diagram> {
        self.store.current()
    }

    /// Number of diagrams opened in this session.
    pub fn count(&self) -> usize {
        self.ids.len()
    }

    /// Rows scrolled off the top of the shown diagram.
    pub fn scroll(&self) -> usize {
        self.scrolls.get(self.current).copied().unwrap_or(0)
    }

    /// Columns scrolled off the left of the shown diagram.
    pub fn hscroll(&self) -> usize {
        self.hscrolls.get(self.current).copied().unwrap_or(0)
    }

    /// The most columns the shown diagram scrolls left: its widest row less the columns the last render showed.
    pub fn max_hscroll(&self) -> usize {
        self.diagram()
            .map_or(0, |d| usize::from(d.width).saturating_sub(self.cols.max(1)))
    }

    /// Whether the last render hid columns of the shown diagram: `(left, right)`.
    pub fn hidden_cols(&self) -> (bool, bool) {
        let at = self.hscroll();
        (at > 0, at < self.max_hscroll())
    }

    /// The zoom level of the shown diagram, as an index into [`zoom::STEPS`].
    pub fn zoom_step(&self) -> usize {
        self.zooms.get(self.current).copied().unwrap_or(zoom::DEFAULT_STEP)
    }

    /// Zooms the shown diagram by `change`: its chart is laid out again at the new level (see
    /// [`diagram::render_zoomed`]). False when the level does not change, or the chart does not render at it.
    pub fn zoom(&mut self, change: ZoomChange) -> bool {
        let (Some(id), Some(&step)) = (self.current_id(), self.zooms.get(self.current)) else {
            return false;
        };
        let next = zoom::next(step, change);
        if next == step {
            return false;
        }
        let Some(source) = with_cache(|cache| cache.source(id)) else {
            return false;
        };
        let Some(d) = diagram::render_zoomed(&source, zoom::percent(next)) else {
            return false;
        };
        self.store.replace_current(d);
        self.zooms[self.current] = next;
        true
    }

    /// Opens the viewer on diagram `id`, from the cache. A diagram opened before is shown again without a second
    /// entry, at the scroll it was left at; a new one starts at row 0, column 0. Unknown ids do nothing.
    pub fn show(&mut self, id: DiagramId) {
        if let Some(pos) = self.ids.iter().position(|&i| i == id) {
            self.select_index(pos);
        } else if let Some(d) = with_cache(|cache| cache.get(id)) {
            self.store.push(d);
            self.ids.push(id);
            self.scrolls.push(0);
            self.hscrolls.push(0);
            self.zooms.push(zoom::DEFAULT_STEP);
            self.current = self.ids.len() - 1;
        } else {
            return;
        }
        self.open = true;
    }

    /// Makes the opened diagram at `pos` the shown one, keeping its scroll. `pos` must be an index of `ids`.
    fn select_index(&mut self, pos: usize) {
        let n = self.ids.len();
        for _ in 0..(pos + n - self.current) % n {
            self.store.next();
        }
        self.current = pos;
    }

    /// The ids of the diagrams opened in this session, newest first.
    pub fn newest_first(&self) -> Vec<DiagramId> {
        self.ids.iter().rev().copied().collect()
    }

    /// Makes the diagram `id` the shown one, if it was opened in this session; its scroll is kept. Open or closed
    /// state is left as it is. `false` (and no change) for an unknown id.
    pub fn select_id(&mut self, id: DiagramId) -> bool {
        let Some(pos) = self.ids.iter().position(|&i| i == id) else {
            return false;
        };
        self.select_index(pos);
        true
    }

    /// Steps `delta` places along [`Self::newest_first`] from the shown diagram, wrapping at both ends: `1` goes to
    /// the next older one, `-1` to the next newer one. Nothing happens without diagrams.
    pub fn step_newest(&mut self, delta: i32) {
        let n = self.ids.len();
        let (Ok(n_i), Ok(cur)) = (i64::try_from(n), i64::try_from(self.current)) else {
            return;
        };
        if n_i == 0 {
            return;
        }
        // Position in newest-first order: the newest is 0.
        let steps = (n_i - 1 - cur + i64::from(delta)).rem_euclid(n_i);
        if let Ok(pos) = usize::try_from(n_i - 1 - steps) {
            self.select_index(pos);
        }
    }

    /// Opens the newest closed mermaid fence of a finished assistant message's `text`, when it can be drawn: a fence
    /// that does not render opens its error view; one wider than `diagram_cap` stays a code block in the transcript
    /// and does not open. A message without a closed mermaid fence leaves the viewer as it is.
    pub fn open_newest(&mut self, text: &str, diagram_cap: u16) {
        let Some(source) = diagram::newest_mermaid(text) else {
            return;
        };
        let id = touch(&source);
        let Some(d) = with_cache(|cache| cache.get(id)) else {
            return;
        };
        if d.kind != Kind::Error && !diagram::fits(&d, diagram_cap) {
            return;
        }
        self.show(id);
    }

    /// Closes the viewer; the column is no longer drawn and the transcript gets its width back.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Shows the next diagram; after the last one, the first.
    pub fn next(&mut self) {
        if !self.ids.is_empty() {
            self.store.next();
            self.current = (self.current + 1) % self.ids.len();
        }
    }

    /// Shows the previous diagram; before the first one, the last. Each diagram keeps its own scroll.
    pub fn prev(&mut self) {
        if !self.ids.is_empty() {
            self.store.prev();
            self.current = (self.current + self.ids.len() - 1) % self.ids.len();
        }
    }

    /// Scrolls by `lines` rows: negative toward the top. Clamped so the last row stays at the bottom edge.
    pub fn scroll_by(&mut self, lines: i32) {
        let max = self
            .diagram()
            .map_or(0, |d| d.lines.len().saturating_sub(self.height.max(1)));
        let delta = isize::try_from(lines).unwrap_or_default();
        if let Some(s) = self.scrolls.get_mut(self.current) {
            *s = s.saturating_add_signed(delta).min(max);
        }
    }

    /// Scrolls by `delta` columns: negative toward the left edge. Clamped to the diagram's widest row less the
    /// columns shown.
    pub fn scroll_cols(&mut self, delta: i32) {
        let max = self.max_hscroll();
        let delta = isize::try_from(delta).unwrap_or_default();
        if let Some(s) = self.hscrolls.get_mut(self.current) {
            *s = s.saturating_add_signed(delta).min(max);
        }
    }

    /// Scrolls up one screen (keeping one row of context).
    pub fn page_up(&mut self) {
        self.scroll_by(-self.page());
    }

    /// Scrolls down one screen.
    pub fn page_down(&mut self) {
        self.scroll_by(self.page());
    }

    fn page(&self) -> i32 {
        i32::try_from(self.height.saturating_sub(1).max(1)).unwrap_or(i32::MAX)
    }

    /// Columns the viewer takes of a `total`-column terminal: 0 while closed or without a diagram.
    pub fn width(&self, total: u16) -> u16 {
        match self.diagram() {
            Some(d) if self.open => panel_width(d, total, self.config),
            _ => 0,
        }
    }

    /// Draws the shown diagram into `area`: a bordered box, the rows from the scroll offset, each clipped to the
    /// width of the box.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let Some(d) = self.store.current() else {
            return;
        };
        let title = format!(" {} {}/{} ", d.title, self.current + 1, self.ids.len());
        let block = Block::bordered()
            .title(title)
            .border_style(theme.fg(Token::MdCodeBlockBorder));
        let inner = block.inner(area);
        block.render(area, buf);
        self.paint_rows(inner, buf, theme, Token::MdCodeBlock);
    }

    /// Draws the shown diagram's rows into `area` with no border (the Diagrams tab's body): the rows from its scroll
    /// offset, each clipped to the width of `area`, in the text colour (the mock's light diagram ink). Draws nothing
    /// when there is no diagram.
    pub fn render_body(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.paint_rows(area, buf, theme, Token::Text);
    }

    /// The rows of the shown diagram from its scroll offsets, into `inner`, in colour `token`; keeps the offsets within
    /// the diagram and records the height and width for the scroll limits. A row is cut by display width: a wide
    /// character is never split (one cut by the left edge leaves blanks).
    fn paint_rows(&mut self, inner: Rect, buf: &mut Buffer, theme: &Theme, token: Token) {
        let Some(d) = self.store.current() else {
            return;
        };
        self.height = usize::from(inner.height);
        self.cols = usize::from(inner.width);
        let max = d.lines.len().saturating_sub(self.height);
        let max_cols = usize::from(d.width).saturating_sub(self.cols);
        let (Some(s), Some(h)) = (self.scrolls.get_mut(self.current), self.hscrolls.get_mut(self.current)) else {
            return;
        };
        *s = (*s).min(max);
        *h = (*h).min(max_cols);
        let (offset, left) = (*s, *h);
        let style = theme.fg(token);
        for (y, row) in (inner.y..inner.bottom()).zip(d.lines.iter().skip(offset)) {
            let shown = slice_cols(row, left, self.cols);
            buf.set_line(inner.x, y, &Line::styled(shown, style), inner.width);
        }
    }
}

/// The part of `row` from display column `start`, at most `width` columns wide. A wide character that starts before
/// `start` and ends after it is replaced by blanks; one that would pass `width` is left out.
fn slice_cols(row: &str, start: usize, width: usize) -> String {
    let mut out = String::new();
    let (mut col, mut used) = (0usize, 0usize);
    for ch in row.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        let end = col + w;
        if end <= start {
            col = end;
            continue;
        }
        if col < start {
            let blanks = (end - start).min(width);
            out.extend(std::iter::repeat_n(' ', blanks));
            used += blanks;
            col = end;
            continue;
        }
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
        col = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(n: usize) -> String {
        format!("flowchart LR\n  A{n}[node {n}] --> B{n}[node {n} end]")
    }

    /// The rendered diagrams stay inside the budget: the least recently used are dropped, and a dropped one renders
    /// again, the same, when it is read.
    #[test]
    fn rendered_diagrams_stay_inside_the_budget_and_render_again_when_read() {
        let mut cache = DiagramCache::with_budget(600);
        let sources: Vec<String> = (0..12).map(flow).collect();
        let ids: Vec<DiagramId> = sources
            .iter()
            .map(|source| cache.lookup(source).expect("a flowchart renders").0)
            .collect();
        let kept: usize = cache
            .entries
            .values()
            .filter_map(|e| e.diagram.as_ref())
            .map(diagram_bytes)
            .sum();
        assert!(kept <= 600, "{kept} bytes of rendered diagrams kept");
        assert!(cache.entries.values().any(|e| e.diagram.is_none()), "some were dropped");
        // Read once each, in order: the dropped ones are the oldest.
        assert!(cache.entries[&ids[0]].diagram.is_none(), "the first one was dropped");
        assert!(cache.entries[&ids[11]].diagram.is_some(), "the last one was kept");
        assert!(
            ids.iter().map(|id| cache.entries[id].diagram.is_some()).is_sorted(),
            "no newer one went before an older one"
        );
        let again = cache.get(ids[0]).expect("a dropped diagram renders again");
        let expected = diagram::render(&sources[0]).expect("renders");
        assert_eq!(again.lines, expected.lines);
        assert_eq!(again.title, expected.title);
    }
}
