//! The run panel's width through the app: a drag of its divider sets it (clamped to 20 to 65 percent), Alt+< and Alt+>
//! step it by four, the host's save hook gets each width the user sets, a width given at start is drawn, and a press
//! in the chat still selects.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};

const WIDE: (u16, u16) = (100, 24);
/// The panel's border column on a `WIDE` screen at the default 28 percent.
const DEFAULT_BORDER: u16 = 71;
const PARAGRAPH: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma";

/// An app with one assistant message and a run panel with one running lead.
fn app_with_panel(now: Instant) -> App {
    let mut app = App::new(Theme::default());
    with_message_and_run(&mut app, now);
    app
}

fn with_message_and_run(app: &mut App, now: Instant) {
    let message = AssistantMessage {
        content: vec![ContentBlock::text(PARAGRAPH)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message)),
        },
        now,
    );
    let run = RunNode {
        pid: None,
        id: "runner-zz".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: PathBuf::from("/w"),
        worktree: None,
        output: PathBuf::from("/w/out.md"),
        started_ms: 1_700_000_000_000,
        ended_ms: None,
        turns: 2,
        tool_calls: 4,
        tokens: 3_400,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: "reading src/lib.rs".into(),
        question: None,
        children: vec![],
    };
    app.handle_ui(UiRequest::SetRuns(vec![run]), now);
}

/// Draws `app` on a `WIDE` terminal; returns the buffer.
fn draw(app: &mut App) -> Buffer {
    let (width, height) = WIDE;
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The column of the run panel's border: the column with the most `┃` cells (the divider's double line).
fn border_column(buf: &Buffer) -> u16 {
    let area = buf.area;
    let count = |x: u16| (area.y..area.bottom()).filter(|&y| buf[(x, y)].symbol() == "┃").count();
    // The divider is a double line in its left column, the right column is blank: the panel's border is the left one.
    let most = (area.x..area.right()).map(count).max().unwrap_or(0);
    (area.x..area.right())
        .find(|&x| most > 3 && count(x) == most)
        .expect("a border column")
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn press(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(mouse(MouseEventKind::Down(MouseButton::Left), column, row), now);
}

fn drag(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(mouse(MouseEventKind::Drag(MouseButton::Left), column, row), now);
}

fn release(app: &mut App, column: u16, row: u16, now: Instant) {
    app.handle_terminal(mouse(MouseEventKind::Up(MouseButton::Left), column, row), now);
}

fn alt(app: &mut App, c: char, now: Instant) {
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)), now);
}

/// The widths the save hook got, in order.
type Saved = Arc<Mutex<Vec<u16>>>;

/// Records every width the save hook gets.
fn recorder() -> (Saved, Box<dyn Fn(u16)>) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&saved);
    (saved, Box::new(move |pct| sink.lock().expect("lock").push(pct)))
}

#[test]
fn drag_of_the_divider_sets_the_panel_width() {
    let now = Instant::now();
    let mut app = app_with_panel(now);
    let buf = draw(&mut app);
    assert_eq!(border_column(&buf), DEFAULT_BORDER, "the default is 28 percent");

    // The divider's first column at 60 on a 100 columns screen: the panel is 40 columns, 39 percent of them plus the divider's extra column.
    press(&mut app, DEFAULT_BORDER, 5, now);
    drag(&mut app, 60, 5, now);
    release(&mut app, 60, 5, now);
    assert_eq!(app.rail_width_pct(), 39);
    assert_eq!(border_column(&draw(&mut app)), 60, "the divider followed the pointer");
}

#[test]
fn drag_is_clamped_to_twenty_and_sixty_five_percent() {
    let now = Instant::now();
    let mut app = app_with_panel(now);
    draw(&mut app);

    press(&mut app, DEFAULT_BORDER, 5, now);
    drag(&mut app, 99, 5, now);
    assert_eq!(
        app.rail_width_pct(),
        spidair_tui::panel::side::WIDTH_MIN_PCT,
        "narrowest is a legible column"
    );
    drag(&mut app, 0, 5, now);
    assert_eq!(app.rail_width_pct(), 65, "widest is 65 percent");
    release(&mut app, 0, 5, now);
}

#[test]
fn alt_angle_keys_step_the_width_by_four() {
    let now = Instant::now();
    let mut app = app_with_panel(now);
    draw(&mut app);

    // The panel starts at 28 %: one step down is the 26 % floor, then two steps up are 8 % wider.
    alt(&mut app, '<', now);
    assert_eq!(app.rail_width_pct(), 26, "Alt+< stops at the narrowest column");
    alt(&mut app, '>', now);
    alt(&mut app, '>', now);
    assert_eq!(app.rail_width_pct(), 34, "Alt+> grows by four");
    for _ in 0..10 {
        alt(&mut app, '<', now);
    }
    assert_eq!(
        app.rail_width_pct(),
        spidair_tui::panel::side::WIDTH_MIN_PCT,
        "the keys stop at the narrowest column"
    );
    for _ in 0..20 {
        alt(&mut app, '>', now);
    }
    assert_eq!(app.rail_width_pct(), 65, "and at 65 percent");
}

#[test]
fn alt_keys_without_a_panel_are_not_taken() {
    let now = Instant::now();
    let mut app = App::new(Theme::default());
    alt(&mut app, '<', now);
    assert_eq!(app.rail_width_pct(), 28);
}

#[test]
fn width_changes_are_handed_to_the_save_hook() {
    let now = Instant::now();
    let (saved, save) = recorder();
    let mut app = app_with_panel(now).with_rail_width(28, save);
    draw(&mut app);

    // A press on the divider without a move changes nothing and saves nothing.
    press(&mut app, DEFAULT_BORDER, 5, now);
    release(&mut app, DEFAULT_BORDER, 5, now);
    assert!(
        saved.lock().expect("lock").is_empty(),
        "a click on the divider saves nothing"
    );

    press(&mut app, DEFAULT_BORDER, 5, now);
    drag(&mut app, 60, 5, now);
    assert!(
        saved.lock().expect("lock").is_empty(),
        "the drag saves on release, not on each move"
    );
    release(&mut app, 60, 5, now);
    alt(&mut app, '>', now);
    assert_eq!(*saved.lock().expect("lock"), vec![39, 43]);
}

#[test]
fn alt_minus_and_equals_are_handed_to_the_save_hook_like_the_angle_keys() {
    let now = Instant::now();
    let (saved, save) = recorder();
    let mut app = app_with_panel(now).with_rail_width(28, save);
    draw(&mut app);
    alt(&mut app, '=', now);
    alt(&mut app, '-', now);
    assert_eq!(*saved.lock().expect("lock"), vec![32, 28]);
}

#[test]
fn a_width_given_at_start_is_drawn() {
    let now = Instant::now();
    let (_, save) = recorder();
    // The host sets the width before the app's first frame, as it does at start.
    let mut app = App::new(Theme::default()).with_rail_width(40, save);
    with_message_and_run(&mut app, now);
    assert_eq!(app.rail_width_pct(), 40);
    assert_eq!(
        border_column(&draw(&mut app)),
        59,
        "40 percent of the columns plus the divider's extra one"
    );
}

#[test]
fn a_press_in_the_chat_still_selects() {
    let now = Instant::now();
    let mut app = app_with_panel(now);
    let buf = draw(&mut app);
    let row = (0..buf.area.height)
        .find(|&y| (0..DEFAULT_BORDER).any(|x| buf[(x, y)].symbol() == "a"))
        .expect("a chat row");

    press(&mut app, 1, row, now);
    drag(&mut app, 30, row, now);
    release(&mut app, 30, row, now);
    assert_eq!(app.rail_width_pct(), 28, "the panel keeps its width");
    let shown = draw(&mut app);
    assert!(
        shown[(1, row)].modifier.contains(Modifier::REVERSED),
        "the chat text is highlighted by the drag"
    );
}
