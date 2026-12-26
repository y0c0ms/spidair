//! Plan mode in the app: the `/plan` toggle on the shared [`PlanMode`], the `PLAN` badge, and the budget line. Shift+Tab
//! cycles the thinking level (Pi), not plan mode.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_plan::PlanMode;
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest, plan_link};
use spidair_tui::footer::FooterData;
use spidair_types::AgentEvent;

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..20)
        .map(|y| {
            (0..100)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn back_tab(app: &mut App) {
    let key = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    app.handle_terminal(Event::Key(key), Instant::now());
}

/// Types `/plan` and presses Enter.
fn plan_command(app: &mut App) {
    for c in "/plan".chars() {
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
            Instant::now(),
        );
    }
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Instant::now(),
    );
}

#[test]
fn plan_command_toggles_the_shared_plan_mode_and_the_badge_follows() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    assert!(!screen(&mut app).contains("PLAN"));

    plan_command(&mut app);
    assert!(mode.enabled(), "the command sets the shared state the gate reads");
    assert!(screen(&mut app).contains("PLAN"));

    plan_command(&mut app);
    assert!(!mode.enabled());
    assert!(!screen(&mut app).contains("PLAN"));
}

#[test]
fn plan_command_works_while_the_agent_runs() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    plan_command(&mut app);
    assert!(mode.enabled(), "applies at the next tool call");
    assert!(app.is_running());
}

#[test]
fn plan_command_without_plan_mode_says_so() {
    let mut app = App::new(Theme::default());
    plan_command(&mut app);
    let shown = screen(&mut app);
    assert!(!shown.contains("PLAN"));
    assert!(shown.contains("Plan mode is not available in this session"));
}

#[test]
fn shift_tab_no_longer_toggles_plan_mode() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    back_tab(&mut app);
    assert!(!mode.enabled(), "Shift+Tab cycles the thinking level");
}

#[test]
fn plan_mode_set_outside_the_key_shows_in_the_footer_on_the_next_frame() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    assert!(!screen(&mut app).contains("PLAN"));
    mode.set(true);
    assert!(screen(&mut app).contains("PLAN"));
}

#[test]
fn an_extension_footer_update_keeps_the_badge() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    mode.set(true);
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        Instant::now(),
    );
    assert!(screen(&mut app).contains("PLAN"));
}

#[test]
fn budget_line_request_shows_and_clears() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(UiRequest::SetBudget(Some("turns 3/10".into())), now);
    assert!(screen(&mut app).contains("turns 3/10"));
    app.handle_ui(UiRequest::SetBudget(None), now);
    assert!(!screen(&mut app).contains("turns"));
}

#[test]
fn shift_tab_inside_a_dialog_still_toggles_the_confirm_answer() {
    let mode = PlanMode::default();
    let (_approver, link) = plan_link();
    let mut app = App::new(Theme::default()).with_plan_mode(mode.clone(), link);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::Confirm {
            title: "Sure?".into(),
            message: String::new(),
            reply: tx,
        },
        Instant::now(),
    );
    back_tab(&mut app);
    assert!(
        !mode.enabled(),
        "Shift+Tab is Confirm's yes/no toggle while a dialog is up"
    );
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Instant::now(),
    );
    assert_eq!(rx.try_recv(), Ok(false));
}
