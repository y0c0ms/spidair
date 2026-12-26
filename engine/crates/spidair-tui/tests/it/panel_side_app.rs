//! The side panel in the app: the column shows the view that has something to show, the keys and the mouse switch,
//! resize and select inside it, the Files tab's dot after a run, and low motion. Driven through the app's terminal
//! events on a `TestBackend`; the Files tab reads a real git repository in a temp directory.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::UserMessage;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::agents::AgentsView;
use spidair_tui::panel::side::files::FilesView;
use spidair_tui::panel::side::icons::{self, ViewIcon};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, ImageContent, Message, ToolResultMessage};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;
/// The divider column of the side panel on a `WIDTH`-column screen at the default 28 percent.
const DIVIDER_X: u16 = WIDTH - 28;

/// An app with low motion: a view switch is instant.
fn quiet() -> App {
    App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true))
}

fn run(id: &str, task: &str, status: RunStatus) -> RunNode {
    RunNode {
        pid: None,
        id: id.into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: task.into(),
        status,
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
    }
}

/// A quiet app whose Agents view holds `runs`: the side column is drawn.
fn app_with_runs(runs: Vec<RunNode>) -> App {
    let mut app = quiet();
    app.handle_ui(UiRequest::SetRuns(runs), Instant::now());
    leave_welcome(&mut app);
    app
}

/// Draws `app` on a `WIDTH` x `HEIGHT` terminal.
fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen rows, trailing blanks trimmed.
fn rows(buf: &Buffer) -> Vec<String> {
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The row (screen y) with `text`, `None` when no row has it.
fn row_of(buf: &Buffer, text: &str) -> Option<u16> {
    rows(buf)
        .iter()
        .position(|r| r.contains(text))
        .and_then(|y| u16::try_from(y).ok())
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

/// Alt+`c`: a side panel key.
fn alt(app: &mut App, c: char) {
    key(app, KeyCode::Char(c), KeyModifiers::ALT);
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        Instant::now(),
    )
}

fn press(app: &mut App, column: u16, row: u16) -> Option<AppCommand> {
    mouse(app, MouseEventKind::Down(MouseButton::Left), column, row)
}

fn drag(app: &mut App, column: u16, row: u16) -> Option<AppCommand> {
    mouse(app, MouseEventKind::Drag(MouseButton::Left), column, row)
}

fn release(app: &mut App, column: u16, row: u16) -> Option<AppCommand> {
    mouse(app, MouseEventKind::Up(MouseButton::Left), column, row)
}

/// The OSC 52 bytes the app queued (a copied selection), empty when none.
fn queued_copy(app: &mut App) -> Vec<u8> {
    app.take_terminal_bytes()
}

/// The id of the run the Agents view has selected.
fn selected_run(app: &App) -> Option<String> {
    app.side()
        .view::<AgentsView>()
        .and_then(|agents| agents.runs.selected().map(str::to_owned))
}

/// Two running runs: `scout-1` first, `builder-2` second (the narrow column cuts the ids; the tree branches stay).
fn two_runs() -> App {
    app_with_runs(vec![
        run("scout-1", "map the crate", RunStatus::Running),
        run("builder-2", "write the tests", RunStatus::Running),
    ])
}

/// A temp git repository with one committed file `a.txt`, removed on drop.
struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("spidair-side-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let repo = Self(dir);
        git(repo.path(), &["init", "-q", "-b", "main"]);
        fs::write(repo.path().join("a.txt"), "one\n").expect("write a.txt");
        git(repo.path(), &["add", "a.txt"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        repo
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_run_shows_the_column_on_the_agents_tab() {
    let mut app = app_with_runs(vec![run("scout", "map the crate", RunStatus::Running)]);
    let buf = draw(&mut app);
    let header = rows(&buf)[0].clone();
    let column: String = header.chars().skip(usize::from(DIVIDER_X)).collect();
    assert!(column.contains("Agents"), "{header:?}");
    assert!(row_of(&buf, "map the crate").is_some(), "the run's row is drawn");
}

#[test]
fn an_empty_run_list_is_an_empty_agents_view_and_no_column() {
    let mut app = app_with_runs(vec![run("scout", "map the crate", RunStatus::Running)]);
    app.handle_ui(UiRequest::SetRuns(vec![]), Instant::now());
    let header = rows(&draw(&mut app))[0].clone();
    assert!(!header.contains("Agents"), "no runs, no column: {header:?}");
}

#[test]
fn a_diagram_rendered_for_the_first_time_opens_the_diagrams_tab() {
    let mut app = quiet();
    // A source no other test renders: the cache queues a diagram at its first successful render.
    let md = "```mermaid\nflowchart TD\n  A[Queue probe 7f3c] --> B[Drawn once]\n```\n";
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(md)],
        ..AssistantMessage::default()
    };
    let replay = vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }];
    app.handle_ui(UiRequest::ReplaceTranscript(replay), Instant::now());
    draw(&mut app);
    assert_eq!(
        app.side().current_id(),
        Some("agents"),
        "the replayed transcript opens nothing"
    );
    app.tick(Instant::now());
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
    let header = rows(&draw(&mut app))[0].clone();
    assert!(
        header.contains("Diagra") || header.contains("D…"),
        "the Diagrams tab is current in the header: {header:?}"
    );
}

#[test]
fn a_diagram_the_transcript_draws_after_a_tick_opens_its_tab_before_any_input() {
    let mut app = quiet();
    // A source no other test renders. The transcript draws it after the tick, as the loop does: the loop must wake
    // at once, and the next tick opens the tab without a key.
    let md = "```mermaid\nflowchart TD\n  A[Late probe 4b2d] --> B[Drawn late]\n```\n";
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(md)],
        ..AssistantMessage::default()
    };
    let replay = vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }];
    app.handle_ui(UiRequest::ReplaceTranscript(replay), Instant::now());
    app.tick(Instant::now());
    draw(&mut app);
    let now = Instant::now();
    assert!(
        app.next_deadline(now).is_some_and(|t| t <= now),
        "a diagram waiting for its tab wakes the loop at once"
    );
    assert_eq!(app.side().current_id(), Some("agents"), "not before the tick");
    app.tick(now);
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert!(app.needs_draw(), "the tick that opens the tab asks for a frame");
    assert_eq!(app.diagrams().expect("diagrams view").count(), 1);
}

#[test]
fn alt_digits_pick_a_view_and_alt_arrows_stay_the_editors() {
    let mut app = two_runs();
    draw(&mut app);
    alt(&mut app, '2');
    draw(&mut app);
    assert_eq!(app.side().current_id(), Some("diagrams"));
    alt(&mut app, '4');
    assert_eq!(app.side().current_id(), Some("git"), "alt+4 is Git");
    alt(&mut app, '5');
    assert_eq!(app.side().current_id(), Some("notes"), "alt+5 is Notes");
    alt(&mut app, '6');
    assert_eq!(app.side().current_id(), Some("todo"), "alt+6 is Todo");
    // Alt+Left/Right are the editor's word movement (the operator's daily keys), not a tab step.
    key(&mut app, KeyCode::Right, KeyModifiers::ALT);
    draw(&mut app);
    assert_eq!(app.side().current_id(), Some("todo"), "alt+right leaves the tab alone");
    key(&mut app, KeyCode::Left, KeyModifiers::ALT);
    assert_eq!(app.side().current_id(), Some("todo"), "alt+left too");

    // With the keys back in the prompt, alt+left moves the cursor a word back.
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.side().focused());
    for c in "aa bb".chars() {
        key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    key(&mut app, KeyCode::Left, KeyModifiers::ALT);
    key(&mut app, KeyCode::Char('X'), KeyModifiers::NONE);
    assert_eq!(app.editor_mut().text(), "aa Xbb");
}

/// The divider is the panel's left edge: it stays in one column whichever tab is on show, so cycling the tabs does not
/// make it jump.
#[test]
fn the_divider_is_in_the_same_column_on_every_tab_at_120_columns() {
    let mut app = two_runs();
    draw(&mut app);
    let mut columns = Vec::new();
    for digit in '1'..='6' {
        alt(&mut app, digit);
        let buf = {
            let mut term = Terminal::new(TestBackend::new(120, HEIGHT)).expect("terminal");
            term.draw(|f| app.draw(f)).expect("draw");
            term.backend().buffer().clone()
        };
        let x = (0..120)
            .find(|&x| buf[(x, 1)].symbol() == "┃")
            .expect("the divider is drawn");
        columns.push((digit, app.side().current_id(), x));
    }
    let first = columns[0].2;
    assert!(
        columns.iter().all(|&(_, _, x)| x == first),
        "divider columns: {columns:?}"
    );
}

#[test]
fn a_click_on_a_header_icon_selects_its_view() {
    let mut app = two_runs();
    let buf = draw(&mut app);
    // Diagrams is the second icon on a 28-column column: the strip shows the first few and counts the rest (`+N`).
    let glyph = icons::glyph(ViewIcon::Diagram, IconMode::Unicode);
    let x = (DIVIDER_X..WIDTH)
        .find(|&x| buf[(x, 0)].symbol() == glyph)
        .expect("the Diagrams icon is in the header strip");
    press(&mut app, x, 0);
    assert_eq!(app.side().current_id(), Some("diagrams"));
    assert!(rows(&draw(&mut app))[0].contains("Diagrams"));
}

#[test]
fn a_divider_press_and_drag_resize_the_panel_and_the_release_reports_the_width() {
    let mut app = two_runs();
    draw(&mut app);
    assert_eq!(
        press(&mut app, DIVIDER_X, 3),
        None,
        "the press starts a drag, no command yet"
    );
    assert_eq!(drag(&mut app, 76, 3), None);
    let out = release(&mut app, 76, 3);
    // 100 - 76 columns is 24 %, under the 26 % floor: the drag clamps there and the release reports what it got.
    assert_eq!(out, Some(AppCommand::SetPanelWidth(26)));
    assert_eq!(app.side().width_pct(), 26);
    let buf = draw(&mut app);
    // The divider is a double line in its left column, the right column is blank.
    assert_eq!(
        (buf[(73, 1)].symbol(), buf[(74, 1)].symbol()),
        ("┃", " "),
        "the divider moved to the new column"
    );
}

#[test]
fn a_divider_drag_draws_the_divider_lit_until_the_release() {
    let mut app = two_runs();
    draw(&mut app);
    press(&mut app, DIVIDER_X, 3);
    let buf = draw(&mut app);
    let accent = Theme::default().color(spidair_tui::theme::Token::Accent);
    // Row 5 is the body: only the divider's double line (its left column) is drawn in the accent there.
    let lit: Vec<u16> = (0..WIDTH)
        .filter(|&x| buf[(x, 5)].symbol() == "┃" && buf[(x, 5)].fg == accent)
        .collect();
    assert_eq!(lit.len(), 1, "the double line is lit while the drag runs: {lit:?}");
    assert_eq!(buf[(lit[0] + 1, 5)].fg, accent, "the blank right column is lit too");
    release(&mut app, DIVIDER_X, 3);
    let buf = draw(&mut app);
    assert!(
        (0..WIDTH).all(|x| !(buf[(x, 5)].symbol() == "┃" && buf[(x, 5)].fg == accent)),
        "the divider is plain again after the release"
    );
}

/// Draws `app` on the test terminal and returns whether a cursor was placed.
fn cursor_visible(app: &mut App) -> bool {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().cursor_visible()
}

/// The rows of the side column that carry the selection background, in screen rows.
fn selected_rows(buf: &Buffer, column: u16) -> Vec<u16> {
    let bg = Theme::default().color(spidair_tui::theme::Token::SelectedBg);
    (0..HEIGHT)
        .filter(|&y| (column..WIDTH).any(|x| buf[(x, y)].bg == bg))
        .collect()
}

/// The prompt's top border row, trailing blanks trimmed.
fn prompt_top(buf: &Buffer) -> String {
    let y = frame_top(buf);
    rows(buf)[usize::from(y)].clone()
}

#[test]
fn the_prompt_gives_up_its_cursor_while_the_column_has_the_keys() {
    let mut app = two_runs();
    assert!(cursor_visible(&mut app), "the prompt has the keys: its caret is drawn");
    assert!(
        !prompt_top(&draw(&mut app)).contains("keys:"),
        "no key-owner hint at rest"
    );
    draw(&mut app);
    alt(&mut app, '1');
    assert!(app.side().focused(), "alt+1 hands the column the keys");
    assert!(
        !cursor_visible(&mut app),
        "the column has the keys: no caret blinks in the prompt"
    );
    let top = prompt_top(&draw(&mut app));
    assert!(
        top.contains("keys: side panel · Agents") && top.contains("esc to prompt"),
        "the prompt's frame says who has the keys: {top:?}"
    );
    // Esc gives the keys back without hiding the column: the caret returns and the hint goes.
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.side().focused());
    assert!(cursor_visible(&mut app), "the prompt has the keys again");
    let top = prompt_top(&draw(&mut app));
    assert!(!top.contains("keys:"), "the hint goes with the keys: {top:?}");
}

#[test]
fn a_click_on_a_files_row_gives_the_column_the_keys() {
    let repo = Repo::new();
    let mut app = two_runs().with_session_cwd(repo.path().to_path_buf());
    // The changes come after the baseline of the session start, so both files have a row of their own.
    fs::write(repo.path().join("a.txt"), "two\n").expect("edit a.txt");
    fs::write(repo.path().join("b.txt"), "two\n").expect("add b.txt");
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, Instant::now());
    draw(&mut app);
    alt(&mut app, '3');
    let buf = draw_until(&mut app, "b.txt");
    let row = row_of(&buf, "a.txt").expect("the file's row");
    let column = column_x(&app);
    // Esc first: the keys go back to the prompt, so the click below is the only thing that can take them.
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.side().focused());
    // A click in the body, not a drag: the column takes the keys, as a click on the header does.
    press(&mut app, column + 2, row);
    release(&mut app, column + 2, row);
    draw(&mut app);
    assert!(app.side().focused(), "the body click gave the column the keys");
    let before = selected_rows(&buf, column);
    key(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
    let after = draw(&mut app);
    assert_ne!(
        selected_rows(&after, column),
        before,
        "j moved the Files selection: the key went to the column, not the prompt"
    );
    assert_eq!(app.editor_mut().text(), "", "nothing was typed into the prompt");
}

/// The divider is grabbable from the column left of it too (a one-cell target is a cell nobody hits on the first try),
/// and a drag says the width it landed on once, when the button goes up.
#[test]
fn the_divider_grabs_from_the_column_left_of_it_and_the_drag_says_the_width() {
    let mut app = two_runs();
    draw(&mut app);
    let divider = column_x(&app);
    let before = app.side().width_pct();
    // A press one column into the transcript starts the drag, and the release lands 12 columns wider.
    assert_eq!(press(&mut app, divider - 1, 3), None);
    assert_eq!(drag(&mut app, divider - 13, 3), None);
    let out = release(&mut app, divider - 13, 3);
    let width = app.side().width_pct();
    assert_eq!(out, Some(AppCommand::SetPanelWidth(width)));
    assert!(width > before + 5, "12 columns wider: {before} -> {width}");
    let said = rows(&draw(&mut app)).join("\n");
    assert!(said.contains(&format!("Side panel {width}%")), "{said}");
    // A press there without a drag is still a click, not a resize: the width is the one it already had.
    let at = column_x(&app) - 1;
    assert_eq!(press(&mut app, at, 5), None);
    release(&mut app, at, 5);
    assert_eq!(app.side().width_pct(), width, "a click on the grab zone moves nothing");
}

#[test]
fn a_click_on_a_run_row_selects_that_run() {
    let mut app = two_runs();
    let buf = draw(&mut app);
    let y = row_of(&buf, "└──").expect("the builder's row, the last branch of the tree");
    press(&mut app, DIVIDER_X + 8, y);
    release(&mut app, DIVIDER_X + 8, y);
    assert_eq!(selected_run(&app).as_deref(), Some("builder-2"));
}

#[test]
fn a_drag_over_the_body_selects_text_and_does_not_select_a_row() {
    let mut app = two_runs();
    let buf = draw(&mut app);
    let first = row_of(&buf, "├──").expect("the scout's row, the first branch of the tree");
    let second = row_of(&buf, "└──").expect("the builder's row, the last branch of the tree");
    let before = selected_run(&app);
    press(&mut app, DIVIDER_X + 2, first);
    drag(&mut app, DIVIDER_X + 20, second);
    release(&mut app, DIVIDER_X + 20, second);
    assert_eq!(
        selected_run(&app),
        before,
        "a drag is text, not a click on the row under the release"
    );
    assert!(!queued_copy(&mut app).is_empty(), "the dragged text was copied");
}

/// Ticks the app until the Files tab's scan, which runs on a thread, has landed.
fn git_answers(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.side().view::<FilesView>().is_some_and(FilesView::is_scanning) {
        assert!(Instant::now() < deadline, "git answered in time");
        std::thread::sleep(Duration::from_millis(5));
        app.tick(Instant::now());
    }
}

#[test]
fn a_changed_file_after_a_run_marks_the_files_tab_until_it_is_visited() {
    let repo = Repo::new();
    let mut app = two_runs().with_session_cwd(repo.path().to_path_buf());
    // The change comes after the baseline of the session start.
    fs::write(repo.path().join("a.txt"), "two\n").expect("edit a.txt");
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, Instant::now());
    git_answers(&mut app);
    assert_eq!(app.side().view::<FilesView>().map(FilesView::count), Some(1));
    assert!(
        app.side().is_unseen("files"),
        "the Files tab is not current: it carries the dot"
    );
    draw(&mut app);
    alt(&mut app, '3');
    assert_eq!(app.side().current_id(), Some("files"));
    assert!(!app.side().is_unseen("files"), "visiting clears the dot");
}

#[test]
fn low_motion_switches_at_once_with_nothing_left_to_animate() {
    let mut app = two_runs();
    draw(&mut app);
    alt(&mut app, '2');
    let header = rows(&draw(&mut app))[0].clone();
    assert!(header.contains("Diagra"), "{header:?}");
    let body: Vec<String> = rows(&draw(&mut app));
    assert!(
        body.iter().any(|r| r.contains("no diagrams yet · a mermai")),
        "the new view is drawn whole, not sliding in: {body:#?}"
    );
    assert!(app.side().next_deadline(Instant::now()).is_none(), "nothing moves");
}

#[test]
fn motion_on_slides_a_switch_and_asks_for_frames_until_it_ends() {
    let mut app = App::new(Theme::default());
    // A finished run: a running one pulses a dot, which asks for frames of its own.
    app.handle_ui(
        UiRequest::SetRuns(vec![run("scout", "map the crate", RunStatus::Done)]),
        Instant::now(),
    );
    leave_welcome(&mut app);
    draw(&mut app);
    alt(&mut app, '2');
    let sliding = draw(&mut app);
    assert!(app.side().next_deadline(Instant::now()).is_some(), "the switch slides");

    // Past the end of the slide the view is at rest and nothing asks for a frame.
    let later = Instant::now() + Duration::from_millis(250);
    app.tick(later);
    let rest = draw(&mut app);
    let text_column = |buf: &Buffer| {
        let y = row_of(buf, "no diag").expect("the empty Diagrams view");
        col_of(buf, y, "no diag")
    };
    assert!(
        text_column(&sliding) > text_column(&rest),
        "the new view comes in from the right"
    );
    assert!(app.side().next_deadline(later).is_none(), "the slide has ended");
}

/// The side column's first column on the test screen, as the app drew it (`App::draw` passes the panel's own ceiling
/// of 60 percent of the body).
fn column_x(app: &App) -> u16 {
    WIDTH - app.side().width(WIDTH, 60)
}

/// The row of the prompt frame's top border (the footer's rows are inside the frame).
fn frame_top(buf: &Buffer) -> u16 {
    (0..HEIGHT)
        .find(|&y| buf[(buf.area.x, y)].symbol() == "╭")
        .expect("the prompt frame is drawn")
}

/// The column of the first cell of `needle` on row `y` (in cells, not bytes: the glyphs are multi-byte).
fn col_of(buf: &Buffer, y: u16, needle: &str) -> u16 {
    let cells: Vec<String> = (0..WIDTH).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    let n = needle.chars().count();
    (0..WIDTH)
        .find(|&x| {
            let start = usize::from(x);
            cells.get(start..start + n).is_some_and(|c| c.concat() == needle)
        })
        .expect("the needle is on the row")
}

/// The two ways the operator changes the side width: Alt+> / Alt+< and the divider drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Keys,
    Drag,
}

/// Changes the side width by `steps` Alt+> (positive) or Alt+< (negative), a frame after each key, as the loop draws.
fn resize_by_keys(app: &mut App, steps: i8) {
    let c = if steps > 0 { '>' } else { '<' };
    for _ in 0..steps.unsigned_abs() {
        alt(app, c);
        draw(app);
    }
}

/// Changes the side width by dragging the divider `cols` columns left (positive: wider) or right (negative), with a
/// frame between the events as the loop draws.
fn resize_by_drag(app: &mut App, cols: i16) {
    let from = column_x(app);
    let to = u16::try_from(i32::from(from) - i32::from(cols)).expect("a column on the screen");
    press(app, from, 3);
    draw(app);
    drag(app, to, 3);
    draw(app);
    release(app, to, 3);
    draw(app);
}

#[test]
fn the_run_panel_re_derives_its_rect_when_the_side_width_changes() {
    for (route, wider) in [
        (Route::Keys, true),
        (Route::Drag, true),
        (Route::Keys, false),
        (Route::Drag, false),
    ] {
        let mut app = two_runs();
        let before = draw(&mut app);
        let side_before = column_x(&app);
        let row = row_of(&before, "└──").expect("the builder's row is drawn");
        // Where the tree starts inside the column: the margin a view that re-derives its rect keeps.
        let offset = col_of(&before, row, "└──").saturating_sub(side_before);

        match (route, wider) {
            (Route::Keys, true) => resize_by_keys(&mut app, 3),
            (Route::Keys, false) => resize_by_keys(&mut app, -1),
            (Route::Drag, true) => resize_by_drag(&mut app, 12),
            (Route::Drag, false) => resize_by_drag(&mut app, -6),
        }
        let after = draw(&mut app);
        let side_after = column_x(&app);
        assert!(
            if wider {
                side_after < side_before
            } else {
                side_after > side_before
            },
            "{route:?} wider {wider}: the column moved ({side_before} -> {side_after})"
        );
        let row_after = row_of(&after, "└──").expect("the builder's row is still drawn");
        assert_eq!(
            col_of(&after, row_after, "└──").saturating_sub(side_after),
            offset,
            "{route:?} wider {wider}: the tree kept its offset inside the column"
        );
        // The column's left edge is its own column on every row of the body: nothing of the view is drawn left of it
        // (the prompt frame below the body crosses the divider column, so the check stops at its top border).
        let frame = frame_top(&after);
        let notice = rows(&after);
        for y in 0..frame {
            // A notice (the drag's own `Side panel 40%`) is a full-width row: it covers the divider for one frame.
            if notice[usize::from(y)].contains("Side panel") {
                continue;
            }
            assert_eq!(
                after[(side_after, y)].symbol(),
                "┃",
                "{route:?} wider {wider}: row {y} at the divider"
            );
        }
    }
}

/// Draws (with the background jobs drained) until the screen shows `text`: the Files tab's walk answers on a thread of
/// its own, so its rows take a frame or two to arrive.
fn draw_until(app: &mut App, text: &str) -> Buffer {
    for _ in 0..400 {
        app.tick(Instant::now());
        let buf = draw(app);
        if rows(&buf).iter().any(|r| r.contains(text)) {
            return buf;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the screen never showed {text:?}");
}

#[test]
fn the_files_view_re_derives_its_rect_when_the_side_width_changes() {
    for (route, wider) in [
        (Route::Keys, true),
        (Route::Drag, true),
        (Route::Keys, false),
        (Route::Drag, false),
    ] {
        let repo = Repo::new();
        let mut app = two_runs().with_session_cwd(repo.path().to_path_buf());
        // The change comes after the baseline of the session start, so `a.txt` is a changed file with a git letter.
        fs::write(repo.path().join("a.txt"), "two\n").expect("edit a.txt");
        app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, Instant::now());
        draw(&mut app);
        alt(&mut app, '3');
        git_answers(&mut app);
        let before = draw_until(&mut app, "a.txt");
        let side_before = column_x(&app);
        let row = row_of(&before, "a.txt").expect("the file's row is drawn");
        assert_eq!(
            before[(WIDTH - 1, row)].symbol(),
            "M",
            "{route:?}: the row's git letter is at the column's right edge"
        );
        // Where the name starts inside the column: the margin a view that re-derives its rect keeps.
        let offset = col_of(&before, row, "a.txt").saturating_sub(side_before);
        match (route, wider) {
            (Route::Keys, true) => resize_by_keys(&mut app, 3),
            (Route::Keys, false) => resize_by_keys(&mut app, -1),
            (Route::Drag, true) => resize_by_drag(&mut app, 12),
            (Route::Drag, false) => resize_by_drag(&mut app, -6),
        }
        let after = draw_until(&mut app, "a.txt");
        let side_after = column_x(&app);
        assert!(
            if wider {
                side_after < side_before
            } else {
                side_after > side_before
            },
            "{route:?} wider {wider}: the column moved ({side_before} -> {side_after})"
        );
        let row_after = row_of(&after, "a.txt").expect("the file's row is still drawn");
        assert_eq!(
            col_of(&after, row_after, "a.txt").saturating_sub(side_after),
            offset,
            "{route:?} wider {wider}: the name kept its offset inside the column"
        );
        // The view's right-aligned letter moved with the column's right edge, and the column's left edge is its own.
        assert_eq!(
            after[(WIDTH - 1, row_after)].symbol(),
            "M",
            "{route:?} wider {wider}: the git letter is at the right edge"
        );
        let frame = frame_top(&after);
        let notice = rows(&after);
        for y in 0..frame {
            // A notice (the drag's own `Side panel 40%`) is a full-width row: it covers the divider for one frame.
            if notice[usize::from(y)].contains("Side panel") {
                continue;
            }
            assert_eq!(
                after[(side_after, y)].symbol(),
                "┃",
                "{route:?} wider {wider}: row {y} at the divider"
            );
        }
    }
}

/// Types `text` into the prompt and runs it with Enter.
fn run_command(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    key(app, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn settings_is_a_column_tab_at_every_width_and_not_an_overlay() {
    for steps in [0i8, 3, -1] {
        let mut app = two_runs();
        draw(&mut app);
        resize_by_keys(&mut app, steps);
        draw(&mut app);
        // `/settings` shows the Settings side tab in the column: no centred overlay, and the tab is the current one.
        run_command(&mut app, "/settings");
        assert!(!app.overlay_open(), "/settings is a side tab (steps {steps})");
        assert_eq!(app.side().current_id(), Some("settings"), "steps {steps}");
        let buf = draw(&mut app);
        let glyph = icons::glyph(ViewIcon::Settings, IconMode::Unicode);
        assert!(
            rows(&buf)[0].contains(glyph),
            "the column's header carries the Settings tab's icon (steps {steps})"
        );
    }
}

#[test]
fn diagrams_images_get_the_terminal_caps_without_a_browser_feed() {
    // No browser feed is mounted: the Diagrams tab still takes the probed capabilities (a preset here, so no probe).
    let settings = PanelSettings::new(60, ImageMode::Auto, true).expect("settings");
    let mut app = App::new(Theme::default())
        .with_browser_caps(Caps {
            kitty: true,
            sixel: false,
            color: true,
            truecolor: true,
        })
        .with_panel_settings(settings);
    app.tick(Instant::now());
    let (mode, caps) = app.diagrams().expect("the diagrams view").images();
    assert_eq!(mode, ImageMode::Auto);
    assert!(
        caps.kitty,
        "the images of a terminal with kitty graphics are drawn, not listed as text"
    );

    // An image that arrives gives the view the caps again: forget them first, so only that can bring them back.
    app.diagrams_mut()
        .expect("the diagrams view")
        .set_images(ImageMode::Auto, Caps::default());
    let image = ContentBlock::Image(ImageContent {
        data: "AAAA".into(),
        mime_type: "image/png".into(),
    });
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::ToolResult(ToolResultMessage {
                tool_call_id: "call-1".into(),
                tool_name: "read".into(),
                content: vec![image],
                ..ToolResultMessage::default()
            })),
        },
        Instant::now(),
    );
    app.tick(Instant::now());
    let (_, caps) = app.diagrams().expect("the diagrams view").images();
    assert!(caps.kitty, "the image's arrival gave the view the terminal's caps");
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hi".to_owned()))),
        }]),
        Instant::now(),
    );
}
