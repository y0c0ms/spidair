//! Lines that programs type into the pane, and text that reaches a question which is none of its choices: through
//! [`App::handle_terminal`], as the UI loop does, on an explicit clock.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::oneshot;

use super::{App, AppCommand, Presence, UiRequest};
use crate::theme::Theme;

const MIN: Duration = Duration::from_mins(1);

fn press(app: &mut App, code: KeyCode, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now)
}

/// Types `line` and Enter, as `herdr pane send-text` and a person do; what the Enter sent.
fn enter_line(app: &mut App, line: &str, now: Instant) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c), now), None, "typing {c}");
    }
    press(app, KeyCode::Enter, now)
}

/// An app whose operator last pressed a key at the returned instant.
fn app() -> (App, Presence, Instant) {
    let presence = Presence::default();
    let mut app = App::new(Theme::default()).with_presence(presence.clone());
    let now = Instant::now();
    press(&mut app, KeyCode::Left, now);
    (app, presence, now)
}

fn ask(app: &mut App, now: Instant) -> oneshot::Receiver<Option<usize>> {
    let (reply, answer) = oneshot::channel();
    let items = ["Send as is", "Compact first, then send", "Cancel"].map(str::to_owned);
    app.handle_ui(
        UiRequest::Select {
            title: "The provider cache expired".into(),
            items: items.to_vec(),
            reply,
        },
        now,
    );
    answer
}

#[test]
fn a_line_a_program_typed_is_its_message_and_no_sign_of_the_operator() {
    let (mut app, presence, start) = app();
    let now = start + 10 * MIN;
    let sent = enter_line(&mut app, "[wake] check: hello", now);
    assert_eq!(sent, Some(AppCommand::FromProgram("[wake] check: hello".into())));
    assert_eq!(presence.idle(now), 10 * MIN, "the operator is still away");
    assert_eq!(
        enter_line(&mut app, "hi", now),
        Some(AppCommand::Prompt("hi".into())),
        "the operator's own line"
    );
    assert_eq!(presence.idle(now), Duration::ZERO);
}

#[test]
fn the_wheel_and_a_paste_are_the_operator_and_a_moving_pointer_or_a_released_key_is_not() {
    let (mut app, presence, start) = app();
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        })
    };
    let now = start + MIN;
    app.handle_terminal(mouse(MouseEventKind::Moved), now);
    app.handle_terminal(mouse(MouseEventKind::Up(MouseButton::Left)), now);
    app.handle_terminal(Event::Resize(80, 24), now);
    let release = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
    app.handle_terminal(Event::Key(release), now);
    assert_eq!(presence.idle(now), MIN);
    app.handle_terminal(mouse(MouseEventKind::ScrollUp), now);
    assert_eq!(presence.idle(now), Duration::ZERO);
    app.handle_terminal(Event::Paste("text".into()), now + MIN);
    assert_eq!(presence.idle(now + MIN), Duration::ZERO);
}

/// 24 Dec 2026: the alarms typed into the open question filled its filter, and nothing could answer it any more.
#[test]
fn an_alarm_typed_or_pasted_into_a_question_is_delivered_and_answers_nothing() {
    let (mut app, presence, start) = app();
    let mut answer = ask(&mut app, start);
    let now = start + 10 * MIN;
    let alarm = Some(AppCommand::FromProgram("[wake] check: hello".into()));
    assert_eq!(enter_line(&mut app, "[wake] check: hello", now), alarm);
    assert_eq!(
        app.handle_terminal(Event::Paste("[wake] check: hello".into()), now),
        alarm
    );
    assert_eq!(press(&mut app, KeyCode::Enter, now), None);
    assert!(answer.try_recv().is_err(), "the question still waits");
    assert_eq!(presence.idle(now), 10 * MIN, "nobody was there");
    assert_eq!(app.editor.text(), "");
    // The operator is back: an arrow and Enter answer.
    press(&mut app, KeyCode::Down, now);
    press(&mut app, KeyCode::Down, now);
    press(&mut app, KeyCode::Enter, now);
    assert_eq!(answer.try_recv(), Ok(Some(1)));
}

#[test]
fn the_operators_text_that_is_no_choice_goes_to_the_prompt() {
    let (mut app, _, now) = app();
    let mut answer = ask(&mut app, now);
    assert_eq!(enter_line(&mut app, "look at the log too", now), None);
    assert_eq!(app.handle_terminal(Event::Paste("one\ntwo".into()), now), None);
    assert_eq!(app.editor.text(), "look at the log too\none\ntwo");
    assert!(answer.try_recv().is_err());
    // The prompt the question was about comes back before it.
    press(&mut app, KeyCode::Esc, now);
    assert_eq!(answer.try_recv(), Ok(None));
    app.handle_ui(UiRequest::ReturnPrompt("the prompt".into()), now);
    assert_eq!(app.editor.text(), "the prompt\n\nlook at the log too\none\ntwo");
}

/// A program's message can raise the question while the operator types: their words are the prompt's, not a filter, and
/// their Enter is no answer.
#[test]
fn words_typed_as_a_question_of_the_hosts_opens_go_on_into_the_prompt() {
    let (mut app, _, start) = app();
    press(&mut app, KeyCode::Char('s'), start);
    let mut answer = ask(&mut app, start);
    let soon = start + Duration::from_millis(200);
    press(&mut app, KeyCode::Char('o'), soon);
    press(&mut app, KeyCode::Enter, soon);
    assert_eq!(app.editor.text(), "so");
    assert!(answer.try_recv().is_err());
    press(&mut app, KeyCode::Enter, start + Duration::from_millis(1_300));
    assert_eq!(answer.try_recv(), Ok(Some(0)));
}

#[test]
fn a_question_the_host_answered_itself_is_taken_down() {
    let (mut app, _, now) = app();
    drop(ask(&mut app, now));
    app.handle_ui(
        UiRequest::Notice {
            text: "compacted".into(),
        },
        now,
    );
    assert!(app.dialogs.is_empty());
}

#[test]
fn an_input_nobody_waits_for_is_taken_down_and_one_somebody_does_stays() {
    let (mut app, _, now) = app();
    let input = |reply| UiRequest::Input {
        title: "Name".into(),
        placeholder: None,
        masked: false,
        reply,
    };
    let (kept, answer) = oneshot::channel();
    app.handle_ui(input(kept), now);
    app.handle_ui(input(oneshot::channel().0), now);
    app.handle_ui(UiRequest::Notice { text: "done".into() }, now);
    assert_eq!(app.dialogs.len(), 1);
    drop(answer);
    app.handle_ui(UiRequest::Notice { text: "done".into() }, now);
    assert!(app.dialogs.is_empty());
}
