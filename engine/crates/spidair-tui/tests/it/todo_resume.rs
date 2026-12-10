//! A resumed session brings the todo list back to the Todo tab: the stored `todo` results on the path are replayed into
//! the app before its first frame, and the last one decides (an open list shows, a cleared one does not). No copy is
//! drawn above the prompt (operator, 2026-12-04: the tab is the one place).

use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::source::replay_session;

const OPEN: &str = include_str!("../fixtures/todo-session.jsonl");
const CLEARED: &str = include_str!("../fixtures/todo-cleared-session.jsonl");

/// Loads a stored session into a fresh app (every event, no frame in between) and returns the first frame.
fn resumed_screen(jsonl: &str) -> String {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    for ev in replay_session(jsonl).unwrap_or_else(|e| panic!("{e}")) {
        app.handle_agent(&ev, now);
    }
    let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap_or_else(|e| panic!("{e}"));
    term.draw(|f| app.draw(f)).unwrap_or_else(|e| panic!("{e}"));
    let buf = term.backend().buffer();
    (0..16)
        .map(|y| {
            (0..60)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The Todo tab's header meta after a resume (`N open`), empty without a list.
fn resumed_tab(jsonl: &str) -> String {
    use spidair_tui::panel::side::SideView;
    use spidair_tui::panel::side::todo::TodoView;
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    for ev in replay_session(jsonl).unwrap_or_else(|e| panic!("{e}")) {
        app.handle_agent(&ev, now);
    }
    app.side().view::<TodoView>().map(SideView::meta).unwrap_or_default()
}

#[test]
fn the_list_is_back_in_the_todo_tab_on_resume() {
    assert_eq!(
        resumed_tab(OPEN),
        "2 open",
        "the stored list (1 of 3 done) is the tab's"
    );
    let screen = resumed_screen(OPEN);
    assert!(!screen.contains("Todo 1/3"), "no widget above the prompt: {screen}");
}

#[test]
fn the_list_is_absent_when_the_last_stored_result_cleared_it() {
    let tab = resumed_tab(CLEARED);
    assert!(tab.is_empty() || tab == "0 open", "{tab:?}");
    let screen = resumed_screen(CLEARED);
    assert!(!screen.contains("Todo "), "{screen}");
    assert!(!screen.contains("tag v1"), "{screen}");
}
