//! The paste-file offer in the App: a big paste opens the attach dialog as soon as it is pasted, and nothing is inserted
//! until the answer. Attach saves it into the session's attachments folder and the editor holds its reference line,
//! Send inline keeps it in the prompt, Esc cancels it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::paste_file::{Block, PasteFileConfig, reference_line};
use spidair_types::AgentEvent;

const NONE: KeyModifiers = KeyModifiers::NONE;

/// `n` lines of text, `line 1` to `line n`, without a trailing newline.
fn lines(n: usize) -> String {
    (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
}

/// The config with `ask` set and the other values as the defaults.
fn cfg(ask: bool) -> PasteFileConfig {
    PasteFileConfig {
        ask,
        ..PasteFileConfig::default()
    }
}

/// An idle app with the paste-file settings `cfg` and the attachments folder `dir`.
fn app_with(cfg: PasteFileConfig, dir: Option<PathBuf>) -> App {
    App::new(Theme::default()).with_paste_file(cfg, dir)
}

/// The screen as text, drawn 160 columns wide so a notice is not wrapped; trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(160, 20)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..20)
        .map(|y| {
            (0..160)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn paste(app: &mut App, text: &str, now: Instant) {
    app.handle_terminal(Event::Paste(text.to_owned()), now);
}

/// Types `text` into the app, one key per character.
fn type_chars(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        key(app, KeyCode::Char(c), now);
    }
}

fn enter(app: &mut App, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(crossterm::event::KeyEvent::new(KeyCode::Enter, NONE)), now)
}

fn key(app: &mut App, code: KeyCode, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(crossterm::event::KeyEvent::new(code, NONE)), now)
}

/// The file of block `n` (1-based) saved in `dir`: the one named `paste-*-{n}.txt`.
#[expect(clippy::unwrap_used, reason = "test helper: a missing file fails the test")]
fn saved_file(dir: &Path, n: usize) -> PathBuf {
    let suffix = format!("-{n}.txt");
    let mut found = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| {
        p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("paste-") && s.ends_with(&suffix))
    });
    let path = found
        .next()
        .unwrap_or_else(|| panic!("no paste file {n} in {}", dir.display()));
    assert!(found.next().is_none(), "more than one paste file {n}");
    path
}

/// The reference line of a prompt that is only `text`, saved at `path`.
fn reference_of(text: &str, path: &Path) -> String {
    let block = Block {
        start: 0,
        end: text.len(),
        text: text.to_owned(),
        lines: text.split('\n').count(),
    };
    reference_line(&block, path)
}

#[test]
fn attach_saves_the_paste_and_sends_the_reference_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(cfg(true), Some(dir.path().join("attachments")));
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 1, "the offer opens when the paste arrives");
    let shown = screen(&mut app);
    assert!(shown.contains("Pasted 30 lines"), "{shown}");
    assert!(shown.contains("Attach as file (Recommended)"), "{shown}");
    assert!(shown.contains("Send inline"), "{shown}");
    assert_eq!(enter(&mut app, now), None, "Attach saves now; nothing is sent yet");
    let file = saved_file(&dir.path().join("attachments"), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), text);
    assert!(
        screen(&mut app).contains("[Pasted text saved to"),
        "the editor shows the reference line"
    );
    assert_eq!(
        enter(&mut app, now),
        Some(AppCommand::Prompt(reference_of(&text, &file)))
    );
}
#[test]
fn send_inline_sends_the_prompt_as_pasted_and_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(true), Some(attachments.clone()));
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    assert_eq!(key(&mut app, KeyCode::Down, now), None);
    assert_eq!(enter(&mut app, now), None);
    assert_eq!(
        enter(&mut app, now),
        Some(AppCommand::Prompt(text)),
        "not asked again on send"
    );
    assert_eq!(app.dialogs(), 0);
    assert!(!attachments.exists());
}
/// A big paste that was not offered when it arrived, because the prompt began with `/` then, is offered on send.
#[test]
fn a_paste_offered_on_send_is_attached_or_sent_inline_as_answered() {
    for attach in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let attachments = dir.path().join("attachments");
        let mut app = app_with(cfg(true), Some(attachments.clone()));
        let now = Instant::now();
        let text = lines(30);
        type_chars(&mut app, "/", now);
        paste(&mut app, &text, now);
        assert_eq!(app.dialogs(), 0, "a command's argument is not offered");
        key(&mut app, KeyCode::Home, now);
        key(&mut app, KeyCode::Delete, now);
        assert_eq!(enter(&mut app, now), None, "the offer comes before the send");
        assert_eq!(app.dialogs(), 1);
        if !attach {
            key(&mut app, KeyCode::Down, now);
        }
        let sent = enter(&mut app, now);
        if attach {
            let file = saved_file(&attachments, 1);
            assert_eq!(sent, Some(AppCommand::Prompt(reference_of(&text, &file))));
        } else {
            assert_eq!(sent, Some(AppCommand::Prompt(text)));
            assert!(!attachments.exists());
        }
    }
}

#[test]
fn esc_cancels_the_paste_and_leaves_the_editor_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(true), Some(attachments.clone()));
    let now = Instant::now();
    type_chars(&mut app, "ac", now);
    key(&mut app, KeyCode::Left, now);
    let before = screen(&mut app);
    paste(&mut app, &lines(30), now);
    assert_eq!(app.dialogs(), 1);
    assert!(
        !screen(&mut app).contains("[paste #"),
        "nothing is inserted while the dialog is open"
    );
    assert_eq!(key(&mut app, KeyCode::Esc, now), None);
    assert_eq!(app.dialogs(), 0);
    assert_eq!(screen(&mut app), before, "the editor is as it was before the paste");
    assert!(!attachments.exists(), "no file is written");
    type_chars(&mut app, "b", now);
    assert_eq!(
        enter(&mut app, now),
        Some(AppCommand::Prompt("abc".to_owned())),
        "the cursor is where the paste was"
    );
    assert!(!attachments.exists());
}
#[test]
fn a_save_failure_notes_the_error_and_keeps_the_paste_inline() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file where the folder should be: the folder cannot be created.
    let blocker = dir.path().join("blocked");
    fs::write(&blocker, "not a folder").unwrap();
    let mut app = app_with(cfg(true), Some(blocker.join("attachments")));
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    enter(&mut app, now);
    let shown = screen(&mut app);
    assert!(shown.contains("paste-file: could not save the paste ("), "{shown}");
    assert!(shown.contains("); it stays in the prompt"), "{shown}");
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(text)));
}
#[test]
fn no_session_folder_notes_the_error_and_keeps_the_paste_inline() {
    let mut app = app_with(cfg(true), None);
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    enter(&mut app, now);
    let shown = screen(&mut app);
    assert!(
        shown.contains("could not save the paste (no session folder); it stays in the prompt"),
        "{shown}"
    );
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(text)));
}
#[test]
fn ask_off_attaches_without_a_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(false), Some(attachments.clone()));
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 0);
    let command = enter(&mut app, now);
    let file = saved_file(&attachments, 1);
    assert_eq!(command, Some(AppCommand::Prompt(reference_of(&text, &file))));
}

#[test]
fn disabled_sends_the_paste_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(
        PasteFileConfig {
            enabled: false,
            ..cfg(true)
        },
        Some(attachments.clone()),
    );
    let now = Instant::now();
    let text = lines(30);
    paste(&mut app, &text, now);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(text)));
    assert_eq!(app.dialogs(), 0);
    assert!(!attachments.exists());
}

#[test]
fn a_paste_under_min_lines_is_not_offered_and_shown_as_text() {
    let mut app = app_with(cfg(true), None);
    let now = Instant::now();
    let text = lines(24);
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 0);
    assert!(screen(&mut app).contains("line 24"), "shown as text, not a marker");
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(text.clone())));

    let mut app = app_with(
        PasteFileConfig {
            min_lines: 10,
            ..cfg(true)
        },
        None,
    );
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 1);
}
#[test]
fn a_slash_prompt_is_not_offered() {
    let mut app = app_with(cfg(true), None);
    let now = Instant::now();
    let text = format!("/skill:x\n{}", lines(30));
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 0);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(text)));
}
#[test]
fn a_paste_during_a_run_is_attached_and_steered() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(false), Some(attachments.clone()));
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    let text = lines(30);
    paste(&mut app, &text, now);
    let command = enter(&mut app, now);
    let file = saved_file(&attachments, 1);
    assert_eq!(command, Some(AppCommand::Steer(reference_of(&text, &file))));
}

#[test]
fn a_run_that_ends_while_the_dialog_is_open_sends_a_prompt_not_a_steer() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(true), Some(attachments.clone()));
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    let text = lines(30);
    paste(&mut app, &text, now);
    app.handle_agent(&AgentEvent::AgentEnd { messages: Vec::new() }, now);
    assert_eq!(enter(&mut app, now), None, "the dialog answer sends nothing");
    let command = enter(&mut app, now);
    let file = saved_file(&attachments, 1);
    assert_eq!(command, Some(AppCommand::Prompt(reference_of(&text, &file))));
}
#[test]
fn a_follow_up_during_a_run_carries_the_reference_line() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(true), Some(attachments.clone()));
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    let text = lines(30);
    for c in "later ".chars() {
        app.handle_terminal(Event::Key(crossterm::event::KeyEvent::new(KeyCode::Char(c), NONE)), now);
    }
    paste(&mut app, &text, now);
    assert_eq!(app.dialogs(), 1, "a paste while the agent runs is offered too");
    assert_eq!(enter(&mut app, now), None);
    let alt_enter = Event::Key(crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    let file = saved_file(&attachments, 1);
    assert_eq!(
        app.handle_terminal(alt_enter, now),
        Some(AppCommand::FollowUp(format!("later {}", reference_of(&text, &file))))
    );
}
#[test]
fn two_big_pastes_are_offered_one_after_the_other_and_both_saved() {
    let dir = tempfile::tempdir().unwrap();
    let attachments = dir.path().join("attachments");
    let mut app = app_with(cfg(true), Some(attachments.clone()));
    let now = Instant::now();
    let (first, second) = (lines(26), lines(27));
    paste(&mut app, &first, now);
    assert_eq!(enter(&mut app, now), None);
    paste(&mut app, " and ", now);
    paste(&mut app, &second, now);
    assert_eq!(app.dialogs(), 1);
    assert_eq!(enter(&mut app, now), None);
    let files: Vec<PathBuf> = fs::read_dir(&attachments).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 2);
    let (one, two) = if fs::read_to_string(&files[0]).unwrap() == first {
        (files[0].clone(), files[1].clone())
    } else {
        (files[1].clone(), files[0].clone())
    };
    let expected = format!("{} and {}", reference_of(&first, &one), reference_of(&second, &two));
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt(expected)));
    assert_eq!(fs::read_to_string(&two).unwrap(), second);
}

/// A paste's bytes as a log or a terminal recording holds them: a bell, colours, a NUL and a DEL.
const CONTROLS: &str = "\u{7}\u{1b}[31mred\u{1b}[0m\0nul\u{7f}";

#[test]
fn an_attached_paste_leaves_no_control_character_in_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with(cfg(false), Some(dir.path().to_owned()));
    let text = format!("{CONTROLS}\r\n{}", lines(30));
    paste(&mut app, &text, Instant::now());
    let prompt = app.editor_mut().text();
    assert!(prompt.ends_with("first line: \"[31mred[0mnul\"]"), "{prompt:?}");
    assert_eq!(
        fs::read_to_string(saved_file(dir.path(), 1)).unwrap(),
        text,
        "the file keeps what was pasted"
    );
}

#[test]
fn a_text_pasted_into_the_offer_reaches_the_prompt_without_control_characters() {
    let mut app = app_with(cfg(true), None);
    let now = Instant::now();
    paste(&mut app, &lines(30), now);
    assert_eq!(app.dialogs(), 1);
    paste(&mut app, &format!("one\n{CONTROLS}"), now);
    assert_eq!(app.editor_mut().text(), "one\n[31mred[0mnul");
}

/// Terminals send a pasted line end as a carriage return (Konsole, xterm, VTE). A big paste of such lines is offered when it
/// is pasted, as one with newlines is: it used to count as one line and went into the prompt.
#[test]
fn a_big_paste_with_carriage_returns_is_offered_when_it_is_pasted() {
    for end in ["\r", "\r\n"] {
        let mut app = app_with(cfg(true), None);
        let now = Instant::now();
        paste(&mut app, &lines(30).replace('\n', end), now);
        let shown = screen(&mut app);
        assert!(
            shown.contains("Pasted 30 lines"),
            "the offer for lines that end in {end:?}:\n{shown}"
        );
    }
}
