//! `!command` and `@` as they are typed: what Enter, Tab and Esc do, what the frame says and what the card shows.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_types::{AgentEvent, BashExecutionMessage, Message};

use super::{App, AppCommand, SHELL_BUSY, ShellUpdate, UiRequest};
use crate::source::replay_messages;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn app() -> App {
    App::new(Theme::default())
}

fn press_with(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now())
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    press_with(app, code, NONE)
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn submit(app: &mut App, text: &str) -> Option<AppCommand> {
    typed(app, text);
    press(app, KeyCode::Enter)
}

fn paste(app: &mut App, text: &str) {
    app.handle_terminal(Event::Paste(text.to_owned()), Instant::now());
}

fn screen_at(app: &mut App, width: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buf = terminal.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn screen(app: &mut App) -> String {
    screen_at(app, 110)
}

fn shell(command: &str, hidden: bool) -> AppCommand {
    AppCommand::Shell {
        command: command.to_owned(),
        hidden,
    }
}

fn host(app: &mut App, update: ShellUpdate, now: Instant) {
    app.handle_ui(UiRequest::UserShell(update), now);
}

fn started(app: &mut App, id: u64, command: &str, hidden: bool, now: Instant) {
    let command = command.to_owned();
    host(app, ShellUpdate::Started { id, command, hidden }, now);
}

fn ran(id: u64, command: &str, output: &str, code: i64) -> BashExecutionMessage {
    BashExecutionMessage {
        command: command.into(),
        output: output.into(),
        exit_code: Some(code),
        timestamp: id,
        ..BashExecutionMessage::default()
    }
}

fn said(message: &BashExecutionMessage) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::BashExecution(message.clone())),
    }
}

/// The promise of the frame's colour (issue #114): Enter runs the command and sends the model nothing.
#[test]
fn enter_on_a_shell_line_runs_it_and_sends_no_prompt() {
    let mut app = app();
    assert_eq!(submit(&mut app, "!git status"), Some(shell("git status", false)));
    assert_eq!(app.editor_mut().text(), "", "the prompt is free for the next message");
    assert_eq!(submit(&mut app, "!!env | sort"), Some(shell("env | sort", true)));
    press(&mut app, KeyCode::Up);
    assert_eq!(
        app.editor_mut().text(),
        "!!env | sort",
        "it is in the history as it was typed"
    );
    // A slash or an inline command in it is the shell's.
    app.editor_mut().set_text("");
    assert_eq!(submit(&mut app, "!ls /loop /afk"), Some(shell("ls /loop /afk", false)));
}

#[test]
fn a_command_during_a_run_is_no_steer_with_enter_or_alt_enter() {
    let mut app = app();
    app.handle_agent(&AgentEvent::AgentStart, Instant::now());
    assert_eq!(submit(&mut app, "!ls"), Some(shell("ls", false)));
    typed(&mut app, "!ls");
    let sent = press_with(&mut app, KeyCode::Enter, KeyModifiers::ALT);
    assert_eq!(sent, Some(shell("ls", false)));
}

#[test]
fn marks_without_a_command_send_nothing_and_say_what_is_missing() {
    for marks in ["!", "!!", "! "] {
        let mut app = app();
        assert_eq!(submit(&mut app, marks), None, "{marks:?}");
        assert_eq!(app.editor_mut().text(), marks.trim(), "{marks:?}");
        assert!(screen(&mut app).contains("Type a command after the !"));
    }
}

#[test]
fn a_backslash_keeps_the_mark_as_text() {
    let mut app = app();
    typed(&mut app, "\\!important: read this");
    assert!(!screen(&mut app).contains("enter runs it here"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Prompt("!important: read this".into()))
    );
}

/// A pasted text of several lines can start with a `!` (a log, a Markdown picture). It must not run.
#[test]
fn a_pasted_text_that_starts_with_the_mark_does_not_run() {
    for text in ["![logo](logo.png)\nrm -rf build", &format!("!{}", "line\n".repeat(40))] {
        let mut app = app();
        app.paste_file.enabled = false;
        paste(&mut app, text);
        assert!(!app.editor_mut().is_shell_line(), "the frame does not say it runs");
        let sent = press(&mut app, KeyCode::Enter);
        assert_eq!(sent, Some(AppCommand::Prompt(text.trim().to_owned())));
    }
    let mut app = app();
    paste(&mut app, "!git status");
    assert!(
        app.editor_mut().is_shell_line(),
        "one line is a command, and the frame shows it"
    );
    assert_eq!(press(&mut app, KeyCode::Enter), Some(shell("git status", false)));
    typed(&mut app, "!");
    paste(&mut app, "echo a\necho b");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(shell("echo a\necho b", false)),
        "the mark was typed"
    );
}

#[test]
fn the_frame_says_what_enter_does() {
    let mut app = app();
    typed(&mut app, "!");
    assert!(screen(&mut app).contains("enter runs it here · !! hides it from the model"));
    typed(&mut app, "!");
    assert!(screen(&mut app).contains("enter runs it here · not sent to the model"));
    let narrow = screen_at(&mut app, 50);
    assert!(
        narrow.contains("enter runs it here") && !narrow.contains("not sent"),
        "{narrow}"
    );
    app.editor_mut().set_text("hello");
    assert!(!screen(&mut app).contains("enter runs it here"));
}

#[test]
fn the_card_follows_the_command_and_ends_once() {
    let mut app = app();
    let t0 = Instant::now();
    started(&mut app, 7, "cargo test", false, t0);
    host(
        &mut app,
        ShellUpdate::Output {
            id: 7,
            output: "running 3 tests".into(),
        },
        t0,
    );
    app.tick(t0 + Duration::from_secs(3));
    app.fix_draw_clock(Some(t0 + Duration::from_secs(3)));
    let live = screen(&mut app);
    assert!(
        live.contains("! cargo test") && live.contains("running 3 tests"),
        "{live}"
    );
    assert!(live.contains("running 3s · esc stops it"), "{live}");

    let message = ran(7, "cargo test", "running 3 tests\n1 failed", 101);
    host(
        &mut app,
        ShellUpdate::Ended(Box::new(message.clone())),
        t0 + Duration::from_secs(4),
    );
    // The session's own event for it comes too (at once, or when the agent's run is over).
    app.handle_agent(&said(&message), t0 + Duration::from_secs(5));
    let done = screen(&mut app);
    assert_eq!(done.matches("! cargo test").count(), 1, "one card:\n{done}");
    assert!(
        done.contains("exit 101") && done.contains("the model reads this too"),
        "{done}"
    );
    assert!(!done.contains("esc stops it"));
}

fn ended(message: BashExecutionMessage) -> String {
    let mut app = app();
    host(&mut app, ShellUpdate::Ended(Box::new(message)), Instant::now());
    screen(&mut app)
}

#[test]
fn the_card_says_where_the_rest_is_and_how_it_ended() {
    let cut = |path: Option<&str>, error: Option<&str>| BashExecutionMessage {
        truncated: true,
        full_output_path: path.map(Into::into),
        full_output_error: error.map(Into::into),
        ..ran(1, "seq", "9", 0)
    };
    let shown = ended(cut(Some("/tmp/all.log"), None));
    assert!(
        shown.contains("only the end is shown, all of it is in /tmp/all.log"),
        "{shown}"
    );
    assert!(ended(cut(None, Some("disk full"))).contains("all of it could not be saved: disk full"));
    let shown = ended(cut(None, None));
    assert!(
        shown.contains("only the end is shown") && !shown.contains("all of it"),
        "{shown}"
    );
    let shown = ended(ran(1, "ls", "a.txt", 0));
    assert!(
        !shown.contains("exit") && !shown.contains("no output") && !shown.contains("only the end"),
        "{shown}"
    );
    // How it ended is read from its code: words in what it printed do not say it.
    let shown = ended(ran(1, "make", "Blocked by the lock\nCommand aborted", 2));
    assert!(
        shown.contains("exit 2") && !shown.contains("not run") && !shown.contains("interrupted"),
        "{shown}"
    );
}

#[test]
fn a_command_that_just_started_says_how_to_stop_it() {
    let mut app = app();
    let now = Instant::now();
    started(&mut app, 7, "sleep 9", true, now);
    app.fix_draw_clock(Some(now));
    let shown = screen(&mut app);
    assert!(
        shown.contains("!! sleep 9") && shown.contains("esc stops it"),
        "{shown}"
    );
    assert!(!shown.contains("running 0"), "{shown}");
}

/// The user ran it to read it: much more shows than of a call of the agent, and of a long one the end.
#[test]
fn the_card_shows_twenty_lines_of_the_output_and_all_with_ctrl_o() {
    let lines = |count: usize| {
        (1..=count)
            .map(|i| format!("row-{i:03}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut app = app();
    let now = Instant::now();
    host(
        &mut app,
        ShellUpdate::Ended(Box::new(ran(1, "seq", &lines(15), 0))),
        now,
    );
    let shown = screen(&mut app);
    assert!(
        shown.contains("row-001") && shown.contains("row-015") && !shown.contains("hidden"),
        "{shown}"
    );
    let mut app = self::app();
    host(
        &mut app,
        ShellUpdate::Ended(Box::new(ran(1, "seq", &lines(60), 0))),
        now,
    );
    let mut tall = Terminal::new(TestBackend::new(100, 90)).expect("terminal");
    let mut draw = |app: &mut App| {
        tall.draw(|frame| app.draw(frame)).expect("draw");
        let buf = tall.backend().buffer().clone();
        buf.content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    };
    let shown = draw(&mut app);
    assert!(
        shown.contains("40 lines hidden") && !shown.contains("row-040"),
        "{shown}"
    );
    assert!(shown.contains("row-041") && shown.contains("row-060"), "{shown}");
    press_with(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert!(draw(&mut app).contains("row-001"));
}

/// The agent's events and the host's come on two channels, so the end may be read first.
#[test]
fn the_sessions_event_may_come_before_the_hosts() {
    let mut app = app();
    let now = Instant::now();
    let message = ran(7, "ls", "a.txt", 0);
    app.handle_agent(&said(&message), now);
    started(&mut app, 7, "ls", false, now);
    host(
        &mut app,
        ShellUpdate::Output {
            id: 7,
            output: "a.txt".into(),
        },
        now,
    );
    host(&mut app, ShellUpdate::Ended(Box::new(message)), now);
    let shown = screen(&mut app);
    assert_eq!(shown.matches("! ls").count(), 1, "{shown}");
    assert!(!shown.contains("esc stops it"), "{shown}");
}

#[test]
fn a_resumed_session_shows_the_commands_as_they_ran() {
    let mut app = app();
    let hidden = BashExecutionMessage {
        exclude_from_context: Some(true),
        ..ran(1, "env", "HOME=/x", 0)
    };
    let stopped = BashExecutionMessage {
        cancelled: true,
        exit_code: None,
        ..ran(2, "sleep 9", "", 0)
    };
    let quiet = ran(3, "true", "", 0);
    let messages = [hidden, stopped, quiet].map(Message::BashExecution);
    app.load_history(replay_messages(messages), Instant::now());
    let shown = screen(&mut app);
    for part in [
        "!! env",
        "not sent to the model",
        "! sleep 9",
        "stopped",
        "! true",
        "no output",
    ] {
        assert!(shown.contains(part), "{part}:\n{shown}");
    }
    for header in ["!! env", "! sleep 9", "! true"] {
        assert_eq!(shown.matches(header).count(), 1, "{header} shown once:\n{shown}");
    }
}

#[test]
fn esc_stops_the_users_command_first() {
    let mut app = app();
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    started(&mut app, 7, "sleep 60", false, now);
    typed(&mut app, "a draft");
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(AppCommand::StopShell),
        "one press, with a draft too"
    );
    assert_eq!(app.editor_mut().text(), "a draft");
    host(&mut app, ShellUpdate::Ended(Box::new(ran(7, "sleep 60", "", 143))), now);
    app.editor_mut().set_text("");
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(AppCommand::InterruptTools),
        "then the run's, as before"
    );
}

#[test]
fn a_second_command_waits_in_the_prompt_and_a_message_is_told_of_the_output() {
    let mut app = app();
    started(&mut app, 7, "sleep 60", false, Instant::now());
    assert_eq!(submit(&mut app, "!ls"), None);
    assert_eq!(app.editor_mut().text(), "!ls");
    assert!(screen(&mut app).contains(SHELL_BUSY));
    app.editor_mut().set_text("");
    assert_eq!(submit(&mut app, "go on"), Some(AppCommand::Prompt("go on".into())));
    assert!(screen(&mut app).contains("its output goes with the message after this one"));
}

/// An app in a folder with `src/main.rs`, `src/my notes.txt` and `shot.png`.
fn in_folder() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("folder");
    for file in ["src/main.rs", "src/my notes.txt", "shot.png", "my shot.png"] {
        std::fs::write(dir.path().join(file), "x").expect("write");
    }
    let app = app().with_session_cwd(dir.path().to_path_buf());
    (dir, app)
}

/// Lets the `@` list find what it is to find.
fn settle(app: &mut App) {
    let until = Instant::now() + Duration::from_secs(20);
    while app.mentions.next_deadline(Instant::now()).is_some() && Instant::now() < until {
        app.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn an_at_sign_lists_the_files_and_tab_or_enter_takes_one() {
    for take in [KeyCode::Tab, KeyCode::Enter] {
        let (_dir, mut app) = in_folder();
        typed(&mut app, "read @main");
        settle(&mut app);
        let shown = screen(&mut app);
        assert!(shown.contains("→ main.rs  src"), "{shown}");
        assert_eq!(press(&mut app, take), None, "nothing is sent");
        assert_eq!(app.editor_mut().text(), "read @src/main.rs ");
        assert_eq!(
            submit(&mut app, "please"),
            Some(AppCommand::Prompt("read @src/main.rs please".into()))
        );
    }
}

#[test]
fn a_folder_goes_on_with_what_is_in_it() {
    let (_dir, mut app) = in_folder();
    typed(&mut app, "@sr");
    settle(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor_mut().text(), "@src/");
    settle(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor_mut().text(), "@\"src/my notes.txt\" ");
    app.editor_mut().set_text("");
    typed(&mut app, "in @src/");
    settle(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(AppCommand::Prompt("in @src/".into())),
        "the folder itself"
    );
}

/// A picture goes in as a pasted one does: its marker in the prompt, its full path in the message, which the host sends as
/// the picture.
#[test]
fn a_picture_is_attached() {
    let (dir, mut app) = in_folder();
    typed(&mut app, "@shot");
    settle(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let marker = app.editor_mut().text();
    assert!(marker.starts_with("[image #"), "{marker}");
    let Some(AppCommand::Prompt(sent)) = submit(&mut app, "what is this") else {
        panic!("a prompt")
    };
    let path = dir.path().join("my shot.png");
    assert_eq!(sent, format!("\"{}\" what is this", path.display()));
}

#[test]
fn a_folder_with_a_space_goes_on_inside_its_quotes() {
    let (dir, mut app) = in_folder();
    std::fs::create_dir(dir.path().join("my folder")).expect("folder");
    std::fs::write(dir.path().join("my folder/inner.txt"), "x").expect("write");
    typed(&mut app, "see @my");
    settle(&mut app);
    assert!(screen(&mut app).contains("→ my folder/"));
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor_mut().text(), "see @\"my folder/\"");
    typed(&mut app, "in");
    settle(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor_mut().text(), "see @\"my folder/inner.txt\" ");
}

#[test]
fn a_file_taken_in_the_middle_of_a_text_leaves_one_space() {
    let (_dir, mut app) = in_folder();
    typed(&mut app, "read  now");
    for _ in 0..4 {
        press(&mut app, KeyCode::Left);
    }
    typed(&mut app, "@main");
    settle(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.editor_mut().text(), "read @src/main.rs now");
}

#[test]
fn a_big_paste_kept_in_the_prompt_does_not_run_either() {
    let mut app = app();
    let text = format!("!{}", "line\n".repeat(40));
    paste(&mut app, &text);
    assert_eq!(app.dialogs(), 1, "it is offered as a file");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&sent, Some(AppCommand::Prompt(text)) if text.starts_with("!line")),
        "{sent:?}"
    );
}

#[test]
fn a_plans_feedback_box_takes_the_mark_as_text() {
    let mut app = app();
    app.editor_mut().set_text("!not this file");
    assert!(app.editor_mut().is_shell_line());
    app.editor_mut().set_takes_shell(false);
    assert!(!app.editor_mut().is_shell_line());
}

#[test]
fn a_shell_line_and_a_mail_address_open_no_list() {
    let (_dir, mut app) = in_folder();
    for text in ["!npm i @s", "!ls /", "mail me@s"] {
        app.editor_mut().set_text("");
        typed(&mut app, text);
        settle(&mut app);
        assert!(!app.mentions.is_open() && !app.completion.is_open(), "{text}");
    }
}

#[test]
fn a_prompt_from_the_history_opens_no_list() {
    let (_dir, mut app) = in_folder();
    submit(&mut app, "first");
    typed(&mut app, "read @main.rs");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Up);
    assert!(!app.mentions.is_open());
    press(&mut app, KeyCode::Up);
    assert_eq!(app.editor_mut().text(), "first", "up goes on through the history");
}
