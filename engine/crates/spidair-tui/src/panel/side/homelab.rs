//! The Homelab view of the side panel: the homelab's health as Prometheus reports it, one refresh every 30 s from the
//! `spidair-homelab` feed (which runs off the UI thread).
//!
//! The body is four sections under a summary line: nodes (cpu, memory and disk as numbers; an off node is `off`, a node
//! with no node-exporter says `no exporter`, a value its exporter gave no sample for is `–`), unhealthy pods (a failed `CronJob` pod is dimmed and only the newest of each
//! `CronJob` from the last day is listed), firing alerts grouped by name, and the GPUs. A Prometheus that does not answer
//! shows "Prometheus unreachable" with the reason, and the last line keeps the keys.
//!
//! Keys, when the panel is focused: `↑`/`↓` (or `j`/`k`) move between the unhealthy pods and the alerts (nodes and GPUs are not selectable); `enter` opens or
//! closes the selected row's details under it; `r` refreshes now; `o` opens Grafana in the browser (the app opens it).
//! The mouse does the same: a click on the selected row opens or closes its details, a click on another row selects it
//! and opens its details. The selected row has the selection background across the column.
//! The tab has no `alt+N` key: the tenth tab is reached with its strip icon or the wheel over the header.

use std::any::Any;
use std::io;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use spidair_homelab::{
    AlertGroup, Feed, Gpu, HomelabSettings, Node, NodeState, PodIssue, PromError, Snapshot, Status, Usage,
};
use spidair_subagents::swarm_status::format_age;
use unicode_width::UnicodeWidthStr;

use super::{Badge, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::text;
use crate::theme::{Theme, Token};

/// How often a shown view redraws by itself (the ages in it move; new data is taken on the same beat).
const REDRAW: Duration = Duration::from_secs(1);
/// How often a hidden view takes the worker's newest status, so the tab's badge follows a refresh (the worker polls
/// hidden every five minutes; see `spidair_homelab::Feed`). Redraws only when the status changed.
const HIDDEN_CHECK: Duration = Duration::from_secs(30);
/// The width from which a row says its words: the usage as `cpu  45%  mem …` and the pressure on the node's line.
const WIDE: u16 = 56;
/// The width from which a node's usage keeps its letters (`c 45% m 49% d 73%`); narrower, only the worst of the three.
const LETTERS: u16 = 33;
/// The body's line while the first refresh has not come back.
const WAITING: &str = "waiting for the first refresh from Prometheus";
/// The footer's keys.
const LEGEND: &str = "enter details · r refresh · o Grafana";
/// The unhealthy pods' section when none is.
const NO_PODS: &str = "no unhealthy pods";
/// The alerts' section when none fire.
const NO_ALERTS: &str = "nothing firing";
/// The body's second line when the `homelab` settings name no Prometheus URL.
const NOT_CONFIGURED_HINT: &str = "set homelab.url in settings.json; nothing is fetched until then";

/// One selectable row: a node, an unhealthy pod, an alert group or a GPU, by its index in its list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Pod(usize),
    Alert(usize),
}

/// A drawn line and the selectable item it belongs to (the section headers and the summary have none).
struct Row {
    line: Line<'static>,
    item: Option<usize>,
}

/// The Homelab tab. See the [module docs](self).
pub struct HomelabView {
    /// The refresh worker; `None` when the view is built without one (tests).
    feed: Option<Feed>,
    /// The newest status the worker sent.
    status: Option<Status>,
    /// The selected row, as its index among [`Self::items`].
    selected: usize,
    /// Whether the selected row shows its details.
    expanded: bool,
    /// The first drawn line on screen.
    offset: usize,
    /// The body's height in lines at the last render.
    capacity: usize,
    /// The item each body line of the last render belongs to (the mouse picks by it).
    drawn: Vec<Option<usize>>,
    /// The Grafana the `o` key opens.
    grafana_url: String,
    /// `o` was pressed: the request the app takes (see [`SideView::take_request`]).
    request: Option<ViewRequest>,
    /// When the view last asked for a redraw by itself.
    redrawn: Instant,
    /// Whether the worker was last told the tab is shown (it starts hidden).
    feed_shown: bool,
    /// The clock the ages are measured from; the system clock when `None` (tests pin it).
    clock: Option<SystemTime>,
}

impl HomelabView {
    /// The tab for `settings`: starts the refresh worker. Nothing is fetched until the worker runs.
    /// Without a Prometheus URL the tab starts no worker and says so.
    pub fn connect(settings: &HomelabSettings) -> io::Result<Self> {
        if !settings.is_configured() {
            let mut view = Self::new(None, &settings.grafana_url);
            view.set_status(Status::Error {
                error: PromError::NotConfigured,
                at: SystemTime::now(),
            });
            return Ok(view);
        }
        Ok(Self::new(Some(Feed::spawn(settings)?), &settings.grafana_url))
    }

    /// A tab with no worker, to be fed with [`HomelabView::set_status`].
    #[must_use]
    pub fn new(feed: Option<Feed>, grafana_url: &str) -> Self {
        Self {
            feed,
            status: None,
            selected: 0,
            expanded: false,
            offset: 0,
            capacity: 0,
            drawn: Vec::new(),
            grafana_url: grafana_url.to_owned(),
            request: None,
            redrawn: Instant::now(),
            feed_shown: false,
            clock: None,
        }
    }

    /// Replaces the status the tab shows (the worker's, or one a test makes).
    pub fn set_status(&mut self, status: Status) {
        self.status = Some(status);
    }

    /// Pins the clock the ages are measured from (tests).
    pub fn set_clock(&mut self, now: SystemTime) {
        self.clock = Some(now);
    }

    /// The newest snapshot, when the last refresh answered.
    #[must_use]
    pub fn snapshot(&self) -> Option<&Snapshot> {
        match &self.status {
            Some(Status::Ready(snapshot)) => Some(snapshot),
            _ => None,
        }
    }

    /// Takes the worker's newest status, if one came in. True when the tab changed (the app redraws): a status equal to
    /// the one shown (a refresh that found the same) changes nothing.
    pub fn poll(&mut self) -> bool {
        let Some(status) = self.feed.as_ref().and_then(Feed::latest) else {
            return false;
        };
        self.adopt(status)
    }

    /// Shows `status`; true when it differs from the one shown (a refresh that found the same changes nothing).
    fn adopt(&mut self, status: Status) -> bool {
        if self.status.as_ref() == Some(&status) {
            return false;
        }
        self.status = Some(status);
        true
    }

    /// The selectable rows, in the order the body draws them: unhealthy pods, then alert groups. Nodes and GPUs are
    /// not selectable: their row already shows everything their details would (the operator found the IP and the
    /// repeated numbers useless, 2026-12-07).
    fn items(snapshot: &Snapshot) -> Vec<Item> {
        (0..snapshot.unhealthy_pods.len())
            .map(Item::Pod)
            .chain((0..snapshot.alerts.len()).map(Item::Alert))
            .collect()
    }

    fn now(&self) -> SystemTime {
        self.clock.unwrap_or_else(SystemTime::now)
    }

    fn move_by(&mut self, steps: isize) -> bool {
        let Some(snapshot) = self.snapshot() else {
            return false;
        };
        let count = Self::items(snapshot).len();
        if count == 0 {
            return false;
        }
        let target = self.selected.saturating_add_signed(steps).min(count - 1);
        let moved = target != self.selected;
        self.selected = target;
        self.expanded = false;
        moved
    }

    fn toggle_details(&mut self) -> bool {
        if self.snapshot().is_none_or(|s| Self::items(s).is_empty()) {
            return false;
        }
        self.expanded = !self.expanded;
        true
    }

    /// The body's rows at `width`, with the selected row marked and, when it is expanded, its details under it.
    fn rows(&self, snapshot: &Snapshot, width: u16, selected: Option<Item>, theme: &Theme) -> Vec<Row> {
        let draw = Draw {
            now: self.now(),
            selected,
            expanded: self.expanded,
            items: Self::items(snapshot),
            width,
            theme,
        };
        let mut rows = Vec::new();
        draw.header(&mut rows, "NODES");
        for node in &snapshot.nodes {
            Draw::plain(&mut rows, node_lines(node, width, theme));
        }
        draw.header(
            &mut rows,
            &format!("UNHEALTHY PODS ({})", snapshot.unhealthy_pods.len()),
        );
        if snapshot.unhealthy_pods.is_empty() {
            draw.header(&mut rows, NO_PODS);
        }
        for (i, pod) in snapshot.unhealthy_pods.iter().enumerate() {
            let item = Item::Pod(i);
            let line = pod_line(pod, width, draw.marked(item), theme);
            draw.item(&mut rows, item, vec![line], &pod_detail(pod, draw.now));
        }
        draw.header(&mut rows, &format!("FIRING ALERTS ({})", firing(snapshot)));
        if snapshot.alerts.is_empty() {
            draw.header(&mut rows, NO_ALERTS);
        }
        for (i, group) in snapshot.alerts.iter().enumerate() {
            let item = Item::Alert(i);
            let line = alert_line(group, width, draw.marked(item), draw.now, theme);
            draw.item(&mut rows, item, vec![line], &alert_detail(group, draw.now));
        }
        if !snapshot.gpus.is_empty() {
            draw.header(&mut rows, "GPU");
        }
        for gpu in &snapshot.gpus {
            Draw::plain(&mut rows, vec![gpu_line(gpu, theme)]);
        }
        if let Some(pvc) = snapshot.pvcs.first() {
            rows.push(Row {
                line: Line::styled(
                    format!("PVC {:.0}% fullest of {} bound", pvc.used_pct, snapshot.pvcs.len()),
                    theme.fg(Token::Muted),
                ),
                item: None,
            });
        }
        rows
    }

    /// The summary line: nodes ready, unhealthy pods, firing alerts. Unreachable and waiting get their own words.
    fn summary(&self, width: u16, theme: &Theme) -> Line<'static> {
        let text = match &self.status {
            None => "Homelab · waiting for Prometheus".to_owned(),
            Some(Status::Error { error, .. }) => format!("Homelab · {}", error_title(error)),
            Some(Status::Ready(snapshot)) => {
                let total = snapshot.nodes.len();
                let ready = snapshot.nodes.iter().filter(|n| n.state == NodeState::Ready).count();
                let unhealthy = snapshot.unhealthy_pods.len();
                let nodes = if width >= WIDE { " nodes" } else { "" };
                format!(
                    "Homelab {ready}/{total}{nodes} · {unhealthy} unhealthy · {} firing",
                    firing(snapshot)
                )
            }
        };
        let token = match &self.status {
            Some(Status::Error { .. }) => Token::Error,
            _ => Token::Text,
        };
        Line::from(vec![Span::styled(text, theme.fg(token))])
    }

    /// The body's lines when the feed did not answer, or before it did.
    fn message(&self, width: u16, theme: &Theme) -> Vec<Row> {
        let plain = |text: &str, token: Token| Row {
            line: Line::styled(text.to_owned(), theme.fg(token)),
            item: None,
        };
        match &self.status {
            None => vec![plain(WAITING, Token::Dim)],
            Some(Status::Error {
                error: PromError::NotConfigured,
                ..
            }) => vec![
                plain(error_title(&PromError::NotConfigured), Token::Dim),
                plain(&cut(NOT_CONFIGURED_HINT, usize::from(width)), Token::Dim),
            ],
            Some(Status::Error { error, at }) => {
                let ago = self.now().duration_since(*at).unwrap_or_default();
                let (why, detail) = match error {
                    PromError::Unreachable(detail) => ("the WireGuard tunnel or the Prometheus may be down", detail),
                    PromError::Rejected(detail) => ("Prometheus answered, but not with the data the tab reads", detail),
                    PromError::NotConfigured => unreachable!("handled above"),
                };
                vec![
                    plain(error_title(error), Token::Error),
                    plain(&cut(detail, usize::from(width)), Token::Dim),
                    plain(&cut(why, usize::from(width)), Token::Dim),
                    plain(&format!("tried {} ago · r retries now", age(ago)), Token::Dim),
                ]
            }
            Some(Status::Ready(_)) => Vec::new(),
        }
    }
}

impl Default for HomelabView {
    fn default() -> Self {
        Self::new(None, "")
    }
}

impl SideView for HomelabView {
    fn id(&self) -> &'static str {
        "homelab"
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "SideView::title is &str for views with dynamic titles"
    )]
    fn title(&self) -> &str {
        "Homelab"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Homelab
    }

    fn badge(&self) -> Badge {
        match &self.status {
            Some(Status::Error { .. }) => Badge::Dot,
            Some(Status::Ready(snapshot)) => match snapshot.unhealthy_pods.len() + snapshot.alerts.len() {
                0 => Badge::None,
                count => Badge::Count(u32::try_from(count).unwrap_or(u32::MAX)),
            },
            None => Badge::None,
        }
    }

    fn loading(&self) -> bool {
        self.status.is_none()
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let legend = area.height >= 3;
        let body = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(1 + u16::from(legend)),
            ..area
        };
        self.capacity = usize::from(body.height);
        buf.set_line(
            area.x,
            area.y,
            &text::truncate(&self.summary(area.width, cx.theme), usize::from(area.width), "…"),
            area.width,
        );
        let rows = match self.snapshot() {
            Some(snapshot) => {
                let selected = Self::items(snapshot).get(self.selected).copied();
                self.rows(snapshot, area.width, selected, cx.theme)
            }
            None => self.message(area.width, cx.theme),
        };
        let selected = self.snapshot().map(|_| self.selected);
        self.offset = self.offset_for(&rows, selected);
        self.drawn = rows.iter().map(|row| row.item).collect();
        for (i, row) in rows.iter().skip(self.offset).take(self.capacity).enumerate() {
            let y = body.y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
            buf.set_line(
                body.x,
                y,
                &text::truncate(&row.line, usize::from(body.width), "…"),
                body.width,
            );
        }
        if legend {
            let foot = Rect {
                y: area.bottom().saturating_sub(1),
                height: 1,
                ..area
            };
            super::foot(foot, buf, cx.theme, &[LEGEND]);
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') if plain => self.move_by(-1),
            KeyCode::Char('j') if plain => self.move_by(1),
            KeyCode::Enter => self.toggle_details(),
            KeyCode::Char('r') if plain => {
                if let Some(feed) = &self.feed {
                    feed.refresh_now();
                }
                true
            }
            KeyCode::Char('o') if plain => {
                if !self.grafana_url.is_empty() {
                    self.request = Some(ViewRequest::OpenUrl(self.grafana_url.clone()));
                }
                true
            }
            _ => false,
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        match ev.kind {
            MouseEventKind::ScrollUp => {
                self.offset = self.offset.saturating_sub(usize::from(wheel.rows));
                true
            }
            MouseEventKind::ScrollDown => {
                self.offset = self.offset.saturating_add(usize::from(wheel.rows));
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(line) = ev.row.checked_sub(area.y.saturating_add(1)) else {
                    return false;
                };
                let index = self.offset + usize::from(line);
                let Some(item) = self.drawn.get(index).copied().flatten() else {
                    return false;
                };
                if item == self.selected {
                    self.expanded = !self.expanded;
                } else {
                    self.selected = item;
                    self.expanded = true;
                }
                true
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl HomelabView {
    /// Takes the worker's newest status and tells the worker whether the tab is `shown`. True when the screen must be
    /// drawn again: the status changed, or a shown tab's ages are a second older.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        if shown != self.feed_shown {
            self.feed_shown = shown;
            if let Some(feed) = &self.feed {
                feed.set_shown(shown);
            }
        }
        let changed = self.poll();
        let redraw = shown && now.saturating_duration_since(self.redrawn) >= REDRAW;
        if redraw {
            self.redrawn = now;
        }
        changed || redraw
    }

    /// When the tab next changes by itself: the next second while it is shown, else the next look at the worker (a
    /// hidden tab redraws only when its badge changes). `None` without a worker.
    #[must_use]
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        self.feed.as_ref()?;
        Some(if shown {
            (self.redrawn + REDRAW).max(now)
        } else {
            now + HIDDEN_CHECK
        })
    }

    /// The first line on screen that keeps item `at` (its first line) in view (`None`: the top).
    fn offset_for(&self, rows: &[Row], at: Option<usize>) -> usize {
        let Some(at) = at else {
            return 0;
        };
        let first = rows.iter().position(|row| row.item == Some(at)).unwrap_or(0);
        let capacity = self.capacity.max(1);
        let offset = if first < self.offset {
            first
        } else if first >= self.offset + capacity {
            first + 1 - capacity
        } else {
            self.offset
        };
        offset.min(rows.len().saturating_sub(capacity))
    }
}

/// What one `rows` pass needs: the clock, the selection and the expansion, the items in draw order, and the width.
struct Draw<'a> {
    now: SystemTime,
    selected: Option<Item>,
    expanded: bool,
    items: Vec<Item>,
    width: u16,
    theme: &'a Theme,
}

impl Draw<'_> {
    fn marked(&self, item: Item) -> bool {
        self.selected == Some(item)
    }

    fn header(&self, rows: &mut Vec<Row>, title: &str) {
        rows.push(Row {
            line: Line::styled(title.to_owned(), self.theme.fg(Token::Muted)),
            item: None,
        });
    }

    /// Lines that belong to no selectable item (a node, a GPU): a click on them does nothing.
    fn plain(rows: &mut Vec<Row>, lines: Vec<Line<'static>>) {
        rows.extend(lines.into_iter().map(|line| Row { line, item: None }));
    }

    /// An item's lines, then its details when it is the selected one and expanded. The selected item's rows take the
    /// selection background across the width.
    fn item(&self, rows: &mut Vec<Row>, item: Item, lines: Vec<Line<'static>>, detail: &str) {
        let index = self.items.iter().position(|i| *i == item);
        let marked = self.marked(item);
        rows.extend(lines.into_iter().map(|line| Row {
            line: if marked { self.selected_row(line) } else { line },
            item: index,
        }));
        if marked && self.expanded {
            let line = Line::from(Span::styled(format!("   {detail}"), self.theme.fg(Token::Dim)));
            rows.push(Row {
                line: self.selected_row(line),
                item: index,
            });
        }
    }

    /// A line of the selected item with the selection background, filled to the width.
    fn selected_row(&self, mut line: Line<'static>) -> Line<'static> {
        let used: usize = line.spans.iter().map(|s| s.content.width()).sum();
        let pad = usize::from(self.width).saturating_sub(used);
        if pad > 0 {
            line.spans.push(Span::raw(" ".repeat(pad)));
        }
        let bg = self.theme.bg(Token::SelectedBg);
        for span in &mut line.spans {
            span.style = span.style.patch(bg);
        }
        line
    }
}

/// The lines of one node: its cpu, memory and disk numbers on one line. An off node is one line, a node with no exporter
/// says so.
fn node_lines(node: &Node, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let lead = " ";
    let name = format!("{:<12} ", cut(&node.name, 12));
    match (node.state, node.usage) {
        (NodeState::Off, _) => vec![Line::from(vec![
            Span::styled(format!("{lead}○ "), theme.fg(Token::Dim)),
            Span::styled(format!("{name}off"), theme.fg(Token::Dim)),
        ])],
        (NodeState::NotReady, _) => vec![Line::from(vec![
            Span::styled(format!("{lead}✗ "), theme.fg(Token::Error)),
            Span::styled(format!("{name}not ready"), theme.fg(Token::Error)),
        ])],
        (NodeState::Ready, None) => no_exporter_lines(node, width, lead, &name, theme),
        (NodeState::Ready, Some(usage)) => vec![usage_line(usage, width, lead, &name, theme)],
    }
}

/// A ready node with no node-exporter: one line; narrow, the pressure conditions go on a line of their own.
fn no_exporter_lines(node: &Node, width: u16, lead: &str, name: &str, theme: &Theme) -> Vec<Line<'static>> {
    let ready = Span::styled(format!("{lead}● "), theme.fg(Token::Success));
    if width >= WIDE {
        let pressure = if node.pressure.is_empty() {
            String::new()
        } else {
            format!(" · {}", node.pressure.join(", "))
        };
        return vec![Line::from(vec![
            ready,
            Span::styled(format!("{name}ready{pressure} · no exporter"), theme.fg(Token::Muted)),
        ])];
    }
    let mut lines = vec![Line::from(vec![
        ready,
        Span::styled(format!("{name}no exporter"), theme.fg(Token::Muted)),
    ])];
    if !node.pressure.is_empty() {
        lines.push(Line::styled(
            format!("   {}", node.pressure.join(", ")),
            theme.fg(Token::Warning),
        ));
    }
    lines
}

/// A ready node's usage on its line. Wide: the words with their numbers in fixed columns (`cpu  45%  mem  49%  disk 73%`).
/// Narrower: the letters (`c 45% m 49% d 73%`). Narrower still: the worst of the three with its letter. A value the
/// exporter gave no sample for is `–`.
fn usage_line(usage: Usage, width: u16, lead: &str, name: &str, theme: &Theme) -> Line<'static> {
    let parts = [
        ("cpu", 'c', usage.cpu_pct),
        ("mem", 'm', usage.mem_pct),
        ("disk", 'd', usage.disk_pct),
    ];
    let mut spans = vec![
        Span::styled(format!("{lead}● "), theme.fg(Token::Success)),
        Span::styled(name.to_owned(), theme.fg(Token::Text)),
    ];
    if width >= WIDE {
        for (i, (label, _, pct)) in parts.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(format!("{label:<4}"), theme.fg(Token::Muted)));
            spans.push(usage_number(pct, 4, theme));
        }
    } else if width >= LETTERS {
        for (i, (_, letter, pct)) in parts.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(format!("{letter} "), theme.fg(Token::Muted)));
            spans.push(usage_number(pct, 0, theme));
        }
    } else {
        // The worst is the highest value; on a tie the earlier one (cpu before mem before disk) is shown.
        let worst = parts
            .into_iter()
            .filter_map(|(_, letter, pct)| pct.map(|p| (letter, p)))
            .reduce(|best, cur| if cur.1 > best.1 { cur } else { best });
        match worst {
            Some((letter, pct)) => {
                spans.push(Span::styled(format!("{letter} "), theme.fg(Token::Muted)));
                spans.push(usage_number(Some(pct), 0, theme));
            }
            None => spans.push(usage_number(None, 0, theme)),
        }
    }
    Line::from(spans)
}

/// A usage percent as `45%`, right-aligned in `cells` columns (0: as wide as it is), coloured by [`pct_token`]; `–` when
/// the exporter gave no sample.
fn usage_number(pct: Option<f64>, cells: usize, theme: &Theme) -> Span<'static> {
    match pct {
        Some(pct) => Span::styled(format!("{:>cells$}", format!("{pct:.0}%")), theme.fg(pct_token(pct))),
        None => Span::styled(format!("{:>cells$}", "–"), theme.fg(Token::Dim)),
    }
}

/// The unhealthy pod's line: `namespace/name` on the left, the reason and restarts on the right; a failed one is dimmed.
fn pod_line(pod: &PodIssue, width: u16, mark: bool, theme: &Theme) -> Line<'static> {
    let lead = if mark { "▌" } else { " " };
    let right = if pod.restarts_1h > 0 {
        format!("{} r{}", pod.reason, pod.restarts_1h)
    } else {
        pod.reason.clone()
    };
    let (left_token, right_token) = match pod.reason.as_str() {
        spidair_homelab::FAILED => (Token::Dim, Token::Dim),
        "Pending" => (Token::Text, Token::Warning),
        _ => (Token::Text, Token::Error),
    };
    let room = usize::from(width).saturating_sub(lead.width() + right.width() + 2);
    let left = cut(&format!("{}/{}", pod.namespace, pod.name), room);
    let gap = usize::from(width).saturating_sub(lead.width() + left.width() + right.width());
    Line::from(vec![
        Span::styled(lead.to_owned(), theme.fg(Token::Text)),
        Span::styled(left, theme.fg(left_token)),
        Span::raw(" ".repeat(gap.max(1))),
        Span::styled(right, theme.fg(right_token)),
    ])
}

/// The alert group's line: its glyph (red for critical, amber for warning, dim for info), its name and count, and how
/// long ago the earliest of them went active.
fn alert_line(group: &AlertGroup, width: u16, mark: bool, now: SystemTime, theme: &Theme) -> Line<'static> {
    let lead = if mark { "▌" } else { " " };
    let (glyph, token) = match group.severity.as_str() {
        "critical" => ("▲", Token::Error),
        "warning" => ("▲", Token::Warning),
        _ => ("●", Token::Muted),
    };
    let severity = if width >= WIDE {
        format!(" {}", group.severity)
    } else {
        String::new()
    };
    let since = group
        .since
        .and_then(|at| now.duration_since(at).ok())
        .map(age)
        .unwrap_or_default();
    let left = format!("{severity} {} ×{}", group.name, group.count);
    let room = usize::from(width).saturating_sub(lead.width() + 2 + since.width());
    let left = cut(&left, room);
    let gap = usize::from(width).saturating_sub(lead.width() + 2 + left.width() + since.width());
    Line::from(vec![
        Span::styled(format!("{lead}{glyph}"), theme.fg(token)),
        Span::styled(left, theme.fg(Token::Text)),
        Span::raw(" ".repeat(gap.max(1))),
        Span::styled(since, theme.fg(Token::Dim)),
    ])
}

/// The GPU's line: name, state, and temperature and power when the exporter answers.
fn gpu_line(gpu: &Gpu, theme: &Theme) -> Line<'static> {
    let lead = " ";
    if !gpu.up {
        return Line::from(vec![
            Span::styled(format!("{lead}○ "), theme.fg(Token::Muted)),
            Span::styled(format!("{} off", gpu.name), theme.fg(Token::Muted)),
        ]);
    }
    let mut parts = vec![gpu.name.clone(), "up".to_owned()];
    if let Some(temp) = gpu.temperature_c {
        parts.push(format!("{temp:.0}°C"));
    }
    if let Some(power) = gpu.power_w {
        parts.push(format!("{power:.0} W"));
    }
    Line::from(vec![
        Span::styled(format!("{lead}● "), theme.fg(Token::Success)),
        Span::styled(parts.join(" · "), theme.fg(Token::Text)),
    ])
}

fn pod_detail(pod: &PodIssue, now: SystemTime) -> String {
    let created = pod
        .created
        .and_then(|at| now.duration_since(at).ok())
        .map_or_else(|| "created: unknown".to_owned(), |d| format!("created {} ago", age(d)));
    let node = if pod.node.is_empty() {
        "unscheduled"
    } else {
        pod.node.as_str()
    };
    let owner = pod.owner.as_deref().map_or(String::new(), |o| format!(" · owner {o}"));
    format!("on {node}{owner} · {created} · restarts 1h {}", pod.restarts_1h)
}

fn alert_detail(group: &AlertGroup, now: SystemTime) -> String {
    let since = group
        .since
        .and_then(|at| now.duration_since(at).ok())
        .map_or_else(|| "since: unknown".to_owned(), |d| format!("active {} ago", age(d)));
    format!("{} · {} series firing · {since}", group.severity, group.count)
}

/// The firing alert series of a snapshot (the sum over its groups).
fn firing(snapshot: &Snapshot) -> usize {
    snapshot.alerts.iter().map(|group| group.count).sum()
}

/// The colour of a usage percent: red from 90, amber from 70, normal text below.
fn pct_token(pct: f64) -> Token {
    if pct >= 90.0 {
        Token::Error
    } else if pct >= 70.0 {
        Token::Warning
    } else {
        Token::Text
    }
}

/// `text` cut to `max` columns, with `…` when it was cut.
fn cut(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.to_string().width() + 1 > max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// The title of a failed refresh: the tunnel or the Prometheus did not answer, or it answered with an error.
fn error_title(error: &PromError) -> &'static str {
    match error {
        PromError::Unreachable(_) => "Prometheus unreachable",
        PromError::Rejected(_) => "Prometheus refused the query",
        PromError::NotConfigured => "Homelab not configured",
    }
}

/// A duration as the tab writes it (`3d`, `11h`, `12m`, `40s`).
fn age(d: Duration) -> String {
    format_age(u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
#[path = "homelab_tests.rs"]
pub(crate) mod tests;
