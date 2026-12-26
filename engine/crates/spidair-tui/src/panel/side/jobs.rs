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
//! The selected row's detail is drawn under the list (see [`detail`]): a bash job's full command, state, elapsed time,
//! exit code and live log tail; a subagent run's full task, model and thinking level, budget used and cap, state, the
//! tool it is running now with its arguments, its last assistant text and, when done, `output.md`. The detail's files
//! are read on a thread and drained on the tick.
//!
//! Keys, when the panel is focused: `↑`/`↓` (or `j`/`k`) move between rows; `enter` toggles the detail to its full
//! height; `o` opens the row's log or output in the main area; `c` cancels a running job or stops a run after a
//! confirm box; `s` sends a reply to a run that waits for one, or a steering message to a working run; `/` filters the
//! rows by text (`enter` keeps it, `esc` clears it); `f` shows or hides the finished rows; `t` cycles the order (start
//! time, cpu, memory); `pgup`/`pgdn` scroll the detail. The strip's badge counts the running rows. The app marks the
//! tab's dot when a row finishes or fails while the tab is not shown.
//!
//! A running row with a process shows its tree's use on its title line, at the right: `cpu 340% · 2.1G · gpu 12%` (see
//! [`super::jobs_usage`]); it is drawn dim while the tree idles. Linux only.
//!
//! The tab's top is a shell in the session's folder (see [`shell`]); the rows are the part under it. `↑` from the first
//! row selects the shell and `enter` focuses it, a click focuses it too. A focused shell takes every key until `ctrl+\`
//! gives them back to the prompt, and `alt+shift+↑`/`↓` or a drag of its divider move the split.

use std::any::Any;
use std::collections::HashMap;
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
mod detail;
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
/// The fewest lines of a job's log worth pinning its command over.
const PINNED_LOG_LINES: usize = 3;
/// Shortest split detail pane (its rule and three lines of content).
const DETAIL_MIN_HEIGHT: u16 = 4;
/// The longest command kept for a job's detail (and its row); a longer one is cut and says so.
const COMMAND_BYTES: usize = 64 * 1024;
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
    /// The command (a job) or the run's task label, on one line.
    pub title: String,
    /// A job's full command (line breaks kept); empty for a run.
    pub command: String,
    /// A run's agent, model and thinking level (`explore sonnet high`); empty for a job.
    pub who: String,
    /// A run's short agent name, model id and thinking level; empty for a job.
    pub agent: String,
    /// A run's model id, empty when it inherits its parent's model or for a job.
    pub model: String,
    /// A run's thinking level, empty when default or for a job.
    pub thinking: String,
    /// A run's budget used and cap, or a job's empty string.
    pub budget: String,
    /// A run's open question while it waits for an answer.
    pub question: String,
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
    /// The run that started this one, for a subagent's own run. Only that run's process can stop or message it.
    pub parent: Option<String>,
}

/// The order of the rows within the running and the finished groups (`t` cycles it).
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
    /// Full commands of bash calls that have not become jobs yet, by tool call id.
    commands: HashMap<String, String>,
    /// The first visible row on screen (a row index among the visible ones).
    offset: usize,
    /// Rows the last render could show (the body height in rows).
    capacity: usize,
    /// The wheel moved the list since the last key: a render leaves the selected row where it is.
    wheeled: bool,
    /// Whether the finished rows are listed (`f`).
    show_finished: bool,
    /// The order of the rows (`t`).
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
    /// A row key was pressed: the request the app takes (see [`SideView::take_request`]).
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
    /// The selected row's files and their background reader (see [`detail`]).
    detail: detail::Watch,
    /// Whether `enter` expanded the detail to the height under the shell (the list hidden).
    detail_full: bool,
    /// The detail's scroll position (see [`DetailScroll`]).
    detail_scroll: DetailScroll,
}

impl JobsView {
    /// An empty view; its clock is the system clock now.
    #[must_use]
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            rows: Vec::new(),
            selected: None,
            commands: HashMap::new(),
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
            detail: detail::Watch::new(),
            detail_full: false,
            detail_scroll: DetailScroll::default(),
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

    /// A background job started: its row, with `summary` (the receipt, or the command in tests) as its title and
    /// `log` as its output.
    pub fn job_started(&mut self, id: &str, summary: &str, log: Option<PathBuf>, now: Instant) {
        self.add_job(id, summary, summary, log, now);
    }

    /// A background job started from a bash call: its full command is the one `tool_started` kept for `tool_call_id`,
    /// without one (a subagent's job, a call that was not seen) the row has `summary` (the receipt) and no command.
    pub fn job_started_from_call(
        &mut self,
        id: &str,
        tool_call_id: &str,
        summary: &str,
        log: Option<PathBuf>,
        now: Instant,
    ) {
        let command = self.commands.remove(tool_call_id).unwrap_or_default();
        let title = if command.is_empty() { summary } else { &command };
        self.add_job(id, title, &command, log, now);
    }

    /// Adds the row of a background job with `command` (its full command, empty when it is not a bash call's) and `log`.
    fn add_job(&mut self, id: &str, title: &str, command: &str, log: Option<PathBuf>, now: Instant) {
        if self.row(id).is_some() {
            return;
        }
        let started_ms = self.clock.unix_at(now);
        self.rows.push(Row {
            id: id.to_owned(),
            kind: Kind::Job,
            title: one_line(title),
            command: command.to_owned(),
            who: String::new(),
            agent: String::new(),
            model: String::new(),
            thinking: String::new(),
            budget: String::new(),
            question: String::new(),
            state: State::Running,
            started_ms,
            ended_ms: None,
            output: log,
            last: String::new(),
            last_seen: now,
            counts: (0, 0),
            pid: None,
            exit_code: None,
            parent: None,
        });
    }

    /// A bash tool call started: its command is kept by `call_id` until the call becomes a job or the turn ends, so the
    /// job's detail shows the full command rather than the tool's receipt. A command longer than [`COMMAND_BYTES`] is cut.
    pub fn tool_started(&mut self, call_id: &str, tool_name: &str, args: &serde_json::Value) {
        if tool_name != "bash" {
            return;
        }
        if let Some(command) = args.get("command").and_then(serde_json::Value::as_str) {
            self.commands.insert(call_id.to_owned(), capped_command(command));
        }
    }

    /// The turn ended: its calls have become their jobs or ended, so the commands kept for them are dropped. A job is
    /// started inside its call, so a turn's end never comes before the job it starts.
    pub fn turn_ended(&mut self) {
        self.commands.clear();
    }

    /// Sets the directory the runs keep their files in (`runs_dir/<id>`, as the engine lays them out).
    pub fn set_runs_dir(&mut self, dir: PathBuf) {
        self.detail.set_runs_dir(dir);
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
    /// the order `t` picks (the newest first, or the most cpu or memory first), filtered by the text filter (title and
    /// id).
    #[must_use]
    pub fn visible(&self) -> Vec<&Row> {
        self.visible_indices().into_iter().map(|i| &self.rows[i]).collect()
    }

    /// The indices into `self.rows` of the rows the tab lists, in order (see [`JobsView::visible`]).
    fn visible_indices(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        let mut order: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| self.show_finished || !r.state.finished())
            .filter(|(_, r)| needle.is_empty() || r.title.to_lowercase().contains(&needle) || r.id.contains(&needle))
            .map(|(i, _)| i)
            .collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&self.rows[a], &self.rows[b]);
            a.state
                .finished()
                .cmp(&b.state.finished())
                .then_with(|| self.order(a, b))
        });
        order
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

    /// The position of the selected row among the visible ones `order` (the first row when none is selected).
    fn selected_index(&self, order: &[usize]) -> usize {
        self.selected
            .as_ref()
            .and_then(|id| order.iter().position(|&i| &self.rows[i].id == id))
            .unwrap_or(0)
    }

    /// Selects the visible row `steps` from the selected one (clamped at both ends).
    fn move_by(&mut self, steps: isize) -> bool {
        let order = self.visible_indices();
        if order.is_empty() {
            return false;
        }
        let current = self.selected_index(&order);
        let target = current.saturating_add_signed(steps).min(order.len() - 1);
        let id = self.rows[order[target]].id.clone();
        if target == current && self.selected.as_ref() == Some(&id) {
            return false;
        }
        self.select_row_id(Some(id));
        true
    }

    /// Selects the row `id` (or none), starting the detail pane at the top of the new row.
    fn select_row_id(&mut self, id: Option<String>) {
        if self.selected == id {
            return;
        }
        self.selected = id;
        self.detail_scroll = DetailScroll::default();
    }

    /// The index into `self.rows` of the selected row, if any row is visible.
    fn selected_row_index(&self) -> Option<usize> {
        let order = self.visible_indices();
        order.get(self.selected_index(&order)).copied()
    }

    /// The selected row, if any row is visible.
    fn selected_row(&self) -> Option<&Row> {
        self.selected_row_index().map(|i| &self.rows[i])
    }

    /// Advances the view to `now`: takes the detail reader's replies and starts its next read, and true once a second
    /// has passed since the last refresh while a row runs, so the elapsed times are drawn again. Hidden (`shown`
    /// false), it asks for nothing: the usage sampler stops (see [`UsageWatch::set_active`]), the readings already
    /// taken are kept and no detail file is read.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        self.usage.set_active(shown);
        let read = self.usage.poll();
        self.clock.catch_up(now, SystemTime::now());
        let selected = self.selected_row_index().and_then(|i| self.rows.get(i));
        let detail = self.detail.sync(now, shown, selected);
        if !shown || self.running_count() == 0 {
            return detail;
        }
        let due = now.saturating_duration_since(self.refreshed) >= REFRESH;
        if due {
            self.refreshed = now;
        }
        due || read || detail
    }

    /// When the view next changes by itself: the next refresh while a row runs, and the detail's next read or reply.
    /// `None` otherwise.
    #[must_use]
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        let refresh = (shown && self.running_count() > 0).then(|| (self.refreshed + REFRESH).max(now));
        let detail = self.detail.deadline(now, shown, self.selected_row());
        [refresh, detail].into_iter().flatten().min()
    }

    /// The request for the app: the row's log or output in the main area, or a stop or reply that needs the operator's
    /// answer. `o` opens the file, `c` (or the old `x`) asks to stop/cancel, `s` (or the old `r`) asks for a run message.
    fn request_for(&mut self, key: &str) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let (id, title, running, kind) = (row.id.clone(), row.title.clone(), !row.state.finished(), row.kind);
        // A run a subagent started is not this process's: the key is taken and nothing is asked (the legend says why).
        if row.parent.is_some() && running && matches!(key, "c" | "x" | "s" | "r") {
            return true;
        }
        let request = match (key, kind) {
            ("o", _) => match row.output.clone() {
                Some(path) => ViewRequest::OpenEditView { path, line: None },
                None => return false,
            },
            ("c" | "x", Kind::Job) if running => ViewRequest::StopJob { id, title },
            ("c" | "x", Kind::Run) if running => ViewRequest::StopRun { id, title },
            ("s" | "r", Kind::Run) if running => ViewRequest::ReplyRun { id, title },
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
            let order = self.visible_indices();
            self.selected_index(&order) == 0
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
        self.select_row_id(None);
        self.offset = 0;
        true
    }

    fn clear_filter(&mut self) {
        self.filter.clear();
        self.filtering = false;
        self.select_row_id(None);
        self.offset = 0;
    }

    /// The row (line `y` of `list`) a click lands on, if any.
    fn row_at(&self, list: Rect, y: u16) -> Option<String> {
        let line = usize::from(y.checked_sub(list.y)? / ROW_HEIGHT);
        // The legend and the spare lines under the rows hold none.
        let index = self.offset + Some(line).filter(|line| *line < self.capacity)?;
        self.visible().get(index).map(|r| r.id.clone())
    }

    /// The last row's text at `width` columns: the filter line while it takes keys or a filter is set, else the keys.
    fn legend(&self, width: usize) -> String {
        if self.filtering {
            format!("filter: {}▏ · enter keep · esc clear", self.filter)
        } else if !self.filter.is_empty() {
            format!("filter: {} · / change · esc clear", self.filter)
        } else {
            self.key_legend(width)
        }
    }

    /// The keys that act on the selected row, as many whole ones as fit `width`: the least needed are left out first, so
    /// no key is cut mid-word.
    fn key_legend(&self, width: usize) -> String {
        let row = self.selected_row();
        let live = row.is_some_and(|row| !row.state.finished());
        let run = row.is_some_and(|row| row.kind == Kind::Run);
        let message = if row.is_some_and(|row| row.state == State::Waiting) {
            "s reply"
        } else {
            "s steer"
        };
        let enter = if self.detail_full { "enter list" } else { "enter detail" };
        let finished = if self.show_finished { "f hide" } else { "f finished" };
        let parent = row.and_then(|row| row.parent.as_deref());
        let elsewhere = parent.map(|parent| format!("{parent} stops it"));
        let own = live && parent.is_none();
        // In the order shown; the number is how much the key is needed (the lowest goes first).
        let mut keys: Vec<(u8, &str)> = [
            (1, "↑↓", true),
            (7, enter, row.is_some()),
            (5, "o open", row.is_some()),
            (6, "c stop", own),
            (4, message, own && run),
            (6, elsewhere.as_deref().unwrap_or_default(), live && elsewhere.is_some()),
            (2, "/ filter", true),
            (3, finished, true),
        ]
        .into_iter()
        .filter_map(|(need, key, shown)| shown.then_some((need, key)))
        .collect();
        loop {
            let joined = keys.iter().map(|(_, key)| *key).collect::<Vec<_>>().join(" · ");
            let least = keys
                .iter()
                .enumerate()
                .min_by_key(|(_, (need, _))| *need)
                .map(|(i, _)| i);
            match least {
                Some(least) if joined.chars().count() > width => keys.remove(least),
                _ => return joined,
            };
        }
    }

    /// Whether a selected row is on screen (so `enter` has a detail to expand).
    fn has_selected(&self) -> bool {
        self.selected_row().is_some()
    }

    /// `enter`: expands the detail to the height under the shell or brings the split back.
    fn toggle_detail_full(&mut self) -> bool {
        if !self.has_selected() {
            return false;
        }
        self.detail_full = !self.detail_full;
        true
    }

    /// Scrolls the detail pane by `delta` lines (negative: up). Wheel or page keys stop the tail follow.
    fn scroll_detail(&mut self, delta: isize) -> bool {
        let scroll = &mut self.detail_scroll;
        let max = isize::try_from(scroll.max).unwrap_or(isize::MAX);
        let current = isize::try_from(scroll.top).unwrap_or(isize::MAX);
        let next = current.saturating_add(delta).clamp(0, max);
        let next = usize::try_from(next).unwrap_or(0);
        let changed = next != scroll.top;
        scroll.top = next;
        if delta.is_negative() {
            scroll.follow = Some(false);
        } else if next == scroll.max {
            scroll.follow = Some(true);
        }
        changed
    }

    /// The list and detail rectangles of the area under the shell (and the legend row, when there is one).
    fn rows_layout(&self, area: Rect) -> RowsLayout {
        split_rows(area, self.detail_full, self.visible_indices().len())
    }

    /// Draws the picked rows, one after the other from the top of `body`, the selected one marked.
    fn draw_rows(&self, rows: &[&Row], selected: Option<&str>, body: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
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

impl JobsView {
    fn row_key(&mut self, key: KeyEvent, plain: bool) -> bool {
        match key.code {
            KeyCode::Up => self.move_up(),
            KeyCode::Down => self.move_down(),
            KeyCode::Char('k') if plain => self.move_up(),
            KeyCode::Char('j') if plain => self.move_down(),
            KeyCode::PageUp => self.scroll_detail(-isize::try_from(self.detail_scroll.page).unwrap_or(isize::MAX)),
            KeyCode::PageDown => self.scroll_detail(isize::try_from(self.detail_scroll.page).unwrap_or(isize::MAX)),
            KeyCode::Enter if self.shell_focus == shell::ShellFocus::Selected => {
                self.focus_shell();
                true
            }
            KeyCode::Enter => self.toggle_detail_full(),
            // The rows' own keys: while the shell is the selection they act on none.
            KeyCode::Char('o' | 'c' | 'x' | 's' | 'r') if self.shell_focus == shell::ShellFocus::Selected => false,
            KeyCode::Char('o') if plain => self.request_for("o"),
            KeyCode::Char('c') if plain => self.request_for("c"),
            KeyCode::Char('x') if plain => self.request_for("x"),
            KeyCode::Char('s') if plain => self.request_for("s"),
            KeyCode::Char('r') if plain => self.request_for("r"),
            KeyCode::Char('f') if plain => self.toggle_finished(),
            KeyCode::Char('t') if plain => {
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
        let layout = self.rows_layout(area);
        self.capacity = usize::from(layout.list.height / ROW_HEIGHT);
        let order = self.visible_indices();
        let selected = self.selected_index(&order);
        if self.wheeled {
            self.offset = self.offset.min(order.len().saturating_sub(self.capacity.max(1)));
        } else {
            self.scroll_to_selection(order.len(), selected);
        }
        // The rows are drawn from `self.rows` by index, so the detail pane can borrow its own state beside them.
        let selected_row = order.get(selected).map(|&i| &self.rows[i]);
        // While the shell is the selection, no row is marked as one too.
        let marked = selected_row
            .filter(|_| self.shell_focus != shell::ShellFocus::Selected)
            .map(|row| row.id.as_str());
        let picked: Vec<&Row> = order
            .iter()
            .skip(self.offset)
            .take(self.capacity)
            .map(|&i| &self.rows[i])
            .collect();
        let empty = if self.rows.is_empty() {
            Some(EMPTY)
        } else if order.is_empty() {
            Some(if self.filter.is_empty() { ALL_FINISHED } else { NO_MATCH })
        } else {
            None
        };
        if let Some(empty) = empty {
            let line = Line::styled(empty, cx.theme.fg(Token::Dim));
            buf.set_line(
                layout.list.x,
                layout.list.y,
                &text::truncate(&line, usize::from(layout.list.width), "…"),
                layout.list.width,
            );
        }
        self.draw_rows(&picked, marked, layout.list, buf, cx);
        if let (Some(rect), Some(row)) = (layout.detail, selected_row) {
            let pane = DetailPane {
                row,
                rect,
                full: self.detail_full,
                elapsed_ms: row
                    .ended_ms
                    .unwrap_or_else(|| self.clock.unix_at(cx.now))
                    .saturating_sub(row.started_ms),
                stale: Self::stale(row, cx.now),
            };
            draw_detail(&mut self.detail_scroll, &mut self.detail, &pane, buf, cx);
        }
        if let Some(legend) = layout.legend {
            super::foot(
                legend,
                buf,
                cx.theme,
                &[self.legend(usize::from(legend.width)).as_str()],
            );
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
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT));
        self.row_key(key, plain)
    }

    fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        if let Some(used) = self.shell_mouse(ev, area, wheel) {
            return used;
        }
        let (_, area) = shell::split(area, self.split_pct);
        let layout = self.rows_layout(area);
        let in_detail = layout
            .detail
            .is_some_and(|rect| ev.row >= rect.y && ev.row < rect.bottom());
        match ev.kind {
            MouseEventKind::ScrollUp if in_detail => {
                self.scroll_detail(-isize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown if in_detail => {
                self.scroll_detail(isize::from(wheel.rows));
                true
            }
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
                // A click on a row gives the keys to the list, not to the shell; a click in the detail leaves the
                // selection alone and still gives the keys to the tab.
                self.shell_focus = shell::ShellFocus::Rows;
                if in_detail {
                    return true;
                }
                match self.row_at(layout.list, ev.row) {
                    Some(id) => {
                        self.select_row_id(Some(id));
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

    fn on_paste(&mut self, pasted: &str) -> bool {
        if self.filtering {
            self.filter.push_str(&text::one_line(pasted));
            self.selected = None;
            self.offset = 0;
            return true;
        }
        self.shell_paste(pasted)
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

/// The detail pane's scroll position: the first line shown below the pinned ones, whether it follows the end (a job's
/// live log tail; `None` while the operator has not scrolled: it does when the command is pinned above it), what the
/// last draw allowed, a page step for `pgup`/`pgdn`, and the row the position belongs to (another row starts at its top).
struct DetailScroll {
    top: usize,
    follow: Option<bool>,
    max: usize,
    page: usize,
    row: Option<String>,
}

impl Default for DetailScroll {
    fn default() -> Self {
        Self {
            top: 0,
            follow: None,
            max: 0,
            page: 4,
            row: None,
        }
    }
}

/// The selected row's detail as a draw lays it out: the row, its rectangle, whether it is full height, and its age.
struct DetailPane<'a> {
    row: &'a Row,
    rect: Rect,
    full: bool,
    elapsed_ms: u64,
    stale: bool,
}

/// The keys of the job and run rows (see [`SideView::key_help`]).
const ROWS_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "↑↓ j k",
        action: "move",
    },
    KeyHelp {
        key: "enter",
        action: "full detail",
    },
    KeyHelp {
        key: "o",
        action: "open log/output",
    },
    KeyHelp {
        key: "c",
        action: "cancel (confirm)",
    },
    KeyHelp {
        key: "s",
        action: "steer/reply",
    },
    KeyHelp {
        key: "/",
        action: "filter",
    },
    KeyHelp {
        key: "f",
        action: "finished",
    },
    KeyHelp {
        key: "t",
        action: "order",
    },
    KeyHelp {
        key: "pgup pgdn",
        action: "scroll detail",
    },
];

/// The list, detail and legend rectangles of the area under the shell.
struct RowsLayout {
    list: Rect,
    detail: Option<Rect>,
    legend: Option<Rect>,
}

/// Splits the area under the shell into the list and the selected row's detail pane. The list takes the rows it shows
/// (`rows` of them) and the detail all the rest, as long as the detail keeps its minimum; when the rows leave the detail no room, the list takes them all and the detail waits for `enter`. The detail alone at full
/// height while `full`. The legend stays on the last row when there is room.
fn split_rows(area: Rect, full: bool, rows: usize) -> RowsLayout {
    let legend = (area.height >= LEGEND_MIN_HEIGHT).then(|| Rect {
        y: area.bottom().saturating_sub(1),
        height: 1,
        ..area
    });
    let height = area.height.saturating_sub(u16::from(legend.is_some()));
    let content = Rect { height, ..area };
    let list_only = RowsLayout {
        list: content,
        detail: None,
        legend,
    };
    if rows == 0 || height == 0 {
        return list_only;
    }
    if full {
        return RowsLayout {
            list: Rect { height: 0, ..content },
            detail: Some(content),
            legend,
        };
    }
    let max_list = (height.saturating_sub(DETAIL_MIN_HEIGHT) / ROW_HEIGHT).saturating_mul(ROW_HEIGHT);
    let needed = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_mul(ROW_HEIGHT)
        .min(height);
    if needed > max_list {
        return list_only;
    }
    let list_h = needed;
    let list = Rect {
        height: list_h,
        ..content
    };
    let detail = Rect {
        y: content.y + list_h,
        height: height - list_h,
        ..content
    };
    RowsLayout {
        list,
        detail: Some(detail),
        legend,
    }
}

/// Draws the detail pane of `pane` into its rectangle: the top lines (the state) and the wrapped body, from the scroll
/// position. A job's state and command stay at the top and its log tail is followed under them; when the pane has no
/// room for that (a command longer than the pane), it scrolls whole, from its top. A run starts at its top.
fn draw_detail(
    scroll: &mut DetailScroll,
    watch: &mut detail::Watch,
    pane: &DetailPane<'_>,
    buf: &mut Buffer,
    cx: &RenderCtx<'_>,
) {
    let mut content = pane.rect;
    if !pane.full {
        if pane.rect.height < 2 || pane.rect.width == 0 {
            return;
        }
        let rule = Line::styled(detail_rule(pane.rect.width), cx.theme.fg(Token::Dim));
        buf.set_line(
            pane.rect.x,
            pane.rect.y,
            &text::truncate(&rule, usize::from(pane.rect.width), ""),
            pane.rect.width,
        );
        content.y += 1;
        content.height -= 1;
    }
    let row = pane.row;
    if scroll.row.as_deref() != Some(row.id.as_str()) {
        scroll.row = Some(row.id.clone());
        scroll.top = 0;
        scroll.follow = None;
    }
    let width = usize::from(content.width);
    let head = detail::head_lines(row, watch.error(row), pane.elapsed_ms, pane.stale, width, cx.theme);
    let (body, body_pinned) = watch.body(row, width, cx.theme);
    let view_h = usize::from(content.height);
    let all: Vec<&Line<'static>> = head.iter().chain(body.iter()).collect();
    // Pinned only while some lines are left under it to read the log in.
    let pinned = Some(head.len() + body_pinned)
        .filter(|&lines| body_pinned > 0 && lines + PINNED_LOG_LINES <= view_h)
        .unwrap_or(0);
    let (top_lines, rest) = all.split_at(pinned.min(all.len()));
    let rest_h = view_h.saturating_sub(top_lines.len());
    let max = rest.len().saturating_sub(rest_h);
    let follow = scroll.follow.unwrap_or(pinned > 0);
    scroll.top = if follow { max } else { scroll.top.min(max) };
    scroll.max = max;
    scroll.page = rest_h.saturating_sub(1).max(1);
    // The last line says so when lines are left under the pane, so that a cut-off section does not look empty. A page
    // down overlaps by one line, so the line it hides is read on the next one.
    let more = (scroll.top < max && view_h > 1).then(|| Line::styled("↓ more · pgdn", cx.theme.fg(Token::Dim)));
    let shown = view_h.saturating_sub(usize::from(more.is_some()));
    let lines = top_lines
        .iter()
        .chain(rest.iter().skip(scroll.top))
        .copied()
        .take(shown)
        .chain(more.as_ref());
    for (y, line) in (content.y..content.bottom()).zip(lines) {
        buf.set_line(content.x, y, line, content.width);
    }
}

/// The rule above the detail pane in split mode, with its label.
fn detail_rule(width: u16) -> String {
    let label = "─ detail ";
    let mut rule = label.to_owned();
    let used = label.chars().count();
    rule.push_str(&"─".repeat(usize::from(width).saturating_sub(used)));
    rule
}

/// The row of a run the tab has not listed yet.
fn run_row(node: &RunNode, now: Instant) -> Row {
    let extra = RunExtra::of(node);
    Row {
        id: node.id.clone(),
        kind: Kind::Run,
        title: one_line(&crate::panel::label::task_label(node)),
        command: String::new(),
        who: run_who(node),
        agent: extra.agent,
        model: extra.model,
        thinking: extra.thinking,
        budget: extra.budget,
        question: extra.question,
        state: State::of_run(node.status),
        started_ms: node.started_ms,
        ended_ms: node.ended_ms,
        output: Some(node.output.clone()),
        last: one_line(&node.activity),
        last_seen: now,
        counts: (node.turns, node.tool_calls),
        pid: node.pid,
        exit_code: None,
        parent: node.parent.clone(),
    }
}

/// Brings a run's row up to date with its node. The state the run ended in, when it ended just now; the row's last-seen
/// time moves when its activity, its counts or its state did.
fn update_run(row: &mut Row, node: &RunNode, now: Instant) -> Option<State> {
    let state = State::of_run(node.status);
    let counts = (node.turns, node.tool_calls);
    let activity = one_line(&node.activity);
    let extra = RunExtra::of(node);
    let ended = !row.state.finished() && state.finished();
    if row.last != activity || row.counts != counts || row.state != state {
        row.last_seen = now;
    }
    row.title = one_line(&crate::panel::label::task_label(node));
    row.who = run_who(node);
    row.agent = extra.agent;
    row.model = extra.model;
    row.thinking = extra.thinking;
    row.budget = extra.budget;
    row.question = extra.question;
    row.state = state;
    row.started_ms = node.started_ms;
    row.ended_ms = node.ended_ms;
    row.output = Some(node.output.clone());
    row.pid = node.pid;
    row.last = activity;
    row.counts = counts;
    ended.then_some(state)
}

/// The run fields the detail pane shows beside the row's one-line title and who.
struct RunExtra {
    agent: String,
    model: String,
    thinking: String,
    budget: String,
    question: String,
}

impl RunExtra {
    fn of(node: &RunNode) -> Self {
        Self {
            agent: crate::panel::label::short_agent(&node.agent).to_owned(),
            model: node.model.clone().unwrap_or_default(),
            thinking: node
                .thinking
                .map(|level| format!("{level:?}").to_lowercase())
                .unwrap_or_default(),
            budget: budget_text(node),
            question: node.question.clone().unwrap_or_default(),
        }
    }
}

/// A run's spend against its cap: each limited axis as `tokens used/max`, `cost $used/$max` and `turns used/max`;
/// without an allocation, its spend and `no cap`.
fn budget_text(node: &RunNode) -> String {
    let tokens = node.spent_tokens();
    let cost = node.spent_cost();
    if let Some(allocation) = node.allocation {
        let mut parts = Vec::new();
        if let Some(max) = allocation.max_tokens {
            parts.push(format!("tokens {}/{}", token_label(tokens), token_label(max)));
        }
        if let Some(max) = allocation.max_cost_usd {
            parts.push(format!("cost ${cost:.2}/${max:.2}"));
        }
        if let Some(max) = allocation.max_turns {
            parts.push(format!("turns {}/{max}", node.turns));
        }
        if !parts.is_empty() {
            return parts.join(" · ");
        }
    }
    format!("{} tokens · ${cost:.2} · no cap", token_label(tokens))
}

/// A token count with zero spelled out (the shared `fmt_tokens` leaves zero blank).
fn token_label(tokens: u64) -> String {
    if tokens == 0 {
        "0".to_owned()
    } else {
        crate::panel::fmt_tokens(tokens)
    }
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
fn one_line(line: &str) -> String {
    let first = line.lines().next().unwrap_or_default();
    // A coloured line loses its escape sequences whole, not only their escape byte.
    let plain: String = text::ansi_line(first)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    plain
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A command as kept for its job: at most [`COMMAND_BYTES`], cut on a character boundary, with the cut said.
fn capped_command(command: &str) -> String {
    if command.len() <= COMMAND_BYTES {
        return command.to_owned();
    }
    let end = (0..=COMMAND_BYTES)
        .rev()
        .find(|&i| command.is_char_boundary(i))
        .unwrap_or(0);
    let kept = command.get(..end).unwrap_or_default();
    format!("{kept}\n… (command cut at 64 KiB)")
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

#[cfg(test)]
#[path = "jobs/pane_tests.rs"]
mod pane_tests;
