//! What a submitted line does: a command, or a prompt for the model.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use spidair_plan::PlanMode;

use super::plan::plan_link;
use super::{App, AppCommand};
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// Types `text` and presses Enter.
fn submit(app: &mut App, text: &str) -> Option<AppCommand> {
    typed(app, text);
    press(app, KeyCode::Enter)
}

fn paste(app: &mut App, text: &str) {
    app.handle_terminal(Event::Paste(text.to_owned()), Instant::now());
}

fn planning(on: bool) -> (App, PlanMode) {
    let mode = PlanMode::default();
    mode.set(on);
    let (_approver, link) = plan_link();
    (App::new(Theme::default()).with_plan_mode(mode.clone(), link), mode)
}

fn prompt(text: &str) -> AppCommand {
    AppCommand::Prompt(text.to_owned())
}

#[test]
fn an_inline_plan_keeps_plan_mode_on_when_it_is_on() {
    let (mut app, mode) = planning(true);
    assert_eq!(
        submit(&mut app, "use /plan fix the parser"),
        Some(prompt("use fix the parser"))
    );
    assert!(mode.enabled(), "a request for a plan never turns the mode off");
}

#[test]
fn an_inline_plan_without_plan_mode_sends_nothing() {
    let mut app = App::new(Theme::default());
    assert_eq!(submit(&mut app, "use /plan fix the parser"), None);
    assert_eq!(app.editor_mut().text(), "use /plan fix the parser");
}

#[test]
fn a_leading_plan_with_text_sends_it_in_plan_mode() {
    for on in [false, true] {
        let (mut app, mode) = planning(on);
        assert_eq!(
            submit(&mut app, "/plan fix it"),
            Some(prompt("fix it")),
            "on before: {on}"
        );
        assert!(mode.enabled(), "on before: {on}");
    }
}

#[test]
fn a_bare_plan_still_toggles() {
    let (mut app, mode) = planning(true);
    assert_eq!(submit(&mut app, "/plan"), None);
    assert!(!mode.enabled());
}

#[test]
fn a_pasted_text_that_holds_an_inline_command_is_a_prompt() {
    for (pasted, typed_after) in [
        ("press /loop again to stop", ""),
        ("use /plan first", ""),
        ("notes:\n/loop", " and more"),
        ("see /afk", ""),
    ] {
        let (mut app, mode) = planning(false);
        paste(&mut app, pasted);
        let sent = submit(&mut app, typed_after);
        assert_eq!(sent, Some(prompt(&format!("{pasted}{typed_after}"))), "{pasted:?}");
        assert!(!mode.enabled(), "{pasted:?}");
    }
}

/// "Send inline" forgets the paste as a file offer, not as pasted text.
#[test]
fn a_big_paste_kept_inline_runs_no_command() {
    let mut app = App::new(Theme::default());
    typed(&mut app, "look: ");
    paste(&mut app, &format!("{}press /loop to stop", "line\n".repeat(30)));
    assert_eq!(app.dialogs(), 1, "the paste is offered as a file");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&sent, Some(AppCommand::Prompt(text)) if text.ends_with("press /loop to stop")),
        "{sent:?}"
    );
}

#[test]
fn a_typed_inline_command_beside_a_paste_still_runs() {
    let mut app = App::new(Theme::default());
    paste(&mut app, "the failing test");
    assert_eq!(
        submit(&mut app, " /loop"),
        Some(AppCommand::Loop("the failing test".to_owned()))
    );
}

#[test]
fn a_deleted_paste_no_longer_makes_the_line_pasted_text() {
    let mut app = App::new(Theme::default());
    paste(&mut app, "x");
    press(&mut app, KeyCode::Backspace);
    assert_eq!(
        submit(&mut app, "lunch now /afk back at two"),
        Some(AppCommand::AfkInline("lunch now back at two".to_owned()))
    );
}

#[test]
fn a_sentence_that_starts_with_a_command_name_is_a_prompt() {
    for name in crate::commands::NAME_ONLY {
        let mut app = App::new(Theme::default());
        let line = format!("/{name} the plan with Ana");
        assert_eq!(submit(&mut app, &line), Some(prompt(&line)), "{line}");
        assert_eq!(app.dialogs(), 0, "{line}");
        assert!(!app.overlay_open(), "{line}");
    }
}

#[test]
fn enter_on_a_slash_in_a_sentence_sends_the_sentence() {
    for line in ["what is in /", "df -h /", "list /a", "see /p", "see /lo"] {
        let mut app = App::new(Theme::default());
        assert_eq!(submit(&mut app, line), Some(prompt(line)), "{line}");
    }
}

/// Mid-line, Enter still takes a name typed whole, and one the operator chose with the arrows.
#[test]
fn enter_takes_a_whole_or_a_chosen_name_mid_line() {
    let mut app = App::new(Theme::default());
    assert_eq!(
        submit(&mut app, "back soon /afk"),
        Some(AppCommand::AfkInline("back soon".to_owned()))
    );
    for arrow in [KeyCode::Down, KeyCode::Up] {
        let mut app = App::new(Theme::default());
        typed(&mut app, "do it /");
        press(&mut app, arrow);
        let sent = press(&mut app, KeyCode::Enter);
        assert_ne!(sent, Some(prompt("do it /")), "{arrow:?} chose a name");
    }
    // A new letter drops the choice.
    let mut app = App::new(Theme::default());
    typed(&mut app, "see /");
    press(&mut app, KeyCode::Down);
    assert_eq!(submit(&mut app, "l"), Some(prompt("see /l")));
}

/// Away mode goes on by a typed line only: a paste anywhere in it leaves `/afk` a word.
#[test]
fn an_inline_afk_beside_a_paste_is_a_word() {
    let mut app = App::new(Theme::default());
    paste(&mut app, "note");
    assert_eq!(submit(&mut app, " see /afk later"), Some(prompt("note see /afk later")));
}
