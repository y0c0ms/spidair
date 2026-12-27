//! A click on a run-tree row of the side panel selects that run and opens its transcript in the main area; a drag from
//! a row selects text in the panel and leaves the selected run alone; a press on the panel's divider resizes it and
//! selects nothing; a click on a row's toggle collapses the row, and a run that finishes moves below the separator with
//! its selection kept.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::path::PathBuf;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};

const WIDE: (u16, u16) = (100, 24);
/// The run panel's width, percent of the screen: wide enough for a row's name and task.
const PANEL_PCT: u16 = 50;
/// The run panel's border column on a `WIDE` screen at `PANEL_PCT` percent.
const BORDER: u16 = 50;
/// The tree's first line: the header is row 0 and its rule row 1.
const FIRST_LINE: u16 = 2;

fn run(id: &str, agent: &str, status: RunStatus, children: Vec<RunNode>) -> RunNode {
    RunNode {
        pid: None,
        id: id.into(),
        parent: None,
        agent: agent.into(),
        model: None,
        thinking: None,
        task: id.into(),
        status,
        depth: 0,
        cwd: PathBuf::from("/w"),
        worktree: None,
        output: PathBuf::from("/w/out.md"),
        started_ms: 1_700_000_000_000,
        ended_ms: status.is_final().then_some(1_700_000_001_000),
        turns: 2,
        tool_calls: 4,
        tokens: 3_400,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: format!("doing {id}"),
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

/// A lead still running with one worker running under it: the tree's running side is the lead and its worker.
fn tree() -> Vec<RunNode> {
    vec![run(
        "runner-zz",
        "spidair-lead",
        RunStatus::Running,
        vec![run("w-1", "spidair-worker", RunStatus::Running, vec![])],
    )]
}

fn app(now: Instant) -> App {
    let mut app = App::new(Theme::default()).with_rail_width(PANEL_PCT, Box::new(|_| {}));
    app.handle_ui(UiRequest::SetRuns(tree()), now);
    app
}

fn draw(app: &mut App) -> Buffer {
    let (width, height) = WIDE;
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()
}

/// The run ids the tests use: a row shows its id as its task.
const IDS: [&str; 3] = ["runner-zz", "w-1", "done-1"];

/// The id of the selected tree row: the one row inside the panel with a background colour (the selection's).
fn selected(buf: &Buffer) -> Option<String> {
    (FIRST_LINE..buf.area.height).find_map(|y| {
        let shaded = (BORDER + 1..buf.area.width).any(|x| buf[(x, y)].bg != Color::Reset);
        let text = row(buf, y);
        let id = IDS.iter().find(|id| text.contains(*id))?;
        shaded.then(|| (*id).to_owned())
    })
}

/// The screen row of the tree line that shows `task`.
fn line_of(buf: &Buffer, task: &str) -> u16 {
    (FIRST_LINE..buf.area.height)
        .find(|&y| row(buf, y).contains(task))
        .expect("a row with the task")
}

fn event(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn press(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(event(MouseEventKind::Down(MouseButton::Left), column, row), now);
}

fn drag(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(event(MouseEventKind::Drag(MouseButton::Left), column, row), now);
}

fn release(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(event(MouseEventKind::Up(MouseButton::Left), column, row), now);
}

/// The text of the OSC 52 copy the app queued, if any.
fn copied(app: &mut App) -> Option<String> {
    let text = String::from_utf8(app.take_terminal_bytes()).expect("utf-8 bytes");
    let body = text.strip_prefix("\x1b]52;c;")?.strip_suffix('\x07')?;
    Some(String::from_utf8(STANDARD.decode(body).expect("base64")).expect("utf-8 text"))
}

#[test]
fn click_on_a_tree_row_selects_that_run_and_opens_its_transcript() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    assert_eq!(
        selected(&buf).as_deref(),
        Some("w-1"),
        "the running worker is selected at first"
    );

    let lead = line_of(&buf, "runner-zz");
    press(&mut app, BORDER + 8, lead, now);
    release(&mut app, BORDER + 8, lead, now);
    let buf = draw(&mut app);
    assert_eq!(
        selected(&buf).as_deref(),
        Some("runner-zz"),
        "the clicked run is selected"
    );
    assert!(
        row(&buf, 0).contains("run runner-zz"),
        "the click opened the run's tab in the main area: {}",
        row(&buf, 0)
    );
    assert_eq!(copied(&mut app), None, "a click copies nothing");
}

#[test]
fn a_click_on_a_finished_run_below_the_separator_opens_it_too() {
    let now = Instant::now();
    let mut app = app(now);
    app.handle_ui(
        UiRequest::SetRuns(vec![
            run("runner-zz", "spidair-lead", RunStatus::Running, vec![]),
            run("done-1", "spidair-reviewer", RunStatus::Done, vec![]),
        ]),
        now,
    );
    let buf = draw(&mut app);
    let finished = line_of(&buf, "done-1");
    assert!(
        row(&buf, finished - 1).contains("finished"),
        "the separator is above it: {}",
        row(&buf, finished - 1)
    );
    press(&mut app, BORDER + 8, finished, now);
    release(&mut app, BORDER + 8, finished, now);
    let buf = draw(&mut app);
    assert_eq!(selected(&buf).as_deref(), Some("done-1"));
    assert!(row(&buf, 0).contains("run done-1"), "{}", row(&buf, 0));
}

#[test]
fn drag_from_a_row_copies_panel_text_and_keeps_the_selected_run() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    // The drag starts on the lead's row, which is not the selected one.
    let lead = line_of(&buf, "runner-zz");
    let worker = line_of(&buf, "w-1");
    assert_eq!(worker, lead + 1, "the worker's row is under the lead's");
    press(&mut app, BORDER + 8, lead, now);
    drag(&mut app, WIDE.0 - 2, worker, now);
    release(&mut app, WIDE.0 - 2, worker, now);
    let buf = draw(&mut app);
    assert_eq!(selected(&buf).as_deref(), Some("w-1"), "a drag selects nothing");
    assert!(
        !row(&buf, 0).contains("run runner-zz") && !row(&buf, 0).contains("run w-1"),
        "and opens no tab: {}",
        row(&buf, 0)
    );
    let text = copied(&mut app).expect("a drag over text copies it");
    assert!(text.contains("w-1"), "the copy has the row's text: {text:?}");
    assert!(
        !text.contains(['│', '┃']) && !text.contains('├'),
        "only panel text is copied: {text:?}"
    );
}

#[test]
fn press_on_the_divider_resizes_and_selects_nothing() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    let before = selected(&buf);
    assert_eq!(before.as_deref(), Some("w-1"));
    // A press on the divider on the lead's row (not the selected one), dragged left: the panel grows, the selection stays.
    let lead = line_of(&buf, "runner-zz");
    press(&mut app, BORDER, lead, now);
    drag(&mut app, BORDER - 10, lead, now);
    release(&mut app, BORDER - 10, lead, now);
    let buf = draw(&mut app);
    assert!(
        (0..WIDE.0)
            .find(|&x| buf[(x, FIRST_LINE + 5)].symbol() == "┃")
            .is_some_and(|x| x < BORDER),
        "the divider moved left"
    );
    assert_eq!(selected(&buf), before, "no run was selected by the divider press");
    assert!(
        !row(&buf, 0).contains("run runner-zz"),
        "and opens no tab: {}",
        row(&buf, 0)
    );
}

#[test]
fn click_without_drag_on_the_divider_selects_nothing() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    let before = selected(&buf);
    assert_eq!(before.as_deref(), Some("w-1"));
    // The lead's row is not the selected one.
    let lead = line_of(&buf, "runner-zz");
    press(&mut app, BORDER, lead, now);
    release(&mut app, BORDER, lead, now);
    let buf = draw(&mut app);
    assert_eq!(selected(&buf), before, "a click on the divider selects nothing");
    assert!(
        !row(&buf, 0).contains("run runner-zz"),
        "and opens no tab: {}",
        row(&buf, 0)
    );
}

#[test]
fn click_on_a_row_toggle_collapses_it() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    let lead = line_of(&buf, "runner-zz");
    // The lead's collapse toggle is the `▾` of its row, where the frame drew it (the row slides in at first).
    let toggle = (BORDER..WIDE.0)
        .find(|&x| buf[(x, lead)].symbol() == "▾")
        .expect("the toggle is drawn");
    press(&mut app, toggle, lead, now);
    release(&mut app, toggle, lead, now);
    let buf = draw(&mut app);
    assert!(
        row(&buf, lead).contains("▸"),
        "the lead is collapsed: {}",
        row(&buf, lead)
    );
    assert!(
        !(FIRST_LINE..buf.area.height).any(|y| row(&buf, y).contains("w-1")),
        "the worker row is hidden"
    );
    assert!(
        row(&buf, lead).contains("+1"),
        "the hidden count shows: {}",
        row(&buf, lead)
    );
}

#[test]
fn a_selection_made_by_click_holds_when_the_run_finishes_and_moves_below_the_line() {
    let now = Instant::now();
    let mut app = app(now);
    let buf = draw(&mut app);
    let worker = line_of(&buf, "w-1");
    press(&mut app, BORDER + 8, worker, now);
    release(&mut app, BORDER + 8, worker, now);
    let mut finished = tree();
    finished[0].children[0].status = RunStatus::Done;
    finished[0].children[0].ended_ms = Some(1_700_000_002_000);
    app.handle_ui(UiRequest::SetRuns(finished), now);
    let buf = draw(&mut app);
    assert_eq!(selected(&buf).as_deref(), Some("w-1"), "the clicked run stays selected");
    assert!(
        line_of(&buf, "w-1") > line_of(&buf, "runner-zz") + 1,
        "and it sits below the separator now"
    );
}
