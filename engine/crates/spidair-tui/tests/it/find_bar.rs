//! The find bar in the app shell: Ctrl+F over the transcript and over the edit pane's file, the counter, the steps that
//! wrap, the highlights (the current match stronger), the collapsed call it widens, new output counted while the bar is
//! open, the clicks on `^`/`v`/`Done`, and a narrow screen that drops `Done` first.

use std::fs;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::overlay::Overlay;
use spidair_tui::overlay::login::LoginPanel;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, ToolOutput, UserMessage};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 24;

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers, now: Instant) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), now);
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        key(app, KeyCode::Char(c), KeyModifiers::NONE, now);
    }
}

/// The screen at [`WIDTH`] x [`HEIGHT`], trailing blanks trimmed.
fn buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn screen(app: &mut App) -> String {
    rows(&buffer(app, WIDTH, HEIGHT)).join("\n")
}

fn prompt(app: &mut App, now: Instant, text: &str) {
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new(text))),
        },
        now,
    );
}

fn answer(app: &mut App, now: Instant, text: &str) {
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(text)],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            })),
        },
        now,
    );
}

/// A call that ran and produced `output`.
fn call(app: &mut App, now: Instant, name: &str, command: &str, output: &str) {
    app.handle_agent(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: "t1".into(),
            tool_name: name.into(),
            args: serde_json::json!({ "command": command }),
        },
        now,
    );
    app.handle_agent(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: "t1".into(),
            tool_name: name.into(),
            result: ToolOutput::text(output),
            duration_ms: Some(12),
        },
        now,
    );
}

/// An idle app whose transcript holds `needle` twice: in the prompt and in the answer.
fn needle_app() -> (App, Instant) {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    prompt(&mut app, now, "find the needle here");
    answer(&mut app, now, "The needle is in the haystack.");
    prompt(&mut app, now, "nothing here");
    let now = now + Duration::from_secs(5);
    app.tick(now);
    (app, now)
}

/// The bar's row (the one with its icon), as text.
fn bar_row(app: &mut App) -> String {
    rows(&buffer(app, WIDTH, HEIGHT))
        .into_iter()
        .find(|row| row.contains(ICON))
        .unwrap_or_default()
}

/// The column a piece of a row starts at (a `str::find` offset is in bytes).
fn column(row: &str, what: &str) -> usize {
    row.find(what).map_or(0, |at| row[..at].chars().count())
}

/// The bar's icon (the unicode mode's search mark, the default).
const ICON: char = '?';

#[test]
fn ctrl_f_opens_the_bar_and_esc_closes_it() {
    let (mut app, now) = needle_app();
    let before = screen(&mut app);
    assert!(!before.contains("0/0"), "no bar before ctrl+f:\n{before}");
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    let open = screen(&mut app);
    assert!(open.contains("0/0"), "the bar is open:\n{open}");
    assert!(open.contains("Done"), "the bar shows Done:\n{open}");
    type_text(&mut app, "needle", now);
    let found = screen(&mut app);
    assert!(found.contains("1/2"), "two matches, the first current:\n{found}");
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE, now);
    let closed = screen(&mut app);
    assert!(!closed.contains("1/2"), "the bar is gone:\n{closed}");
    assert_eq!(closed.lines().count(), before.lines().count());
}

/// Ctrl+Shift+F opens the same bar (Pi's alt-screen search key).
#[test]
fn ctrl_shift_f_opens_the_bar_too() {
    let (mut app, now) = needle_app();
    key(
        &mut app,
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        now,
    );
    assert!(screen(&mut app).contains("0/0"));
}

/// Typed keys go to the query: the prompt keeps its text, and the agent's own keys are the bar's while it is open.
#[test]
fn the_bar_takes_the_typed_keys() {
    let (mut app, now) = needle_app();
    app.editor_mut().set_text("draft");
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    assert_eq!(app.editor_mut().text(), "draft");
    // Ctrl+O would expand the tools; here it is swallowed and the query keeps its text.
    key(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL, now);
    let shown = screen(&mut app);
    assert!(shown.contains("1/2"), "{shown}");
    assert!(
        !shown.contains("Tool output:"),
        "ctrl+o did not reach the app:\n{shown}"
    );
}

#[test]
fn the_steps_wrap_and_the_counter_follows() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    assert!(bar_row(&mut app).contains("1/2"));
    key(&mut app, KeyCode::Down, KeyModifiers::NONE, now);
    assert!(bar_row(&mut app).contains("2/2"), "down: the next match");
    key(&mut app, KeyCode::Down, KeyModifiers::NONE, now);
    assert!(bar_row(&mut app).contains("1/2"), "down again wraps");
    key(&mut app, KeyCode::Up, KeyModifiers::NONE, now);
    assert!(bar_row(&mut app).contains("2/2"), "up: the previous, wrapping");
    key(&mut app, KeyCode::Enter, KeyModifiers::SHIFT, now);
    assert!(bar_row(&mut app).contains("1/2"), "shift+enter: previous");
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
    assert!(bar_row(&mut app).contains("2/2"), "enter: next");
}

#[test]
fn a_query_with_no_match_says_so() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "xyzzy", now);
    assert!(bar_row(&mut app).contains("no matches"));
    assert_snapshot!(screen(&mut app));
}

#[test]
fn the_bar_with_matches_snapshot() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "the", now);
    assert_snapshot!(screen(&mut app));
}

/// Draws until the screen shows `text`: the pane reads the file on a thread of its own.
fn wait_for(app: &mut App, text: &str) -> String {
    let mut drawn = String::new();
    for _ in 0..400 {
        let now = Instant::now();
        app.tick(now);
        drawn = screen(app);
        if drawn.contains(text) {
            return drawn;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the screen never showed {text:?}:\n{drawn}");
}

/// The bar's row on a `width`-column screen.
fn bar_row_in(app: &mut App, width: u16) -> String {
    rows(&buffer(app, width, HEIGHT))
        .into_iter()
        .find(|row| row.contains(ICON))
        .unwrap_or_default()
}

/// A narrow screen keeps the query field and drops `Done` first, then the steps, then the counter.
#[test]
fn a_narrow_screen_drops_done_first() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    let narrow = bar_row_in(&mut app, 26);
    assert!(narrow.contains("1/2"), "the counter stays:\n{narrow}");
    assert!(!narrow.contains("Done"), "Done is dropped:\n{narrow}");
    let tiny = bar_row_in(&mut app, 14);
    assert!(tiny.starts_with(ICON), "the icon stays:\n{tiny}");
    assert!(!tiny.contains("1/2"), "the counter goes too:\n{tiny}");
    assert!(tiny.contains("needle"), "the query stays:\n{tiny}");
    assert_snapshot!("narrow_bar", bar_row_in(&mut app, 26));
}

/// Every match is highlighted; the current one is bolder as well.
#[test]
fn every_match_is_highlighted_and_the_current_one_stronger() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    let theme = Theme::default();
    let buf = buffer(&mut app, WIDTH, HEIGHT);
    let rows = rows(&buf);
    let at: Vec<(u16, u16)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| !row.contains(ICON))
        .filter_map(|(y, row)| {
            let x = u16::try_from(column(row, "needle")).unwrap_or(0);
            let y = u16::try_from(y).unwrap_or(0);
            row.contains("needle").then_some((x, y))
        })
        .collect();
    assert_eq!(at.len(), 2, "two rows hold a match:\n{}", rows.join("\n"));
    for (x, y) in &at {
        assert_eq!(
            buf[(*x, *y)].bg,
            theme.color(spidair_tui::Token::SearchMatchBg),
            "the match at {x},{y} is highlighted"
        );
    }
    let current = at[0];
    let other = at[1];
    assert!(
        buf[current].modifier.contains(Modifier::UNDERLINED),
        "the current match is stronger"
    );
    assert!(!buf[other].modifier.contains(Modifier::UNDERLINED));
}

/// A match inside the output of a collapsed call widens that call while it is current.
#[test]
fn a_match_in_a_collapsed_call_widens_it() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let output: String = (0..8)
        .map(|n| {
            if n == 4 {
                "line 4 holds the buried word".to_owned()
            } else {
                format!("line {n} is plain")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    call(&mut app, now, "bash", "run the thing", &output);
    let now = now + Duration::from_secs(5);
    app.tick(now);
    let collapsed = screen(&mut app);
    assert!(!collapsed.contains("buried"), "collapsed:\n{collapsed}");
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "buried", now);
    let widened = screen(&mut app);
    // The whole output line: the bar's own query field holds "buried" too.
    assert!(
        widened.contains("line 4 holds the buried word"),
        "the current match widened it:\n{widened}"
    );
    assert!(widened.contains("1/1"));
}

/// New output that arrives while the bar is open is counted at the next recheck, and the view stays on the match.
#[test]
fn new_output_is_counted_while_the_bar_is_open() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    assert!(bar_row(&mut app).contains("1/2"));
    answer(&mut app, now, "one more needle below");
    let later = now + Duration::from_millis(300);
    app.tick(later);
    assert!(bar_row(&mut app).contains("1/3"), "the new block counts");
    let shown = screen(&mut app);
    assert!(shown.contains("one more needle below"), "the newest output:\n{shown}");
}

/// The `^`, `v` and `Done` buttons are clickable, and a press elsewhere on the row is swallowed.
#[test]
fn the_buttons_take_a_click() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    let row = bar_row(&mut app);
    let x = |what: &str| u16::try_from(column(&row, what)).unwrap_or(0);
    let press = |app: &mut App, column: u16, now: Instant| {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
            now,
        );
    };
    press(&mut app, x("v"), now);
    assert!(bar_row(&mut app).contains("2/2"), "v: the next match");
    press(&mut app, x("^"), now);
    assert!(bar_row(&mut app).contains("1/2"), "^: the previous match");
    // Column 0 is the bar's icon: no button.
    press(&mut app, 0, now);
    assert!(
        bar_row(&mut app).contains("1/2"),
        "a press beside the buttons is swallowed"
    );
    press(&mut app, x("Done"), now);
    assert!(!screen(&mut app).contains("1/2"), "Done closes the bar");
}

/// With the edit pane on file mode and focused, Ctrl+F searches that file's buffer and the counter follows.
#[test]
fn ctrl_f_in_the_edit_pane_searches_the_open_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.txt");
    fs::write(&path, "alpha\nbeta needle\ngamma\ndelta needle\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let now = Instant::now();
    let _ = buffer(&mut app, WIDTH, HEIGHT);
    type_text(&mut app, &format!("/edit {}", path.display()), now);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
    let shown = wait_for(&mut app, "beta needle");
    assert!(shown.contains("notes.txt"), "the pane is open:\n{shown}");
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, "needle", now);
    assert!(bar_row(&mut app).contains("1/2"), "the file's two matches");
    assert_snapshot!(bar_row(&mut app));
    key(&mut app, KeyCode::Down, KeyModifiers::NONE, now);
    assert!(bar_row(&mut app).contains("2/2"));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE, now);
    assert!(!screen(&mut app).contains("2/2"));
}

/// A paste while the bar has the keys is the query's, its line ends as spaces: it used to go into the prompt.
#[test]
fn a_paste_goes_into_the_query() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    app.handle_terminal(Event::Paste("needle\r".into()), now);
    assert!(bar_row(&mut app).contains("needle"), "{}", bar_row(&mut app));
    assert!(
        bar_row(&mut app).contains("1/"),
        "it is searched: {}",
        bar_row(&mut app)
    );
    assert_eq!(app.editor_mut().text(), "", "nothing reaches the prompt");
}

/// The bar opened from a file being edited: the paste is the query's and the file is not changed.
#[test]
fn a_paste_into_the_query_does_not_edit_the_open_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.txt");
    fs::write(&path, "alpha\nbeta needle\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let now = Instant::now();
    let _ = buffer(&mut app, WIDTH, HEIGHT);
    type_text(&mut app, &format!("/edit {}", path.display()), now);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
    wait_for(&mut app, "beta needle");
    key(&mut app, KeyCode::Char('i'), KeyModifiers::NONE, now);
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    app.handle_terminal(Event::Paste("needle".into()), now);
    assert!(bar_row(&mut app).contains("1/1"), "{}", bar_row(&mut app));
    let shown = screen(&mut app);
    assert_eq!(
        shown.matches("needle").count(),
        2,
        "the query and the file's own:\n{shown}"
    );
}

/// A query wider than its field shows the part the caret is in, and the caret is on its cell.
#[test]
fn a_long_query_scrolls_with_its_caret() {
    let (mut app, now) = needle_app();
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL, now);
    type_text(&mut app, &format!("start{}", "abcdefghij".repeat(12)), now);
    type_text(&mut app, "TAIL", now);
    assert!(bar_row(&mut app).contains("TAIL"), "{}", bar_row(&mut app));
    key(&mut app, KeyCode::Home, KeyModifiers::NONE, now);
    let row = bar_row(&mut app);
    assert!(row.contains("start") && !row.contains("TAIL"), "{row}");
}

/// A panel open in front of the file being edited takes its own paste: the unsaved buffer behind it does not.
#[test]
fn a_paste_reaches_the_open_file_only_with_no_panel_in_front() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.txt");
    fs::write(&path, "alpha\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let now = Instant::now();
    let _ = buffer(&mut app, WIDTH, HEIGHT);
    type_text(&mut app, &format!("/edit {}", path.display()), now);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
    wait_for(&mut app, "alpha");
    key(&mut app, KeyCode::Char('i'), KeyModifiers::NONE, now);
    app.handle_terminal(Event::Paste("pasted-once ".into()), now);
    assert!(screen(&mut app).contains("pasted-once alpha"), "{}", screen(&mut app));
    app.open_overlay(Overlay::Login(LoginPanel::new(&[], &[])));
    app.handle_terminal(Event::Paste("behind".into()), now);
    app.open_overlay(Overlay::Login(LoginPanel::new(&[], &[])));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE, now);
    assert!(!screen(&mut app).contains("behind"), "{}", screen(&mut app));
}
