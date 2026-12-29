//! `/skills`: the popup opens on the manage tab and asks the host for the skills; its switches, its shop view and its
//! install are sent as commands and the host's answer is drawn on the screen. The host's side (the fixture folders, the
//! state file, the install) is in `spidair/src/skills_host.rs`. The Settings button is in `src/app/settings_tests.rs`.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::overlay::skills::{ShopRow, SkillRow, SkillScope, SkillsData};

const NONE: KeyModifiers = KeyModifiers::NONE;

fn skill(name: &str, description: &str, on: bool, source: &str) -> SkillRow {
    SkillRow {
        name: name.into(),
        description: description.into(),
        source: source.into(),
        user_only: false,
        session: None,
        default: None,
        on,
        listed: on,
    }
}

/// Two skills of the folder: `pdf` on, `tdd` switched off for this session (the prompt still lists it: at compaction).
fn manage_data() -> SkillsData {
    let mut tdd = skill("tdd", "Test first.", false, "shipped");
    tdd.session = Some(false);
    tdd.listed = true;
    SkillsData {
        rows: vec![skill("pdf", "Read and write PDF files.", true, "user"), tdd],
        ..SkillsData::default()
    }
}

/// The shop index: two skills from one repository, one of them installed already.
fn shop_data() -> SkillsData {
    let row = |id: &str, name: &str, description: &str, installed: bool| ShopRow {
        id: id.into(),
        name: name.into(),
        description: description.into(),
        source: "anthropics/skills".into(),
        license: "Apache-2.0".into(),
        files: vec!["SKILL.md".into()],
        installed,
    };
    SkillsData {
        rows: manage_data().rows,
        shop: vec![
            row(
                "anthropics/skills#skills/docx",
                "docx",
                "Word documents: create and edit.",
                false,
            ),
            row("anthropics/skills#skills/pdf", "pdf", "Read and write PDF files.", true),
        ],
        fetched: "2026-12-21T10:00:00Z".into(),
        ..SkillsData::default()
    }
}

fn app() -> App {
    App::new(Theme::default())
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

fn ctrl(app: &mut App, c: char) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
        Instant::now(),
    )
}

/// Types `line` and presses Enter; the command's answer, if any.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
}

/// The screen as text, one string (80 columns, 24 rows).
fn screen_text(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..24)
        .flat_map(|y| (0..100).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect()
}

/// The first row of a [`screen_text`] that holds `needle`.
fn row_with(screen: &str, needle: &str) -> String {
    screen
        .chars()
        .collect::<Vec<_>>()
        .chunks(100)
        .map(|row| row.iter().collect::<String>())
        .find(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("no row with {needle:?}: {screen}"))
}

fn answer(app: &mut App, data: SkillsData) {
    app.handle_ui(UiRequest::SetSkills(Box::new(data)), Instant::now());
}

#[test]
fn skills_opens_the_popup_on_the_manage_tab_and_asks_for_the_skills() {
    let mut app = app();
    app.handle_ui(UiRequest::SetCommandData(Box::default()), Instant::now());
    assert_eq!(run_line(&mut app, "/skills"), Some(AppCommand::SkillsData));
    answer(&mut app, manage_data());
    let screen = screen_text(&mut app);
    assert!(screen.contains("Skills"), "the popup's title: {screen}");
    assert!(screen.contains("manage"), "the manage tab: {screen}");
    assert!(
        screen.contains("pdf") && screen.contains("tdd"),
        "the active skills: {screen}"
    );
    assert!(screen.contains("1 on · 1 off"), "the count in the title: {screen}");
    let tdd = row_with(&screen, "  tdd ");
    assert!(tdd.contains("[ ]"), "tdd is switched off for this session: {tdd}");
    let pdf = row_with(&screen, "▸ pdf ");
    assert!(pdf.contains("(on)"), "pdf has no switch set and is on: {pdf}");
}

#[test]
fn space_switches_the_highlighted_skill_for_this_session_and_g_by_default() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, manage_data());
    assert_eq!(
        press(&mut app, KeyCode::Char(' ')),
        Some(AppCommand::SkillsSet {
            name: "pdf".into(),
            scope: SkillScope::Session,
            on: false,
        }),
        "pdf is on: the session switch turns it off"
    );
    assert_eq!(
        ctrl(&mut app, 'g'),
        Some(AppCommand::SkillsSet {
            name: "pdf".into(),
            scope: SkillScope::Default,
            on: false,
        })
    );
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Char(' ')),
        Some(AppCommand::SkillsSet {
            name: "tdd".into(),
            scope: SkillScope::Session,
            on: true,
        }),
        "tdd is off: the session switch turns it on"
    );
}

#[test]
fn the_shop_lists_the_index_and_searches_it_by_name_and_description() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, shop_data());
    press(&mut app, KeyCode::Tab);
    let screen = screen_text(&mut app);
    assert!(screen.contains("shop"), "the shop tab: {screen}");
    assert!(
        screen.contains("docx") && screen.contains("anthropics/skills"),
        "{screen}"
    );
    assert!(screen.contains("installed"), "the installed one is marked: {screen}");
    assert!(screen.contains("  pdf "), "both are listed: {screen}");
    for c in "word".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = screen_text(&mut app);
    assert!(screen.contains("docx"), "matched by description: {screen}");
    assert!(!screen.contains("  pdf "), "filtered out: {screen}");

    for _ in 0.."word".len() {
        press(&mut app, KeyCode::Backspace);
    }
    // "docx" is in the name only, not in the description or the source.
    for c in "docx".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = screen_text(&mut app);
    assert!(screen.contains("▸ docx "), "matched by name: {screen}");
    assert!(!screen.contains("  pdf "), "filtered out: {screen}");
}

#[test]
fn an_install_asks_once_and_the_second_enter_sends_it() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, shop_data());
    press(&mut app, KeyCode::Tab);
    assert_eq!(press(&mut app, KeyCode::Enter), None, "the first enter asks");
    assert!(screen_text(&mut app).contains("install docx from anthropics/skills?"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::SkillsInstall {
            id: "anthropics/skills#skills/docx".into(),
        })
    );
}

#[test]
fn ctrl_r_on_the_shop_refreshes_the_index_and_an_installed_skill_is_not_installed_again() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, shop_data());
    assert_eq!(ctrl(&mut app, 'r'), None, "ctrl+r does nothing on the manage tab");
    press(&mut app, KeyCode::Tab);
    assert_eq!(ctrl(&mut app, 'r'), Some(AppCommand::SkillsRefresh));
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "pdf is installed: no install asked"
    );
    assert!(
        screen_text(&mut app).contains("pdf is installed already."),
        "the note says so"
    );
}

#[test]
fn an_empty_index_says_to_retry_the_fetch() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, manage_data());
    press(&mut app, KeyCode::Tab);
    let screen = screen_text(&mut app);
    assert!(screen.contains("the shop is empty: ctrl+r to retry"), "{screen}");
    assert!(!screen.contains("refreshing"), "{screen}");
}

#[test]
fn g_sets_the_default_to_the_opposite_of_the_default_on_screen() {
    let mut app = app();
    run_line(&mut app, "/skills");
    // Off for this session, on by default: g must turn the default off (on: false), not set it to the shown state.
    let mut row = skill("pdf", "Read and write PDF files.", false, "user");
    row.session = Some(false);
    row.default = Some(true);
    answer(
        &mut app,
        SkillsData {
            rows: vec![row],
            ..SkillsData::default()
        },
    );
    assert_eq!(
        ctrl(&mut app, 'g'),
        Some(AppCommand::SkillsSet {
            name: "pdf".into(),
            scope: SkillScope::Default,
            on: false,
        })
    );
}

#[test]
fn ctrl_r_is_not_sent_while_a_refresh_runs() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut busy = shop_data();
    busy.refreshing = true;
    answer(&mut app, busy);
    press(&mut app, KeyCode::Tab);
    assert_eq!(ctrl(&mut app, 'r'), None, "a refresh is running: no second one");
    assert!(screen_text(&mut app).contains("refreshing the index"));
}

#[test]
fn the_prompt_column_says_per_prompt_with_injection_on_and_no_for_a_user_only_skill() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut hidden = skill("deploy", "Deploy the service.", true, "user");
    hidden.user_only = true;
    answer(
        &mut app,
        SkillsData {
            rows: vec![skill("pdf", "Read and write PDF files.", true, "user"), hidden],
            injection: true,
            ..SkillsData::default()
        },
    );
    let screen = screen_text(&mut app);
    assert!(screen.contains("per prompt"), "an injected skill: {screen}");
    assert!(!screen.contains("at compaction"), "no listing to wait for: {screen}");
    let deploy = row_with(&screen, "deploy (/name only)");
    assert!(deploy.contains(" no ") && !deploy.contains("per prompt"), "{deploy}");
}

#[test]
fn the_prompt_column_without_injection_is_no_for_a_user_only_skill_that_is_on() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut hidden = skill("deploy", "Deploy the service.", true, "user");
    hidden.user_only = true;
    hidden.listed = false;
    answer(
        &mut app,
        SkillsData {
            rows: vec![hidden],
            ..SkillsData::default()
        },
    );
    let screen = screen_text(&mut app);
    assert!(
        !screen.contains("at compaction"),
        "the listing never holds it: {screen}"
    );
    let deploy = row_with(&screen, "deploy (/name only)");
    assert!(deploy.contains(" no ") && !deploy.contains("yes"), "{deploy}");
}

#[test]
fn the_confirm_names_the_licence_and_lists_the_files_flagging_scripts_and_non_markdown() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut data = shop_data();
    data.shop[0].files = vec!["SKILL.md".into(), "scripts/extract.py".into(), "notes.txt".into()];
    answer(&mut app, data);
    press(&mut app, KeyCode::Tab);
    assert_eq!(press(&mut app, KeyCode::Enter), None, "the first enter asks");
    let screen = screen_text(&mut app);
    assert!(screen.contains("licence: Apache-2.0"), "{screen}");
    assert!(
        screen.contains("files (3): SKILL.md, scripts/extract.py, notes.txt"),
        "{screen}"
    );
    assert!(
        screen.contains("look first (2): scripts/extract.py (script, not .md), notes.txt (not .md)"),
        "{screen}"
    );
}

#[test]
fn the_confirm_warns_when_no_licence_was_found() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut data = shop_data();
    data.shop[0].license = String::new();
    answer(&mut app, data);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    let screen = screen_text(&mut app);
    assert!(screen.contains("licence: none found"), "{screen}");
    assert!(
        screen.contains("no licence file in the skill or its repository"),
        "{screen}"
    );
}

/// A filter may start with `g`: the switch that is saved for every later session takes a chord.
#[test]
fn typing_a_filter_that_starts_with_g_changes_no_default() {
    let mut app = app();
    run_line(&mut app, "/skills");
    answer(&mut app, manage_data());
    for c in "git".chars() {
        assert_eq!(press(&mut app, KeyCode::Char(c)), None, "{c}");
    }
    assert!(screen_text(&mut app).contains("git"), "the filter is typed");
}

/// Esc on a filter leaves the cursor on the row it found, so `space` switches that one.
#[test]
fn esc_on_a_filter_keeps_the_row_the_cursor_was_on() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let data = manage_data();
    let second = data.rows[1].name.clone();
    answer(&mut app, data);
    for c in second.chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Esc);
    let Some(AppCommand::SkillsSet { name, .. }) = press(&mut app, KeyCode::Char(' ')) else {
        panic!("space switches a skill");
    };
    assert_eq!(name, second);
}

/// The shop keeps its row too, and an Esc with no filter closes the popup.
#[test]
fn esc_keeps_the_shop_row_and_closes_an_unfiltered_popup() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut data = shop_data();
    data.shop.reverse();
    answer(&mut app, data);
    press(&mut app, KeyCode::Tab);
    for c in "docx".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Esc);
    let shown = screen_text(&mut app);
    assert!(shown.contains("▸ docx"), "{shown}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.overlay_open(), "an Esc with no filter closes the popup");
}

/// The files to look at are on screen when the install asks, whole, on a small terminal and far down the list.
#[test]
fn the_install_warning_is_whole_and_on_screen_on_a_small_terminal() {
    let mut app = app();
    run_line(&mut app, "/skills");
    let mut data = shop_data();
    let mut row = data.shop[0].clone();
    data.shop = (0..12)
        .map(|i| {
            let mut other = row.clone();
            (other.id, other.name) = (format!("id-{i}"), format!("skill-{i}"));
            other
        })
        .collect();
    row.license = String::new();
    row.files = vec!["SKILL.md".into(), "a.txt".into(), "b.txt".into(), "scripts/x.sh".into()];
    data.shop[4] = row;
    answer(&mut app, data);
    press(&mut app, KeyCode::Tab);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let mut term = Terminal::new(TestBackend::new(60, 24)).unwrap();
    term.draw(|frame| app.draw(frame)).unwrap();
    let buf = term.backend().buffer();
    let shown: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    for part in ["scripts/x.sh", "look first (3)", "read the terms before", "esc cancels"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
}
