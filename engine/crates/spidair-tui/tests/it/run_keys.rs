//! The run panel's keys: j and k move the selected run through the visible rows (clamped at both ends), space collapses
//! the selected row; the finished runs sit below the separator and the keys move over them too. All of them act only while the panel holds the keyboard focus. A press in the panel gives it the focus; a
//! press outside it, or Esc, takes the focus back. A click on a row and the keys select the same run.

use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};

const WIDE: (u16, u16) = (100, 24);
/// The run panel's width, percent of the screen.
const PANEL_PCT: u16 = 50;
/// The panel's border column on a `WIDE` screen at `PANEL_PCT` percent.
const BORDER: u16 = 50;
/// Tree lines on screen: the header is row 0 and its rule row 1, so the first line is row 2. The running side is the
/// lead with its worker under it; the separator comes next and the finished lead sits below it.
const LEAD_ROW: u16 = 2;
const WORKER_ROW: u16 = 3;
const SECOND_LEAD_ROW: u16 = 5;
/// A column inside the panel, past its border and clear of a row's toggle.
const IN_PANEL: u16 = BORDER + 8;

fn run(id: &str, agent: &str, status: RunStatus, children: Vec<RunNode>) -> RunNode {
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
        activity: "reading src/lib.rs".into(),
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

/// Three visible runs on the running side and below: `lead-a` (running, with the running worker `w-1` under it), then
/// the separator, then `lead-b` (done). The selection starts on the running worker, as it does in the app.
fn tree() -> Vec<RunNode> {
    vec![
        run(
            "lead-a",
            "spidair-lead",
            RunStatus::Running,
            vec![run("w-1", "spidair-worker", RunStatus::Running, vec![])],
        ),
        run("lead-b", "spidair-reviewer", RunStatus::Done, vec![]),
    ]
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
const IDS: [&str; 3] = ["lead-a", "w-1", "lead-b"];

/// The id of the selected run among `ids`: the tree row drawn with a background colour (the selection's).
fn selected_among(app: &mut App, ids: &[&str]) -> String {
    let buf = draw(app);
    (LEAD_ROW..buf.area.height)
        .find_map(|y| {
            let shaded = (BORDER + 1..buf.area.width).any(|x| buf[(x, y)].bg != Color::Reset);
            let text = row(&buf, y);
            let id = ids.iter().find(|id| text.contains(*id))?;
            shaded.then(|| (*id).to_owned())
        })
        .unwrap_or_default()
}

/// The selected run of the three in [`IDS`].
fn selected(app: &mut App) -> String {
    selected_among(app, &IDS)
}

fn key(app: &mut App, code: KeyCode, now: Instant) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16, now: Instant) {
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        now,
    );
}

/// A press and release on one cell: a click.
fn click(app: &mut App, column: u16, row: u16, now: Instant) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), column, row, now);
    mouse(app, MouseEventKind::Up(MouseButton::Left), column, row, now);
}

/// Gives the panel the focus with a press on the lead's row (which also selects the lead).
fn focus_panel(app: &mut App, now: Instant) {
    draw(app);
    click(app, IN_PANEL, LEAD_ROW, now);
    draw(app);
}

#[test]
fn j_and_k_move_the_selected_run_and_clamp_at_both_ends() {
    let now = Instant::now();
    let mut app = app(now);
    focus_panel(&mut app, now);
    assert_eq!(selected(&mut app), "lead-a");

    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "w-1", "j selects the next visible run");
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(
        selected(&mut app),
        "lead-b",
        "j moves over the separator to the finished run"
    );
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "lead-b", "j clamps at the last run");

    key(&mut app, KeyCode::Char('k'), now);
    assert_eq!(selected(&mut app), "w-1", "k selects the previous visible run");
    key(&mut app, KeyCode::Char('k'), now);
    assert_eq!(selected(&mut app), "lead-a");
    key(&mut app, KeyCode::Char('k'), now);
    assert_eq!(selected(&mut app), "lead-a", "k clamps at the first run");
}

#[test]
fn space_collapses_the_selected_row_and_expands_it_again() {
    let now = Instant::now();
    let mut app = app(now);
    focus_panel(&mut app, now);
    let buf = draw(&mut app);
    assert!(
        row(&buf, WORKER_ROW).contains("w-1"),
        "the worker shows under its lead: {}",
        row(&buf, WORKER_ROW)
    );

    key(&mut app, KeyCode::Char(' '), now);
    let buf = draw(&mut app);
    assert!(
        row(&buf, LEAD_ROW).contains("+1"),
        "space folds the lead and shows what is hidden: {}",
        row(&buf, LEAD_ROW)
    );
    assert!(
        row(&buf, WORKER_ROW).contains("finished"),
        "the worker is hidden: the separator takes its line: {}",
        row(&buf, WORKER_ROW)
    );
    assert_eq!(selected(&mut app), "lead-a", "the collapsed lead stays selected");

    key(&mut app, KeyCode::Char(' '), now);
    let buf = draw(&mut app);
    assert!(
        row(&buf, WORKER_ROW).contains("w-1"),
        "space shows them again: {}",
        row(&buf, WORKER_ROW)
    );
}

#[test]
fn space_on_a_run_without_workers_does_nothing() {
    let now = Instant::now();
    let mut app = app(now);
    focus_panel(&mut app, now);
    key(&mut app, KeyCode::Char('j'), now);
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "lead-b");
    key(&mut app, KeyCode::Char(' '), now);
    assert_eq!(selected(&mut app), "lead-b");
    assert!(
        row(&draw(&mut app), WORKER_ROW).contains("w-1"),
        "the other lead's rows are unchanged"
    );
    assert!(row(&draw(&mut app), SECOND_LEAD_ROW).contains("lead-b"));
}

#[test]
fn keys_do_nothing_without_the_panel_focus_and_j_still_types_in_the_prompt() {
    let now = Instant::now();
    let mut app = app(now);
    draw(&mut app);
    key(&mut app, KeyCode::Char('j'), now);
    key(&mut app, KeyCode::Char('k'), now);
    assert_eq!(
        selected(&mut app),
        "w-1",
        "j and k do not move the selection without the focus"
    );
    key(&mut app, KeyCode::Char(' '), now);
    let buf = draw(&mut app);
    assert!(
        row(&buf, WORKER_ROW).contains("w-1"),
        "space does not collapse without the focus"
    );
    assert_eq!(app.editor_mut().text(), "jk ", "the prompt takes the keys");
}

#[test]
fn a_press_in_the_panel_focuses_it_and_a_press_outside_releases_it() {
    let now = Instant::now();
    let mut app = app(now);
    focus_panel(&mut app, now);
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "w-1", "the panel has the focus after a press in it");

    // A press in the chat (outside the panel) releases the focus.
    click(&mut app, 5, 5, now);
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "w-1", "a press outside releases the focus");
    assert_eq!(app.editor_mut().text(), "j", "the prompt takes the key again");
}

#[test]
fn esc_releases_the_panel_focus() {
    let now = Instant::now();
    let mut app = app(now);
    focus_panel(&mut app, now);
    key(&mut app, KeyCode::Esc, now);
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(
        selected(&mut app),
        "lead-a",
        "Esc released the focus: j does not move the selection"
    );
    assert_eq!(app.editor_mut().text(), "j");
}

#[test]
fn a_click_on_a_row_and_the_keys_agree_on_the_selected_run() {
    let now = Instant::now();
    let mut app = app(now);
    draw(&mut app);
    click(&mut app, IN_PANEL, WORKER_ROW, now);
    assert_eq!(selected(&mut app), "w-1", "the click selects the worker");
    key(&mut app, KeyCode::Char('k'), now);
    assert_eq!(selected(&mut app), "lead-a", "k moves up from the clicked run");
    key(&mut app, KeyCode::Char('j'), now);
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "lead-b");

    click(&mut app, IN_PANEL, LEAD_ROW, now);
    assert_eq!(selected(&mut app), "lead-a", "the click selects the lead");
    key(&mut app, KeyCode::Char('j'), now);
    assert_eq!(selected(&mut app), "w-1", "j moves down from the clicked run");
}

#[test]
fn j_scrolls_the_tree_to_keep_the_selected_run_on_screen() {
    let now = Instant::now();
    let mut app = App::new(Theme::default()).with_rail_width(PANEL_PCT, Box::new(|_| {}));
    // Thirty finished runs: more lines than the column holds, so the tree scrolls under the selection.
    let leads: Vec<RunNode> = (0..30)
        .map(|i| {
            run(
                &format!("lead-{i:02}"),
                &format!("agent-{i:02}"),
                RunStatus::Done,
                vec![],
            )
        })
        .collect();
    app.handle_ui(UiRequest::SetRuns(leads), now);
    focus_panel(&mut app, now);
    let names: Vec<String> = (0..30).map(|i| format!("lead-{i:02}")).collect();
    let ids: Vec<&str> = names.iter().map(String::as_str).collect();
    for _ in 0..29 {
        key(&mut app, KeyCode::Char('j'), now);
    }
    let buf = draw(&mut app);
    assert_eq!(selected_among(&mut app, &ids), "lead-29", "the last run is selected");
    let tree: String = (LEAD_ROW..buf.area.height).map(|y| row(&buf, y)).collect();
    assert!(tree.contains("lead-29"), "the last run's row is on screen: {tree}");
    assert!(!tree.contains("lead-00"), "the first run scrolled off the top");
}
