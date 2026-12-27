//! In-app mouse selection through the app: a drag copies the text of the pane it starts in (chat rows with their
//! wrapping undone, or the run panel without its divider), the highlight follows the drag, a scroll keeps the text
//! of a chat selection, a press on the pane divider starts nothing, and the copy goes out as OSC 52 bytes.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};

const NARROW: (u16, u16) = (60, 20);
const WIDE: (u16, u16) = (100, 24);
/// The first column of the run panel on a `WIDE` screen (28 percent wide, the panel's border column).
const PANEL_X: u16 = 72;
const PARAGRAPH: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma";

/// An app holding one assistant message with `text` (its paragraphs separated by blank lines).
fn app_with(text: &str, now: Instant) -> App {
    let mut app = App::new(Theme::default());
    let message = AssistantMessage {
        content: vec![ContentBlock::text(text)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message)),
        },
        now,
    );
    app
}

/// A run panel with one running lead (its task is the row the tests look for).
fn with_run(app: &mut App, now: Instant) {
    with_run_task(app, "map the crate", now);
}

/// As [`with_run`], with the lead's task.
fn with_run_task(app: &mut App, task: &str, now: Instant) {
    let run = RunNode {
        pid: None,
        id: "runner-zz".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: task.into(),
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

/// Draws `app` on a `size` terminal; returns the buffer.
fn draw(app: &mut App, (width, height): (u16, u16)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The rows of `buf` as text, trailing blanks trimmed.
fn rows(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The first screen row containing `needle`.
fn row_of(buf: &Buffer, needle: &str) -> u16 {
    let at = rows(buf).iter().position(|r| r.contains(needle));
    u16::try_from(at.expect("a row with the text")).expect("row")
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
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

/// The OSC 52 sequence the app queued for the terminal, as the text it carries (none when nothing was queued).
fn copied(app: &mut App) -> Option<String> {
    let bytes = app.take_terminal_bytes();
    let text = String::from_utf8(bytes).expect("utf-8 bytes");
    let body = text.strip_prefix("\x1b]52;c;")?.strip_suffix('\x07')?;
    let decoded = STANDARD.decode(body).expect("base64");
    Some(String::from_utf8(decoded).expect("utf-8 text"))
}

#[test]
fn chat_drag_across_wrapped_lines_copies_the_paragraph() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    let buf = draw(&mut app, NARROW);
    let (first, last) = (row_of(&buf, "alpha"), row_of(&buf, "sigma"));
    assert!(last > first, "the paragraph wraps over several rows");

    press(&mut app, 1, first, now);
    drag(&mut app, 59, last, now);
    let shown = draw(&mut app, NARROW);
    assert!(
        shown[(5, first)].modifier.contains(Modifier::REVERSED),
        "the first row is highlighted while dragging"
    );
    assert!(
        shown[(5, last)].modifier.contains(Modifier::REVERSED),
        "the last row is highlighted"
    );
    assert_eq!(copied(&mut app), None, "nothing is copied before the release");

    release(&mut app, 59, last, now);
    assert_eq!(copied(&mut app).as_deref(), Some(PARAGRAPH));
}

#[test]
fn copy_sequence_is_osc52_with_the_base64_text() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    let buf = draw(&mut app, NARROW);
    let (first, last) = (row_of(&buf, "alpha"), row_of(&buf, "sigma"));
    press(&mut app, 1, first, now);
    drag(&mut app, 59, last, now);
    release(&mut app, 59, last, now);
    let bytes = app.take_terminal_bytes();
    let expected = format!("\x1b]52;c;{}\x07", STANDARD.encode(PARAGRAPH));
    assert_eq!(bytes, expected.into_bytes());
    assert!(app.take_terminal_bytes().is_empty(), "the bytes go out once");
}

#[test]
fn panel_drag_copies_only_panel_text_not_the_divider() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    with_run(&mut app, now);
    let buf = draw(&mut app, WIDE);
    let run_row = row_of(&buf, "map the crate");
    let last = WIDE.1 - 2;
    // The divider takes PANEL_X and PANEL_X + 1: the body starts at PANEL_X + 2.
    press(&mut app, PANEL_X + 2, run_row, now);
    drag(&mut app, WIDE.0 - 1, last, now);
    release(&mut app, WIDE.0 - 1, last, now);
    let text = copied(&mut app).expect("the panel text is copied");
    assert!(text.contains("map the crate"), "the run's row is copied: {text:?}");
    // The tree's guides are "└──"; the body's separator (when runs have finished) is a rule of "──" with its label.
    assert!(!text.contains("finished"), "no separator here: {text:?}");
    assert!(!text.contains('├'), "no divider is copied: {text:?}");
    assert!(!text.contains("alpha"), "chat text is not copied: {text:?}");
    assert!(!text.contains(['│', '┃']), "the border is not copied: {text:?}");
}

/// A wide character covers two cells: the copy has it once, with no space after it.
#[test]
fn a_copy_of_wide_text_from_the_panel_adds_no_spaces() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    with_run_task(&mut app, "日本語 task", now);
    let buf = draw(&mut app, WIDE);
    let run_row = row_of(&buf, "task");
    press(&mut app, PANEL_X + 2, run_row, now);
    drag(&mut app, WIDE.0 - 1, run_row, now);
    release(&mut app, WIDE.0 - 1, run_row, now);
    let text = copied(&mut app).expect("the panel text is copied");
    assert!(text.contains("日本語 task"), "{text:?}");
}

#[test]
fn selection_started_in_chat_copies_no_panel_text() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    with_run(&mut app, now);
    let buf = draw(&mut app, WIDE);
    let (first, last) = (row_of(&buf, "alpha"), row_of(&buf, "sigma"));
    press(&mut app, 1, first, now);
    // The pointer ends over the panel: the chat selection clamps to the chat's right edge.
    drag(&mut app, PANEL_X + 5, last, now);
    release(&mut app, PANEL_X + 5, last, now);
    let text = copied(&mut app).expect("the chat text is copied");
    assert_eq!(text, PARAGRAPH);
    assert!(!text.contains("running") && !text.contains("runner"), "{text:?}");
}

#[test]
fn selection_across_a_scroll_keeps_its_text() {
    let now = Instant::now();
    let mut text = String::new();
    for i in 0..14 {
        let _ = write!(text, "paragraph number {i:02} keeps its words\n\n");
    }
    let mut app = app_with(&text, now);
    let buf = draw(&mut app, NARROW);
    let target = "paragraph number 10";
    let row = row_of(&buf, target);
    press(&mut app, 1, row, now);
    // The wheel moves the content down one row (`panel.wheelLines`): the same paragraph now sits one row lower.
    app.handle_terminal(mouse(MouseEventKind::ScrollUp, 30, 5), now);
    let moved = draw(&mut app, NARROW);
    let below = row + 1;
    assert!(
        rows(&moved)[usize::from(below)].contains(target),
        "the scroll moved the text"
    );
    drag(&mut app, 59, below, now);
    release(&mut app, 59, below, now);
    assert_eq!(
        copied(&mut app).as_deref(),
        Some("paragraph number 10 keeps its words"),
        "the selection copies the paragraph it started on, not the rows under the pointer"
    );
}

#[test]
fn press_on_the_divider_starts_nothing() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    with_run(&mut app, now);
    let buf = draw(&mut app, WIDE);
    let row = row_of(&buf, "map the crate");
    for column in [PANEL_X, PANEL_X + 1] {
        press(&mut app, column, row, now);
        drag(&mut app, 95, row + 3, now);
        release(&mut app, 95, row + 3, now);
        assert_eq!(
            copied(&mut app),
            None,
            "a press on divider column {column} copies nothing"
        );
        let shown = draw(&mut app, WIDE);
        let highlighted = (0..WIDE.0).any(|x| shown[(x, row)].modifier.contains(Modifier::REVERSED));
        assert!(!highlighted, "no highlight is drawn");
    }
}

#[test]
fn a_selection_dragged_over_the_divider_copies_no_border() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    with_run(&mut app, now);
    let buf = draw(&mut app, WIDE);
    let run_row = row_of(&buf, "map the crate");
    // From the task's first word back onto the divider: the copy starts at the body's first cell, after the divider.
    let word = col_of(&buf, run_row, "map");
    let body: String = (PANEL_X + 1..=word + 2).map(|x| buf[(x, run_row)].symbol()).collect();
    assert!(body.ends_with("map"), "{body:?}");
    press(&mut app, word + 2, run_row, now);
    drag(&mut app, PANEL_X, run_row, now);
    release(&mut app, PANEL_X, run_row, now);
    let text = copied(&mut app).unwrap_or_default();
    assert_eq!(text, body);
    assert!(
        !text.contains(['│', '┃', '┃']),
        "the divider's columns are not copied: {text:?}"
    );
}

#[test]
fn a_click_selects_nothing() {
    let now = Instant::now();
    let mut app = app_with(PARAGRAPH, now);
    let buf = draw(&mut app, NARROW);
    let row = row_of(&buf, "alpha");
    press(&mut app, 3, row, now);
    release(&mut app, 3, row, now);
    assert_eq!(copied(&mut app), None);
}

/// The join heuristic: a wrapped row continues the one above when the next word did not fit on it.
#[test]
fn soft_join_follows_greedy_word_wrapping() {
    use spidair_tui::transcript::soft_join;
    // "one two three" fills 13 of 20 columns; "four" would fit (13 + 1 + 4 <= 20): a hard break.
    assert_eq!(soft_join(" one two three", " four", 20), None);
    // "aaaa bbbb cccc dddd" is 19 wide; "eeee" (19 + 1 + 4 > 20) did not fit: a wrapped line.
    assert_eq!(soft_join(" aaaa bbbb cccc dddd", " eeee", 20), Some(" "));
    // A word wider than a whole line, after a full row: cut by the layout, joined without a space.
    assert_eq!(
        soft_join(" aaaaaaaaaaaaaaaaaaaa", " bbbbbbbbbbbbbbbbbbbbbbbbb", 20),
        Some("")
    );
    // Structure starts a row of its own.
    assert_eq!(soft_join(" aaaa bbbb cccc dddd", " - eeee", 20), None);
    assert_eq!(soft_join(" aaaa bbbb cccc dddd", " 2. eeee", 20), None);
    // A table row never joins.
    assert_eq!(soft_join(" │ a │ b │", " │ c │ d │", 20), None);
    // A quote's gutter is not text: the rows of one quoted paragraph join.
    assert_eq!(soft_join(" │ aaaa bbbb cccc dddd", " │ eeee", 22), Some(" "));
}

/// The first screen column of `needle` on screen row `row` (cells, not bytes).
fn col_of(buf: &Buffer, row: u16, needle: &str) -> u16 {
    let line = &rows(buf)[usize::from(row)];
    let at = line.find(needle).expect("the text on that row");
    u16::try_from(line[..at].chars().count()).expect("a column")
}

/// The app of a prompt selection: one long prompt line, the transcript empty. Returns the app and the drawn buffer.
fn prompt_app(text: &str, size: (u16, u16)) -> (App, Buffer) {
    let mut app = App::new(Theme::default());
    app.editor_mut().set_text(text);
    let buf = draw(&mut app, size);
    (app, buf)
}

#[test]
fn a_drag_over_the_prompt_copies_the_prompt_text() {
    const PROMPT: &str = "the prompt line is selectable too";
    let now = Instant::now();
    let (mut app, buf) = prompt_app(PROMPT, WIDE);
    let row = row_of(&buf, "the prompt line");
    // The frame's first item is 3 cells wide ("│  "): the prompt's first char sits at column 3.
    let first = col_of(&buf, row, "the prompt line");
    assert_eq!(first, 3, "the prompt text starts after the frame's chrome");

    press(&mut app, first, row, now);
    drag(&mut app, first + 3, row, now);
    let shown = draw(&mut app, WIDE);
    for x in first..first + 4 {
        assert!(
            shown[(x, row)].modifier.contains(Modifier::REVERSED),
            "the dragged cells are highlighted at {x}"
        );
    }
    assert!(
        !shown[(first + 4, row)].modifier.contains(Modifier::REVERSED),
        "the cell after the focus is not"
    );
    assert!(
        !shown[(first - 1, row)].modifier.contains(Modifier::REVERSED),
        "the frame's chrome is not highlighted"
    );
    assert_eq!(copied(&mut app), None, "nothing is copied before the release");

    release(&mut app, first + 3, row, now);
    assert_eq!(copied(&mut app).as_deref(), Some("the "));
    // A selection never edits the buffer: the prompt still holds the whole line.
    assert_eq!(app.editor_mut().text(), PROMPT);
}

#[test]
fn a_prompt_drag_over_a_wrapped_line_keeps_the_line_and_the_click_on_a_border_starts_nothing() {
    const PROMPT: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi";
    let now = Instant::now();
    let (mut app, buf) = prompt_app(PROMPT, NARROW);
    let first = row_of(&buf, "alpha");
    let last = row_of(&buf, "omicron");
    assert!(last > first, "the prompt wraps over several rows");

    // A press on the frame's top border selects nothing: no highlight, no copy.
    press(&mut app, 5, first - 1, now);
    drag(&mut app, 10, last, now);
    release(&mut app, 10, last, now);
    assert_eq!(copied(&mut app), None, "the border press copies nothing");

    // From the first char of the line to the right edge of its last row: a drag past the end of the line stops at it.
    press(&mut app, 3, first, now);
    drag(&mut app, 57, last, now);
    release(&mut app, 57, last, now);
    let text = copied(&mut app).expect("the prompt text is copied");
    // The rows of one wrapped line join without a newline: the copy is the buffer line, not the screen's rows.
    assert!(text.starts_with("alpha beta gamma delta"), "{text:?}");
    assert!(
        !text.contains('\n'),
        "a wrapped prompt line copies as one line: {text:?}"
    );
    assert_eq!(text, PROMPT, "the whole line, the wrap undone");
}
