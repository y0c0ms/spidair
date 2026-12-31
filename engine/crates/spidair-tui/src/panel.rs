//! Run-tree side panel: the subagent runs of [`spidair_subagents::tree::Registry::snapshot`] beside the conversation.
//!
//! [`RunPanel`] keeps what the snapshots alone do not carry: the transitions started by a change (a new run fades
//! in, a finished run brightens and settles, a failed run flashes once), every node's activity history, the
//! selection, collapsed nodes and scroll positions. Feed it with [`RunPanel::set_runs`], advance it with
//! [`RunPanel::tick`] and sleep until [`RunPanel::next_deadline`]: `None` while nothing runs and no transition is
//! in flight, so an idle panel costs no CPU. Running nodes show Pi's braille spinner (driven by a
//! [`spidair_anim::Ticker`], so at most 60 frames per second); elapsed times move once per second.
//!
//! How the panel looks is its [`Design`]; every design draws the same state and registers the same mouse targets
//! (select, collapse, scroll), so a new design is one render function.

pub mod browser_feed;
pub mod cell;
pub mod changes;
pub mod changes_local;
pub mod diagram;
pub mod edit;
pub mod files;
pub mod git;
pub mod image;
mod inline;
mod label;
pub mod motion;
mod nav;
mod pointer_grid;
mod rail;
pub mod settings;
pub mod side;
mod spark;
pub mod tabs;
pub mod viewer;
pub mod wheel;
pub mod zoom;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use spidair_anim::{AnimId, FRAME_CAP, SPINNER_INTERVAL, Spinner, Ticker};
use spidair_subagents::{RunNode, RunStatus};

use self::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;

pub(crate) use label::{
    Role, StateKind, role_glyph, role_of, row_label, run_label, shorten, state_glyph, state_kind, status_icon,
    status_word,
};

/// Activity lines kept per node.
const HISTORY: usize = 64;
/// The rail's width when nothing is set: percent of the screen (the operator's `railWidthPct` default).
pub const RAIL_WIDTH_PCT: u16 = 28;
/// Narrowest and widest rail the operator may set, percent of the screen.
pub const RAIL_WIDTH_PCT_RANGE: (u16, u16) = (20, 65);

/// `pct` held to [`RAIL_WIDTH_PCT_RANGE`].
#[must_use]
pub fn clamp_rail_width_pct(pct: u16) -> u16 {
    pct.clamp(RAIL_WIDTH_PCT_RANGE.0, RAIL_WIDTH_PCT_RANGE.1)
}

/// How the panel draws the run tree. Rail is the default (operator's choice, 2026-11-28); F2 cycles the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Design {
    /// A: a rail on the right: header with counts, the tree, the selected run's activity below a divider.
    #[default]
    Rail,
    /// B: the tree across the transcript column above the editor, no side column; one line per run, the selected
    /// run's activity expanded below it.
    Inline,
    /// C: one row per lead, with a strip of its workers (one status glyph per worker, running ones spin); the
    /// selected run's detail below a divider.
    Spark,
}

impl Design {
    /// The next design (F2 cycles through them).
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Rail => Self::Inline,
            Self::Inline => Self::Spark,
            Self::Spark => Self::Rail,
        }
    }

    /// `a`/`rail`, `b`/`inline`, `c`/`spark`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "a" | "rail" => Some(Self::Rail),
            "b" | "inline" => Some(Self::Inline),
            "c" | "spark" => Some(Self::Spark),
            _ => None,
        }
    }

    /// Columns the panel takes of a `total` columns wide screen, the rail at `width_pct` percent of it.
    pub fn width(self, total: u16, width_pct: u16) -> u16 {
        match self {
            Self::Rail | Self::Spark => rail::width(total, width_pct),
            Self::Inline => total,
        }
    }
}

/// A transition a node plays after a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    /// New node: dim to normal, sliding in from the right.
    FadeIn,
    /// Turned done: brighten, then settle.
    Settle,
    /// Turned failed: flash once in the error color.
    Flash,
}

impl Effect {
    /// Ends of the steps, in ms after the start; the last one ends the transition.
    fn steps(self) -> &'static [u64] {
        match self {
            Self::FadeIn => &[100, 200, 300],
            Self::Settle => &[150, 400],
            Self::Flash => &[200, 600],
        }
    }

    /// The step at `ms` after the start; `None` once the transition is over.
    fn step_at(self, ms: u64) -> Option<usize> {
        self.steps().iter().position(|&end| ms < end)
    }
}

#[derive(Debug, Clone, Copy)]
struct Transition {
    effect: Effect,
    start: Instant,
}

/// What a mouse event over a registered rectangle does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// Click selects this run.
    Select(String),
    /// Click collapses or expands this run.
    Toggle(String),
    /// Wheel scrolls the tree.
    Tree,
    /// Wheel scrolls the activity of the selected run.
    Log,
}

/// One row of the visible tree.
#[derive(Debug)]
pub(crate) struct Row<'a> {
    pub(crate) node: &'a RunNode,
    /// Per ancestor level: whether that ancestor has siblings below it (draws a guide line).
    pub(crate) guides: Vec<bool>,
    /// Last child of its parent.
    pub(crate) last: bool,
    pub(crate) collapsed: bool,
    /// Children shown under it (see [`is_active`]); its toggle folds them.
    pub(crate) kids: usize,
    /// A finished run, listed under the separator with no guide and no toggle.
    pub(crate) flat: bool,
}

/// The run-tree panel. See the [module docs](self).
pub struct RunPanel {
    design: Design,
    /// The rail's share of the screen width, percent (see [`RAIL_WIDTH_PCT_RANGE`]).
    width_pct: u16,
    /// The glyph set the tree and the detail head draw their role and state marks in.
    icons: IconMode,
    st: State,
}

/// State shared by every design.
pub(crate) struct State {
    pub(crate) runs: Vec<RunNode>,
    statuses: HashMap<String, RunStatus>,
    transitions: HashMap<String, Transition>,
    pub(crate) history: HashMap<String, VecDeque<String>>,
    pub(crate) collapsed: HashSet<String>,
    /// The run the last click selected (the Agents tab opens it in the main area), taken by [`RunPanel::take_clicked`].
    pub(crate) clicked: Option<String>,
    pub(crate) selected: Option<String>,
    pinned: bool,
    pub(crate) tree_scroll: usize,
    /// Activity lines scrolled up from the newest.
    pub(crate) log_back: usize,
    /// Set by a key that moves the selection: the next rail render scrolls the tree to show the selected row.
    pub(crate) follow: bool,
    ticker: Ticker,
    spinner: Option<AnimId>,
    clock: (Instant, u64),
    /// A test or a replay set the clock: the system's is not read.
    fixed_clock: bool,
    pub(crate) now: Instant,
    last_frame: Option<Instant>,
    seconds: u64,
    hits: Vec<(Rect, Target)>,
}

impl RunPanel {
    /// An empty panel drawn as `design`; elapsed times use the system clock.
    pub fn new(design: Design) -> Self {
        let now = Instant::now();
        let unix = unix_ms();
        Self {
            design,
            width_pct: RAIL_WIDTH_PCT,
            icons: IconMode::Unicode,
            st: State {
                runs: Vec::new(),
                statuses: HashMap::new(),
                transitions: HashMap::new(),
                history: HashMap::new(),
                collapsed: HashSet::new(),
                selected: None,
                clicked: None,
                pinned: false,
                tree_scroll: 0,
                log_back: 0,
                follow: false,
                ticker: Ticker::new(),
                spinner: None,
                clock: (now, unix),
                fixed_clock: false,
                now,
                last_frame: None,
                seconds: 0,
                hits: Vec::new(),
            },
        }
    }

    /// Pins the clock: `at` is unix time `unix_ms` (tests, replays).
    pub fn set_clock(&mut self, at: Instant, unix_ms: u64) {
        self.st.clock = (at, unix_ms);
        self.st.fixed_clock = true;
    }

    /// The current design.
    pub fn design(&self) -> Design {
        self.design
    }

    /// Switches the design.
    pub fn set_design(&mut self, design: Design) {
        self.design = design;
    }

    /// The glyph set of the run tree and the detail head (see [`crate::prompt_frame::icons::IconMode`]).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// The glyph set of the run tree and the detail head.
    pub fn icon_mode(&self) -> IconMode {
        self.icons
    }

    /// Starts the rail at `pct` percent of the screen width (held to the range).
    #[must_use]
    pub fn with_width_pct(mut self, pct: u16) -> Self {
        self.width_pct = clamp_rail_width_pct(pct);
        self
    }

    /// The rail's share of the screen width, percent.
    pub fn width_pct(&self) -> u16 {
        self.width_pct
    }

    /// Sets the rail's share of the screen width, percent (held to the range).
    pub fn set_width_pct(&mut self, pct: u16) {
        self.width_pct = clamp_rail_width_pct(pct);
    }

    /// Columns the panel wants of a `total` columns wide screen.
    pub fn width(&self, total: u16) -> u16 {
        self.design.width(total, self.width_pct)
    }

    /// The selected run, if any.
    pub fn selected(&self) -> Option<&str> {
        self.st.selected.as_deref()
    }

    /// The run with id `id` in the newest snapshot, if it is still there.
    pub fn node(&self, id: &str) -> Option<&RunNode> {
        find(&self.st.runs, id)
    }

    /// The panel's wall clock as unix milliseconds (its pinned clock in tests): what a run's elapsed time is measured
    /// against.
    pub fn wall_clock_ms(&self) -> u64 {
        self.st.wall_ms(self.st.now)
    }

    /// Activity history of a run, oldest first.
    pub fn history(&self, id: &str) -> Vec<String> {
        self.st
            .history
            .get(id)
            .map(|h| h.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// True while `id`'s transition plays.
    pub fn in_transition(&self, id: &str) -> bool {
        self.st.transitions.contains_key(id)
    }

    /// Takes a new snapshot that arrived at `now`; changes against the previous one start transitions.
    pub fn set_runs(&mut self, runs: &[RunNode], now: Instant) {
        self.st.set_runs(runs, now);
    }

    /// Advances the spinner, transitions and elapsed times to `now`. True when the panel looks different.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.st.tick(now)
    }

    /// When the panel next changes by itself; `None` when nothing moves.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.st.next_deadline(now)
    }

    /// Draws the panel into `area`.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.st.hits.clear();
        let mode = self.icons;
        match self.design {
            Design::Rail => rail::render(&mut self.st, area, buf, theme, mode),
            Design::Spark => spark::render(&mut self.st, area, buf, theme, mode),
            Design::Inline => inline::render(&mut self.st, area, buf, theme, mode),
        }
    }

    /// Draws the Agents tab body into `area`: the run tree, full height (the running runs, then the finished ones below
    /// a separator), with no header and no left border (the tab draws its own). Always the rail's tree, whatever the
    /// design. Mouse targets are registered in `area`'s coordinates for [`RunPanel::handle_mouse`].
    pub fn render_body(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.st.hits.clear();
        let mode = self.icons;
        rail::render_body(&mut self.st, area, buf, theme, mode);
    }

    /// The run a click selected since the last call, for the Agents tab to open in the main area.
    pub fn take_clicked(&mut self) -> Option<String> {
        self.st.clicked.take()
    }

    /// Runs at any depth that are running now.
    pub fn running_count(&self) -> usize {
        self.counts().1
    }

    /// Runs at any depth that failed.
    pub fn failed_count(&self) -> usize {
        self.counts().2
    }

    /// `2/3 running` (running/total), then ` 1 failed` when some failed; empty with no runs.
    pub fn meta(&self) -> String {
        let (total, running, failed) = self.counts();
        if total == 0 {
            return String::new();
        }
        let failed = if failed > 0 {
            format!(" {failed} failed")
        } else {
            String::new()
        };
        format!("{running}/{total} running{failed}")
    }

    /// `(total, running, failed)` over every run at any depth.
    fn counts(&self) -> (usize, usize, usize) {
        let (mut total, mut running, mut failed) = (0, 0, 0);
        walk(&self.st.runs, &mut |n| {
            total += 1;
            running += usize::from(n.status == RunStatus::Running);
            failed += usize::from(n.status == RunStatus::Failed);
        });
        (total, running, failed)
    }

    /// Handles a mouse event at screen coordinates (as rendered last); true when the panel changed. `wheel` is the steps
    /// of one wheel event: rows of the run tree, lines of the log.
    pub fn handle_mouse(&mut self, ev: MouseEvent, wheel: Wheel) -> bool {
        self.st.handle_mouse(ev, wheel)
    }

    /// No runs at all (the empty hint shows).
    pub fn is_empty(&self) -> bool {
        self.st.runs.is_empty()
    }

    /// Moves the selection `delta` visible rows (negative: up), clamped to the first and last row; with no selection
    /// the first row is picked. The selected row is kept inside the tree window of the last render. Like a click, a
    /// key selection pins the choice (new runs no longer move it). True when the selection changed.
    pub fn select_row_by(&mut self, delta: isize) -> bool {
        let all = self.st.rows();
        let rows: Vec<String> = all.iter().map(|r| r.node.id.clone()).collect();
        let Some(last) = rows.len().checked_sub(1) else {
            return false;
        };
        let current = self
            .st
            .selected
            .as_ref()
            .and_then(|s| rows.iter().position(|id| id == s));
        let to = match (current, usize::try_from(delta)) {
            (None, _) => 0,
            (Some(i), Ok(d)) => i.saturating_add(d).min(last),
            (Some(i), Err(_)) => i.saturating_sub(delta.unsigned_abs()),
        };
        let line = line_of(&all, to);
        if current == Some(to) {
            return false;
        }
        self.st.selected = Some(rows[to].clone());
        self.st.pinned = true;
        self.st.log_back = 0;
        let height = self.window_height(|t| *t == Target::Tree);
        if height > 0 {
            if line < self.st.tree_scroll {
                self.st.tree_scroll = line;
            } else if line >= self.st.tree_scroll + height {
                self.st.tree_scroll = line + 1 - height;
            }
        }
        true
    }

    /// Collapses the selected run, or expands it when it is collapsed (only runs with children have a toggle). True
    /// when something toggled.
    pub fn toggle_selected(&mut self) -> bool {
        let Some(id) = self.st.selected.clone() else {
            return false;
        };
        if !self.st.rows().iter().any(|r| r.node.id == id && r.kids > 0) {
            return false;
        }
        if !self.st.collapsed.remove(&id) {
            self.st.collapsed.insert(id);
        }
        true
    }

    /// Height of the last render's mouse target matching `want` (0 when there is none).
    fn window_height(&self, want: impl Fn(&Target) -> bool) -> usize {
        self.st
            .hits
            .iter()
            .find(|(_, t)| want(t))
            .map_or(0, |(r, _)| usize::from(r.height))
    }
}

/// The system clock now, in unix milliseconds.
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl State {
    /// Takes `wall`, the system clock at `at`, when the time counted with `Instant` has left it behind by more than a
    /// second: that one stands still while the machine sleeps.
    fn follow_wall(&mut self, at: Instant, wall: u64) {
        if !self.fixed_clock && wall.abs_diff(self.wall_ms(at)) > 1000 {
            self.clock = (at, wall);
        }
    }

    fn set_runs(&mut self, runs: &[RunNode], now: Instant) {
        self.follow_wall(now, unix_ms());
        let mut seen = HashSet::new();
        let mut changes = Vec::new();
        walk(runs, &mut |n| {
            seen.insert(n.id.clone());
            changes.push((n.id.clone(), n.status, n.activity.clone()));
        });
        for (id, status, activity) in changes {
            self.note(&id, status, &activity, now);
        }
        self.statuses.retain(|id, _| seen.contains(id));
        self.transitions.retain(|id, _| seen.contains(id));
        self.history.retain(|id, _| seen.contains(id));
        self.runs = runs.to_vec();
        // The shown seconds follow the new runs too, else the next tick reports a change that is not one.
        self.seconds = self.seconds_shown(now);
        self.now = self.now.max(now);
        self.update_spinner(now);
        self.auto_select();
    }

    /// Records one node's state: transitions on status changes, new activity into its history.
    fn note(&mut self, id: &str, status: RunStatus, activity: &str, now: Instant) {
        let previous = self.statuses.insert(id.to_owned(), status);
        let effect = match (previous, status) {
            (None, _) => Some(Effect::FadeIn),
            (Some(p), RunStatus::Done) if p != RunStatus::Done => Some(Effect::Settle),
            (Some(p), RunStatus::Failed) if p != RunStatus::Failed => Some(Effect::Flash),
            _ => None,
        };
        if let Some(effect) = effect {
            self.transitions
                .insert(id.to_owned(), Transition { effect, start: now });
        }
        let history = self.history.entry(id.to_owned()).or_default();
        if !activity.is_empty() && history.back().is_none_or(|last| last != activity) {
            history.push_back(activity.to_owned());
        }
        if previous.is_some_and(|p| p != status) && status.is_final() {
            history.push_back(format!("{} {}", status_icon(status), status_word(status)));
        }
        while history.len() > HISTORY {
            history.pop_front();
        }
    }

    /// The spinner runs while any node runs.
    fn update_spinner(&mut self, now: Instant) {
        let mut running = false;
        walk(&self.runs, &mut |n| running |= n.status == RunStatus::Running);
        match (running, self.spinner) {
            (true, None) => {
                let spinner = Spinner::new(SPINNER_INTERVAL, Style::new());
                self.spinner = Some(self.ticker.add(spinner, 1, 1, now));
            }
            (false, Some(id)) => {
                self.ticker.remove(id);
                self.spinner = None;
            }
            _ => {}
        }
    }

    /// Until the user clicks a run, the selection follows the first running worker (else the first running run,
    /// else the first run).
    fn auto_select(&mut self) {
        let current = self.selected.clone().filter(|id| self.statuses.contains_key(id));
        self.pinned &= current.is_some();
        if self.pinned {
            return;
        }
        let worker = first_running_worker(&self.runs);
        let running = first_running(&self.runs);
        let first = self.runs.first();
        let pick = worker.or(running).map(|n| n.id.clone()).or(current);
        let pick = pick.or_else(|| first.map(|n| n.id.clone()));
        if pick != self.selected {
            self.log_back = 0;
        }
        self.selected = pick;
    }

    fn tick(&mut self, now: Instant) -> bool {
        if self.last_frame.is_some_and(|last| now < last + FRAME_CAP) {
            return false;
        }
        self.follow_wall(now, unix_ms());
        let mut moved = self.ticker.tick(now);
        let before = self.now;
        self.transitions.retain(|_, t| {
            let step = |at: Instant| t.effect.step_at(ms_since(t.start, at));
            let (old, new) = (step(before), step(now));
            moved |= old != new;
            new.is_some()
        });
        let seconds = self.seconds_shown(now);
        moved |= seconds != self.seconds;
        self.seconds = seconds;
        self.now = self.now.max(now);
        if moved {
            self.last_frame = Some(now);
        }
        moved
    }

    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let transitions = self.transitions.values().map(|t| {
            let ms = ms_since(t.start, now);
            let end = t.effect.steps().iter().find(|&&end| ms < end);
            end.map_or(now, |&end| t.start + Duration::from_millis(end))
        });
        let wall = self.wall_ms(now);
        let mut seconds = Vec::new();
        walk(&self.runs, &mut |n| {
            if !n.status.is_final() {
                let left = 1000 - wall.saturating_sub(n.started_ms) % 1000;
                seconds.push(now + Duration::from_millis(left));
            }
        });
        let due = transitions.chain(seconds).chain(self.ticker.next_deadline(now)).min()?;
        Some(self.last_frame.map_or(due, |last| due.max(last + FRAME_CAP)))
    }

    /// Sum of the whole seconds shown for runs that have not ended (changes when any of them moves).
    fn seconds_shown(&self, now: Instant) -> u64 {
        let wall = self.wall_ms(now);
        let mut sum = 0;
        walk(&self.runs, &mut |n| {
            if !n.status.is_final() {
                sum += wall.saturating_sub(n.started_ms) / 1000;
            }
        });
        sum
    }

    /// Unix ms at `at`.
    pub(crate) fn wall_ms(&self, at: Instant) -> u64 {
        let (anchor, unix) = self.clock;
        match at.checked_duration_since(anchor) {
            Some(d) => unix + u64::try_from(d.as_millis()).unwrap_or(0),
            None => unix.saturating_sub(u64::try_from((anchor - at).as_millis()).unwrap_or(0)),
        }
    }

    /// Elapsed ms of `n` as of the last tick.
    pub(crate) fn elapsed_ms(&self, n: &RunNode) -> u64 {
        n.ended_ms
            .unwrap_or_else(|| self.wall_ms(self.now))
            .saturating_sub(n.started_ms)
    }

    /// The running transition of `id` and its step, as of the last tick.
    pub(crate) fn effect(&self, id: &str) -> Option<(Effect, usize)> {
        let t = self.transitions.get(id)?;
        Some((t.effect, t.effect.step_at(ms_since(t.start, self.now))?))
    }

    /// The spinner's current symbol.
    pub(crate) fn spinner(&mut self) -> &'static str {
        let id = self.spinner;
        id.and_then(|id| self.ticker.get_mut::<Spinner>(id))
            .map_or(spidair_anim::BRAILLE[0], |s| s.symbol())
    }

    /// The visible rows, in the order the tree shows them: the runs not finished, depth first (a finished run with one
    /// still going under it keeps its place in the tree, and its finished workers are listed below), children of
    /// collapsed nodes hidden; then the finished runs, flat, most recent first. The tree draws a separator before them
    /// when running runs come first (see [`separator_at`]).
    pub(crate) fn rows(&self) -> Vec<Row<'_>> {
        let mut out = Vec::new();
        self.push_rows(&self.runs, &mut Vec::new(), &mut out);
        let mut finished = Vec::new();
        walk(&self.runs, &mut |n| {
            if !is_active(n) {
                finished.push(n);
            }
        });
        finished.sort_by_key(|n| std::cmp::Reverse(n.ended_ms.unwrap_or(n.started_ms)));
        out.extend(finished.into_iter().map(|node| Row {
            node,
            guides: Vec::new(),
            last: false,
            collapsed: false,
            kids: 0,
            flat: true,
        }));
        out
    }

    fn push_rows<'a>(&'a self, nodes: &'a [RunNode], guides: &mut Vec<bool>, out: &mut Vec<Row<'a>>) {
        let shown: Vec<&'a RunNode> = nodes.iter().filter(|n| is_active(n)).collect();
        for (i, &node) in shown.iter().enumerate() {
            let last = i + 1 == shown.len();
            let collapsed = self.collapsed.contains(&node.id);
            out.push(Row {
                node,
                guides: guides.clone(),
                last,
                collapsed,
                kids: node.children.iter().filter(|c| is_active(c)).count(),
                flat: false,
            });
            if !collapsed {
                guides.push(!last);
                self.push_rows(&node.children, guides, out);
                guides.pop();
            }
        }
    }

    /// The selected node.
    pub(crate) fn selected_node(&self) -> Option<&RunNode> {
        let id = self.selected.as_deref()?;
        find(&self.runs, id)
    }

    /// Registers a mouse target for this render.
    pub(crate) fn hit(&mut self, rect: Rect, target: Target) {
        self.hits.push((rect, target));
    }

    fn handle_mouse(&mut self, ev: MouseEvent, wheel: Wheel) -> bool {
        let pos = Position::new(ev.column, ev.row);
        let mut hits = self
            .hits
            .iter()
            .filter(|(r, _)| r.contains(pos))
            .map(|(_, t)| t.clone());
        match ev.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = ev.kind == MouseEventKind::ScrollUp;
                match hits.find(|t| matches!(t, Target::Tree | Target::Log)) {
                    Some(Target::Tree) => self.tree_scroll = step(self.tree_scroll, usize::from(wheel.rows), up),
                    Some(Target::Log) => self.log_back = step(self.log_back, usize::from(wheel.lines), !up),
                    _ => return false,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) => match hits.find(|t| matches!(t, Target::Toggle(_))) {
                Some(Target::Toggle(id)) => {
                    if !self.collapsed.remove(&id) {
                        self.collapsed.insert(id);
                    }
                    true
                }
                _ => self.click_select(pos),
            },
            _ => false,
        }
    }

    fn click_select(&mut self, pos: Position) -> bool {
        let Some(id) = self.hits.iter().find_map(|(r, t)| match t {
            Target::Select(id) if r.contains(pos) => Some(id.clone()),
            _ => None,
        }) else {
            return false;
        };
        if self.selected.as_deref() != Some(&id) {
            self.log_back = 0;
        }
        self.clicked = Some(id.clone());
        self.selected = Some(id);
        self.pinned = true;
        true
    }
}

/// The index of the first finished row when the separator is drawn: the finished runs follow running ones, so a list
/// with no running run has no separator (see [`State::rows`]).
#[must_use]
pub(crate) fn separator_at(rows: &[Row<'_>]) -> Option<usize> {
    rows.iter().position(|r| r.flat).filter(|&s| s > 0)
}

/// The tree line of visible row `i`: the finished runs sit one line lower, under the separator.
#[must_use]
pub(crate) fn line_of(rows: &[Row<'_>], i: usize) -> usize {
    i + usize::from(separator_at(rows).is_some_and(|s| i >= s))
}

/// Whether a run belongs to the running side of the tree: it has not ended, or a run under it has not.
fn is_active(node: &RunNode) -> bool {
    !node.status.is_final() || node.children.iter().any(is_active)
}

/// `v` moved `n` wheel steps toward zero (`toward_zero`) or away from it.
fn step(v: usize, n: usize, toward_zero: bool) -> usize {
    if toward_zero { v.saturating_sub(n) } else { v + n }
}

fn ms_since(start: Instant, at: Instant) -> u64 {
    u64::try_from(at.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX)
}

/// The first running node (any depth), depth first.
fn first_running(nodes: &[RunNode]) -> Option<&RunNode> {
    let mut found = None;
    walk(nodes, &mut |n| {
        if n.status == RunStatus::Running && found.is_none() {
            found = Some(n);
        }
    });
    found
}

/// The first running node with depth > 0 (a worker), depth first.
fn first_running_worker(nodes: &[RunNode]) -> Option<&RunNode> {
    let mut found = None;
    walk(nodes, &mut |n| {
        if n.status == RunStatus::Running && n.depth > 0 && found.is_none() {
            found = Some(n);
        }
    });
    found
}

/// Calls `f` on every node, depth first.
fn walk<'a>(nodes: &'a [RunNode], f: &mut impl FnMut(&'a RunNode)) {
    for n in nodes {
        f(n);
        walk(&n.children, f);
    }
}

fn find<'a>(nodes: &'a [RunNode], id: &str) -> Option<&'a RunNode> {
    nodes
        .iter()
        .find_map(|n| if n.id == id { Some(n) } else { find(&n.children, id) })
}

/// Elapsed time as `42s`, `3m07s` or `1h05m`.
pub(crate) fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// Token count as `950`, `12.3k` or `1.2M`; empty for 0.
#[expect(clippy::cast_precision_loss, reason = "display only, one decimal")]
pub(crate) fn fmt_tokens(tokens: u64) -> String {
    match tokens {
        0 => String::new(),
        1..1000 => tokens.to_string(),
        1000..1_000_000 => format!("{:.1}k", tokens as f64 / 1e3),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(fmt_elapsed(4_200), "4s");
        assert_eq!(fmt_elapsed(187_000), "3m07s");
        assert_eq!(fmt_elapsed(3_900_000), "1h05m");
        assert_eq!(fmt_tokens(0), "");
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(12_345), "12.3k");
        assert_eq!(fmt_tokens(1_234_567), "1.2M");
    }

    #[test]
    fn designs_cycle_and_parse() {
        assert_eq!(Design::Rail.next(), Design::Inline);
        assert_eq!(Design::Inline.next(), Design::Spark);
        assert_eq!(Design::Spark.next(), Design::Rail);
        assert_eq!(Design::default(), Design::Rail);
        assert_eq!(Design::parse("b"), Some(Design::Inline));
        assert_eq!(Design::parse("spark"), Some(Design::Spark));
        assert_eq!(Design::parse("x"), None);
        assert_eq!(Effect::Flash.step_at(0), Some(0));
        assert_eq!(Effect::Flash.step_at(600), None);
    }

    /// The elapsed times follow the system clock after a sleep, which `Instant` does not count.
    #[test]
    fn the_clock_follows_the_system_clock_after_a_sleep() {
        let mut panel = RunPanel::new(Design::Rail);
        let start = panel.st.clock;
        panel.st.follow_wall(start.0, start.1 + 1_000);
        assert_eq!(panel.st.clock, start, "a second is no drift");
        panel.st.follow_wall(start.0, start.1 + 7_200_000);
        assert_eq!(panel.st.wall_ms(start.0), start.1 + 7_200_000);
        panel.st.follow_wall(start.0, start.1);
        assert_eq!(panel.st.wall_ms(start.0), start.1, "also when the clock was set back");
        panel.set_clock(start.0, 0);
        panel.st.follow_wall(start.0, start.1);
        assert_eq!(panel.st.wall_ms(start.0), 0, "a pinned clock stays");
    }

    #[test]
    fn a_new_panel_counts_from_the_system_clock() {
        let panel = RunPanel::new(Design::Rail);
        assert!(panel.st.wall_ms(panel.st.clock.0) > 1_700_000_000_000);
    }
}
