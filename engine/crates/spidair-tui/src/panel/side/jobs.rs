//! The Jobs view of the side panel: everything the session has running, in one list.
//!
//! Two kinds of row share the list. A background bash job comes from the agent's events (`JobStarted`, `JobProgress`,
//! `JobFinished`); a subagent run comes from the run tree the app hands over with [`JobsView::set_runs`] (every run,
//! its children included). A row is three lines: its state, id and elapsed time; what it runs; its last output line
//! (a job) or its last activity and how long ago that was (a run), with the log or output file after it.
//!
//! A running row that showed no new output or activity for [`STALE_AFTER`] is marked `stale`. Elapsed times are drawn
//! from the frame's clock. A running row's status mark breathes (see [`motion::breath_percent`]) and the view asks for a
//! frame every [`motion::FRAME_MS`] while one runs and motion is on.
//!
//! Keys, when the panel is focused: `↑`/`↓` (or `j`/`k`) move between rows; `enter` opens the row's log or output in the
//! edit pane; `x` stops the row after a confirm box (a job is cancelled, a run stopped for good); `r` sends a reply to a
//! run that waits for one, or a steering message to a working run; `/` filters the rows by text (`enter` keeps it, `esc`
//! clears it); `f` shows or hides the finished rows; `s` cycles the order (start time, cpu, memory). The strip's badge
//! counts the running rows. The app marks the tab's dot when a row finishes or fails while the tab is not shown.
//!
//! A running row with a process shows its tree's use on its title line, at the right: `cpu 340% · 2.1G · gpu 12%` (see
//! [`super::jobs_usage`]); it is drawn dim while the tree idles. Linux only.
//!
//! The tab's top is a shell in the session's folder (see [`shell`]); the rows are the part under it. `↑` from the first
//! row selects the shell and `enter` focuses it, a click focuses it too. A focused shell takes every key until `ctrl+\`
//! gives them back to the prompt, and `alt+shift+↑`/`↓` or a drag of its divider move the split.

use std::any::Any;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_proctree::usage::Usage;
use spidair_subagents::swarm_status::format_age;
use spidair_subagents::{RunNode, RunStatus};

use super::jobs_usage::{UsageWatch, is_idle, usage_label};
use super::panel_terminal::PanelTerminal;
use super::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::motion;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::{self, IconMode};
use crate::text;
use crate::theme::{Theme, Token};
use clock::Clock;

mod clock;
mod shell;
pub mod shell_detect;

/// How long a running row may go without a new output line or activity before it is marked stale.
pub const STALE_AFTER: Duration = Duration::from_mins(10);
/// The elapsed times are drawn again at most this often while a row runs (see [`JobsView::tick`]).
const REFRESH: Duration = Duration::from_secs(1);
/// The narrowest title that keeps room beside a row's usage (the usage is left out when it would leave less).
const MIN_TITLE: usize = 10;
/// Shortest body that keeps a row above the legend (a row is [`ROW_HEIGHT`] lines).
const LEGEND_MIN_HEIGHT: u16 = 4;
/// Lines of one row.
const ROW_HEIGHT: u16 = 3;
/// The tab's key legend, on its last row (the panel's foot says how to leave the column). The finished rows' key is
/// added after it (see `render`), so the legend fits a 60-column column.
/// The body's line while nothing has run in the session.
const EMPTY: &str = "no jobs or subagent runs yet · a background command or a subagent run lists here";
/// The body's line while the filter matches no row.
const NO_MATCH: &str = "no job or run matches the filter";
/// The body's line while every row is finished and they are hidden.
const ALL_FINISHED: &str = "nothing running · f shows the finished rows";

/// What a row is: a background bash job or a subagent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A background bash job (`job-…`).
    Job,
    /// A subagent run (its run id).
    Run,
}

/// Where a row stands, as the tab shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Working (a queued run included).
    Running,
    /// A subagent run that asked its supervisor and waits for a reply.
    Waiting,
    /// Finished with a result.
    Done,
    /// Finished with an error.
    Failed,
    /// Stopped or cancelled, or interrupted (a run that can be resumed is shown as ended).
    Cancelled,
}

impl State {
    /// Whether the row has ended (done, failed or cancelled).
    #[must_use]
    pub fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    /// The state of a subagent run.
    #[must_use]
    pub fn of_run(status: RunStatus) -> Self {
        match status {
            RunStatus::Queued | RunStatus::Running => Self::Running,
            RunStatus::Waiting => Self::Waiting,
            RunStatus::Done => Self::Done,
            RunStatus::Failed => Self::Failed,
            RunStatus::Interrupted | RunStatus::Stopped => Self::Cancelled,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// The colour of the row's status mark at full brightness (a running row breathes up to it from dim).
    fn mark_token(self) -> Token {
        match self {
            Self::Running => Token::Accent,
            Self::Waiting => Token::Warning,
            Self::Done => Token::Success,
            Self::Failed => Token::Error,
            Self::Cancelled => Token::Dim,
        }
    }
}

/// The style of a breathing mark: `full` at `percent` 100. With RGB colours the colour blends down to `dim` at 0; with
/// palette colours (which cannot blend) the mark is `full`, and below the half of the breath it is `full` dimmed by the
/// terminal.
fn breath_style(full: Color, dim: Color, percent: u8) -> Style {
    match (dim, full) {
        (Color::Rgb(dr, dg, db), Color::Rgb(fr, fg, fb)) => {
            let blend = |d: u8, f: u8| {
                let (dv, fv, pv) = (u16::from(d), u16::from(f), u16::from(percent));
                u8::try_from((dv * (100 - pv) + fv * pv + 50) / 100).unwrap_or(f)
            };
            Style::new().fg(Color::Rgb(blend(dr, fr), blend(dg, fg), blend(db, fb)))
        }
        _ if percent >= 50 => Style::new().fg(full),
        _ => Style::new().fg(full).add_modifier(Modifier::DIM),
    }
}

/// One row of the list: a job or a run, as the tab last heard of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The job id (`job-…`) or the run id.
    pub id: String,
    /// What the row is.
    pub kind: Kind,
    /// The command (a job's receipt) or the run's task label, on one line.
    pub title: String,
    /// A run's agent, model and thinking level (`explore sonnet high`); empty for a job.
    pub who: String,
    /// Where the row stands.
    pub state: State,
    /// Unix ms the row started, and ended once it has.
    pub started_ms: u64,
    /// Unix ms the row ended.
    pub ended_ms: Option<u64>,
    /// The file the output goes to (a job's log, a run's output): `enter` opens it.
    pub output: Option<PathBuf>,
    /// A job's last output line, or a run's last activity, on one line.
    pub last: String,
    /// When the row last showed new output or activity: the stale mark and "ago" count from here.
    pub last_seen: Instant,
    /// A run's turn and tool-call counts when it was last seen: a change in them is activity too.
    counts: (u32, u32),
    /// The process id of a job (once the engine reports it) or of a run's child: shown while the row runs, and its
    /// process tree is what the row's usage reads.
    pub pid: Option<u32>,
    /// A job's exit code, once it exited with one (shown when it has ended).
    pub exit_code: Option<i32>,
}

/// The order of the rows within the running and the finished groups (`s` cycles it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// The newest first.
    #[default]
    Start,
    /// The most cpu first.
    Cpu,
    /// The most resident memory first.
    Memory,
}

impl Sort {
    fn next(self) -> Self {
        match self {
            Self::Start => Self::Cpu,
            Self::Cpu => Self::Memory,
            Self::Memory => Self::Start,
        }
    }

    /// The word the header names the order by, empty for the default.
    fn word(self) -> &'static str {
        match self {
            Self::Start => "",
            Self::Cpu => "by cpu",
            Self::Memory => "by memory",
        }
    }
}

/// The Jobs tab. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "the view's flags are independent: the filter, the finished rows, the unseen failure, low motion"
)]
pub struct JobsView {
    rows: Vec<Row>,
    /// The selected row's id; the first visible row when that one is gone or filtered out.
    selected: Option<String>,
    /// The first visible row on screen (a row index among the visible ones).
    offset: usize,
    /// Rows the last render could show (the body height in rows).
    capacity: usize,
    /// The wheel moved the list since the last key: a render leaves the selected row where it is.
    wheeled: bool,
    /// Whether the finished rows are listed (`f`).
    show_finished: bool,
    /// The order of the rows (`s`).
    sort: Sort,
    /// The latest usage of the running rows' process trees (see [`super::jobs_usage`]).
    usage: UsageWatch,
    /// The text filter (`/`), empty for every row.
    filter: String,
    /// Whether the filter line takes the keys (after `/`, until `enter`).
    filtering: bool,
    /// Turns an instant into the rows' unix times.
    clock: Clock,
    /// The last time the elapsed times were refreshed (see [`JobsView::tick`]).
    refreshed: Instant,
    /// `enter`, `x` or `r` was pressed: the request the app takes (see [`SideView::take_request`]).
    request: Option<ViewRequest>,
    /// A row failed and the tab has not been shown since: its icon shows the red dot (see [`SideView::alert`]).
    failed_unseen: bool,
    /// The shell pane at the top of the tab (see [`shell`]).
    shell: PanelTerminal,
    /// Where the keys go: the rows, the shell as the selection (above the first row), or the shell itself.
    shell_focus: shell::ShellFocus,
    /// The shell pane the last render drew (`None` when a body too short for it hid it).
    shell_shown: Option<Rect>,
    /// The shell pane's share of the body in percent, kept for the session.
    split_pct: u16,
    /// Whether a press on the divider is being dragged.
    grip: shell::Grip,
    /// The glyph set of the status marks (`job_mark`), set by the app with the strip's.
    icons: IconMode,
    /// Low motion (`panel.lowMotion`): a running row's mark stays full and the view asks for no frames for it.
    low_motion: bool,
}

impl JobsView {
    /// An empty view; its clock is the system clock now.
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            rows: Vec::new(),
            selected: None,
            offset: 0,
            capacity: 0,
            wheeled: false,
            show_finished: false,
            sort: Sort::default(),
            usage: UsageWatch::default(),
            filter: String::new(),
            filtering: false,
            clock: Clock::new(now, unix_ms(SystemTime::now())),
            refreshed: now,
            request: None,
            failed_unseen: false,
            shell: Self::default_shell(),
            shell_focus: shell::ShellFocus::Rows,
            shell_shown: None,
            split_pct: shell::SPLIT_DEFAULT_PCT,
            grip: shell::Grip::Idle,
            icons: IconMode::Unicode,
            low_motion: false,
        }
    }

    /// The glyph set of the status marks (`job_mark`): the strip's, as the app sets it.
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// Low motion on or off (`panel.lowMotion`): a running row's mark is still when on.
    pub fn set_low_motion(&mut self, low_motion: bool) {
        self.low_motion = low_motion;
    }

    /// Milliseconds from the view's clock to `now`: the phase of a running row's breath.
    fn breath_ms(&self, now: Instant) -> u64 {
        u64::try_from(self.clock.since_start(now).as_millis()).unwrap_or(u64::MAX)
    }

    /// Whether a running row's mark breathes now: a row runs and motion is on.
    fn breathing(&self) -> bool {
        !self.low_motion && self.rows.iter().any(|row| row.state == State::Running)
    }

    /// Pins the clock: `at` is unix time `unix_ms` (tests, replays).
    pub fn set_clock(&mut self, at: Instant, unix_ms: u64) {
        self.clock = Clock::new(at, unix_ms);
        self.refreshed = at;
    }

    /// The usage readings as the sampling thread would hand them over (the render bench shows usage on the rows).
    #[cfg(all(test, feature = "tab-bench"))]
    pub(crate) fn record_usage(&mut self, readings: Vec<(String, Usage)>) {
        self.usage.record(readings);
    }

    /// True when there are no rows at all (the column is not drawn for an empty tab).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The number of running rows (the badge), waiting ones included.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.rows.iter().filter(|r| !r.state.finished()).count()
    }

    /// The rows, in the order the tab keeps them (see [`JobsView::visible`] for the order shown).
    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The row with `id`, if the tab has it.
    #[must_use]
    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    /// A background job started: its row, with `summary` (the receipt) as its title and `log` as its output.
    pub fn job_started(&mut self, id: &str, summary: &str, log: Option<PathBuf>, now: Instant) {
        if self.row(id).is_some() {
            return;
        }
        let started_ms = self.clock.unix_at(now);
        self.rows.push(Row {
            id: id.to_owned(),
            kind: Kind::Job,
            title: one_line(summary),
            who: String::new(),
            state: State::Running,
            started_ms,
            ended_ms: None,
            output: log,
            last: String::new(),
            last_seen: now,
            counts: (0, 0),
            pid: None,
            exit_code: None,
        });
    }

    /// A background job's last output line changed.
    pub fn job_progress(&mut self, id: &str, last_line: &str, now: Instant) {
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id && r.kind == Kind::Job) else {
            return;
        };
        if row.state.finished() {
            return;
        }
        row.last = one_line(last_line);
        row.last_seen = now;
    }

    /// The process of a background job started (its id is shown while the job runs).
    pub fn job_pid(&mut self, id: &str, pid: u32) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id && r.kind == Kind::Job) {
            row.pid = Some(pid);
        }
        self.sync_usage_targets();
    }

    /// A background job ended: `failed` is its result's error flag, `cancelled` whether it was cancelled (not failed),
    /// `exit_code` its process's exit code when it had one. True when the row was running: the app marks the tab's dot
    /// then, and a failure sets the red dot until the tab is shown.
    pub fn job_finished(
        &mut self,
        id: &str,
        failed: bool,
        cancelled: bool,
        exit_code: Option<i32>,
        now: Instant,
    ) -> bool {
        let ended_ms = self.clock.unix_at(now);
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id && r.kind == Kind::Job) else {
            return false;
        };
        if row.state.finished() {
            return false;
        }
        row.state = match (cancelled, failed) {
            (true, _) => State::Cancelled,
            (false, true) => State::Failed,
            (false, false) => State::Done,
        };
        row.exit_code = exit_code;
        row.ended_ms = Some(ended_ms);
        if row.state == State::Failed {
            self.failed_unseen = true;
        }
        self.sync_usage_targets();
        true
    }

    /// The tab has been shown: its failures are seen, so the red dot goes.
    pub fn acknowledge(&mut self) {
        self.failed_unseen = false;
    }

    /// Takes the subagent runs of the session (the whole tree, flattened). A run whose activity, turn or tool-call
    /// counts changed is active now; one that ended since the last snapshot is returned as newly ended (true when any
    /// did, so the app can mark the tab).
    pub fn set_runs(&mut self, runs: &[RunNode], now: Instant) -> bool {
        let mut newly_ended = false;
        let listed = flatten(runs);
        // A run the registry no longer lists (the session was cleared) leaves the tab with it.
        self.rows
            .retain(|r| r.kind == Kind::Job || listed.iter().any(|node| node.id == r.id));
        for node in listed {
            let ended = if let Some(row) = self.rows.iter_mut().find(|r| r.id == node.id) {
                update_run(row, node, now)
            } else {
                self.rows.push(run_row(node, now));
                None
            };
            if let Some(state) = ended {
                newly_ended = true;
                self.failed_unseen |= state == State::Failed;
            }
        }
        self.sync_usage_targets();
        newly_ended
    }

    /// Hands the usage thread the running rows that have a process: their ids and pids.
    fn sync_usage_targets(&mut self) {
        let targets = self
            .rows
            .iter()
            .filter(|r| !r.state.finished())
            .filter_map(|r| r.pid.map(|pid| (r.id.clone(), pid)))
            .collect();
        self.usage.set_targets(targets);
    }

    /// Whether a running row is stale at `now`: no new output or activity for [`STALE_AFTER`].
    fn stale(row: &Row, now: Instant) -> bool {
        !row.state.finished() && now.saturating_duration_since(row.last_seen) > STALE_AFTER
    }

    /// The rows the tab lists, in order: running rows first, then the finished ones when they are shown, each group in
    /// the order `s` picks (the newest first, or the most cpu or memory first), filtered by the text filter (title and
    /// id).
    #[must_use]
    pub fn visible(&self) -> Vec<&Row> {
        let needle = self.filter.to_lowercase();
        let mut rows: Vec<&Row> = self
            .rows
            .iter()
            .filter(|r| self.show_finished || !r.state.finished())
            .filter(|r| needle.is_empty() || r.title.to_lowercase().contains(&needle) || r.id.contains(&needle))
            .collect();
        rows.sort_by(|a, b| {
            a.state
                .finished()
                .cmp(&b.state.finished())
                .then_with(|| self.order(a, b))
        });
        rows
    }

    /// The order of two rows under the sort key, the newest first on a tie.
    fn order(&self, a: &Row, b: &Row) -> std::cmp::Ordering {
        let newest = || {
            std::cmp::Reverse(a.ended_ms.unwrap_or(a.started_ms))
                .cmp(&std::cmp::Reverse(b.ended_ms.unwrap_or(b.started_ms)))
        };
        match self.sort {
            Sort::Start => newest(),
            Sort::Cpu => self.cpu(b).total_cmp(&self.cpu(a)).then_with(newest),
            Sort::Memory => self.rss(b).cmp(&self.rss(a)).then_with(newest),
        }
    }

    /// A row's cpu for the sort: its usage's, or -1 for a row with none (so it sorts last).
    fn cpu(&self, row: &Row) -> f64 {
        self.usage.usage(&row.id).map_or(-1.0, |u| u.cpu_percent)
    }

    /// A row's resident memory for the sort: its usage's, or 0.
    fn rss(&self, row: &Row) -> u64 {
        self.usage.usage(&row.id).map_or(0, |u| u.rss_bytes)
    }

    /// The index of the selected row among the visible ones (the first row when none is selected).
    fn selected_index(&self, visible: &[&Row]) -> usize {
        self.selected
            .as_ref()
            .and_then(|id| visible.iter().position(|r| &r.id == id))
            .unwrap_or(0)
    }

    /// Selects the visible row `index` steps from the selected one (clamped at both ends).
    fn move_by(&mut self, steps: isize) -> bool {
        let visible = self.visible();
        if visible.is_empty() {
            return false;
        }
        let current = self.selected_index(&visible);
        let target = current.saturating_add_signed(steps).min(visible.len() - 1);
        let id = visible[target].id.clone();
        if target == current && self.selected.as_ref() == Some(&id) {
            return false;
        }
        self.selected = Some(id);
        true
    }

    /// The selected row, if any row is visible.
    fn selected_row(&self) -> Option<&Row> {
        let visible = self.visible();
        visible.get(self.selected_index(&visible)).copied()
    }

    /// Advances the view to `now`: true once a second has passed since the last refresh while a row runs, so the
    /// elapsed times are drawn again. Never more often than once a second. Hidden (`shown` false), it asks for nothing:
    /// the usage sampler stops (see [`UsageWatch::set_active`]) and the readings already taken are kept.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        self.usage.set_active(shown);
        let read = self.usage.poll();
        self.clock.catch_up(now, SystemTime::now());
        if !shown || self.running_count() == 0 {
            return false;
        }
        let due = now.saturating_duration_since(self.refreshed) >= REFRESH;
        if due {
            self.refreshed = now;
        }
        due || read
    }

    /// When the view next changes by itself: the next refresh while a row runs and the tab is shown; `None` otherwise.
    #[must_use]
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        (shown && self.running_count() > 0).then(|| (self.refreshed + REFRESH).max(now))
    }

    /// The request for the app: the row's output in the edit pane, or a stop or reply that needs the operator's answer.
    fn request_for(&mut self, key: &str) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let (id, title, running, kind) = (row.id.clone(), row.title.clone(), !row.state.finished(), row.kind);
        let request = match (key, kind) {
            ("enter", _) => match row.output.clone() {
                Some(path) => ViewRequest::OpenEditView { path, line: None },
                None => return false,
            },
            ("x", Kind::Job) if running => ViewRequest::StopJob { id, title },
            ("x", Kind::Run) if running => ViewRequest::StopRun { id, title },
            ("r", Kind::Run) if running => ViewRequest::ReplyRun { id, title },
            _ => return false,
        };
        self.request = Some(request);
        true
    }

    /// `↑`: the row above the selected one; from the first row (or with no rows) the shell, when it is shown.
    fn move_up(&mut self) -> bool {
        if self.shell_focus == shell::ShellFocus::Selected {
            return false;
        }
        let at_top = {
            let visible = self.visible();
            self.selected_index(&visible) == 0
        };
        if at_top && self.shell_shown.is_some() {
            self.shell_focus = shell::ShellFocus::Selected;
            return true;
        }
        self.move_by(-1)
    }

    /// `↓`: from the shell, the first row; else the row below the selected one.
    fn move_down(&mut self) -> bool {
        if self.shell_focus == shell::ShellFocus::Selected {
            self.shell_focus = shell::ShellFocus::Rows;
            self.move_by(0);
            return true;
        }
        self.move_by(1)
    }

    fn toggle_finished(&mut self) -> bool {
        self.show_finished = !self.show_finished;
        true
    }

    /// The first row on screen, keeping the selected row in view for `capacity` rows.
    fn scroll_to_selection(&mut self, visible_len: usize, selected: usize) {
        let capacity = self.capacity.max(1);
        if selected < self.offset {
            self.offset = selected;
        } else if selected >= self.offset + capacity {
            self.offset = selected + 1 - capacity;
        }
        self.offset = self.offset.min(visible_len.saturating_sub(capacity));
    }

    /// The filter line's key handling while it takes the keys: typed text edits the filter, `enter` keeps it, `esc`
    /// clears it.
    fn filter_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => self.clear_filter(),
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.filter.push(c);
            }
            _ => return false,
        }
        self.selected = None;
        self.offset = 0;
        true
    }

    fn clear_filter(&mut self) {
        self.filter.clear();
        self.filtering = false;
        self.selected = None;
        self.offset = 0;
    }

    /// The row (line `y` of the body) a click lands on, if any.
    fn row_at(&self, area: Rect, y: u16) -> Option<String> {
        let line = usize::from(y.checked_sub(area.y)? / ROW_HEIGHT);
        // The legend and the spare lines under the rows hold none.
        let index = self.offset + Some(line).filter(|line| *line < self.capacity)?;
        self.visible().get(index).map(|r| r.id.clone())
    }

    /// The last row's text: the filter line while it takes keys or a filter is set, else the keys.
    fn legend(&self) -> String {
        if self.filtering {
            format!("filter: {}▏ · enter keep · esc clear", self.filter)
        } else if !self.filter.is_empty() {
            format!("filter: {} · / change · esc clear", self.filter)
        } else {
            let finished = if self.show_finished { "f hide" } else { "f finished" };
            format!("↑↓ · enter open · x stop · r reply · / filter · {finished}")
        }
    }

    /// Draws the picked rows, one after the other from the top of `body`, the selected one marked.
    fn draw_rows(&self, rows: &[Row], selected: Option<&str>, body: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let lines = rows.iter().enumerate().flat_map(|(i, row)| {
            let top = u16::try_from(i).unwrap_or(u16::MAX).saturating_mul(ROW_HEIGHT);
            let is_selected = selected == Some(row.id.as_str());
            self.lines(row, is_selected, cx.now, body.width, cx)
                .into_iter()
                .enumerate()
                .map(move |(n, line)| (top.saturating_add(u16::try_from(n).unwrap_or(u16::MAX)), line))
        });
        for (offset, line) in lines {
            let y = body.y.saturating_add(offset);
            if y < body.bottom() {
                buf.set_line(body.x, y, &line, body.width);
            }
        }
    }

    /// The three lines of `row` at `now`, cut to `width` columns.
    fn lines(&self, row: &Row, selected: bool, now: Instant, width: u16, cx: &RenderCtx<'_>) -> [Line<'static>; 3] {
        let theme = cx.theme;
        // A running job shows its process id, an ended one its exit code (a cancelled one has none).
        let process = if row.state.finished() {
            row.exit_code.map(|code| format!(" exit {code}"))
        } else {
            row.pid.map(|pid| format!(" pid {pid}"))
        }
        .unwrap_or_default();
        let stale = Self::stale(row, now);
        let word = if stale { "stale" } else { row.state.word() };
        let state_token = match row.state {
            _ if stale => Token::Error,
            State::Failed => Token::Error,
            State::Running | State::Waiting => Token::Accent,
            State::Done | State::Cancelled => Token::Dim,
        };
        let elapsed = row
            .ended_ms
            .unwrap_or_else(|| self.clock.unix_at(now))
            .saturating_sub(row.started_ms);
        let full = theme.color(row.state.mark_token());
        let mark_style = if row.state == State::Running {
            let percent = motion::breath_percent(self.breath_ms(now), cx.low_motion);
            breath_style(full, theme.color(Token::Dim), percent)
        } else {
            Style::new().fg(full)
        };
        let mark_bar = if selected {
            icons::glyphs(self.icons).edge_bar
        } else {
            " "
        };
        let head = Line::from(vec![
            Span::styled(mark_bar, theme.fg(Token::Accent)),
            Span::styled(format!("{} ", icons::glyphs(self.icons).job_mark), mark_style),
            Span::styled(format!("{} ", row.id), theme.fg(Token::Text)),
            Span::styled(format!("{word} "), theme.fg(state_token)),
            Span::styled(format_age(elapsed), theme.fg(Token::Dim)),
            Span::styled(process, theme.fg(Token::Dim)),
        ]);
        let title = Line::from(vec![
            Span::styled(" ", Style::default()),
            Span::styled(
                if row.who.is_empty() {
                    row.title.clone()
                } else {
                    format!("{} · {}", row.who, row.title)
                },
                theme.fg(Token::Text),
            ),
        ]);
        let usage = if row.state.finished() {
            None
        } else {
            self.usage.usage(&row.id)
        };
        let title = title_with_usage(title, usage, usize::from(width), theme);
        let ago = now.saturating_duration_since(row.last_seen);
        let mut tail = vec![Span::styled(" ↳ ", theme.fg(Token::Dim))];
        let last = if row.last.is_empty() {
            "no output yet".to_owned()
        } else {
            row.last.clone()
        };
        tail.push(Span::styled(last, theme.fg(Token::Text)));
        if !row.state.finished() {
            tail.push(Span::styled(
                format!(" · {} ago", format_age(ago_ms(ago))),
                theme.fg(Token::Dim),
            ));
        }
        if let Some(path) = &row.output {
            tail.push(Span::styled(format!(" · {}", path.display()), theme.fg(Token::Dim)));
        }
        let cut = |line: Line<'static>| text::truncate(&line, usize::from(width), "…");
        [cut(head), cut(title), cut(Line::from(tail))]
    }
}

impl Default for JobsView {
    fn default() -> Self {
        Self::new()
    }
}

impl SideView for JobsView {
    fn id(&self) -> &'static str {
        "jobs"
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "SideView::title is &str for views with dynamic titles"
    )]
    fn title(&self) -> &str {
        "Jobs"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Jobs
    }

    fn meta(&self) -> String {
        let running = match self.running_count() {
            0 => String::new(),
            n => format!("{n} running"),
        };
        match (running.is_empty(), self.sort.word()) {
            (_, "") => running,
            (true, word) => word.to_owned(),
            (false, word) => format!("{running} · {word}"),
        }
    }

    fn badge(&self) -> Badge {
        match self.running_count() {
            0 => Badge::Dot,
            n => Badge::Count(u32::try_from(n).unwrap_or(u32::MAX)),
        }
    }

    fn alert(&self) -> bool {
        self.failed_unseen
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let (shell_area, area) = shell::split(area, self.split_pct);
        self.draw_shell(shell_area, buf, cx.theme);
        // The last row is the tab's key legend (or the filter line while it takes keys); the rows get the rest.
        let legend = area.height >= LEGEND_MIN_HEIGHT;
        let body = Rect {
            height: area.height.saturating_sub(u16::from(legend)),
            ..area
        };
        self.capacity = usize::from(body.height / ROW_HEIGHT);
        let (total, selected) = {
            let visible = self.visible();
            (visible.len(), self.selected_index(&visible))
        };
        if self.wheeled {
            self.offset = self.offset.min(total.saturating_sub(self.capacity.max(1)));
        } else {
            self.scroll_to_selection(total, selected);
        }
        let visible = self.visible();
        // While the shell is the selection, no row is marked as one too.
        let selected_id = visible
            .get(selected)
            .filter(|_| self.shell_focus != shell::ShellFocus::Selected)
            .map(|r| r.id.clone());
        let picked: Vec<Row> = visible
            .iter()
            .skip(self.offset)
            .take(self.capacity)
            .map(|r| (*r).clone())
            .collect();
        let empty = if self.rows.is_empty() {
            Some(EMPTY)
        } else if visible.is_empty() {
            Some(if self.filter.is_empty() { ALL_FINISHED } else { NO_MATCH })
        } else {
            None
        };
        if let Some(empty) = empty {
            let line = Line::styled(empty, cx.theme.fg(Token::Dim));
            buf.set_line(
                body.x,
                body.y,
                &text::truncate(&line, usize::from(body.width), "…"),
                body.width,
            );
        }
        self.draw_rows(&picked, selected_id.as_deref(), body, buf, cx);
        if legend {
            let legend = Rect {
                y: area.bottom().saturating_sub(1),
                height: 1,
                ..area
            };
            super::foot(legend, buf, cx.theme, &[self.legend().as_str()]);
        }
    }

    fn pane(&self) -> Option<&'static str> {
        Some(if self.filtering { "filter" } else { "list" })
    }

    fn cycle_pane(&mut self, _forward: bool) -> bool {
        self.filtering = !self.filtering;
        true
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.shell_focus == shell::ShellFocus::Focused {
            return self.shell_key(key);
        }
        self.wheeled = false;
        if self.split_key(key) {
            return true;
        }
        if self.filtering {
            return self.filter_key(key);
        }
        // `j`/`k` are plain letters: a Ctrl or Alt chord is not the tab's.
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up => self.move_up(),
            KeyCode::Down => self.move_down(),
            KeyCode::Char('k') if plain => self.move_up(),
            KeyCode::Char('j') if plain => self.move_down(),
            KeyCode::Enter if self.shell_focus == shell::ShellFocus::Selected => {
                self.focus_shell();
                true
            }
            KeyCode::Enter => self.request_for("enter"),
            // The rows' own keys: while the shell is the selection they act on none.
            KeyCode::Char('x' | 'r') if self.shell_focus == shell::ShellFocus::Selected => false,
            KeyCode::Char('x') if plain => self.request_for("x"),
            KeyCode::Char('r') if plain => self.request_for("r"),
            KeyCode::Char('f') if plain => self.toggle_finished(),
            KeyCode::Char('s') if plain => {
                self.sort = self.sort.next();
                true
            }
            KeyCode::Char('/') if plain => {
                self.filtering = true;
                true
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                self.clear_filter();
                true
            }
            _ => false,
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        if let Some(used) = self.shell_mouse(ev, area, wheel) {
            return used;
        }
        let (_, area) = shell::split(area, self.split_pct);
        match ev.kind {
            MouseEventKind::ScrollUp => {
                self.wheeled = true;
                self.offset = self.offset.saturating_sub(usize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown => {
                self.wheeled = true;
                let max = self.visible().len().saturating_sub(self.capacity.max(1));
                self.offset = (self.offset + usize::from(wheel.rows)).min(max);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A click on a row gives the keys to the list, not to the shell.
                self.shell_focus = shell::ShellFocus::Rows;
                match self.row_at(area, ev.row) {
                    Some(id) => {
                        self.selected = Some(id);
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        match self.shell_focus {
            shell::ShellFocus::Focused => shell::FOCUSED_KEYS,
            shell::ShellFocus::Selected => shell::SELECTED_KEYS,
            shell::ShellFocus::Rows => ROWS_KEYS,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn takes_text(&self) -> bool {
        self.filtering
    }

    fn takes_alt_digits(&self) -> bool {
        self.shell_focus == shell::ShellFocus::Focused
    }

    fn takes_quit_keys(&self) -> bool {
        self.shell_focus == shell::ShellFocus::Focused
    }

    fn modal(&self) -> bool {
        self.shell_focus == shell::ShellFocus::Focused
    }

    fn on_paste(&mut self, text: &str) -> bool {
        self.shell_paste(text)
    }

    fn lost_focus(&mut self) {
        self.lose_shell_focus();
    }

    fn grabs_press(&self, ev: MouseEvent, area: Rect) -> bool {
        shell::divider_row(area, self.split_pct) == Some(ev.row)
    }

    fn tick_shown(&mut self, _now: Instant, shown: bool) -> bool {
        self.tick_shell(shown) | (shown && self.breathing())
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        let breath = (shown && self.breathing()).then(|| now + Duration::from_millis(motion::FRAME_MS));
        [self.shell_deadline(now, shown), breath].into_iter().flatten().min()
    }

    fn takes_esc(&self) -> bool {
        self.filtering || !self.filter.is_empty()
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

/// The keys of the job and run rows (see [`SideView::key_help`]).
const ROWS_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "↑↓ j k",
        action: "move",
    },
    KeyHelp {
        key: "enter",
        action: "open",
    },
    KeyHelp {
        key: "x",
        action: "stop",
    },
    KeyHelp {
        key: "r",
        action: "reply",
    },
    KeyHelp {
        key: "/",
        action: "filter",
    },
    KeyHelp {
        key: "f",
        action: "finished",
    },
];

/// The row of a run the tab has not listed yet.
fn run_row(node: &RunNode, now: Instant) -> Row {
    Row {
        id: node.id.clone(),
        kind: Kind::Run,
        title: one_line(&crate::panel::label::task_label(node)),
        who: run_who(node),
        state: State::of_run(node.status),
        started_ms: node.started_ms,
        ended_ms: node.ended_ms,
        output: Some(node.output.clone()),
        last: one_line(&node.activity),
        last_seen: now,
        counts: (node.turns, node.tool_calls),
        pid: node.pid,
        exit_code: None,
    }
}

/// Brings a run's row up to date with its node. The state the run ended in, when it ended just now; the row's last-seen
/// time moves when its activity, its counts or its state did.
fn update_run(row: &mut Row, node: &RunNode, now: Instant) -> Option<State> {
    let state = State::of_run(node.status);
    let counts = (node.turns, node.tool_calls);
    let activity = one_line(&node.activity);
    let ended = !row.state.finished() && state.finished();
    if row.last != activity || row.counts != counts || row.state != state {
        row.last_seen = now;
    }
    row.title = one_line(&crate::panel::label::task_label(node));
    row.who = run_who(node);
    row.state = state;
    row.started_ms = node.started_ms;
    row.ended_ms = node.ended_ms;
    row.output = Some(node.output.clone());
    row.pid = node.pid;
    row.last = activity;
    row.counts = counts;
    ended.then_some(state)
}

/// The row's title line with the tree's usage at its right edge: the full form when the title keeps at least
/// [`MIN_TITLE`] columns beside it, else the cpu part alone, else no usage. Dim while the tree idles.
fn title_with_usage(title: Line<'static>, usage: Option<Usage>, width: usize, theme: &Theme) -> Line<'static> {
    let Some(usage) = usage else {
        return title;
    };
    let fits = |text: &str| width >= text.chars().count() + 1 + MIN_TITLE;
    let full = usage_label(&usage, true);
    let label = if fits(&full) { full } else { usage_label(&usage, false) };
    if !fits(&label) {
        return title;
    }
    let token = if is_idle(&usage) { Token::Dim } else { Token::Text };
    let tail = Span::styled(label, theme.fg(token));
    let tail_width = tail.width();
    let mut line = text::truncate(&title, width.saturating_sub(tail_width + 1), "…");
    let pad = width.saturating_sub(line.width() + tail_width);
    line.spans.push(Span::raw(" ".repeat(pad)));
    line.spans.push(tail);
    line
}

/// A run's agent, model and thinking level, as the row shows them (empty parts left out).
fn run_who(node: &RunNode) -> String {
    [
        crate::panel::label::short_agent(&node.agent).to_owned(),
        node.model.clone().unwrap_or_default(),
        node.thinking
            .map(|t| format!("{t:?}").to_lowercase())
            .unwrap_or_default(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

/// Every run of `nodes`, the children after their parent.
fn flatten(nodes: &[RunNode]) -> Vec<&RunNode> {
    let mut out = Vec::new();
    for node in nodes {
        out.push(node);
        out.extend(flatten(&node.children));
    }
    out
}

/// `text` as one line: its first line, trimmed, with control characters turned to spaces (a command may hold anything).
fn one_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn ago_ms(ago: Duration) -> u64 {
    u64::try_from(ago.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "jobs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "jobs/list_tests.rs"]
mod list_tests;
