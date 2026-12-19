//! The run-tree panel: transitions, deadlines, the rail's look and its mouse handling.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::panel::{Design, RunPanel};
use spidair_tui::theme::Token;

/// Unix ms the tests' clock starts at.
const T0_MS: u64 = 1_700_000_000_000;

fn node(id: &str, agent: &str, status: RunStatus, started_s: u64, children: Vec<RunNode>) -> RunNode {
    RunNode {
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        pid: None,
        id: id.into(),
        parent: None,
        agent: agent.into(),
        model: None,
        thinking: None,
        task: format!("task of {id}: port something to the Rust TUI"),
        status,
        depth: 0,
        cwd: PathBuf::from("/w"),
        worktree: None,
        output: PathBuf::from("/w/out.md"),
        started_ms: T0_MS - started_s * 1000,
        ended_ms: status.is_final().then_some(T0_MS - 1000),
        turns: 3,
        tool_calls: 7,
        tokens: 12_345,
        cache_read: 0,
        activity: String::new(),
        question: None,
        children: children
            .into_iter()
            .map(|c| RunNode {
                cost_usd: 0.0,
                subtree_tokens: 0,
                subtree_cost_usd: 0.0,
                allocation: None,
                pid: None,
                parent: Some(id.into()),
                depth: 1,
                ..c
            })
            .collect(),
    }
}

fn panel() -> (RunPanel, Instant) {
    let t0 = Instant::now();
    let mut p = RunPanel::new(Design::Rail);
    p.set_clock(t0, T0_MS);
    (p, t0)
}

fn ms(t: Instant, ms: u64) -> Instant {
    t + Duration::from_millis(ms)
}

/// Ticks every frame from `from` to `to` ms after `t`; returns how many ticks moved the panel.
fn moves(p: &mut RunPanel, t: Instant, from: u64, to: u64) -> usize {
    (from..=to).step_by(17).filter(|&m| p.tick(ms(t, m))).count()
}

fn render(p: &mut RunPanel, w: u16, h: u16) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
    p.render(buf.area, &mut buf, &Theme::default());
    buf
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// First column of a spark row's worker strip at 44 columns: the row reads `▾ state role label` then one cell per
/// worker, the label cut to leave the strip its room.
const STRIP: u16 = 24;

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn fade_in_ends_and_idle_has_no_deadline() {
    let (mut p, t0) = panel();
    assert_eq!(p.next_deadline(t0), None, "empty panel sleeps");
    p.set_runs(&[node("a", "spidair-lead", RunStatus::Done, 5, vec![])], t0);
    assert!(p.in_transition("a"));
    assert_eq!(p.next_deadline(t0), Some(ms(t0, 100)));
    assert!(p.tick(ms(t0, 100)));
    assert!(p.tick(ms(t0, 200)));
    assert!(p.tick(ms(t0, 300)));
    assert!(!p.in_transition("a"));
    assert_eq!(p.next_deadline(ms(t0, 300)), None, "finished nodes do not move");
    assert!(!p.tick(ms(t0, 2000)));
}

#[test]
fn done_brightens_then_settles() {
    let (mut p, t0) = panel();
    p.set_runs(&[node("a", "spidair-lead", RunStatus::Running, 5, vec![])], t0);
    moves(&mut p, t0, 0, 400);
    let t1 = ms(t0, 1000);
    p.set_runs(&[node("a", "spidair-lead", RunStatus::Done, 5, vec![])], t1);
    assert!(p.in_transition("a"));
    let buf = render(&mut p, 40, 12);
    let icon = (0..40).find(|&x| buf[(x, 1)].symbol() == "·").expect("done icon");
    assert!(buf[(icon, 1)].modifier.contains(Modifier::BOLD), "bright first");
    assert_eq!(moves(&mut p, t1, 17, 1000), 2, "two steps: brighten, settle");
    assert!(!p.in_transition("a"));
    let buf = render(&mut p, 40, 12);
    assert!(!buf[(icon, 1)].modifier.contains(Modifier::BOLD), "settled");
    assert_eq!(p.next_deadline(ms(t1, 1000)), None);
    assert_eq!(p.history("a"), ["· done"]);
}

#[test]
fn failure_flashes_exactly_once() {
    let (mut p, t0) = panel();
    p.set_runs(&[node("a", "spidair-lead", RunStatus::Running, 5, vec![])], t0);
    moves(&mut p, t0, 0, 400);
    let t1 = ms(t0, 1000);
    p.set_runs(&[node("a", "spidair-lead", RunStatus::Failed, 5, vec![])], t1);
    p.tick(ms(t1, 20));
    let buf = render(&mut p, 40, 12);
    let icon = (0..40).find(|&x| buf[(x, 1)].symbol() == "!").expect("failed icon");
    assert!(buf[(icon, 1)].modifier.contains(Modifier::REVERSED), "flash on");
    let mut flashes = 0;
    let mut was_on = true;
    for m in (40..3000).step_by(17) {
        p.tick(ms(t1, m));
        let on = render(&mut p, 40, 12)[(icon, 1)].modifier.contains(Modifier::REVERSED);
        flashes += usize::from(on && !was_on);
        was_on = on;
    }
    assert_eq!(flashes, 0, "never flashes again");
    assert!(!was_on);
    assert!(!p.in_transition("a"));
    assert_eq!(p.next_deadline(ms(t1, 3000)), None);
}

#[test]
fn elapsed_ticks_at_second_boundaries() {
    let (mut p, t0) = panel();
    let mut waiting = node("a", "spidair-lead", RunStatus::Waiting, 0, vec![]);
    waiting.started_ms = T0_MS - 1250;
    p.set_runs(&[waiting], t0);
    moves(&mut p, t0, 0, 306);
    assert!(!p.in_transition("a"));
    // 1.25 s + 0.306 s elapsed: the display changes at 2 s, 444 ms later.
    assert_eq!(p.next_deadline(ms(t0, 306)), Some(ms(t0, 750)));
    assert!(!p.tick(ms(t0, 700)));
    assert!(p.tick(ms(t0, 750)));
    // Running nodes spin: the next frame comes within one spinner step.
    p.set_runs(&[node("b", "spidair-lead", RunStatus::Running, 0, vec![])], ms(t0, 800));
    moves(&mut p, ms(t0, 800), 0, 400);
    let now = ms(t0, 1300);
    let due = p.next_deadline(now).expect("spinner moves");
    assert!(due <= now + Duration::from_millis(80));
}

#[test]
fn activity_history_accumulates() {
    let (mut p, t0) = panel();
    let mut a = node("a", "spidair-lead", RunStatus::Running, 0, vec![]);
    for (i, act) in ["read a.rs", "read a.rs", "edit a.rs", "bash cargo test"]
        .iter()
        .enumerate()
    {
        a.activity = (*act).into();
        p.set_runs(std::slice::from_ref(&a), ms(t0, 100 * i as u64));
    }
    assert_eq!(p.history("a"), ["read a.rs", "edit a.rs", "bash cargo test"]);
    p.set_runs(&[], ms(t0, 1000));
    assert!(p.history("a").is_empty(), "gone runs are forgotten");
}

fn swarm() -> Vec<RunNode> {
    let mut status = node(
        "run-lead-status",
        "spidair-lead",
        RunStatus::Running,
        75,
        vec![
            node("run-w-status-1", "spidair-worker", RunStatus::Done, 40, vec![]),
            node("run-w-status-2", "spidair-worker", RunStatus::Running, 38, vec![]),
        ],
    );
    status.activity = "subagent spidair-worker x2".into();
    let view = node(
        "run-lead-view",
        "spidair-lead",
        RunStatus::Running,
        74,
        vec![
            node("run-w-view-1", "spidair-worker", RunStatus::Failed, 30, vec![]),
            node("run-w-view-2", "spidair-worker", RunStatus::Queued, 2, vec![]),
        ],
    );
    let rail = node("run-lead-rail", "spidair-lead", RunStatus::Done, 70, vec![]);
    vec![status, view, rail]
}

/// A realistic tree: a lead designing a page with three workers under it — one running, one done, one failed — and
/// tasks that carry the boilerplate prefixes a real snapshot gives them.
fn realistic() -> Vec<RunNode> {
    let mut lead = node(
        "run-lead-design",
        "spidair-lead",
        RunStatus::Running,
        75,
        vec![
            node("run-w-html", "spidair-worker", RunStatus::Running, 40, vec![]),
            node("run-w-icon", "spidair-worker", RunStatus::Done, 30, vec![]),
            node("run-w-fail", "spidair-worker", RunStatus::Failed, 20, vec![]),
        ],
    );
    lead.task = "Task: design the page".into();
    lead.children[0].task = "You are a worker. html design".into();
    lead.children[1].task = "Repo: icon refactor".into();
    lead.children[2].task = "port the footer into a shared widget, then test it".into();
    lead.children[1].activity = "edit engine/crates/spidair-tui/src/footer.rs".into();
    vec![lead]
}

#[test]
fn tree_snapshot_at_44_columns() {
    let (mut p, t0) = panel();
    p.set_runs(&realistic(), t0);
    moves(&mut p, t0, 0, 1000);
    assert_snapshot!(format!("{:?}", render(&mut p, 44, 14)));
}

#[test]
fn tree_snapshot_at_30_columns() {
    let (mut p, t0) = panel();
    p.set_runs(&realistic(), t0);
    moves(&mut p, t0, 0, 1000);
    assert_snapshot!(format!("{:?}", render(&mut p, 30, 14)));
}

#[test]
fn no_design_prints_an_agent_name_or_a_tick() {
    for design in [Design::Rail, Design::Inline, Design::Spark] {
        for width in [30, 44, 60] {
            let (mut p, t0) = panel();
            p.set_design(design);
            p.set_runs(&realistic(), t0);
            moves(&mut p, t0, 0, 1000);
            let buf = render(&mut p, width, 22);
            let text: String = (0..buf.area.height).map(|y| row_text(&buf, y)).collect();
            assert!(!text.contains("spidair-"), "{design:?} at {width}:\n{text}");
            for tick in ['✓', '✕', '✗'] {
                assert!(!text.contains(tick), "{design:?} at {width} has {tick}:\n{text}");
            }
            assert!(text.contains('+'), "the lead's role glyph at {width}:\n{text}");
            assert!(
                text.contains('>'),
                "a nested worker's glyph (unicode: >) at {width}:\n{text}"
            );
            assert!(text.contains("design"), "the lead's label at {width}:\n{text}");
        }
    }
}

#[test]
fn rail_snapshot() {
    let (mut p, t0) = panel();
    let mut runs = swarm();
    runs[0].children[1].activity = "read extensions/status-line/index.ts".into();
    p.set_runs(&runs, t0);
    runs[0].children[1].activity = "edit engine/crates/spidair-tui/src/footer.rs".into();
    runs[0].children[1].question = Some("keep the old drop order?".into());
    p.set_runs(&runs, ms(t0, 10));
    moves(&mut p, t0, 0, 1000);
    assert_eq!(p.selected(), Some("run-w-status-2"), "follows the first running worker");
    assert_snapshot!(format!("{:?}", render(&mut p, 44, 22)));
}

#[test]
fn mouse_collapses_and_selects() {
    let (mut p, t0) = panel();
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    let buf = render(&mut p, 44, 22);
    assert!(row_text(&buf, 1).contains("├─▾"), "{}", row_text(&buf, 1));
    // Rail: border, pad, then `├─▾`: the toggle is column 4.
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4, 1), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert!(row_text(&buf, 1).contains("├─▸"), "{}", row_text(&buf, 1));
    // Its running worker is hidden (+1); the finished ones are listed below the separator, not under it.
    assert!(row_text(&buf, 1).contains("+1"), "{}", row_text(&buf, 1));
    assert!(
        row_text(&buf, 2).contains("└─▾"),
        "the next running lead is the last root, its workers shown: {}",
        row_text(&buf, 2)
    );
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4, 1), Wheel::default()));
    render(&mut p, 44, 22);
    // Click a finished worker's row (row 7, under the separator) selects it and pins the selection.
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 20, 7), Wheel::default()));
    assert_eq!(p.selected(), Some("run-w-view-1"));
    p.set_runs(&swarm(), ms(t0, 500));
    assert_eq!(p.selected(), Some("run-w-view-1"), "pinned");
}

#[test]
fn mouse_scrolls_and_ignores_outside_targets() {
    let (mut p, t0) = panel();
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    // Wheel over the tree scrolls it (tree is 9 rows tall here, 7 runs: scrolled back to the end).
    let buf = render(&mut p, 44, 12);
    let first = row_text(&buf, 1);
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollDown, 20, 1), Wheel::default()));
    let buf = render(&mut p, 44, 12);
    assert_ne!(row_text(&buf, 1), first, "scrolled");
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollUp, 20, 1), Wheel::default()));
    let buf = render(&mut p, 44, 12);
    assert_eq!(row_text(&buf, 1), first);
    // Outside any target nothing happens.
    assert!(!p.handle_mouse(mouse(MouseEventKind::Moved, 20, 1), Wheel::default()));
    assert!(!p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 60, 1), Wheel::default()));
}

#[test]
fn log_scrolls_back_and_follows() {
    let (mut p, t0) = panel();
    let mut runs = swarm();
    for i in 0..30 {
        runs[0].children[1].activity = format!("bash step {i}");
        p.set_runs(&runs, ms(t0, i));
    }
    moves(&mut p, t0, 0, 400);
    let buf = render(&mut p, 44, 22);
    let bottom = row_text(&buf, 21);
    assert!(bottom.contains("› bash step 29"), "{bottom}");
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollUp, 20, 20), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert!(row_text(&buf, 21).contains("bash step 28"), "{}", row_text(&buf, 21));
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollDown, 20, 20), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert_eq!(row_text(&buf, 21), bottom);
}

/// The state-glyph cell of the row at `y` whose label starts with `lead` (a row reads `guide state role label`).
#[expect(clippy::expect_used, reason = "test helper: a missing row should fail loudly")]
fn icon_cell(buf: &Buffer, y: u16) -> (u16, u16) {
    let cells: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    let at = cells
        .windows(4)
        .position(|w| w == ["l", "e", "a", "d"])
        .expect("a lead row");
    (u16::try_from(at - 4).expect("small"), y)
}

#[test]
fn designs_draw_differently() {
    let (mut p, t0) = panel();
    p.set_runs(&swarm(), t0);
    let rail = render(&mut p, 44, 22);
    p.set_design(Design::Spark);
    assert_eq!(p.design(), Design::Spark);
    assert_ne!(render(&mut p, 44, 22), rail, "spark has its own look");
    assert_eq!(p.width(160), 44, "spark takes the rail's width");
    p.set_design(Design::Inline);
    assert_eq!(p.design(), Design::Inline);
    assert_ne!(render(&mut p, 44, 22), rail, "inline has its own look");
    assert_eq!(p.width(160), 160, "inline takes the whole width");
    let tiny = render(&mut p, 5, 2);
    assert_eq!(row_text(&tiny, 0), "     ");
}

#[test]
fn inline_snapshot() {
    let (mut p, t0) = panel();
    p.set_design(Design::Inline);
    let mut runs = swarm();
    runs[0].children[1].activity = "read extensions/status-line/index.ts".into();
    p.set_runs(&runs, t0);
    runs[0].children[1].activity = "edit engine/crates/spidair-tui/src/footer.rs".into();
    runs[0].children[1].question = Some("keep the old drop order?".into());
    p.set_runs(&runs, ms(t0, 10));
    moves(&mut p, t0, 0, 1000);
    assert_eq!(p.selected(), Some("run-w-status-2"));
    assert_snapshot!(format!("{:?}", render(&mut p, 44, 22)));
}

#[test]
fn inline_new_run_fades_in_and_done_run_settles() {
    let (mut p, t0) = panel();
    p.set_design(Design::Inline);
    p.set_runs(
        &[
            node("a", "spidair-lead", RunStatus::Running, 5, vec![]),
            node("b", "spidair-lead", RunStatus::Running, 4, vec![]),
        ],
        t0,
    );
    moves(&mut p, t0, 0, 400);
    let t1 = ms(t0, 1000);
    p.set_runs(
        &[
            node("a", "spidair-lead", RunStatus::Running, 5, vec![]),
            node("b", "spidair-lead", RunStatus::Done, 4, vec![]),
            node("c", "spidair-lead", RunStatus::Running, 0, vec![]),
        ],
        t1,
    );
    p.tick(ms(t1, 20));
    let buf = render(&mut p, 44, 22);
    // Rows: header, the running runs (a, then the new c), the separator, then the done b. The new run (row 2) dims and
    // slides in by two columns.
    let (x, y) = icon_cell(&buf, 2);
    assert_eq!(x, 6, "slides in from the right");
    assert_eq!(
        buf[(x, y)].fg,
        Theme::default().fg(Token::Dim).fg.unwrap(),
        "fade-in starts dim"
    );
    // The done run (row 4, under the separator) brightens first.
    let (x, y) = icon_cell(&buf, 4);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "bright first");
    assert!(moves(&mut p, t1, 40, 1000) >= 2, "fade-in and settle step through");
    assert!(!p.in_transition("b") && !p.in_transition("c"));
    let buf = render(&mut p, 44, 22);
    let (x, y) = icon_cell(&buf, 4);
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD), "settled");
    let (x, y) = icon_cell(&buf, 2);
    assert_eq!(x, 4, "slid in");
    assert_ne!(
        buf[(x, y)].fg,
        Theme::default().fg(Token::Dim).fg.unwrap(),
        "no longer dim"
    );
}

#[test]
fn inline_draws_the_selected_activity_below_the_tree() {
    let (mut p, t0) = panel();
    p.set_design(Design::Inline);
    let mut runs = swarm();
    runs[0].children[1].activity = "edit engine/crates/spidair-tui/src/footer.rs".into();
    runs[0].children[1].question = Some("keep the old drop order?".into());
    p.set_runs(&runs, t0);
    moves(&mut p, t0, 0, 400);
    let buf = render(&mut p, 44, 22);
    // Tree rows 1..=9 at 44x22, then the divider labelled with the selected run, then its activity.
    let divider = row_text(&buf, 10);
    assert!(divider.starts_with("─"), "no left junction: {divider}");
    assert!(divider.contains("run-w-status-2"), "{divider}");
    assert!(
        row_text(&buf, 11).contains("task of run-w-status-2"),
        "head: {}",
        row_text(&buf, 11)
    );
    assert!(!row_text(&buf, 11).contains("spidair-"), "head: {}", row_text(&buf, 11));
    assert!(
        (12..22).any(|y| row_text(&buf, y).starts_with("› edit engine/crates/spidair-tui/")),
        "newest activity"
    );
    assert!(
        (12..22).any(|y| row_text(&buf, y).starts_with("? keep")),
        "question shown"
    );
    // No border column on the left of the header, the divider or the activity.
    for y in [0, 10, 11] {
        assert!(!row_text(&buf, y).starts_with('║'), "row {y}: {}", row_text(&buf, y));
    }
}

#[test]
fn inline_mouse_selects_toggles_and_scrolls() {
    let (mut p, t0) = panel();
    p.set_design(Design::Inline);
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    render(&mut p, 44, 22);
    // The toggle of the first row is column 2 (no border, no pad).
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert!(row_text(&buf, 1).contains("├─▸"), "{}", row_text(&buf, 1));
    assert!(row_text(&buf, 1).contains("+1"), "{}", row_text(&buf, 1));
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1), Wheel::default()));
    render(&mut p, 44, 22);
    // Click a finished row (row 7: the header, the running runs, the separator, then the finished ones) selects it.
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 20, 7), Wheel::default()));
    assert_eq!(p.selected(), Some("run-w-view-1"));
    p.set_runs(&swarm(), ms(t0, 500));
    assert_eq!(p.selected(), Some("run-w-view-1"), "pinned");
    let mut runs = swarm();
    // Wheel over the tree scrolls it, over the activity scrolls the log back.
    let buf = render(&mut p, 44, 12);
    let first = row_text(&buf, 1);
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollDown, 20, 1), Wheel::default()));
    let buf = render(&mut p, 44, 12);
    assert_ne!(row_text(&buf, 1), first, "tree scrolled");
    for i in 0..30 {
        runs[1].children[0].activity = format!("bash step {i}");
        p.set_runs(&runs, ms(t0, 600 + i));
    }
    let buf = render(&mut p, 44, 22);
    let bottom = row_text(&buf, 21);
    assert!(bottom.contains("› bash step 29"), "{bottom}");
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollUp, 20, 15), Wheel::default()));
    assert_ne!(row_text(&render(&mut p, 44, 22), 21), bottom, "log scrolled back");
}

#[test]
fn inline_tiny_areas_do_not_panic() {
    let (mut p, t0) = panel();
    p.set_design(Design::Inline);
    p.set_runs(&swarm(), t0);
    for (w, h) in [(0, 0), (7, 9), (8, 2), (8, 3), (20, 4), (44, 5), (44, 1)] {
        render(&mut p, w, h);
    }
    let buf = render(&mut p, 44, 5);
    assert!(row_text(&buf, 0).contains("Manager"), "header still drawn");
}

#[test]
fn spark_snapshot() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    let mut runs = swarm();
    runs[0].children[1].activity = "read extensions/status-line/index.ts".into();
    p.set_runs(&runs, t0);
    runs[0].children[1].activity = "edit engine/crates/spidair-tui/src/footer.rs".into();
    runs[0].children[1].question = Some("keep the old drop order?".into());
    p.set_runs(&runs, ms(t0, 10));
    moves(&mut p, t0, 0, 1000);
    assert_eq!(p.selected(), Some("run-w-status-2"));
    assert_snapshot!(format!("{:?}", render(&mut p, 44, 22)));
}

#[test]
fn spark_strip_shows_one_glyph_per_worker() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    let buf = render(&mut p, 44, 22);
    let theme = Theme::default();
    // Lead with a done and a running worker: the quiet done mark, then the spinner (the lead's own icon).
    assert_eq!(buf[(STRIP, 1)].symbol(), "·", "{}", row_text(&buf, 1));
    assert_eq!(buf[(STRIP, 1)].fg, theme.fg(Token::Dim).fg.unwrap());
    assert_eq!(buf[(STRIP + 1, 1)].symbol(), buf[(4, 1)].symbol(), "running cell spins");
    assert_eq!(buf[(STRIP + 1, 1)].fg, theme.fg(Token::Accent).fg.unwrap());
    assert!(row_text(&buf, 1).contains("1/2 1m15s"), "{}", row_text(&buf, 1));
    // Lead with a failed and a queued worker: the `!`, then the hollow circle.
    assert_eq!(buf[(STRIP, 2)].symbol(), "!", "{}", row_text(&buf, 2));
    assert_eq!(buf[(STRIP, 2)].fg, theme.fg(Token::Error).fg.unwrap());
    assert_eq!(buf[(STRIP + 1, 2)].symbol(), ".");
    assert_eq!(buf[(STRIP + 1, 2)].fg, theme.fg(Token::Dim).fg.unwrap());
    // A lead without workers has an empty strip and no count, only its elapsed.
    assert!(!row_text(&buf, 3).contains("0/0"), "{}", row_text(&buf, 3));
}

#[test]
fn spark_running_cells_animate() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    p.set_runs(&swarm(), t0);
    let mut seen = std::collections::HashSet::new();
    for m in (0..1000).step_by(17) {
        p.tick(ms(t0, m));
        seen.insert(render(&mut p, 44, 22)[(STRIP + 1, 1)].symbol().to_owned());
    }
    assert!(seen.len() > 2, "spinner frames in the cell: {seen:?}");
}

#[test]
fn spark_strip_cuts_to_a_tail() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    let workers: Vec<RunNode> = (0..5)
        .map(|i| {
            let status = if i == 0 { RunStatus::Done } else { RunStatus::Running };
            node(&format!("run-w-wide-{i}"), "spidair-worker", status, 40, vec![])
        })
        .collect();
    p.set_runs(
        &[node("run-lead-wide", "spidair-lead", RunStatus::Running, 75, workers)],
        t0,
    );
    moves(&mut p, t0, 0, 400);
    // 25 columns: the label yields, the strip keeps its room and cuts to a `+N` tail.
    let buf = render(&mut p, 25, 8);
    assert!(row_text(&buf, 1).contains("+3"), "{}", row_text(&buf, 1));
    assert!(row_text(&buf, 1).contains("1/5 1m15s"), "{}", row_text(&buf, 1));
}

#[test]
fn spark_mouse_selects_workers() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    render(&mut p, 44, 22);
    // A click on a lead's name selects the lead.
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 7, 2), Wheel::default()));
    assert_eq!(p.selected(), Some("run-lead-view"));
    // A click on a worker cell selects that worker: the first cell of row 1, then the second.
    assert!(p.handle_mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), STRIP, 1),
        Wheel::default()
    ));
    assert_eq!(p.selected(), Some("run-w-status-1"));
    p.set_runs(&swarm(), ms(t0, 500));
    assert_eq!(p.selected(), Some("run-w-status-1"), "pinned");
    assert!(p.handle_mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), STRIP + 1, 1),
        Wheel::default()
    ));
    assert_eq!(p.selected(), Some("run-w-status-2"));
    let buf = render(&mut p, 44, 22);
    assert!(
        buf[(STRIP + 1, 1)].modifier.contains(Modifier::BOLD),
        "selected cell is bold"
    );
    assert!(
        !buf[(STRIP, 1)].modifier.contains(Modifier::BOLD),
        "other cells are not"
    );
}

#[test]
fn spark_chevron_collapses_the_strip() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    let buf = render(&mut p, 44, 22);
    // The chevron (column 2) collapses the lead: its strip goes, `+2` shows.
    assert!(row_text(&buf, 1).contains('▾'), "{}", row_text(&buf, 1));
    assert_eq!(buf[(STRIP, 1)].symbol(), "·", "first cell: {}", row_text(&buf, 1));
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert!(row_text(&buf, 1).contains("▸"), "{}", row_text(&buf, 1));
    assert!(row_text(&buf, 1).contains("+2"), "{}", row_text(&buf, 1));
    assert_ne!(buf[(STRIP, 1)].symbol(), "·", "strip hidden: {}", row_text(&buf, 1));
    assert!(
        row_text(&buf, 2).contains("lead"),
        "next lead moves up: {}",
        row_text(&buf, 2)
    );
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 1), Wheel::default()));
    let buf = render(&mut p, 44, 22);
    assert_eq!(buf[(STRIP, 1)].symbol(), "·", "expanded again: {}", row_text(&buf, 1));
}

#[test]
fn spark_wheel_scrolls_the_list() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    let mut runs = swarm();
    for i in 0..5 {
        runs.push(node(
            &format!("run-extra-{i}"),
            "spidair-lead",
            RunStatus::Done,
            60,
            vec![],
        ));
    }
    p.set_runs(&runs, t0);
    moves(&mut p, t0, 0, 400);
    // 8 leads in a 4-row list (44x12): the wheel moves it.
    let buf = render(&mut p, 44, 12);
    let first = row_text(&buf, 1);
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollDown, 20, 2), Wheel::default()));
    let buf = render(&mut p, 44, 12);
    assert_ne!(row_text(&buf, 1), first, "scrolled");
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollUp, 20, 2), Wheel::default()));
    assert_eq!(row_text(&render(&mut p, 44, 12), 1), first);
}

#[test]
fn spark_tiny_areas_do_not_panic() {
    let (mut p, t0) = panel();
    p.set_design(Design::Spark);
    p.set_runs(&swarm(), t0);
    for (w, h) in [(0, 0), (7, 9), (8, 2), (8, 3), (20, 4), (44, 5), (44, 1)] {
        render(&mut p, w, h);
    }
    let buf = render(&mut p, 44, 5);
    assert!(row_text(&buf, 0).contains("Manager"), "header still drawn");
}

/// Three top-level runs: two running, the last failed.
fn trio() -> Vec<RunNode> {
    vec![
        node("a", "spidair-lead", RunStatus::Running, 5, vec![]),
        node("b", "spidair-worker", RunStatus::Running, 4, vec![]),
        node("c", "spidair-lead", RunStatus::Failed, 3, vec![]),
    ]
}

fn body(p: &mut RunPanel, w: u16, h: u16) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
    p.render_body(buf.area, &mut buf, &Theme::default());
    buf
}

#[test]
fn body_has_no_header_and_no_border() {
    for w in [36, 60] {
        let (mut p, t0) = panel();
        p.set_runs(&trio(), t0);
        moves(&mut p, t0, 0, 400);
        let buf = body(&mut p, w, 14);
        let first = row_text(&buf, 0);
        assert!(first.starts_with("├─"), "tree on the first row at {w}: {first}");
        assert!(first.contains("lead"), "{first}");
        for y in 0..14 {
            let line = row_text(&buf, y);
            assert!(!line.contains("Manager"), "no header at {w}: {line}");
            assert!(!line.contains("SIMPLE") && !line.contains("LEADS"), "no badge: {line}");
            assert_ne!(buf[(0, y)].symbol(), "║", "no border at {w}, row {y}");
        }
        // Two running runs, then the separator (the failed run is finished), and no divider with a border join.
        assert!(row_text(&buf, 2).starts_with("── finished"), "{}", row_text(&buf, 2));
    }
}

#[test]
fn body_meta_and_counts() {
    let (mut p, t0) = panel();
    assert_eq!(p.meta(), "", "no runs, no meta");
    assert_eq!((p.running_count(), p.failed_count()), (0, 0));
    p.set_runs(&trio(), t0);
    assert_eq!(p.meta(), "2/3 running 1 failed");
    assert_eq!((p.running_count(), p.failed_count()), (2, 1));
    let mut runs = trio();
    runs[1].status = RunStatus::Done;
    runs[2].status = RunStatus::Done;
    p.set_runs(&runs, ms(t0, 10));
    assert_eq!(p.meta(), "1/3 running");
    assert_eq!((p.running_count(), p.failed_count()), (1, 0));
    // Nested runs count too.
    p.set_runs(&swarm(), ms(t0, 20));
    assert_eq!(p.meta(), "3/7 running 1 failed");
}

#[test]
fn body_click_selects_row_and_the_separator_does_not() {
    let (mut p, t0) = panel();
    p.set_runs(&trio(), t0);
    moves(&mut p, t0, 0, 400);
    let buf = body(&mut p, 36, 14);
    assert_eq!(p.selected(), Some("a"), "first running run is selected");
    assert!(row_text(&buf, 1).contains("task of b"), "{}", row_text(&buf, 1));
    assert!(p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 5, 1), Wheel::default()));
    assert_eq!(p.selected(), Some("b"));
    body(&mut p, 36, 14);
    // Row 2 is the separator: a click there changes nothing.
    assert!(!p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 5, 2), Wheel::default()));
    assert_eq!(p.selected(), Some("b"));
}

#[test]
fn body_wheel_scrolls_the_tree() {
    let (mut p, t0) = panel();
    p.set_runs(&swarm(), t0);
    moves(&mut p, t0, 0, 400);
    // Eight lines (four running, the separator, three finished) in six rows: the wheel has to scroll them.
    let buf = body(&mut p, 36, 6);
    let first = row_text(&buf, 0);
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollDown, 5, 1), Wheel::default()));
    let buf = body(&mut p, 36, 6);
    assert_ne!(row_text(&buf, 0), first, "wheel scrolled the tree");
    assert!(p.handle_mouse(mouse(MouseEventKind::ScrollUp, 5, 1), Wheel::default()));
    assert_eq!(row_text(&body(&mut p, 36, 6), 0), first);
}

#[test]
fn body_empty_and_tiny_areas_do_not_panic() {
    let (mut p, _) = panel();
    let buf = body(&mut p, 36, 14);
    assert!(row_text(&buf, 0).contains("no subagents yet"), "{}", row_text(&buf, 0));
    for (w, h) in [(0, 0), (7, 5), (36, 0), (36, 1), (36, 3)] {
        body(&mut p, w, h);
    }
    p.set_runs(&swarm(), ms(Instant::now(), 0));
    for (w, h) in [(0, 0), (7, 5), (36, 0), (36, 1), (36, 3), (8, 2)] {
        body(&mut p, w, h);
    }
}
