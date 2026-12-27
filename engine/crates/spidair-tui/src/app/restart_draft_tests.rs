//! The draft across a restart: what the hand-over's environment says, and what the next app starts with.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use super::super::RESTART_DRAFT_ENV;
use super::*;
use crate::theme::Theme;

fn app_in(folder: &Path) -> App {
    App::new(Theme::default()).with_paste_file(
        crate::paste_file::PasteFileConfig::default(),
        Some(folder.to_path_buf()),
    )
}

fn paste(app: &mut App, text: &str) {
    app.handle_terminal(Event::Paste(text.to_owned()), Instant::now());
}

fn press(app: &mut App, code: KeyCode) -> Option<super::super::AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

fn hand_over() -> Handover {
    Handover {
        program: "/bin/true".into(),
        args: Vec::new(),
        env: Vec::new(),
        launcher_file: None,
    }
}

/// What the hand-over's environment gives the next build for `name`.
fn var(handover: &Handover, name: &str) -> Option<String> {
    let (_, value) = handover.env.iter().find(|(key, _)| key == name).expect("the variable");
    value.as_ref().map(|value| value.to_str().expect("text").to_owned())
}

/// The app the next build would be, with the draft of `handover`.
fn restarted(folder: &Path, handover: &Handover) -> App {
    let mut app = app_in(folder)
        .with_restart_draft(var(handover, RESTART_DRAFT_ENV))
        .with_restart_draft_file(var(handover, RESTART_DRAFT_FILE_ENV));
    app.prefill_restart_draft();
    app
}

fn sent(app: &mut App) -> String {
    match press(app, KeyCode::Enter) {
        Some(super::super::AppCommand::Prompt(text)) => text,
        other => panic!("expected a prompt, got {other:?}"),
    }
}

#[test]
fn a_typed_draft_travels_in_the_variable() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.editor.set_text("fix it");
    let handover = app.carry_draft(hand_over());
    assert_eq!(var(&handover, RESTART_DRAFT_ENV).as_deref(), Some("fix it"));
    assert_eq!(var(&handover, RESTART_DRAFT_FILE_ENV), None);
    assert_eq!(sent(&mut restarted(dir.path(), &handover)), "fix it");
}

#[test]
fn a_drafts_pastes_and_images_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let lines = vec!["row"; 30].join("\n");
    app.editor.set_text("draft: ");
    paste(&mut app, &lines);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.editor.insert_image("/tmp/shot.png", None);
    let handover = app.carry_draft(hand_over());
    assert_eq!(var(&handover, RESTART_DRAFT_ENV), None);
    let file = var(&handover, RESTART_DRAFT_FILE_ENV).expect("a draft file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "for the user alone");
    }
    let mut next = restarted(dir.path(), &handover);
    assert_eq!(next.editor.text(), app.editor.text());
    assert!(
        !Path::new(&file).exists(),
        "the file goes once the draft is in the prompt"
    );
    assert_eq!(sent(&mut next), format!("draft: {lines} /tmp/shot.png"));
}

/// Linux starts no process with a variable of 128 KiB: the hand-over must start all the same.
#[cfg(unix)]
#[test]
fn a_very_long_draft_does_not_stop_the_next_build_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let long = "word ".repeat(40_000);
    app.editor.set_text(long.trim_end());
    let handover = app.carry_draft(hand_over());
    assert!(handover.command().status().expect("starts").success());
    assert_eq!(sent(&mut restarted(dir.path(), &handover)), long.trim_end());
}

/// A draft that cannot be written to a file goes into the variable with its pastes expanded when it fits there, and the
/// next build says that it is gone when it does not.
#[test]
fn a_draft_file_that_cannot_be_written_loses_as_little_as_it_can() {
    let dir = tempfile::tempdir().unwrap();
    // A file where the folder should be: nothing can be created in it.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, "x").unwrap();
    let mut app = app_in(&blocked);
    app.editor.set_text("see ");
    paste(&mut app, "a\nb");
    let handover = app.carry_draft(hand_over());
    assert_eq!(var(&handover, RESTART_DRAFT_ENV).as_deref(), Some("see a\nb"));
    assert_eq!(var(&handover, RESTART_DRAFT_FILE_ENV), None);

    let mut app = app_in(&blocked);
    app.editor.set_text(&"x".repeat(ENV_DRAFT_MAX + 1));
    let handover = app.carry_draft(hand_over());
    assert_eq!(var(&handover, RESTART_DRAFT_ENV), None);
    let mut next = restarted(dir.path(), &handover);
    assert_eq!(next.editor.text(), "");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 30)).unwrap();
    term.draw(|frame| next.draw(frame)).unwrap();
    let shown: String = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(shown.contains("The draft did not come through the restart"), "{shown}");
}

/// A short paste has no marker, but the next build must still know it was pasted: a `/loop` in it starts nothing.
#[test]
fn a_short_paste_is_still_pasted_text_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    paste(&mut app, "press /loop to stop");
    let handover = app.carry_draft(hand_over());
    assert!(var(&handover, RESTART_DRAFT_FILE_ENV).is_some());
    assert_eq!(sent(&mut restarted(dir.path(), &handover)), "press /loop to stop");
}

/// What the app shows, as one string.
fn shown(app: &mut App) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 30)).unwrap();
    term.draw(|frame| app.draw(frame)).unwrap();
    term.backend()
        .buffer()
        .content
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

/// Keys typed while the new build loaded do not cost the draft: it goes ahead of them, as one in the variable does.
#[test]
fn a_draft_file_comes_ahead_of_what_was_typed_since() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    paste(&mut app, "old draft");
    let handover = app.carry_draft(hand_over());
    let file = var(&handover, RESTART_DRAFT_FILE_ENV).expect("a draft file");
    let mut next = app_in(dir.path()).with_restart_draft_file(Some(file.clone()));
    next.editor.set_text("typed since");
    next.prefill_restart_draft();
    assert_eq!(next.editor.text(), "old draft\n\ntyped since");
    assert!(!Path::new(&file).exists(), "it is in the prompt");
}

/// A paste made since has a marker whose number the draft may use too: the draft stays in its file, and the file is named.
#[test]
fn a_draft_that_cannot_join_a_paste_made_since_is_kept_and_named() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    paste(&mut app, "old draft");
    let handover = app.carry_draft(hand_over());
    let file = var(&handover, RESTART_DRAFT_FILE_ENV).expect("a draft file");
    let mut next = app_in(dir.path()).with_restart_draft_file(Some(file.clone()));
    paste(&mut next, "pasted since");
    next.prefill_restart_draft();
    assert_eq!(next.editor.text(), "pasted since");
    assert!(Path::new(&file).exists());
    let shown = shown(&mut next);
    assert!(
        shown.contains("The draft from before the restart was not put into the prompt"),
        "{shown}"
    );
    assert!(shown.contains("restart-draft-"), "{shown}");
}

/// Only a file that a restart wrote is removed, whatever the variable names.
#[test]
fn a_file_that_no_restart_wrote_is_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    paste(&mut app, "a draft");
    let handover = app.carry_draft(hand_over());
    let written = var(&handover, RESTART_DRAFT_FILE_ENV).expect("a draft file");
    let other = dir.path().join("notes.json");
    std::fs::copy(&written, &other).unwrap();
    let mut next = app_in(dir.path()).with_restart_draft_file(Some(other.to_str().unwrap().to_owned()));
    next.prefill_restart_draft();
    assert!(other.exists());
}

/// Windows starts no process with a variable of 32,768 characters.
#[test]
fn a_draft_too_long_for_a_windows_variable_travels_in_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let long = "word ".repeat(8_000);
    app.editor.set_text(long.trim_end());
    let handover = app.carry_draft(hand_over());
    assert_eq!(var(&handover, RESTART_DRAFT_ENV), None);
    assert!(var(&handover, RESTART_DRAFT_FILE_ENV).is_some());
    assert_eq!(sent(&mut restarted(dir.path(), &handover)), long.trim_end());
}
