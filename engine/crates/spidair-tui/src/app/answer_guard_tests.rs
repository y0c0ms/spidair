//! A key typed in the prompt, or meant for the question before, answers no approval and accepts no plan.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use spidair_approve::{Answer, AskBridge, AskRequest};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

use super::plan::PlanRequest;
use super::{App, UiRequest, approval_bridge};
use crate::dialog::DialogOutcome;
use crate::theme::Theme;

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now);
}

fn letter(app: &mut App, c: char, mods: KeyModifiers, now: Instant) {
    press(app, KeyCode::Char(c), mods, now);
}

/// The gate's side of the approvals of one app.
struct Gate {
    bridge: Arc<dyn AskBridge>,
    ui: UnboundedReceiver<UiRequest>,
}

fn gate() -> Gate {
    let (tx, ui) = tokio::sync::mpsc::unbounded_channel();
    Gate {
        bridge: approval_bridge(tx),
        ui,
    }
}

/// A bash question that offers the session choice.
fn request() -> AskRequest {
    AskRequest {
        tool: "bash".to_owned(),
        pattern: "rm *".to_owned(),
        summary: "bash `rm x`".to_owned(),
        detail: "rm x".to_owned(),
        offers_session: true,
        deny_focused: false,
        rule: None,
    }
}

/// A bash question on `app`'s screen, with the session choice; the handle gives its answer.
async fn ask(gate: &mut Gate, app: &mut App, now: Instant) -> JoinHandle<Answer> {
    let bridge = Arc::clone(&gate.bridge);
    let pending = tokio::spawn(async move { bridge.ask(request()).await });
    let request = gate.ui.recv().await.expect("the question reaches the UI");
    app.handle_ui(request, now);
    pending
}

fn plan(app: &mut App, now: Instant) -> Receiver<DialogOutcome> {
    let (reply, decided) = std::sync::mpsc::sync_channel(1);
    let plan = "# Plan\n\nDo it.".to_owned();
    app.handle_plan(PlanRequest { plan, reply }, now);
    decided
}

/// Ctrl+A goes to the start of the prompt's line and Ctrl+Y yanks: neither allows a call, during the typing hold and
/// after it.
#[tokio::test]
async fn the_prompts_editing_chords_answer_no_approval() {
    let start = Instant::now();
    let later = start + Duration::from_secs(5);
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    letter(&mut app, 'x', NONE, start);
    let pending = ask(&mut gate, &mut app, start).await;
    letter(&mut app, 'a', CTRL, start);
    assert_eq!(app.dialogs(), 1, "Ctrl+A during the hold");
    assert_eq!(app.editor_mut().cursor_offset(), 0, "Ctrl+A moved the prompt's cursor");
    for (c, mods) in [('a', CTRL), ('y', CTRL), ('y', ALT), ('n', CTRL), ('a', ALT)] {
        letter(&mut app, c, mods, later);
        assert_eq!(app.dialogs(), 1, "{mods:?}+{c} after the pause");
    }
    assert!(!pending.is_finished());
    letter(&mut app, 'y', NONE, later);
    assert_eq!(pending.await.unwrap(), Answer::AllowOnce);
}

#[test]
fn a_chord_neither_accepts_a_plan_nor_says_yes() {
    let now = Instant::now();
    let mut app = App::new(Theme::default());
    let decided = plan(&mut app, now);
    for (c, mods) in [('a', CTRL), ('a', ALT), ('d', CTRL), ('c', ALT)] {
        letter(&mut app, c, mods, now);
    }
    assert!(decided.try_recv().is_err(), "no chord decides a plan");
    assert_eq!(app.dialogs(), 1);
    letter(&mut app, 'a', NONE, now);
    assert_eq!(decided.try_recv(), Ok(DialogOutcome::Confirmed(true)));

    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let (title, message) = ("Sure?".to_owned(), String::new());
    app.handle_ui(UiRequest::Confirm { title, message, reply }, now);
    letter(&mut app, 'y', CTRL, now);
    letter(&mut app, 'y', ALT, now);
    assert!(answer.try_recv().is_err(), "Ctrl+Y is no yes");
    letter(&mut app, 'y', NONE, now);
    assert_eq!(answer.try_recv(), Ok(true));
}

/// A doubled or held key answers one question: the next one stays until the key is pressed again on its own.
#[tokio::test]
async fn a_doubled_or_held_answer_key_answers_one_question() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    let first = ask(&mut gate, &mut app, start).await;
    let second = ask(&mut gate, &mut app, start).await;
    letter(&mut app, 'y', NONE, at(0));
    assert_eq!(first.await.unwrap(), Answer::AllowOnce);
    // Held: a press every 100 ms, each one within the last one's wait.
    for ms in [50, 150, 250, 600, 900] {
        letter(&mut app, 'Y', NONE, at(ms));
        assert_eq!(app.dialogs(), 1, "the press at {ms} ms");
    }
    let repeat = KeyEvent::new_with_kind(KeyCode::Char('y'), NONE, KeyEventKind::Repeat);
    app.handle_terminal(Event::Key(repeat), at(5_000));
    assert_eq!(app.dialogs(), 1, "a key the terminal calls a repeat");
    letter(&mut app, 'y', NONE, at(6_000));
    assert_eq!(second.await.unwrap(), Answer::AllowOnce);
}

/// Another answer key is another press: it answers at once.
#[tokio::test]
async fn a_different_answer_key_answers_the_next_question_at_once() {
    let now = Instant::now();
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    let first = ask(&mut gate, &mut app, now).await;
    let second = ask(&mut gate, &mut app, now).await;
    letter(&mut app, 'y', NONE, now);
    letter(&mut app, 'n', NONE, now);
    assert_eq!(first.await.unwrap(), Answer::AllowOnce);
    assert_eq!(second.await.unwrap(), Answer::Deny);
}

/// A key pressed for a question that expires under the finger does not answer the one behind it.
#[tokio::test(start_paused = true)]
async fn a_key_pressed_as_a_question_expires_does_not_answer_the_next() {
    let now = Instant::now();
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    let first = ask(&mut gate, &mut app, now).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    let second = ask(&mut gate, &mut app, now).await;
    tokio::time::advance(Duration::from_secs(50)).await;
    let expiry = gate.ui.recv().await.expect("the first question expires");
    app.handle_ui(expiry, now);
    assert_eq!(first.await.unwrap(), Answer::TimedOut(Duration::from_secs(60)));
    letter(&mut app, 'y', NONE, now + Duration::from_millis(100));
    assert_eq!(app.dialogs(), 1, "the press was for the question that closed");
    letter(&mut app, 'y', NONE, now + Duration::from_secs(2));
    assert_eq!(second.await.unwrap(), Answer::AllowOnce);
}

/// A side view with a box open (the Files search) keeps its keys until a question comes: then the question has them,
/// else nobody could answer it.
#[tokio::test]
async fn a_question_takes_the_keys_from_a_side_field() {
    let now = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let mut gate = gate();
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    letter(&mut app, 'p', CTRL, now);
    assert!(app.side_modal(), "the search field has the keys");
    let pending = ask(&mut gate, &mut app, now).await;
    letter(&mut app, 'y', NONE, now);
    assert_eq!(app.dialogs(), 0);
    assert_eq!(pending.await.unwrap(), Answer::AllowOnce);
    assert!(app.side_modal(), "and the field has the keys again");
}

/// The wait is 400 ms from the last press: at its end the key is a press of its own.
#[tokio::test]
async fn the_same_key_answers_again_once_the_wait_is_over() {
    let start = Instant::now();
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    let first = ask(&mut gate, &mut app, start).await;
    let second = ask(&mut gate, &mut app, start).await;
    letter(&mut app, 'y', NONE, start);
    letter(&mut app, 'y', NONE, start + Duration::from_millis(400));
    assert_eq!(first.await.unwrap(), Answer::AllowOnce);
    assert_eq!(second.await.unwrap(), Answer::AllowOnce);
}

/// Only a key that answered is held back: moving in a question twice moves twice.
#[tokio::test]
async fn a_key_that_answered_nothing_is_not_held_back() {
    let now = Instant::now();
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    let pending = ask(&mut gate, &mut app, now).await;
    for code in [KeyCode::Down, KeyCode::Down, KeyCode::Enter] {
        press(&mut app, code, NONE, now);
    }
    assert_eq!(pending.await.unwrap(), Answer::Deny);
}

/// A question that expires behind the one in front leaves the front one's keys alone.
#[tokio::test(start_paused = true)]
async fn an_expiry_behind_the_front_question_holds_no_key() {
    let now = Instant::now();
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    // The one asked first is shown second, so it expires while the other is in front.
    let bridge = Arc::clone(&gate.bridge);
    let behind = tokio::spawn(async move { bridge.ask(request()).await });
    let first_asked = gate.ui.recv().await.expect("the first question");
    tokio::time::advance(Duration::from_secs(10)).await;
    let front = ask(&mut gate, &mut app, now).await;
    app.handle_ui(first_asked, now);
    tokio::time::advance(Duration::from_secs(50)).await;
    let expiry = gate.ui.recv().await.expect("the first question expires");
    app.handle_ui(expiry, now);
    assert_eq!(behind.await.unwrap(), Answer::TimedOut(Duration::from_secs(60)));
    letter(&mut app, 'y', NONE, now);
    assert_eq!(front.await.unwrap(), Answer::AllowOnce);
}

/// The feedback box is the prompt: the Enter that sends the comment is not held back by the Enter that answered the
/// question before the plan.
#[test]
fn the_feedback_box_takes_every_key_at_once() {
    let now = Instant::now();
    let mut app = App::new(Theme::default());
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let (title, message) = ("Sure?".to_owned(), String::new());
    app.handle_ui(UiRequest::Confirm { title, message, reply }, now);
    let decided = plan(&mut app, now);
    press(&mut app, KeyCode::Enter, NONE, now);
    letter(&mut app, 'c', NONE, now);
    letter(&mut app, 'n', NONE, now);
    press(&mut app, KeyCode::Enter, NONE, now);
    assert_eq!(decided.try_recv(), Ok(DialogOutcome::Submitted("n".to_owned())));
}

/// During the typing hold a chord the app binds is no typing: it does not reach the prompt, and it does not make the
/// hold longer.
#[tokio::test]
async fn a_bound_chord_does_not_renew_the_typing_hold() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut gate = gate();
    let mut app = App::new(Theme::default());
    letter(&mut app, 'x', NONE, start);
    let pending = ask(&mut gate, &mut app, start).await;
    letter(&mut app, 'v', CTRL, at(900));
    letter(&mut app, 'y', NONE, at(1_100));
    assert_eq!(pending.await.unwrap(), Answer::AllowOnce);
}
