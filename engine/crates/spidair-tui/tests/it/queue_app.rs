//! The queue of the running agent in the app: the lines above the editor that show what is queued, and Alt+Up, which
//! takes the queued messages back into the editor (Node's `Steering:` / `Follow-up:` lines and the restore).

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::keys::{Action, Keymap};
use spidair_types::AgentEvent;

/// The screen as text, trailing blanks trimmed per row.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), now)
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), KeyModifiers::NONE, now), None);
    }
}

fn queue(app: &mut App, steering: &[&str], follow_up: &[&str], now: Instant) {
    app.handle_agent(
        &AgentEvent::QueueUpdate {
            steering: steering.iter().map(|t| (*t).to_owned()).collect(),
            follow_up: follow_up.iter().map(|t| (*t).to_owned()).collect(),
        },
        now,
    );
}

#[test]
fn queued_messages_show_above_the_editor_with_the_restore_hint() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    queue(&mut app, &["draft"], &["later"], now);
    let shown = screen(&mut app, 100, 24);
    assert!(shown.contains("Steering: draft"), "{shown}");
    assert!(shown.contains("Follow-up: later"), "{shown}");
    assert!(shown.contains("Alt+Up to edit all queued messages"), "{shown}");
    assert!(shown.contains("esc esc to interrupt the agent and send now"), "{shown}");

    queue(&mut app, &[], &[], now);
    let shown = screen(&mut app, 100, 24);
    assert!(!shown.contains("Steering: draft"), "the queue left the screen: {shown}");
    assert!(!shown.contains("Alt+Up to edit"), "{shown}");
}

#[test]
fn the_queue_hint_says_esc_again_to_stop_after_one_esc_and_reverts_after_the_window() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    queue(&mut app, &["draft"], &[], now);
    assert_eq!(
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE, now),
        Some(AppCommand::InterruptTools),
        "the first esc only arms the stop"
    );
    let armed = screen(&mut app, 100, 24);
    assert!(
        armed.contains("↳ Alt+Up to edit all queued messages · esc again to stop"),
        "{armed}"
    );
    assert!(!armed.contains("send now"), "{armed}");
    app.tick(now + Duration::from_millis(1100));
    let reverted = screen(&mut app, 100, 24);
    assert!(
        reverted.contains("esc esc to interrupt the agent and send now"),
        "{reverted}"
    );
}

#[test]
fn alt_up_asks_for_the_queue_and_the_answer_goes_into_the_editor_ahead_of_its_text() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    type_text(&mut app, "mine", now);
    assert_eq!(
        press(&mut app, KeyCode::Up, KeyModifiers::ALT, now),
        Some(AppCommand::Dequeue),
        "Alt+Up leaves the queue to the host"
    );
    app.handle_ui(UiRequest::Dequeued(vec!["draft".into(), "later".into()]), now);
    let shown = screen(&mut app, 100, 24);
    assert!(shown.contains("Restored 2 queued messages to editor"), "{shown}");
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now),
        Some(AppCommand::Prompt("draft\n\nlater\n\nmine".into())),
        "the restored messages are the editor's text, to send or edit"
    );
}

#[test]
fn alt_up_with_nothing_queued_says_so() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(UiRequest::Dequeued(Vec::new()), now);
    assert!(
        screen(&mut app, 100, 24).contains("No queued messages to restore"),
        "the answer shows as a notice"
    );
}

#[test]
fn the_restore_key_is_alt_up_and_its_label_is_capitalised_as_the_hints_spell_it() {
    assert_eq!(Keymap::defaults().label(Action::Dequeue).as_deref(), Some("Alt+Up"));
}

/// One running subagent: it opens the side panel's Agents view, so the column is drawn beside the transcript.
fn with_side_panel(app: &mut App, now: Instant) {
    let run = RunNode {
        pid: None,
        id: "scout".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: std::path::PathBuf::from("/w"),
        worktree: None,
        output: std::path::PathBuf::from("/w/out.md"),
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

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    term.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// The side panel's divider: the first column of the divider (`┃`) in the top row.
fn divider_x(buf: &Buffer) -> u16 {
    (0..buf.area.width)
        .find(|&x| buf[(x, 0)].symbol() == "┃")
        .unwrap_or_else(|| panic!("the side panel divider"))
}

/// The rows of the band above the editor: from the first `Steering:` or `Follow-up:` row to the hint.
fn queue_band(buf: &Buffer) -> Vec<u16> {
    let rows: Vec<u16> = (0..buf.area.height).collect();
    let first = rows
        .iter()
        .copied()
        .find(|&y| row_text(buf, y).contains("Steering:"))
        .unwrap_or_else(|| panic!("a steering row"));
    let hint = rows
        .iter()
        .copied()
        .find(|&y| row_text(buf, y).contains("↳"))
        .unwrap_or_else(|| panic!("the hint row"));
    (first..=hint).collect()
}

#[test]
fn a_long_steering_message_wraps_left_of_the_side_panel() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.fix_draw_clock(Some(now));
    app.handle_agent(&AgentEvent::AgentStart, now);
    with_side_panel(&mut app, now);
    let long = "steering ".repeat(30);
    queue(&mut app, &[&long], &[], now);
    let buf = draw(&mut app, 100, 24);
    let divider = divider_x(&buf);
    let band = queue_band(&buf);
    for &y in &band {
        let beside: String = (divider..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(
            beside.trim(),
            "",
            "row {y} runs under the side panel: {}",
            row_text(&buf, y)
        );
    }
    let message_rows = band.len() - 1;
    assert_eq!(
        message_rows, 3,
        "the message wraps to three lines, then the hint: {band:?}"
    );
    assert!(
        row_text(&buf, band[2]).trim_end().ends_with('…'),
        "the last line is cut with an ellipsis"
    );
    let hint = row_text(&buf, *band.last().unwrap_or(&0));
    assert!(hint.contains("Alt+Up to edit"), "the hint keeps its start: {hint}");
    assert_snapshot!(screen(&mut app, 100, 24));
}

#[test]
fn a_message_that_fits_the_transcript_stays_on_one_line_when_the_panel_is_hidden() {
    let text = "word ".repeat(17).trim_end().to_owned();
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    queue(&mut app, &[&text], &[], now);
    let buf = draw(&mut app, 100, 24);
    assert_eq!(
        queue_band(&buf).len(),
        2,
        "one message line and the hint, the full width is the transcript's"
    );

    with_side_panel(&mut app, now);
    let buf = draw(&mut app, 100, 24);
    assert_eq!(
        queue_band(&buf).len(),
        3,
        "beside the panel the same message wraps to two lines"
    );
}

#[test]
fn the_queue_band_stays_left_of_the_rail_on_a_narrow_screen() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    with_side_panel(&mut app, now);
    let long = "steering ".repeat(30);
    queue(&mut app, &[&long], &["later"], now);
    let buf = draw(&mut app, 60, 20);
    let divider = divider_x(&buf);
    let band = queue_band(&buf);
    for &y in &band {
        let beside: String = (divider..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        assert_eq!(beside.trim(), "", "row {y} runs under the rail: {}", row_text(&buf, y));
    }
    assert!(
        row_text(&buf, *band.last().unwrap_or(&0)).contains("↳"),
        "the hint is the band's last row"
    );
}
