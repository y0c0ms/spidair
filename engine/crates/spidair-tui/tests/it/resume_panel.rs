//! The `/resume` panel: its three tabs over a rich fixture (several folders, ages and models), at 44 and 30 columns;
//! the keys — tabs, typing a filter, `j`/`k`/`g`/`G` and the wheel, `esc`, `ctrl+d` asking once and deleting.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::overlay::Overlay;
use spidair_tui::overlay::resume::{ResumeData, ResumePanel, SessionRow, SesyncRow, Tab};
use spidair_tui::overlay::resume_preview::{PreviewBody, PreviewEntry};

const NONE: KeyModifiers = KeyModifiers::NONE;

/// The transcript a fixture row stands for: the store's folder layout (`sessions/--<folder>--/<stamp>_<id>.jsonl`).
fn path_of(id: &str, cwd: &str) -> std::path::PathBuf {
    let folder = cwd.replace('/', "-");
    format!("/agent/sessions/{folder}--/2026-11-20T10-00-00-000Z_{id}.jsonl").into()
}

/// A row of the fixture: its ids and title, then `(age, messages, model, tokens)`.
fn row(id: &str, cwd: &str, title: &str, facts: (u64, u64, &str, u64)) -> SessionRow {
    SessionRow {
        id: id.into(),
        path: path_of(id, cwd),
        cwd: cwd.into(),
        title: title.into(),
        age_secs: facts.0,
        messages: facts.1,
        model: facts.2.into(),
        tokens: facts.3,
    }
}

fn sesync(id: &str, machine: &str, tool: &str, title: &str, folder: &str, age_secs: u64) -> SesyncRow {
    SesyncRow {
        id: id.into(),
        machine: machine.into(),
        tool: tool.into(),
        title: title.into(),
        folder: folder.into(),
        age_secs,
        path: Some(format!("/sesync/{id}.jsonl").into()),
    }
}

/// Three folders, ages from minutes to a month, four models.
fn data() -> ResumeData {
    ResumeData {
        folder: "/work/proj".into(),
        sessions: vec![
            row(
                "01a2b3c4-proj",
                "/work/proj",
                "fix the parser",
                (180, 14, "claude-sonnet-4", 128_400),
            ),
            row(
                "01a2b3c5-proj",
                "/work/proj",
                "add the resume panel",
                (7_200, 42, "gpt-5", 1_204_000),
            ),
            row(
                "01a2b3c6-proj",
                "/work/proj",
                "older idea about tabs",
                (4 * 86_400, 3, "claude-opus-4", 0),
            ),
            row(
                "01a2b3c7-docs",
                "/work/other",
                "write the docs",
                (3_600, 7, "claude-opus-4", 4_500),
            ),
            row(
                "01a2b3c8-scr",
                "/home/me/scratch",
                "probe the sesync state",
                (30 * 86_400, 2, "qwen3", 900),
            ),
        ],
        sesync: Some(vec![
            sesync("c-omp", "node00Main", "omp", "recover the history", "/work/proj", 120),
            sesync(
                "c-claude",
                "node00Main",
                "claude",
                "test the tile coder",
                "/work/bench",
                7_200,
            ),
            sesync("c-open", "WORKPC00000001", "opencode", "probe", "", 4 * 86_400),
        ]),
        error: None,
    }
}

fn without_sesync() -> ResumeData {
    ResumeData { sesync: None, ..data() }
}

/// The panel over `data`, with every row's preview read already: the tests that press keys are not about previews, and
/// a key on an unread row asks the host for it (see [`unread_app`]).
fn app(data: ResumeData, filter: &str) -> App {
    let paths: Vec<std::path::PathBuf> = data
        .sessions
        .iter()
        .map(|s| s.path.clone())
        .chain(data.sesync.iter().flatten().filter_map(|s| s.path.clone()))
        .collect();
    let mut app = unread_app(data, filter);
    for path in paths {
        answer_preview(&mut app, path, PreviewBody::default());
    }
    app
}

/// The panel over `data` with no preview read yet.
fn unread_app(data: ResumeData, filter: &str) -> App {
    let mut app = App::new(Theme::default());
    app.open_overlay(Overlay::Resume(ResumePanel::with_data(data, filter)));
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

fn press_with(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

/// Wheels `lines` notches down on the panel.
fn wheel(app: &mut App, lines: i64) {
    let event = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 2,
        modifiers: NONE,
    };
    for _ in 0..lines {
        app.handle_terminal(Event::Mouse(event), Instant::now());
    }
}

fn screen_at(app: &mut App, width: u16) -> String {
    let height = 18;
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

fn screen(app: &mut App) -> String {
    screen_at(app, 100)
}

#[test]
fn the_folder_tab_at_44_columns() {
    let mut app = app(data(), "");
    assert_snapshot!(screen_at(&mut app, 44));
}

#[test]
fn the_folder_tab_at_30_columns() {
    let mut app = app(data(), "");
    assert_snapshot!(screen_at(&mut app, 30));
}

#[test]
fn the_machine_tab_groups_by_folder_at_44_columns() {
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Tab);
    assert_snapshot!(screen_at(&mut app, 44));
}

#[test]
fn the_machine_tab_groups_by_folder_at_30_columns() {
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Tab);
    assert_snapshot!(screen_at(&mut app, 30));
}

#[test]
fn the_sesync_tab_at_44_columns() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_snapshot!(screen_at(&mut app, 44));
}

#[test]
fn the_sesync_tab_at_30_columns() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_snapshot!(screen_at(&mut app, 30));
}

#[test]
fn the_sesync_tab_is_hidden_when_sesync_is_absent() {
    let mut app = app(without_sesync(), "");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    let text = screen(&mut app);
    assert!(text.contains("all spidair"), "{text}");
    assert!(!text.contains("sesync"), "{text}");
    let before = app.overlay_resume_tab();
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(app.overlay_resume_tab(), before, "there is no third tab to go to");
    let text = screen(&mut app);
    assert!(!text.contains("sesync"), "{text}");
    assert!(text.contains("fix the parser"), "the rows stay listed:\n{text}");
}

#[test]
fn tab_shift_tab_and_alt_numbers_switch_tabs() {
    let mut app = App::new(Theme::default());
    app.open_overlay(Overlay::Resume(ResumePanel::with_data(data(), "")));
    let panel_tab = |app: &App| app.overlay_resume_tab().expect("the resume panel is open");
    assert_eq!(panel_tab(&app), Tab::Folder);
    press(&mut app, KeyCode::Tab);
    assert_eq!(panel_tab(&app), Tab::All);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(panel_tab(&app), Tab::Folder);
    press_with(&mut app, KeyCode::Char('2'), KeyModifiers::ALT);
    assert_eq!(panel_tab(&app), Tab::All);
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(panel_tab(&app), Tab::Sesync);
    press_with(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    assert_eq!(panel_tab(&app), Tab::Folder);
}

#[test]
fn the_rows_of_each_tab_and_the_count_per_tab() {
    let mut app = app(data(), "");
    let text = screen(&mut app);
    assert!(text.contains("this folder 3"), "the folder's three sessions:\n{text}");
    assert!(text.contains("all spidair 5"), "every session of the machine:\n{text}");
    assert!(text.contains("sesync 3"), "{text}");
    assert!(text.contains("3 of 3"), "the count line:\n{text}");

    press(&mut app, KeyCode::Tab);
    let text = screen(&mut app);
    assert!(text.contains("/work/proj") && text.contains("/work/other"), "{text}");

    press(&mut app, KeyCode::Tab);
    let text = screen(&mut app);
    assert!(text.contains("node00Main"), "{text}");
    assert!(text.contains("opencode"), "{text}");
}

#[test]
fn typing_filters_on_title_folder_and_id_and_says_n_of_m() {
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Tab);
    for c in "other".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let text = screen(&mut app);
    assert!(text.contains("⌕ other"), "{text}");
    assert!(text.contains("write the docs"), "{text}");
    assert!(!text.contains("fix the parser"), "{text}");
    assert!(text.contains("1 of 5"), "the filtered count:\n{text}");
    // The id matches too, and the case does not matter.
    for _ in 0.."other".len() {
        press(&mut app, KeyCode::Backspace);
    }
    for c in "01A2B3C8".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(screen(&mut app).contains("probe the sesync state"));
    press_with(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    assert!(screen(&mut app).contains("5 of 5"), "ctrl+u clears the filter");
    // A word that only one title has.
    for c in "parser".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let text = screen(&mut app);
    assert!(text.contains("fix the parser"), "{text}");
    assert!(!text.contains("write the docs"), "{text}");
    assert!(text.contains("1 of 5"), "the filtered count:\n{text}");
}

#[test]
fn j_k_g_and_capital_g_move_until_a_filter_is_typed() {
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c5-proj", "/work/proj")))
    );
    let mut app = self::app(data(), "");
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c6-proj", "/work/proj")))
    );
    let mut app = self::app(data(), "");
    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c4-proj", "/work/proj")))
    );
    // Once a filter is typed, `j` is one of its letters.
    let mut app = self::app(data(), "");
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('j'));
    assert!(screen(&mut app).contains("⌕ xj"));
}

#[test]
fn the_wheel_moves_the_selection() {
    // The machine tab has five rows; each wheel event moves one row, so three events reach the fourth.
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Tab);
    for _ in 0..3 {
        wheel(&mut app, 1);
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c7-docs", "/work/other")))
    );
}

/// The wheel goes both ways.
#[test]
fn the_wheel_moves_the_selection_back_up() {
    let mut app = app(data(), "");
    wheel(&mut app, 2);
    let up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 2,
        row: 2,
        modifiers: NONE,
    };
    app.handle_terminal(Event::Mouse(up), Instant::now());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c5-proj", "/work/proj")))
    );
}

#[test]
fn esc_clears_then_closes_and_enter_opens() {
    let mut app = app(data(), "");
    press(&mut app, KeyCode::Char('p'));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.overlay_open());
    assert!(!screen(&mut app).contains("⌕ p"));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());

    let mut app = self::app(data(), "");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(
            "/agent/sessions/-work-proj--/2026-11-20T10-00-00-000Z_01a2b3c4-proj.jsonl".into()
        ))
    );
}

#[test]
fn a_sesync_row_without_a_file_says_why_instead_of_importing() {
    let mut app = app(
        ResumeData {
            sesync: Some(vec![SesyncRow {
                path: None,
                ..sesync("c-open", "node00Main", "opencode", "probe", "", 60)
            }]),
            ..data()
        },
        "",
    );
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let text = screen(&mut app);
    assert!(text.contains("OpenCode keeps this session"), "{text}");
    assert!(app.overlay_open(), "the panel stays open");
}

#[test]
fn enter_on_a_sesync_row_imports_it() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeImport {
            path: "/sesync/c-omp.jsonl".into(),
            tool: "omp".into(),
        })
    );
}

#[test]
fn ctrl_d_asks_once_and_then_deletes_the_fixture() {
    let mut app = app(data(), "");
    assert_eq!(press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL), None);
    let text = screen(&mut app);
    assert!(text.contains("Delete this session? y/N"), "{text}");
    assert!(
        text.contains("fix the parser"),
        "the question names the session:\n{text}"
    );
    // Anything but y or enter cancels, and asks again next time.
    assert_eq!(press(&mut app, KeyCode::Char('n')), None);
    assert!(!screen(&mut app).contains("Delete this session?"));
    press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(
        press(&mut app, KeyCode::Char('y')),
        Some(AppCommand::DeleteSession {
            id: "01a2b3c4-proj".into(),
            path: path_of("01a2b3c4-proj", "/work/proj"),
        })
    );
    // The host's answer removes the row.
    app.handle_ui(
        UiRequest::ResumeDeleted {
            path: path_of("01a2b3c4-proj", "/work/proj"),
            result: Ok(()),
        },
        Instant::now(),
    );
    let text = screen(&mut app);
    assert!(text.contains("Deleted the session."), "{text}");
    assert!(!text.contains("fix the parser"), "{text}");
    assert!(text.contains("2 of 2"), "the counts follow the store:\n{text}");
}

#[test]
fn a_session_that_cannot_be_deleted_says_why() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('y'));
    app.handle_ui(
        UiRequest::ResumeDeleted {
            path: path_of("01a2b3c4-proj", "/work/proj"),
            result: Err("the session file is in use".into()),
        },
        Instant::now(),
    );
    let text = screen(&mut app);
    assert!(text.contains("Not deleted: the session file is in use"), "{text}");
    assert!(text.contains("fix the parser"), "the row stays:\n{text}");
}

#[test]
fn ctrl_d_on_the_sesync_tab_asks_and_deletes_the_tools_file() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    let text = screen(&mut app);
    assert!(text.contains("Delete this omp session file? y/N"), "{text}");
    assert!(text.contains("recover the history"), "the question names it:\n{text}");
    let path: std::path::PathBuf = "/sesync/c-omp.jsonl".into();
    assert_eq!(
        press(&mut app, KeyCode::Char('Y')),
        Some(AppCommand::DeleteSesyncSession { path: path.clone() })
    );
    app.handle_ui(UiRequest::ResumeDeleted { path, result: Ok(()) }, Instant::now());
    let text = screen(&mut app);
    assert!(text.contains("Deleted the session."), "{text}");
    assert!(!text.contains("recover the history"), "the row goes:\n{text}");
}

#[test]
fn ctrl_r_opens_the_rename_prefilled_and_enter_saves_the_name() {
    let mut app = app(data(), "");
    assert_eq!(press_with(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL), None);
    let text = screen(&mut app);
    assert!(
        text.contains("fix the parser\u{258f}"),
        "the edit is prefilled:\n{text}"
    );
    assert!(text.contains("enter save"), "the hint names the edit's keys:\n{text}");
    press(&mut app, KeyCode::Char('!'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::RenameSession {
            id: "01a2b3c4-proj".into(),
            path: path_of("01a2b3c4-proj", "/work/proj"),
            name: "fix the parser!".into(),
        })
    );
    app.handle_ui(
        UiRequest::ResumeRenamed {
            path: path_of("01a2b3c4-proj", "/work/proj"),
            name: "fix the parser!".into(),
            result: Ok(()),
        },
        Instant::now(),
    );
    let text = screen(&mut app);
    assert!(text.contains("Renamed the session."), "{text}");
    assert!(text.contains("fix the parser!"), "the row shows the new title:\n{text}");
    assert!(!text.contains("enter save"), "the hint is the list's again:\n{text}");
}

#[test]
fn esc_cancels_the_rename_and_changes_nothing() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Char('z'));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    let text = screen(&mut app);
    assert!(text.contains("fix the parser"), "{text}");
    assert!(!text.contains("fix the parserz"), "{text}");
    assert!(app.overlay_open(), "esc ends the edit, not the panel");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c4-proj", "/work/proj")))
    );
}

#[test]
fn an_empty_name_is_refused_and_the_edit_stays_open() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    for _ in 0..64 {
        press(&mut app, KeyCode::Backspace);
    }
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let text = screen(&mut app);
    assert!(text.contains("the name is empty"), "{text}");
    assert!(text.contains("enter save"), "the edit stays open:\n{text}");
}

#[test]
fn a_rename_the_host_refuses_says_why_and_keeps_the_title() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    app.handle_ui(
        UiRequest::ResumeRenamed {
            path: path_of("01a2b3c4-proj", "/work/proj"),
            name: "other name".into(),
            result: Err("the session file is in use".into()),
        },
        Instant::now(),
    );
    let text = screen(&mut app);
    assert!(text.contains("Not renamed: the session file is in use"), "{text}");
    assert!(text.contains("fix the parser"), "{text}");
    assert!(!text.contains("other name"), "the refused name is not shown:\n{text}");
}

#[test]
fn ctrl_r_on_the_sesync_tab_says_the_rename_is_not_possible() {
    let mut app = app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(press_with(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL), None);
    let text = screen(&mut app);
    assert!(text.contains("sesync cannot rename the other tool"), "{text}");
    assert!(!text.contains("enter save"), "no edit opens there:\n{text}");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeImport {
            path: "/sesync/c-omp.jsonl".into(),
            tool: "omp".into(),
        })
    );
}

/// The screen at `width` x `height`, every row trimmed.
fn screen_of(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

/// A preview as the host reads it for the fixture's first row.
fn preview_body() -> PreviewBody {
    PreviewBody {
        model: "claude-sonnet-4".into(),
        created: "2026-11-20 10:00".into(),
        updated: "2026-11-20 10:05".into(),
        messages: None,
        lines: vec![
            PreviewEntry::User("fix the parser in the tail reader".into()),
            PreviewEntry::Assistant("I will read the parser first.".into()),
            PreviewEntry::Tool {
                name: "bash".into(),
                summary: "cargo test -p parser".into(),
            },
            PreviewEntry::Assistant("The parser passes now.".into()),
        ],
    }
}

fn answer_preview(app: &mut App, path: std::path::PathBuf, body: PreviewBody) {
    app.handle_ui(UiRequest::SetResumePreview { path, result: Ok(body) }, Instant::now());
}

#[test]
fn the_preview_sits_beside_the_list_at_120_columns() {
    let mut app = unread_app(data(), "");
    answer_preview(&mut app, path_of("01a2b3c4-proj", "/work/proj"), preview_body());
    assert_snapshot!("resume_preview_120x40", screen_of(&mut app, 120, 40));
}

#[test]
fn the_preview_sits_beside_the_list_at_200_columns() {
    let mut app = unread_app(data(), "");
    answer_preview(&mut app, path_of("01a2b3c4-proj", "/work/proj"), preview_body());
    assert_snapshot!("resume_preview_200x50", screen_of(&mut app, 200, 50));
}

#[test]
fn a_long_message_in_the_preview_stays_inside_the_frame() {
    let mut app = unread_app(data(), "");
    let mut body = preview_body();
    body.lines[0] = PreviewEntry::User("word ".repeat(80));
    answer_preview(&mut app, path_of("01a2b3c4-proj", "/work/proj"), body);
    let screen = screen_of(&mut app, 120, 40);
    let rows: Vec<&str> = screen.lines().filter(|row| row.contains("word word")).collect();
    assert!(!rows.is_empty(), "{screen}");
    let edge = screen
        .lines()
        .find_map(|row| row.chars().position(|c| c == '╮'))
        .unwrap();
    for row in rows {
        let end: String = row.chars().skip(edge - 1).take(2).collect();
        assert_eq!(end, " │", "text over the frame:\n{screen}");
    }
}

#[test]
fn the_preview_follows_the_cursor_and_is_read_once_per_row() {
    let mut app = unread_app(data(), "");
    answer_preview(&mut app, path_of("01a2b3c4-proj", "/work/proj"), preview_body());
    let text = screen_of(&mut app, 120, 40);
    assert!(text.contains("you › fix the parser in the tail reader"), "{text}");

    // The second row has no preview yet: the panel asks for it, and says so until the answer comes.
    let asked = press(&mut app, KeyCode::Down);
    assert_eq!(
        asked,
        Some(AppCommand::ResumePreview {
            path: path_of("01a2b3c5-proj", "/work/proj"),
            tool: None,
        })
    );
    let text = screen_of(&mut app, 120, 40);
    assert!(text.contains("loading…"), "{text}");
    assert!(!text.contains("you › fix the parser"), "{text}");

    answer_preview(
        &mut app,
        path_of("01a2b3c5-proj", "/work/proj"),
        PreviewBody {
            lines: vec![PreviewEntry::User("add the tab strip".into())],
            ..preview_body()
        },
    );
    let text = screen_of(&mut app, 120, 40);
    assert!(text.contains("you › add the tab strip"), "{text}");
    assert!(!text.contains("you › fix the parser"), "{text}");

    // Back to the first row: its read is kept, nothing is asked again.
    assert_eq!(press(&mut app, KeyCode::Up), None);
    assert!(screen_of(&mut app, 120, 40).contains("you › fix the parser"));
}

#[test]
fn a_read_that_fails_says_why_in_the_preview() {
    let mut app = unread_app(data(), "");
    press(&mut app, KeyCode::Down);
    app.handle_ui(
        UiRequest::SetResumePreview {
            path: path_of("01a2b3c5-proj", "/work/proj"),
            result: Err("the session file is gone".into()),
        },
        Instant::now(),
    );
    assert!(screen_of(&mut app, 120, 40).contains("the session file is gone"));
}

#[test]
fn a_sesync_row_asks_for_its_file_with_the_tool_that_wrote_it() {
    let mut app = unread_app(data(), "");
    press_with(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert_eq!(
        press(&mut app, KeyCode::Down),
        Some(AppCommand::ResumePreview {
            path: "/sesync/c-claude.jsonl".into(),
            tool: Some("claude".into()),
        })
    );
}

#[test]
fn a_narrow_panel_has_no_preview() {
    let mut app = app(data(), "");
    answer_preview(&mut app, path_of("01a2b3c4-proj", "/work/proj"), preview_body());
    let text = screen_of(&mut app, 80, 30);
    assert!(!text.contains("you › fix the parser"), "{text}");
}

/// A click selects the row under the pointer, wherever the panel is on screen; a click beside the list selects nothing.
#[test]
fn a_click_selects_the_row_under_the_pointer() {
    let mut app = app(data(), "");
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer().clone();
    let at = |needle: &str| {
        (0..40)
            .find_map(|y| {
                let row: String = (0..120).map(|x| buf[(x, y)].symbol()).collect();
                row.find(needle).map(|byte| {
                    let column = u16::try_from(row[..byte].chars().count()).unwrap();
                    (column, y)
                })
            })
            .unwrap_or_else(|| panic!("no {needle}"))
    };
    let click = |app: &mut App, column, row, button| {
        let event = MouseEvent {
            kind: MouseEventKind::Down(button),
            column,
            row,
            modifiers: NONE,
        };
        app.handle_terminal(Event::Mouse(event), Instant::now());
    };
    let (column, row) = at("add the");
    click(&mut app, column, row, MouseButton::Left);
    // Another button, and a click right of the list, leave the choice.
    let (first_column, first_row) = at("fix the");
    click(&mut app, first_column, first_row, MouseButton::Right);
    click(&mut app, 110, first_row, MouseButton::Left);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c5-proj", "/work/proj")))
    );
}

/// The delete question names its row: the mouse leaves the cursor on it.
#[test]
fn the_mouse_does_not_move_the_cursor_under_a_delete_question() {
    let mut app = app(data(), "");
    screen(&mut app);
    press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    wheel(&mut app, 2);
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(path_of("01a2b3c4-proj", "/work/proj")))
    );
}

/// Esc clears the filter and keeps the highlighted session, so Enter opens that one.
#[test]
fn esc_on_a_filter_keeps_the_highlighted_session() {
    let mut app = app(data(), "");
    let data = data();
    let second = data
        .sessions
        .iter()
        .filter(|s| s.cwd == data.folder)
        .nth(1)
        .expect("two sessions here");
    for c in second.title.chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Esc);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::ResumeFile(second.path.clone()))
    );
}

/// The question says `y/N`: Enter is its No. Ctrl+Y is the editor's key, not a yes.
#[test]
fn enter_or_a_chord_on_the_delete_question_deletes_nothing() {
    for tab in ['1', '3'] {
        for (code, mods) in [
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::Char('y'), KeyModifiers::CONTROL),
            (KeyCode::Char('y'), KeyModifiers::ALT),
        ] {
            let mut app = app(data(), "");
            press_with(&mut app, KeyCode::Char(tab), KeyModifiers::ALT);
            press_with(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
            assert!(screen(&mut app).contains("y/N"), "tab {tab}");
            assert_eq!(press_with(&mut app, code, mods), None, "tab {tab} {code:?} {mods:?}");
            assert!(!screen(&mut app).contains("y/N"), "the question is gone: {code:?}");
        }
    }
}

/// The All tab lists each folder once, under one header, whatever order its sessions were used in.
#[test]
fn the_all_tab_lists_each_folder_once() {
    let mut data = without_sesync();
    let first = data.sessions[0].clone();
    let mut other = first.clone();
    (other.id, other.cwd, other.title) = ("other".into(), "/work/elsewhere".into(), "a talk".into());
    let mut third = first.clone();
    (third.id, third.title) = ("third".into(), "third".into());
    data.sessions = vec![first, other, third];
    let mut app = app(data, "");
    press(&mut app, KeyCode::Tab);
    let shown = screen(&mut app);
    let headers = |folder: &str| {
        shown
            .lines()
            .filter(|line| line.trim_start_matches(['│', ' ']).starts_with(&format!("{folder} ")))
            .count()
    };
    assert_eq!(headers("/work/proj"), 1, "{shown}");
    assert_eq!(headers("/work/elsewhere"), 1, "{shown}");
    assert!(
        shown.find("third").unwrap() < shown.find("/work/elsewhere").unwrap(),
        "{shown}"
    );
}
