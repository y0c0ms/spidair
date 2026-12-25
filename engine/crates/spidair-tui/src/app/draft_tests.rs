//! The prompt's draft keeps what its markers stand for: beside a plan's feedback box, in the box, and under the cursor.

use std::io;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use super::plan::PlanRequest;
use super::{App, AppCommand};
use crate::clipboard_paste::{ClipboardReader, Contents};
use crate::dialog::DialogOutcome;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;

struct Clipboard;

impl ClipboardReader for Clipboard {
    fn contents(&self) -> io::Result<Contents> {
        Ok(Contents::Text("from the clipboard".to_owned()))
    }
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn paste(app: &mut App, text: &str) {
    app.handle_terminal(Event::Paste(text.to_owned()), Instant::now());
}

fn big(line: &str) -> String {
    vec![line; 30].join("\n")
}

/// Pastes `text` and answers "Send inline".
fn paste_inline(app: &mut App, text: &str) {
    paste(app, text);
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert_eq!(app.dialogs(), 0, "answered");
}

fn sent_prompt(app: &mut App) -> String {
    match press(app, KeyCode::Enter) {
        Some(AppCommand::Prompt(text)) => text,
        other => panic!("expected a prompt, got {other:?}"),
    }
}

/// A plan's question in front, and `c` chosen: the prompt is the feedback box.
fn comment_box(app: &mut App) -> Receiver<DialogOutcome> {
    let (reply, decided) = std::sync::mpsc::sync_channel(1);
    let plan = "# Plan\n\nDo it.".to_owned();
    app.handle_plan(PlanRequest { plan, reply }, Instant::now());
    // The typing of the draft is over: the question takes the key.
    app.last_typed = None;
    press(app, KeyCode::Char('c'));
    assert!(app.plan_feedback(), "the box is open");
    decided
}

#[test]
fn commenting_on_a_plan_keeps_the_drafts_pastes_and_cursor() {
    let mut app = App::new(Theme::default());
    typed(&mut app, "draft: ");
    paste_inline(&mut app, &big("kept"));
    typed(&mut app, " end");
    press(&mut app, KeyCode::Left);
    let cursor = app.editor_mut().cursor_offset();
    let decided = comment_box(&mut app);
    assert_eq!(app.editor_mut().text(), "", "the box starts empty");
    typed(&mut app, "no");
    press(&mut app, KeyCode::Enter);
    assert_eq!(decided.try_recv(), Ok(DialogOutcome::Submitted("no".to_owned())));
    assert_eq!(app.editor_mut().cursor_offset(), cursor);
    assert_eq!(sent_prompt(&mut app), format!("draft: {} end", big("kept")));
}

#[test]
fn a_big_paste_into_the_feedback_box_is_part_of_the_comment() {
    let mut app = App::new(Theme::default());
    let decided = comment_box(&mut app);
    typed(&mut app, "see: ");
    paste(&mut app, &big("row"));
    assert_eq!(app.dialogs(), 1, "no file question waits behind the plan's");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        decided.try_recv(),
        Ok(DialogOutcome::Submitted(format!("see: {}", big("row"))))
    );
    assert_eq!(app.dialogs(), 0);
}

#[test]
fn the_paste_key_reads_the_clipboard_into_the_feedback_box() {
    let mut app = App::new(Theme::default());
    app.clipboard_reader = Box::new(Clipboard);
    let decided = comment_box(&mut app);
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        Instant::now(),
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        decided.try_recv(),
        Ok(DialogOutcome::Submitted("from the clipboard".to_owned()))
    );
}

#[test]
fn a_paste_with_tabs_kept_inline_is_not_asked_about_again() {
    let mut app = App::new(Theme::default());
    paste_inline(&mut app, &big("x\tline"));
    assert_eq!(sent_prompt(&mut app), big("x    line"));
    assert_eq!(app.dialogs(), 0);
}

/// The cursor steps over a marker as one character, so no key can break it.
#[test]
fn a_key_never_lands_inside_a_paste_marker() {
    let paste_text = "y".repeat(20_001);
    for keys in [
        vec![KeyCode::Left],
        vec![KeyCode::Left, KeyCode::Right],
        vec![KeyCode::Home, KeyCode::Right],
    ] {
        let mut app = App::new(Theme::default());
        paste(&mut app, &paste_text);
        for key in &keys {
            press(&mut app, *key);
        }
        typed(&mut app, "x");
        let sent = sent_prompt(&mut app);
        assert!(sent.contains(&paste_text), "{keys:?}: {} chars", sent.len());
        assert_eq!(sent.len(), paste_text.len() + 1, "{keys:?}");
    }
}
