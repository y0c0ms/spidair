//! Navigation by name (VM-67): `open_view` and the "open \<view\>" phrases switch the side view named, an unknown name
//! lists the names and changes nothing, and Browser is a name only while its tab is on.

use super::App;
use super::view_names::{VIEW_NAMES, display_name, resolve_view};
use crate::panel::settings::PanelSettings;
use crate::theme::Theme;

const DEFAULT_IDS: [&str; 8] = [
    "agents", "diagrams", "files", "git", "todo", "jobs", "board", "settings",
];

#[test]
fn vm67_the_built_in_view_names_are_the_side_bar_names() {
    let names: Vec<&str> = VIEW_NAMES.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "Agents", "Canvas", "Files", "Git", "Todo", "Jobs", "Board", "Settings", "Browser"
        ],
        "Board replaced the Inbox tab"
    );
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_browser_tab(true));
    let mut shown = 0;
    // A hosted view has no tab of its own.
    for view in app.side.views_mut().filter(|view| view.host().is_none()) {
        assert_eq!(view.title(), display_name(view.id()), "the {} tab's title", view.id());
        shown += 1;
    }
    assert_eq!(shown, VIEW_NAMES.len(), "every name is a side view");
}

#[test]
fn vm67_a_name_resolves_to_its_view_id_case_free() {
    assert_eq!(resolve_view("git", &DEFAULT_IDS), Ok("git"));
    assert_eq!(resolve_view("  Files ", &DEFAULT_IDS), Ok("files"));
    assert_eq!(resolve_view("the board", &DEFAULT_IDS), Ok("board"));
}

#[test]
fn vm67_an_unknown_name_gives_the_list_of_names() {
    let message = resolve_view("calendar", &DEFAULT_IDS).unwrap_err();
    for name in ["Agents", "Canvas", "Files", "Git", "Todo", "Jobs", "Board", "Settings"] {
        assert!(message.contains(name), "{message}");
    }
    assert!(
        !message.contains("Browser"),
        "no Browser while its tab is off: {message}"
    );
}

#[test]
fn the_reminders_and_the_old_notes_name_open_the_todo_tab() {
    assert_eq!(resolve_view("reminders", &DEFAULT_IDS), Ok("todo"));
    assert_eq!(resolve_view("Notes", &DEFAULT_IDS), Ok("todo"));
}

/// The tab was called Diagrams until 30 Dec 2026: the `open_view` description of a running session and the operator's habit
/// still say it, and a saved layout holds its id.
#[test]
fn the_old_diagrams_name_opens_the_canvas_tab_by_name_and_from_a_saved_layout() {
    for name in ["Canvas", "canvas", "Diagrams", "the diagrams"] {
        assert_eq!(resolve_view(name, &DEFAULT_IDS), Ok("diagrams"), "{name}");
        let mut app = App::new(Theme::default());
        assert_eq!(app.open_view_named(name), "Opened Canvas.", "{name}");
        assert_eq!(app.side().current_id(), Some("diagrams"), "{name}");
    }
    let saved = App::new(Theme::default()).with_side_layout(false, Some("diagrams".into()), Box::new(|_, _| {}));
    assert_eq!(saved.side().current_id(), Some("diagrams"));
    assert_eq!(display_name("diagrams"), "Canvas");
}

#[test]
fn vm67_browser_is_a_name_only_while_its_tab_is_on() {
    assert!(resolve_view("browser", &DEFAULT_IDS).is_err());
    let with_browser = [DEFAULT_IDS.as_slice(), &["browser"]].concat();
    assert_eq!(resolve_view("browser", &with_browser), Ok("browser"));
}

#[test]
fn vm67_open_view_switches_to_the_named_view() {
    let mut app = App::new(Theme::default());
    let reply = app.open_view_named("git");
    assert!(reply.contains("Git"), "{reply}");
    assert_eq!(app.side().current_id(), Some("git"));
}

/// "Opened X." means the column is there, also for a tab with nothing to show yet. A screen too narrow for it beside
/// the chat keeps the chat and says where the view is.
#[test]
fn an_opened_view_is_on_screen_or_the_answer_says_it_is_not() {
    let draw = |app: &mut App, width: u16| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 30)).unwrap();
        term.draw(|frame| app.draw(frame)).unwrap();
    };
    for name in ["todo", "notes", "jobs"] {
        let mut app = App::new(Theme::default());
        draw(&mut app, 100);
        let reply = app.open_view_named(name);
        assert!(reply.starts_with("Opened "), "{reply}");
        draw(&mut app, 100);
        assert!(
            app.side_area.width > app.side().rail_width(),
            "{name}: the column is drawn"
        );

        let mut app = App::new(Theme::default());
        draw(&mut app, 50);
        let reply = app.open_view_named(name);
        assert!(reply.contains("too narrow"), "{reply}");
        assert!(!app.side().takes_over(), "{name}: the chat stays");
    }
}

#[test]
fn vm67_an_unknown_view_changes_nothing_and_says_the_names() {
    let mut app = App::new(Theme::default());
    let before = app.side().current_id();
    let reply = app.open_view_named("calendar");
    assert!(reply.contains("Agents") && reply.contains("Board"), "{reply}");
    assert_eq!(app.side().current_id(), before);
}

#[test]
fn vm67_browser_opens_by_name_only_with_its_tab() {
    let mut off = App::new(Theme::default());
    assert!(
        off.open_view_named("browser").contains("Agents"),
        "the names without Browser"
    );
    let mut on = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_browser_tab(true));
    assert!(on.open_view_named("browser").contains("Opened Browser"));
    assert_eq!(on.side().current_id(), Some("browser"));
}

/// The perf gate (`tools/tab-perf.py`) fails a train for a tab with no budget; this fails the test run first.
#[test]
fn every_built_in_side_tab_has_a_perf_budget_in_each_render_and_app_table() {
    let budgets = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/budgets.toml"))
        .expect("tools/budgets.toml");
    for table in [
        "perf.render_p99_us_60x50",
        "perf.render_p99_us_40x30",
        "perf.app_p99_us_120x50",
    ] {
        let body: Vec<&str> = budgets
            .lines()
            .skip_while(|line| line.trim() != format!("[{table}]"))
            .skip(1)
            .take_while(|line| !line.trim_start().starts_with('['))
            .collect();
        for id in App::new(Theme::default()).side_view_ids() {
            assert!(
                body.iter().any(|line| line.trim_start().starts_with(&format!("{id} "))),
                "tools/budgets.toml [{table}] has no budget for the {id} tab"
            );
        }
    }
}

/// "show files" said by the operator opens the column in a narrow window too; the model's `open_view` does not take
/// the screen from the chat.
#[test]
fn a_view_the_operator_asked_for_by_voice_shows_in_a_narrow_window() {
    for (by_operator, shown) in [(false, false), (true, true)] {
        let mut app = App::new(Theme::default());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(62, 24)).expect("terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        let (reply, _answer) = tokio::sync::oneshot::channel();
        app.handle_ui(
            crate::app::UiRequest::OpenView {
                name: "todo".into(),
                by_operator,
                reply,
            },
            std::time::Instant::now(),
        );
        term.draw(|frame| app.draw(frame)).expect("draw");
        assert_eq!(app.side.takes_over(), shown, "by_operator {by_operator}");
    }
}

/// The model's `open_view` while the operator types in a field of the column: the field stays in front with its keys, and the
/// view gets the dot. Over a list that has the keys the view shows, and the keys go to the prompt: they were not meant for it.
#[test]
fn the_models_open_view_never_hands_the_operators_keys_to_another_view() {
    let ask = |app: &mut App, name: &str| {
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let request = crate::app::UiRequest::OpenView {
            name: name.into(),
            by_operator: false,
            reply,
        };
        app.handle_ui(request, std::time::Instant::now());
        answer.try_recv().expect("answered")
    };
    let mut app = App::new(Theme::default());
    app.select_view("files");
    app.side.set_focused(true);
    assert_eq!(ask(&mut app, "git"), "Opened Git.");
    assert!(!app.side.focused(), "the prompt has the keys");

    app.select_view("files");
    app.side.set_focused(true);
    app.side
        .handle_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('/')));
    assert!(app.side.modal(), "the search field has the keys");
    let answer = ask(&mut app, "canvas");
    assert!(
        answer.starts_with("Canvas is not in front: the operator types in the Files tab"),
        "{answer}"
    );
    assert_eq!(app.side.current_id(), Some("files"));
    assert!(app.side.modal() && app.side.is_unseen("diagrams"));
}
