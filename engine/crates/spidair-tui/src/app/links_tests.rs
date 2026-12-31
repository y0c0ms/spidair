//! The paths of the conversation as links: what they look like, and what a click or the keys do with one.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::Modifier;
use serde_json::json;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, ToolOutput};

use super::{App, AppCommand, UiRequest};
use crate::panel::changes::{Change, ChangeKind};
use crate::panel::edit::Mode;
use crate::panel::side::files::FilesView;
use crate::panel::tabs::Current;
use crate::theme::{Theme, Token};
use crate::voice::hold::{News, Report};

const WAIT: Duration = Duration::from_secs(20);
const SIZE: (u16, u16) = (120, 40);

fn says(app: &mut App, text: &str) {
    let message = Message::Assistant(AssistantMessage {
        content: vec![ContentBlock::text(text)],
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    });
    let event = AgentEvent::MessageEnd {
        message: Box::new(message),
    };
    app.handle_agent(&event, Instant::now());
}

/// A project with a few files, and an app on it.
fn project() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("tempdir");
    let lines = (1..=80).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
    for (file, text) in [
        ("src/net/client.rs", lines.as_bytes()),
        ("src/net/mod.rs", b"mod client;\n".as_slice()),
        ("src/ui/mod.rs", b"mod draw;\n"),
        ("src/ui/draw.rs", b"fn draw() {}\n"),
        ("data.bin", b"ab\0cd"),
        ("Os Meus/relatório 1.txt", "olá\n".as_bytes()),
    ] {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
    let app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    (dir, app)
}

fn draw_at(app: &mut App, (width, height): (u16, u16)) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    term.backend().buffer().clone()
}

fn draw(app: &mut App) -> Buffer {
    draw_at(app, SIZE)
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// Whether the links are at rest: nothing is being looked up or opened.
fn quiet(app: &App) -> bool {
    app.links.next_deadline(Instant::now()).is_none()
}

/// Ticks and draws until `done` says so.
fn until(app: &mut App, what: &str, done: impl Fn(&App, &Buffer) -> bool) -> Buffer {
    let begun = Instant::now();
    loop {
        app.tick(Instant::now());
        let buf = draw(app);
        if done(app, &buf) {
            return buf;
        }
        assert!(begun.elapsed() < WAIT, "{what}:\n{}", rows(&buf).join("\n"));
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Where `text` begins on the screen.
fn find(buf: &Buffer, text: &str) -> Position {
    let rows = rows(buf);
    let y = rows.iter().position(|row| row.contains(text));
    let y = y.unwrap_or_else(|| panic!("{text:?} is not on the screen:\n{}", rows.join("\n")));
    let x = rows[y].split(text).next().unwrap_or_default().chars().count();
    Position::new(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())
}

fn is_link(buf: &Buffer, text: &str) -> bool {
    let cell = &buf[find(buf, text)];
    cell.modifier.contains(Modifier::UNDERLINED) && cell.fg == Theme::default().color(Token::MdLink)
}

/// The app after the agent wrote `text`, with `link` drawn as a link.
fn shows(app: &mut App, text: &str, link: &str) -> Buffer {
    says(app, text);
    until(app, "no link", |_, buf| is_link(buf, link))
}

fn mouse(app: &mut App, kind: MouseEventKind, at: Position) {
    let event = MouseEvent {
        kind,
        column: at.x,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_terminal(Event::Mouse(event), Instant::now());
}

fn click(app: &mut App, at: Position) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), at);
    mouse(app, MouseEventKind::Up(MouseButton::Left), at);
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

fn step(app: &mut App) {
    press(app, KeyCode::Char('l'), KeyModifiers::ALT);
}

fn files(app: &App) -> &FilesView {
    app.side().view::<FilesView>().expect("the Files tab")
}

fn open_file(app: &App) -> Option<&Path> {
    match app.main_view() {
        Current::File(path) => Some(path),
        _ => None,
    }
}

#[test]
fn a_click_on_a_file_opens_it_and_selects_it_in_the_files_tab() {
    let (dir, mut app) = project();
    let buf = shows(
        &mut app,
        "It is in `src/net/client.rs` and/or elsewhere.",
        "src/net/client.rs",
    );
    assert!(!is_link(&buf, "and/or"), "a word with a slash is a word");
    click(&mut app, find(&buf, "src/net/client.rs"));
    let file = dir.path().join("src/net/client.rs");
    until(&mut app, "the file is selected", |app, _| {
        open_file(app) == Some(&file) && files(app).selected_file().as_deref() == Some(&file)
    });
    assert_eq!(app.side().current_id(), Some("files"));
    let buf = until(&mut app, "its text shows", |_, buf| {
        rows(buf).iter().any(|row| row.contains("line 1"))
    });
    assert!(rows(&buf).iter().any(|row| row.contains("client.rs")));
}

#[test]
fn a_line_behind_the_path_is_the_line_it_opens_at() {
    let (_dir, mut app) = project();
    for (n, text) in ["src/net/client.rs:42", "src/net/client.rs#L42"]
        .into_iter()
        .enumerate()
    {
        let buf = shows(&mut app, &format!("Number {n}: {text}"), text);
        click(&mut app, find(&buf, text));
        until(&mut app, "line 42 shows", |app, buf| {
            open_file(app).is_some() && rows(buf).iter().any(|row| row.contains("line 42"))
        });
        assert_eq!(app.edit.mode(), Mode::File);
        app.show_main(Current::Agent);
    }
}

/// A changed file opens as its diff, as everywhere; with a line behind it, as the file at that line.
#[test]
fn a_line_of_a_changed_file_is_one_of_the_file_not_of_its_diff() {
    let (dir, mut app) = project();
    let change = Change {
        path: "src/net/client.rs".into(),
        kind: ChangeKind::Modified,
        added: Some(1),
        removed: Some(1),
    };
    app.edit.set_change_source(dir.path().to_path_buf(), None);
    app.edit.set_changes(vec![change]);
    let buf = shows(
        &mut app,
        "First src/net/client.rs then src/net/client.rs:42",
        "src/net/client.rs then",
    );
    let file = find(&buf, "src/net/client.rs then");
    click(&mut app, file);
    until(&mut app, "the file opens", |app, _| open_file(app).is_some());
    assert_eq!(app.edit.mode(), Mode::Diff);
    app.show_main(Current::Agent);
    let buf = draw(&mut app);
    click(&mut app, find(&buf, "client.rs:42"));
    until(&mut app, "line 42 shows", |app, buf| {
        app.edit.mode() == Mode::File && rows(buf).iter().any(|row| row.contains("line 42"))
    });
}

#[test]
fn a_file_that_cannot_be_shown_is_selected_and_says_why() {
    let (dir, mut app) = project();
    let buf = shows(&mut app, "The dump is data.bin.", "data.bin");
    click(&mut app, find(&buf, "data.bin"));
    let file = dir.path().join("data.bin");
    let buf = until(&mut app, "it is selected", |app, _| {
        files(app).selected_file().as_deref() == Some(&file)
    });
    assert_eq!(open_file(&app), None, "the conversation stays");
    let screen = rows(&buf).join("\n");
    assert!(
        screen.contains("Not shown: data.bin: a binary file, not text"),
        "{screen}"
    );
}

#[test]
fn a_folder_opens_in_the_files_tab() {
    let (dir, mut app) = project();
    let buf = shows(&mut app, "Look into src/net/ first.", "src/net/");
    click(&mut app, find(&buf, "src/net/"));
    let folder = dir.path().join("src/net");
    until(&mut app, "it is selected and open", |app, buf| {
        files(app).selected_path_for_test().as_deref() == Some(&folder)
            && rows(buf).iter().any(|row| row.contains("client.rs"))
    });
    assert_eq!(open_file(&app), None);
    assert!(app.side().focused(), "its keys are the tab's");
}

#[test]
fn a_part_of_one_path_is_that_path_and_of_several_a_search() {
    let (dir, mut app) = project();
    let buf = shows(&mut app, "See ui/draw.rs and mod.rs.", "ui/draw.rs");
    let one = find(&buf, "ui/draw.rs");
    let several = find(&buf, "mod.rs");
    click(&mut app, several);
    until(&mut app, "both are found", |app, _| files(app).len() == 2);
    assert_eq!(files(&app).query_for_test(), "mod.rs");
    assert_eq!(open_file(&app), None);
    click(&mut app, one);
    let file = dir.path().join("src/ui/draw.rs");
    until(&mut app, "the file opens", |app, _| open_file(app) == Some(&file));
}

#[test]
fn a_wrapped_path_with_spaces_and_accents_is_one_link() {
    let (dir, mut app) = project();
    let full = dir.path().join("Os Meus/relatório 1.txt");
    let filler = "word ".repeat(18);
    says(&mut app, &format!("{filler} `{}`", full.display()));
    // Narrow, so the path is on two rows at least.
    let started = Instant::now();
    let buf = loop {
        app.tick(Instant::now());
        let buf = draw_at(&mut app, (44, 30));
        if is_link(&buf, "1.txt") {
            break buf;
        }
        assert!(started.elapsed() < WAIT, "{}", rows(&buf).join("\n"));
        std::thread::sleep(Duration::from_millis(3));
    };
    let end = find(&buf, "1.txt");
    let name = dir.path().file_name().unwrap().to_string_lossy().into_owned();
    let start = find(&buf, name.get(..3).expect("three characters"));
    assert!(start.y < end.y, "it is on two rows:\n{}", rows(&buf).join("\n"));
    click(&mut app, end);
    until(&mut app, "the file opens", |app, _| open_file(app) == Some(&full));
}

#[test]
fn a_tool_header_is_a_link_to_its_file() {
    let (dir, mut app) = project();
    let path = dir.path().join("src/net/client.rs");
    let now = Instant::now();
    for event in [
        AgentEvent::ToolExecutionStart {
            tool_call_id: "c".into(),
            tool_name: "read".into(),
            args: json!({ "path": "src/net/client.rs", "offset": 30, "limit": 5 }),
        },
        AgentEvent::ToolExecutionEnd {
            tool_call_id: "c".into(),
            tool_name: "read".into(),
            result: ToolOutput::text("line 30"),
            duration_ms: None,
        },
    ] {
        app.handle_agent(&event, now);
    }
    let buf = until(&mut app, "no link", |_, buf| is_link(buf, "src/net/client.rs:30-34"));
    click(&mut app, find(&buf, "client.rs:30-34"));
    until(&mut app, "line 30 shows", |app, buf| {
        open_file(app) == Some(&path) && rows(buf).iter().any(|row| row.contains("line 30"))
    });
}

/// A drag selects text and opens nothing; so do a release where the press was not, and a press beside the link.
#[test]
fn a_drag_over_a_link_selects_and_does_not_open() {
    let (_dir, mut app) = project();
    let buf = shows(&mut app, "It is src/net/client.rs here.", "src/net/client.rs");
    let from = find(&buf, "src/net/client.rs");
    let to = Position::new(from.x + 6, from.y);
    app.take_terminal_bytes();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to);
    let copied = String::from_utf8(app.take_terminal_bytes()).unwrap();
    assert_eq!(copied, crate::clipboard::osc52_sequence("src/net").unwrap());
    // Back where it began is no click either: the mouse was dragged on the way.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), from);
    // A release that is not where the press was is none, with no drag reported between them.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to);
    // A press beside the link and a release on it neither.
    let beside = Position::new(from.x - 2, from.y);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), beside);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), from);
    assert!(quiet(&app), "nothing is being opened");
    assert_eq!(open_file(&app), None);
}

/// A paste, spoken words and a mouse press are the operator doing something else: the keys leave the links, and the next
/// Enter sends the prompt.
#[test]
fn a_paste_spoken_words_and_a_press_end_the_stepping() {
    let (_dir, mut app) = project();
    shows(&mut app, "It is src/net/client.rs here.", "src/net/client.rs");
    let enter = |app: &mut App| {
        let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.handle_terminal(Event::Key(key), Instant::now())
    };
    step(&mut app);
    app.handle_terminal(Event::Paste("pasted".into()), Instant::now());
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("pasted".into())));
    for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        step(&mut app);
        assert!(app.on_links());
        mouse(&mut app, MouseEventKind::Down(button), Position::new(0, 0));
        mouse(&mut app, MouseEventKind::Up(button), Position::new(0, 0));
        assert!(!app.on_links(), "{button:?}");
        assert_eq!(enter(&mut app), Some(AppCommand::Prompt("x".into())), "{button:?}");
    }
    // Words that were still being written down when the keys went to the links.
    let now = Instant::now();
    let hold_key = |app: &mut App, kind, at| {
        let key = KeyEvent::new_with_kind(KeyCode::F(8), KeyModifiers::NONE, kind);
        app.handle_terminal(Event::Key(key), at);
    };
    let report = |app: &mut App, news| app.handle_ui(UiRequest::Hold(Report { id: 1, news }), now);
    app.handle_ui(UiRequest::HoldReady(true), now);
    hold_key(&mut app, KeyEventKind::Press, now);
    report(&mut app, News::Level { level: 60, ms: 2100 });
    hold_key(&mut app, KeyEventKind::Release, now + Duration::from_secs(2));
    step(&mut app);
    report(&mut app, News::Done("spoken".into()));
    assert_eq!(app.editor.text(), "[TRANSCRIBED] spoken");
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("[TRANSCRIBED] spoken".into())));
    assert!(quiet(&app), "no link was opened");
    assert_eq!(open_file(&app), None);
}

/// The engine gives a prompt back while the keys are on the links: the next Enter sends it.
#[test]
fn a_prompt_that_comes_back_ends_the_stepping() {
    let (_dir, mut app) = project();
    shows(&mut app, "It is src/net/client.rs here.", "src/net/client.rs");
    step(&mut app);
    app.handle_ui(UiRequest::ReturnPrompt("returned".into()), Instant::now());
    let buf = draw(&mut app);
    let at = find(&buf, "src/net/client.rs");
    assert_ne!(buf[at].bg, Theme::default().color(Token::SelectedBg), "no link is lit");
    let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let sent = app.handle_terminal(Event::Key(key), Instant::now());
    assert_eq!(sent, Some(AppCommand::Prompt("returned".into())));
    assert!(quiet(&app), "no link was opened");
}

/// A link lights up while the button is held on it, and the keys that step through the links say on the prompt frame
/// which one they are on and where it leads; a path outside the project in full.
#[test]
fn stepping_through_links_lights_one_and_says_where_it_leads() {
    let (_dir, mut app) = project();
    let outside = tempfile::tempdir().expect("tempdir");
    let other = outside.path().join("notes.txt");
    fs::write(&other, "x").expect("write");
    let name = other.file_name().unwrap().to_string_lossy().into_owned();
    let text = format!(
        "Paths: src/net/client.rs:7 then src/ui/ then mod.rs then {}",
        other.display()
    );
    shows(&mut app, &text, "src/net/client.rs");
    let buf = until(&mut app, "the others", |_, buf| {
        is_link(buf, "mod.rs then") && is_link(buf, &name)
    });
    let ground = Theme::default().color(Token::SelectedBg);
    let at = find(&buf, "src/net/client.rs:7");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), at);
    assert_eq!(draw(&mut app)[at].bg, ground, "pressed: it lights up");
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), Position::new(0, 0));
    step(&mut app);
    for (link, says) in [
        (&*name, format!("keys: links 4/4: open {}", other.display())),
        ("mod.rs then", "keys: links 3/4: find mod.rs".to_owned()),
        ("src/ui/", "keys: links 2/4: open folder src/ui/".to_owned()),
        (
            "src/net/client.rs:7",
            "keys: links 1/4: open src/net/client.rs:7".to_owned(),
        ),
    ] {
        let buf = draw(&mut app);
        let line = rows(&buf)
            .into_iter()
            .find(|row| row.contains("keys: links"))
            .unwrap_or_default();
        assert!(line.contains(&says), "{says:?} in {line:?} for {link}");
        assert_eq!(buf[find(&buf, link)].bg, ground, "{link} is lit");
        step(&mut app);
    }
}

#[test]
fn the_keys_step_through_the_links_and_open_one() {
    let (dir, mut app) = project();
    let links = "One src/net/client.rs two src/ui/draw.rs three src/net/mod.rs";
    shows(&mut app, links, "src/net/mod.rs");
    let ground = Theme::default().color(Token::SelectedBg);
    let lit = |app: &mut App| {
        let buf = draw(app);
        ["src/net/client.rs", "src/ui/draw.rs", "src/net/mod.rs"]
            .into_iter()
            .filter(|link| buf[find(&buf, link)].bg == ground)
            .collect::<Vec<_>>()
    };
    assert_eq!(lit(&mut app), [""; 0]);
    step(&mut app);
    assert_eq!(lit(&mut app), ["src/net/mod.rs"], "the lowest is first");
    let screen = rows(&draw(&mut app)).join("\n");
    assert!(screen.contains("keys: links 3/3: open src/net/mod.rs"), "{screen}");
    assert!(screen.contains("enter opens · esc"), "{screen}");
    step(&mut app);
    assert_eq!(lit(&mut app), ["src/ui/draw.rs"]);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(lit(&mut app), ["src/net/client.rs"]);
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(lit(&mut app), ["src/net/mod.rs"], "it wraps");
    press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(lit(&mut app), ["src/net/client.rs"], "both ways");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(lit(&mut app), ["src/ui/draw.rs"]);
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(lit(&mut app), [""; 0], "esc leaves");
    // Another key leaves and is typed.
    step(&mut app);
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(lit(&mut app), [""; 0]);
    assert_eq!(app.editor.text(), "x");
    step(&mut app);
    step(&mut app);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let file = dir.path().join("src/ui/draw.rs");
    until(&mut app, "the file opens", |app, _| open_file(app) == Some(&file));
    assert_eq!(app.editor.text(), "x", "the prompt was not sent");
}

#[test]
fn without_a_link_the_key_says_so() {
    let (_dir, mut app) = project();
    says(&mut app, "Nothing here.");
    draw(&mut app);
    step(&mut app);
    let screen = rows(&draw(&mut app)).join("\n");
    assert!(screen.contains("No file or folder to open on the screen"), "{screen}");
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "x");
}

#[test]
fn a_file_that_went_away_says_so_and_is_no_link_any_more() {
    let (dir, mut app) = project();
    let buf = shows(&mut app, "It is src/ui/draw.rs.", "src/ui/draw.rs");
    fs::remove_file(dir.path().join("src/ui/draw.rs")).expect("remove");
    click(&mut app, find(&buf, "src/ui/draw.rs"));
    until(&mut app, "a notice", |_, buf| {
        rows(buf)
            .iter()
            .any(|row| row.contains("src/ui/draw.rs is no longer there"))
    });
    assert_eq!(open_file(&app), None);
    until(&mut app, "plain text", |_, buf| !is_link(buf, "src/ui/draw.rs."));
}

#[test]
fn a_file_the_agent_writes_becomes_a_link() {
    let (dir, mut app) = project();
    says(&mut app, "I will write src/new.rs.");
    until(&mut app, "the answer", |app, _| quiet(app));
    assert!(!is_link(&draw(&mut app), "src/new.rs"));
    fs::write(dir.path().join("src/new.rs"), "x").expect("write");
    let end = AgentEvent::ToolExecutionEnd {
        tool_call_id: "b".into(),
        tool_name: "bash".into(),
        result: ToolOutput::text(""),
        duration_ms: None,
    };
    app.handle_agent(&end, Instant::now());
    until(&mut app, "a link", |_, buf| is_link(buf, "src/new.rs"));
}

#[test]
fn a_path_that_does_not_answer_is_given_up() {
    let (_dir, mut app) = project();
    let buf = shows(&mut app, "It is src/ui/draw.rs.", "src/ui/draw.rs");
    click(&mut app, find(&buf, "src/ui/draw.rs"));
    let now = Instant::now();
    // The answer is lost: its ticket is another click's.
    app.links.lose_answer_for_test();
    assert!(app.links.next_deadline(now).is_some());
    app.tick(now + Duration::from_secs(2));
    assert!(!rows(&draw(&mut app)).join("\n").contains("does not answer"));
    app.tick(now + Duration::from_secs(4));
    let screen = rows(&draw(&mut app)).join("\n");
    assert!(screen.contains("src/ui/draw.rs does not answer"), "{screen}");
    assert_eq!(open_file(&app), None);
}

/// A question in front has the mouse and the keys.
#[test]
fn a_question_in_front_keeps_the_links_out() {
    let (_dir, mut app) = project();
    let buf = shows(&mut app, "It is src/ui/draw.rs.", "src/ui/draw.rs");
    let at = find(&buf, "src/ui/draw.rs");
    let confirm = crate::dialog::Confirm::new_default_no("Sure?", "Really?".to_owned());
    app.dialogs
        .push_back((crate::dialog::Dialog::Confirm(confirm), super::Reply::Quit));
    click(&mut app, at);
    step(&mut app);
    assert!(!app.on_links());
    assert!(quiet(&app), "nothing is being opened");
}

/// Of two places that overlap only one is a link: the name with the space, not the end of it that is there too.
#[test]
fn links_do_not_overlap() {
    let (dir, mut app) = project();
    for file in ["a b/c.rs", "b/c.rs"] {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    says(&mut app, "It is `a b/c.rs` here.");
    until(&mut app, "all answers", |app, buf| {
        is_link(buf, "a b/c.rs") && quiet(app)
    });
    step(&mut app);
    let screen = rows(&draw(&mut app)).join("\n");
    assert!(screen.contains("keys: links 1/1: open a b/c.rs"), "{screen}");
}

#[test]
fn a_picture_opens_in_its_own_tab() {
    let (dir, mut app) = project();
    fs::write(dir.path().join("chart.png"), b"\x89PNG\0").unwrap();
    let buf = shows(&mut app, "The chart is chart.png.", "chart.png");
    click(&mut app, find(&buf, "chart.png"));
    let buf = until(&mut app, "its tab", |app, _| {
        app.side().current_id() == Some("diagrams")
    });
    assert!(!rows(&buf).join("\n").contains("Not shown"));
    assert_eq!(open_file(&app), None);
}

/// The link the keys are on scrolls out: they are on the nearest one that is still there.
#[test]
fn the_keys_stay_on_a_link_when_theirs_scrolls_out() {
    let (_dir, mut app) = project();
    let filler = "word\n\n".repeat(30);
    let text = format!("Top src/net/client.rs\n\n{filler}src/ui/draw.rs\n\nend");
    shows(&mut app, &text, "src/ui/draw.rs");
    step(&mut app);
    assert!(rows(&draw(&mut app)).join("\n").contains("open src/ui/draw.rs"));
    app.transcript.scroll_to_top();
    until(&mut app, "the other link", |_, buf| {
        is_link(buf, "src/net/client.rs") && rows(buf).join("\n").contains("open src/net/client.rs")
    });
}

/// Before the link that scrolled in is known a key is the prompt's, and the keys do not go to the links after it.
#[test]
fn a_key_while_the_links_are_looked_up_ends_the_steps() {
    let (_dir, mut app) = project();
    let filler = "word\n\n".repeat(30);
    let text = format!("Top src/net/client.rs\n\n{filler}src/ui/draw.rs\n\nend");
    shows(&mut app, &text, "src/ui/draw.rs");
    step(&mut app);
    app.transcript.scroll_to_top();
    // This frame asks about the path; no tick has taken its answer.
    draw(&mut app);
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.editor.text(), "x");
    until(&mut app, "the other link", |_, buf| is_link(buf, "src/net/client.rs"));
    assert!(!app.on_links());
}

#[test]
fn an_arrow_with_a_modifier_is_no_step() {
    let (_dir, mut app) = project();
    shows(&mut app, "One src/net/client.rs two src/ui/draw.rs", "src/ui/draw.rs");
    for code in [KeyCode::Up, KeyCode::Down] {
        step(&mut app);
        assert!(app.on_links());
        press(&mut app, code, KeyModifiers::CONTROL);
        assert!(!app.on_links(), "{code:?} is the prompt's again");
    }
}

#[test]
fn the_answer_for_each_click_is_its_own() {
    let (_dir, mut app) = project();
    let buf = shows(&mut app, "It is src/ui/draw.rs.", "src/ui/draw.rs");
    let at = find(&buf, "src/ui/draw.rs");
    click(&mut app, at);
    let first = app.links.ticket_for_test();
    click(&mut app, at);
    assert!(first.is_some() && app.links.ticket_for_test() != first);
    until(&mut app, "it opens", |app, _| open_file(app).is_some());
    assert!(quiet(&app));
}

/// A hundred parts of paths on the screen over a folder of 300,000 files: the files are looked through on the resolver's
/// own thread, and no frame waits for them.
#[test]
fn a_frame_with_a_hundred_parts_stays_under_its_budget_over_300_000_files() {
    use crate::panel::files::index::{Entry, Index};
    let (dir, mut app) = project();
    let text = (0..100)
        .map(|i| format!("none/d{i}/name{i}.rs"))
        .collect::<Vec<_>>()
        .join(" ");
    says(&mut app, &text);
    let entries = (0..300_000)
        .map(|i| Entry::new(format!("d{}/f{i}.rs", i % 100), false))
        .collect();
    let index = Index {
        root: dir.path().to_path_buf(),
        entries,
        truncated: false,
        read_at: Some(Instant::now()),
        took: Duration::from_millis(1),
    };
    app.seed_link_names(dir.path(), index);
    // The first frame lays the text out and asks; the frames after it must not wait for the files.
    draw(&mut app);
    let mut times = Vec::new();
    let begun = Instant::now();
    let mut frames = 0;
    while frames < 50 || app.links_waiting() {
        app.tick(Instant::now());
        let start = Instant::now();
        draw(&mut app);
        times.push(start.elapsed());
        frames += 1;
        assert!(begun.elapsed() < WAIT, "the lookup never ended");
    }
    times.sort();
    eprintln!(
        "FRAMES n={} p50={:?} p90={:?} max={:?}",
        times.len(),
        times[times.len() / 2],
        times[times.len() * 9 / 10],
        times.last().unwrap()
    );
    // The budgets are of the release build; a debug frame lays the same text out about four times slower.
    let budget = if cfg!(debug_assertions) { 20 } else { 4 };
    assert!(
        times[times.len() / 2] < Duration::from_millis(budget),
        "a frame took {:?} with 100 parts and 300,000 files",
        times[times.len() / 2]
    );
}
