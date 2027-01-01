//! The Agents view of the side panel: the subagent run tree of [`RunPanel`] as the view's body.
//!
//! The header row belongs to the [`SidePanel`](super::SidePanel): it shows `Agents` and the meta (`2/3 running`). The
//! body is [`RunPanel::render_body`]: the tree, full height, the runs that have not finished on top and the finished ones
//! below a `── finished ──` separator. The icon carries a count badge while runs are running.
//!
//! Keys, when the panel is focused: `↑`/`↓` select the previous/next visible row, `Enter` opens the selected run's
//! transcript in the main area (as a tab, see [`ViewRequest::OpenRun`]), `Space` collapses or expands it. Mouse: a click
//! selects a row and opens its run, a click on a toggle collapses it, the wheel scrolls the tree (see
//! [`RunPanel::handle_mouse`]).

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_subagents::RunNode;

use super::{Badge, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::label::task_label;
use crate::panel::wheel::Wheel;
use crate::panel::{Design, RunPanel};
use crate::prompt_frame::icons::IconMode;

/// The tab's key legend, on its last row while the column has the keys: what the Agents tab answers, in the panel's one
/// convention (see [`super::foot_row`]). The panel's own foot is the other half (how to leave the column).
const HINT: &str = "↑↓ move · enter open · space fold";
/// Shortest body that keeps a tree row above the legend.
const LEGEND_MIN_HEIGHT: u16 = 3;

/// The Agents tab. The run panel is public so the app can read it (for instance its [`RunPanel::selected`]).
pub struct AgentsView {
    /// The run tree and its state.
    pub runs: RunPanel,
    /// `o` was pressed: the run to open in the main area, until the app takes it.
    request: Option<ViewRequest>,
}

impl AgentsView {
    /// An empty view, drawn with the rail's body.
    #[must_use]
    pub fn new() -> Self {
        Self {
            runs: RunPanel::new(Design::Rail),
            request: None,
        }
    }

    /// Takes a new snapshot of the runs at `now` (see [`RunPanel::set_runs`]).
    pub fn set_runs(&mut self, runs: &[RunNode], now: Instant) {
        self.runs.set_runs(runs, now);
    }

    /// The glyph set of the tree's role and state marks (see [`RunPanel::set_icon_mode`]).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.runs.set_icon_mode(mode);
    }

    /// Advances the view to `now` while the column draws it (`shown`). A hidden view keeps its runs and its state; the
    /// spinner and the elapsed times are brought up to date when it is shown again. True when the screen must be drawn.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        shown && self.runs.tick(now)
    }

    /// When the view next changes by itself while it is shown (see [`RunPanel::next_deadline`]). `None` while it is
    /// hidden, since nothing of it is drawn then.
    #[must_use]
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        if shown { self.runs.next_deadline(now) } else { None }
    }

    /// True when there are no runs at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
}

impl AgentsView {
    /// Asks the app to open run `id` in the main area, as a tab of its own. False when no such run is in the tree.
    fn open(&mut self, id: String) -> bool {
        let Some(label) = self.runs.node(&id).map(task_label) else {
            return false;
        };
        self.request = Some(ViewRequest::OpenRun { id, label });
        true
    }

    /// `Enter` and `o`: opens the selected run. False when nothing is selected.
    fn open_selected(&mut self) -> bool {
        let Some(id) = self.runs.selected().map(str::to_owned) else {
            return false;
        };
        self.open(id)
    }
}

impl Default for AgentsView {
    fn default() -> Self {
        Self::new()
    }
}

impl SideView for AgentsView {
    fn id(&self) -> &'static str {
        "agents"
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "SideView::title is &str for views with dynamic titles"
    )]
    fn title(&self) -> &str {
        "Agents"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Agents
    }

    fn meta(&self) -> String {
        self.runs.meta()
    }

    fn badge(&self) -> Badge {
        match self.runs.running_count() {
            0 => Badge::None,
            n => Badge::Count(u32::try_from(n).unwrap_or(u32::MAX)),
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        // The last row is the tab's own key legend (the panel's foot says how to leave the column, not what the tab
        // answers): the tree gets the rows above it. A column too short for both keeps the tree.
        let legend = area.height >= LEGEND_MIN_HEIGHT;
        let body = Rect {
            height: area.height.saturating_sub(u16::from(legend)),
            ..area
        };
        self.runs.render_body(body, buf, cx.theme);
        if legend {
            let legend = Rect {
                y: area.bottom().saturating_sub(1),
                height: 1,
                ..area
            };
            super::foot(legend, buf, cx.theme, &[HINT]);
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        // `j`/`k` are plain letters: a Ctrl or Alt chord is not the panel's.
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // A key the tab names stays the tab's also where it does nothing (`k` on the first row, Enter with no runs): a
        // refused one is typed into the prompt, and Enter sends it.
        match key.code {
            KeyCode::Up => _ = self.runs.select_row_by(-1),
            KeyCode::Down => _ = self.runs.select_row_by(1),
            KeyCode::Char('k') if plain => _ = self.runs.select_row_by(-1),
            KeyCode::Char('j') if plain => _ = self.runs.select_row_by(1),
            KeyCode::Enter => _ = self.open_selected(),
            KeyCode::Char(' ') => _ = self.runs.toggle_selected(),
            // `o`: the same as Enter, for the operator who learned it first.
            KeyCode::Char('o') if plain => _ = self.open_selected(),
            _ => return false,
        }
        true
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        let changed = self.runs.handle_mouse(ev, wheel);
        match self.runs.take_clicked() {
            Some(id) => self.open(id),
            None => changed,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_subagents::{RunNode, RunStatus};

    use super::*;
    use crate::panel::side::{MouseOutcome, SidePanel};
    use crate::theme::Theme;
    use spidair_budget::Limits;

    fn node(id: &str, agent: &str, status: RunStatus, depth: u32, children: Vec<RunNode>) -> RunNode {
        RunNode {
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            pid: None,
            id: id.to_owned(),
            parent: None,
            agent: agent.to_owned(),
            model: None,
            thinking: None,
            task: format!("task of {id}"),
            status,
            depth,
            cwd: PathBuf::from("/tmp"),
            worktree: None,
            output: PathBuf::from("/tmp/out"),
            started_ms: 1_000,
            ended_ms: None,
            turns: 1,
            tool_calls: 0,
            tokens: 0,
            cache_read: 0,
            activity: format!("doing {id}"),
            question: None,
            children,
        }
    }

    #[test]
    fn a_run_row_shows_its_spend_against_its_allocation_and_a_new_snapshot_moves_it() {
        let mut runs = three();
        runs[0].allocation = Some(Limits {
            max_tokens: Some(5_000),
            ..Limits::NONE
        });
        runs[0].tokens = 1_200;
        runs[0].subtree_tokens = 1_800;
        let mut p = panel_with(&runs);
        assert!(joined(&screen(&mut p, 80, 12)).contains("3.0k/5.0k"));
        runs[0].subtree_tokens = 3_800;
        view(&mut p).set_runs(&runs, Instant::now());
        let after = joined(&screen(&mut p, 80, 12));
        assert!(after.contains("5.0k/5.0k"), "{after}");
    }

    /// Two running (one a worker under `run-a`), one done: meta `2/3 running`.
    fn three() -> Vec<RunNode> {
        vec![
            node(
                "run-a",
                "explore",
                RunStatus::Running,
                0,
                vec![node("run-b", "review", RunStatus::Running, 1, Vec::new())],
            ),
            node("run-c", "build", RunStatus::Done, 0, Vec::new()),
        ]
    }

    /// A focused panel holding the agents view with `runs`. The clock is pinned: the runs started at `1_000` ms and it
    /// is `61_000` ms now, so every elapsed time reads one minute.
    fn panel_with(runs: &[RunNode]) -> SidePanel {
        let mut view = AgentsView::new();
        let now = Instant::now();
        view.runs.set_clock(now, 61_000);
        view.set_runs(runs, now);
        let mut panel = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], true);
        panel.set_focused(true);
        panel
    }

    fn view(p: &mut SidePanel) -> &mut AgentsView {
        p.view_mut::<AgentsView>().expect("the agents view")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Renders the panel over a `width`x`height` screen (the panel takes all of it) and returns the text rows.
    fn screen(p: &mut SidePanel, width: u16, height: u16) -> Vec<String> {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        p.render(area, &mut buf, &Theme::default(), Instant::now());
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn joined(rows: &[String]) -> String {
        rows.join("\n")
    }

    #[test]
    fn header_says_agents_with_meta_and_never_manager() {
        for width in [36, 60] {
            let mut p = panel_with(&three());
            let rows = screen(&mut p, width, 12);
            let text = joined(&rows);
            assert!(rows[0].contains("Agents"), "{width} cols: {}", rows[0]);
            assert!(rows[0].contains("2/3 running"), "{width} cols: {}", rows[0]);
            assert!(!text.contains("Manager"), "{width} cols:\n{text}");
        }
    }

    #[test]
    fn body_lists_the_run_tree_at_both_widths() {
        for width in [36, 60] {
            // A row is named by what its run is doing, not by the agent: three distinguishable tasks.
            let mut runs = three();
            // No word of a task is an agent name, so a row named by its agent is seen.
            runs[0].task = "map the tree".into();
            runs[0].children[0].task = "read the diff".into();
            runs[1].task = "fix the parser".into();
            let mut p = panel_with(&runs);
            let text = joined(&screen(&mut p, width, 12));
            assert!(text.contains("map the tree"), "{width} cols:\n{text}");
            assert!(text.contains("read the diff"), "{width} cols:\n{text}");
            assert!(text.contains("fix the parser"), "{width} cols:\n{text}");
            assert!(!text.contains("spidair-"), "{width} cols:\n{text}");
        }
    }

    #[test]
    fn up_and_down_move_the_selection_over_visible_rows() {
        let mut p = panel_with(&three());
        // The first running worker is selected at start.
        assert_eq!(view(&mut p).runs.selected(), Some("run-b"));
        assert!(p.handle_key(key(KeyCode::Up)));
        assert_eq!(view(&mut p).runs.selected(), Some("run-a"));
        assert!(
            p.handle_key(key(KeyCode::Up)),
            "no row above the first, and the key stays the tab's"
        );
        assert_eq!(view(&mut p).runs.selected(), Some("run-a"));
        assert!(p.handle_key(key(KeyCode::Down)));
        assert!(p.handle_key(key(KeyCode::Down)));
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"));
        assert!(
            p.handle_key(key(KeyCode::Down)),
            "no row below the last, the key the tab's"
        );
    }

    #[test]
    fn up_and_down_skip_collapsed_children() {
        let mut p = panel_with(&three());
        view(&mut p).runs.select_row_by(-1);
        assert!(view(&mut p).runs.toggle_selected(), "run-a has a child: collapsible");
        assert!(p.handle_key(key(KeyCode::Down)));
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"), "run-b is hidden");
    }

    #[test]
    fn j_and_k_move_the_selection_like_the_arrows_and_clamp() {
        let mut p = panel_with(&three());
        assert_eq!(view(&mut p).runs.selected(), Some("run-b"));
        assert!(p.handle_key(key(KeyCode::Char('k'))));
        assert_eq!(view(&mut p).runs.selected(), Some("run-a"));
        assert!(
            p.handle_key(key(KeyCode::Char('k'))),
            "clamped at the first row, the key the tab's"
        );
        assert!(p.handle_key(key(KeyCode::Char('j'))));
        assert!(p.handle_key(key(KeyCode::Char('j'))));
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"));
        assert!(p.handle_key(key(KeyCode::Char('j'))), "clamped at the last row");
        let ctrl_j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
        assert!(!p.handle_key(ctrl_j), "a Ctrl chord is not a move");
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"));
    }

    #[test]
    fn keys_go_to_the_view_only_while_the_panel_is_focused() {
        let mut p = panel_with(&three());
        p.set_focused(false);
        assert!(!p.handle_key(key(KeyCode::PageUp)), "unfocused: the app keeps the key");
        assert!(!p.handle_key(key(KeyCode::Char('j'))));
        assert_eq!(view(&mut p).runs.selected(), Some("run-b"));
    }

    #[test]
    fn drag_over_the_body_is_not_used_so_text_can_be_selected() {
        let mut p = panel_with(&three());
        screen(&mut p, 60, 12);
        let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 5, 2);
        assert_eq!(p.handle_mouse(drag), MouseOutcome::Ignored);
        assert_eq!(view(&mut p).runs.selected(), Some("run-b"), "a drag selects nothing");
    }

    /// The first frame of a session: the empty tab says what puts a run there, the whole sentence at every width.
    #[test]
    fn empty_state_names_what_puts_a_run_there_at_both_widths() {
        for width in [36, 60] {
            let mut p = panel_with(&[]);
            let text = joined(&screen(&mut p, width, 12));
            assert!(text.contains("no subagents yet"), "{width} cols:\n{text}");
            assert!(text.contains("the work"), "to its last word, {width} cols:\n{text}");
        }
        let mut p = panel_with(&[]);
        insta::assert_snapshot!("agents_empty_60", joined(&screen(&mut p, 60, 8)));
        let mut p = panel_with(&[]);
        insta::assert_snapshot!("agents_empty_36", joined(&screen(&mut p, 36, 8)));
    }

    #[test]
    fn snapshot_header_and_body_at_36_columns() {
        let mut p = panel_with(&three());
        insta::assert_snapshot!("agents_36", joined(&screen(&mut p, 36, 14)));
    }

    #[test]
    fn snapshot_header_and_body_at_60_columns() {
        let mut p = panel_with(&three());
        insta::assert_snapshot!("agents_60", joined(&screen(&mut p, 60, 14)));
    }

    #[test]
    fn enter_and_space_toggle_collapse_of_the_selected_run() {
        let mut p = panel_with(&three());
        view(&mut p).runs.select_row_by(-1);
        let before = joined(&screen(&mut p, 60, 12));
        assert!(p.handle_key(key(KeyCode::Char(' '))));
        let collapsed = joined(&screen(&mut p, 60, 12));
        assert_ne!(before, collapsed, "the tree shrinks when run-a collapses");
        assert!(
            collapsed.contains("+1"),
            "collapsed run shows its hidden child count:\n{collapsed}"
        );
        assert!(p.handle_key(key(KeyCode::Char(' '))));
        assert_eq!(joined(&screen(&mut p, 60, 12)), before, "space expands it again");
    }

    #[test]
    fn enter_opens_the_selected_run_and_space_does_not() {
        let mut p = panel_with(&three());
        view(&mut p).runs.select_row_by(1);
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"));
        assert!(p.handle_key(key(KeyCode::Enter)), "enter opens the run");
        let request = view(&mut p).take_request();
        assert_eq!(
            request,
            Some(ViewRequest::OpenRun {
                id: "run-c".into(),
                label: "task of run-c".into(),
            })
        );
        assert!(
            p.handle_key(key(KeyCode::Char(' '))),
            "a leaf has nothing to fold, the key the tab's"
        );
    }

    #[test]
    fn the_legend_names_enter_open_and_space_fold_and_no_log_keys() {
        let mut p = panel_with(&three());
        let text = joined(&screen(&mut p, 60, 12));
        assert!(text.contains("enter open"), "{text}");
        assert!(text.contains("space fold"), "{text}");
        assert!(!text.contains("pgup") && !text.contains("log"), "{text}");
    }

    #[test]
    fn the_body_is_the_tree_alone_with_no_activity_section() {
        let mut runs = three();
        runs[0].activity = "reading src/panel.rs".into();
        let mut p = panel_with(&runs);
        let text = joined(&screen(&mut p, 60, 14));
        assert!(!text.contains("reading src/panel.rs"), "no activity log:\n{text}");
        assert!(!text.contains("doing run-"), "nor the selected run's activity:\n{text}");
        assert!(!text.contains("click a run"), "{text}");
    }

    #[test]
    fn running_runs_sit_above_a_separator_and_finished_ones_below_it_most_recent_first() {
        let mut runs = three();
        // run-c finished at 9 s; run-d failed at 5 s: the newer one is listed first.
        runs[1].ended_ms = Some(9_000);
        runs.push(node("run-d", "review", RunStatus::Failed, 0, Vec::new()));
        runs[2].ended_ms = Some(5_000);
        let mut p = panel_with(&runs);
        let rows = screen(&mut p, 60, 12);
        let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).expect(needle);
        let rule = at("finished");
        assert!(
            at("task of run-a") < at("task of run-b"),
            "the running child under its lead"
        );
        assert!(at("task of run-b") < rule, "the separator comes after the running runs");
        assert!(rule < at("task of run-c"), "finished runs are below the line");
        assert!(at("task of run-c") < at("task of run-d"), "most recent first");
    }

    #[test]
    fn a_run_that_finishes_moves_below_the_separator() {
        let mut runs = three();
        runs[1].status = RunStatus::Running;
        runs[1].ended_ms = None;
        let mut p = panel_with(&runs);
        let before = joined(&screen(&mut p, 60, 12));
        assert!(!before.contains("finished"), "nothing finished yet:\n{before}");
        assert!(
            before.lines().nth(4).is_some_and(|r| r.contains("task of run-c")),
            "{before}"
        );
        runs[1].status = RunStatus::Done;
        runs[1].ended_ms = Some(20_000);
        view(&mut p).set_runs(&runs, Instant::now());
        let after = joined(&screen(&mut p, 60, 12));
        let rows: Vec<&str> = after.lines().collect();
        assert!(
            rows[4].contains("finished"),
            "the separator now sits under the running run:\n{after}"
        );
        assert!(rows[5].contains("task of run-c"), "{after}");
    }

    #[test]
    fn the_separator_is_a_rule_across_the_width_and_absent_without_finished_runs() {
        let mut p = panel_with(&three());
        let rows = screen(&mut p, 36, 14);
        let rule = rows.iter().find(|r| r.contains("finished")).expect("separator");
        assert!(rule.contains("── finished ───"), "{rule:?}");
        let running = vec![node("run-a", "explore", RunStatus::Running, 0, Vec::new())];
        let mut p = panel_with(&running);
        assert!(!joined(&screen(&mut p, 36, 8)).contains("finished"));
    }

    #[test]
    fn click_on_a_row_selects_it_and_opens_its_run() {
        let mut p = panel_with(&three());
        // The header is row 0 and its rule row 1; the tree's lines are run-a (2), run-b (3), the separator (4) and
        // run-c (5), the first finished run.
        screen(&mut p, 60, 12);
        let outcome = p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 40, 5));
        assert_eq!(outcome, MouseOutcome::Consumed);
        assert_eq!(view(&mut p).runs.selected(), Some("run-c"));
        assert_eq!(
            view(&mut p).take_request(),
            Some(ViewRequest::OpenRun {
                id: "run-c".into(),
                label: "task of run-c".into(),
            })
        );
    }

    #[test]
    fn click_on_the_toggle_collapses_the_run() {
        let mut p = panel_with(&three());
        screen(&mut p, 60, 12);
        // run-a is the first row (screen row 2, under the header rule); its toggle is after the guide and icon.
        let row = joined(&screen(&mut p, 60, 12))
            .lines()
            .nth(2)
            .unwrap_or_default()
            .to_owned();
        let col = u16::try_from(
            row.find('▾')
                .map_or(0, |b| crate::text::slice_or_empty(&row, ..b).chars().count()),
        )
        .unwrap_or(0);
        assert_eq!(
            p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 2)),
            MouseOutcome::Consumed
        );
        let text = joined(&screen(&mut p, 60, 12));
        assert!(text.contains("+1"), "toggle collapsed run-a:\n{text}");
    }

    #[test]
    fn badge_counts_running_runs_and_is_none_without_any() {
        let p = panel_with(&three());
        let v = p.view::<AgentsView>().expect("view");
        assert_eq!(SideView::badge(v), Badge::Count(2));
        let done = vec![node("run-z", "build", RunStatus::Done, 0, Vec::new())];
        let p = panel_with(&done);
        let v = p.view::<AgentsView>().expect("view");
        assert_eq!(SideView::badge(v), Badge::None);
        let empty = panel_with(&[]);
        assert!(empty.view::<AgentsView>().expect("view").is_empty());
    }

    #[test]
    fn tick_and_deadline_follow_the_running_runs() {
        let mut view = AgentsView::new();
        let now = Instant::now();
        view.set_runs(&three(), now);
        assert!(view.next_deadline(now, true).is_some(), "running runs tick");
        let done = vec![node("run-z", "build", RunStatus::Done, 0, Vec::new())];
        view.set_runs(&done, now + Duration::from_secs(1));
        assert!(!view.is_empty());
        // The first tick ends the new row's fade; after that nothing moves.
        let _ = view.tick(now + Duration::from_secs(2), true);
        assert!(!view.tick(now + Duration::from_secs(3), true), "no run is running");
        assert_eq!(view.next_deadline(now + Duration::from_secs(3), true), None);
    }

    /// A key the tab names is the tab's also where it has nothing to do: refused, it would be typed into the prompt.
    #[test]
    fn a_key_of_the_tab_that_moves_nothing_is_still_the_tabs() {
        let mut view = AgentsView::new();
        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Char('k'),
            KeyCode::Char('j'),
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Char('o'),
        ] {
            assert!(view.on_key(KeyEvent::new(code, KeyModifiers::NONE)), "{code:?}");
        }
        assert!(!view.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
        for chord in ['j', 'k', 'o'] {
            assert!(
                !view.on_key(KeyEvent::new(KeyCode::Char(chord), KeyModifiers::CONTROL)),
                "{chord}"
            );
        }
    }
}
