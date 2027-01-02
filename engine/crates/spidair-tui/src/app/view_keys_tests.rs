//! Keys and clicks on the main area, the side column and the dialogs: they do what the view on screen means, and no
//! more.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use spidair_approve::AskRequest;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};

use super::{App, AppCommand, Reply, UiRequest};
use crate::dialog::{ApprovalDialog, Dialog, Input};
use crate::panel::side::files::FilesView;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now())
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c), NONE);
    }
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    };
    app.handle_terminal(Event::Mouse(event), Instant::now());
}

fn drag_over(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

fn draw(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

fn row_of(buf: &Buffer, needle: &str) -> u16 {
    let at = rows(buf).iter().position(|row| row.contains(needle));
    u16::try_from(at.unwrap_or_else(|| panic!("no {needle:?} in {:#?}", rows(buf)))).expect("row")
}

/// Ticks and draws until the screen shows `needle` (files are read on threads of their own).
fn wait_for(app: &mut App, needle: &str) -> Buffer {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let buf = draw(app, 100, 30);
        if rows(&buf).iter().any(|row| row.contains(needle)) {
            return buf;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{:#?}", rows(&buf));
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn said(app: &mut App, text: &str) {
    let message = AssistantMessage {
        content: vec![ContentBlock::text(text)],
        ..AssistantMessage::default()
    };
    let message = Box::new(Message::Assistant(message));
    app.handle_agent(&AgentEvent::MessageEnd { message }, Instant::now());
}

/// An app with `name` (holding `content`) open in the edit view, drawn.
fn editing(folder: &Path, name: &str, content: &str) -> App {
    let file = folder.join(name);
    fs::write(&file, content).expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(folder.to_path_buf());
    // A screen full of rows: every row of the file view lies over one of the conversation's.
    let earlier: String = (1..=30)
        .map(|n| format!("earlier {n}\n\n"))
        .collect::<Vec<_>>()
        .concat();
    said(
        &mut app,
        &format!("{earlier}the hidden conversation\n\nsecond paragraph"),
    );
    draw(&mut app, 100, 30);
    typed(&mut app, &format!("/edit {}", file.display()));
    press(&mut app, KeyCode::Enter, NONE);
    wait_for(&mut app, content.lines().next().expect("a line"));
    app
}

#[test]
fn a_drag_over_an_open_file_copies_nothing_of_the_conversation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = editing(dir.path(), "x.txt", "file line one\nfile line two\nfile line three\n");
    let buf = draw(&mut app, 100, 30);
    let row = row_of(&buf, "file line one");
    drag_over(&mut app, (0, row), (60, row + 2));
    assert!(app.take_terminal_bytes().is_empty(), "nothing was copied");
}

#[test]
fn a_click_elsewhere_or_a_view_change_does_not_copy_the_old_selection_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = editing(dir.path(), "x.txt", "file text\n");
    // Back on the Agent's tab, with a selection in its chat.
    app.show_main(crate::panel::tabs::Current::Agent);
    let buf = draw(&mut app, 100, 30);
    let row = row_of(&buf, "the hidden conversation");
    drag_over(&mut app, (0, row), (40, row));
    assert!(!app.take_terminal_bytes().is_empty(), "the selection is copied once");
    assert!(app.selection.is_some());

    // A press that selects nothing: its release copies nothing.
    let strip = row_of(&draw(&mut app, 100, 30), "A Agent");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 2, strip);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 2, strip);
    assert!(app.take_terminal_bytes().is_empty(), "copied again");

    // A view change drops the highlight with the rows it covered.
    let buf = draw(&mut app, 100, 30);
    let row = row_of(&buf, "the hidden conversation");
    drag_over(&mut app, (0, row), (40, row));
    app.take_terminal_bytes();
    press(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
    assert!(app.selection.is_none(), "gone with the view");
    press(&mut app, KeyCode::Char('m'), KeyModifiers::ALT);
    let buf = draw(&mut app, 100, 30);
    let row = row_of(&buf, "the hidden conversation");
    let highlighted = (0..40).any(|x| buf[(x, row)].modifier.contains(Modifier::REVERSED));
    assert!(!highlighted, "and it does not come back");
}

/// Enter in the side column never sends the prompt's draft, and the keys the Files list documents stay the list's even
/// with nothing to do.
#[test]
fn keys_in_a_side_view_with_nothing_to_open_do_not_reach_the_draft() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("empty")).expect("mkdir");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().join("empty"));
    typed(&mut app, "hello");
    app.side.select("files");
    app.side.set_focused(true);
    wait_for(&mut app, "keys: side panel");
    let quiet = |app: &mut App, what: &str| {
        assert_eq!(app.editor_mut().text(), "hello", "{what}");
        assert!(app.side.focused(), "{what}: the list keeps the keys");
    };
    for code in [KeyCode::Enter, KeyCode::Right, KeyCode::Char(' ')] {
        assert_eq!(press(&mut app, code, NONE), None, "{code:?}");
        quiet(&mut app, &format!("{code:?}"));
    }
    for c in ['l', 'e', '@', 'x', '9', 'c', 's', 'r', '+', '.', '[', ']', '\\', '/'] {
        press(&mut app, KeyCode::Char(c), NONE);
        quiet(&mut app, &c.to_string());
    }
    // The diagrams view leaves Enter unused; the draft stays all the same.
    app.side.select("diagrams");
    assert_eq!(press(&mut app, KeyCode::Enter, NONE), None);
    quiet(&mut app, "diagrams");
}

/// An approval of 25 lines on an 80x24 screen: its choices and keys stay, and the pages show the rest.
#[test]
fn a_long_question_keeps_its_choices_on_screen_and_scrolls_its_text() {
    let mut app = App::new(Theme::default());
    let message = (1..=25)
        .map(|n| format!("\tdetail {n:02}\n"))
        .collect::<Vec<_>>()
        .concat();
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let title = "Update?".to_owned();
    app.handle_ui(UiRequest::Confirm { title, message, reply }, Instant::now());
    let buf = draw(&mut app, 80, 24);
    for text in [
        "Update?",
        "    detail 01",
        "Yes",
        "No",
        "y/n",
        "lines 1-12 of 25 · PgUp/PgDn",
    ] {
        row_of(&buf, text);
    }
    assert!(!rows(&buf).iter().any(|row| row.contains("detail 25")));
    press(&mut app, KeyCode::PageDown, NONE);
    draw(&mut app, 80, 24);
    press(&mut app, KeyCode::PageDown, NONE);
    let buf = draw(&mut app, 80, 24);
    for text in ["detail 14", "detail 25", "lines 14-25 of 25", "Yes", "y/n"] {
        row_of(&buf, text);
    }
    press(&mut app, KeyCode::PageUp, NONE);
    let buf = draw(&mut app, 80, 24);
    assert!(!rows(&buf).iter().any(|row| row.contains("detail 25")), "back up");
    // The typing hold's line still goes over the hints, not over the closing rule.
    app.last_typed = Some(Instant::now());
    app.fix_draw_clock(app.last_typed);
    let buf = draw(&mut app, 80, 24);
    assert!(row_of(&buf, "Still typing") < row_of(&buf, "No") + 4);
    assert!(
        rows(&buf).last().is_some_and(|row| row.starts_with('─')),
        "{:#?}",
        rows(&buf)
    );
}

/// A sign-in address longer than the screen is shown whole, from the left edge, so that it can be selected and copied.
#[test]
fn a_long_address_in_a_question_is_whole_on_screen() {
    let url = format!(
        "https://claude.ai/oauth/authorize?code=true&{}&state=end",
        "x".repeat(420)
    );
    let mut app = App::new(Theme::default());
    let (reply, _typed) = tokio::sync::oneshot::channel();
    let request = UiRequest::InputDescribed {
        title: "Sign in".to_owned(),
        description: format!("Open this URL in a browser, sign in, then paste the code:\n\n{url}"),
        placeholder: Some("code#state".to_owned()),
        reply,
    };
    app.handle_ui(request, Instant::now());
    let buf = draw(&mut app, 100, 30);
    let first = usize::from(row_of(&buf, "https://"));
    let shown = rows(&buf);
    let joined: String = shown[first..first + url.len().div_ceil(100)].concat();
    assert_eq!(joined, url, "{shown:#?}");
    row_of(&buf, "code#state");
}

/// A description that just fits has no window, and Page Up stays the conversation's.
#[test]
fn a_question_that_fits_has_no_window_and_leaves_the_page_keys_to_the_conversation() {
    let mut app = App::new(Theme::default());
    let long: String = (1..=60)
        .map(|n| format!("paragraph {n}\n\n"))
        .collect::<Vec<_>>()
        .concat();
    said(&mut app, &long);
    draw(&mut app, 80, 40);
    let message = (1..=13)
        .map(|n| format!("detail {n:02}\n"))
        .collect::<Vec<_>>()
        .concat();
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let title = "Update?".to_owned();
    app.handle_ui(UiRequest::Confirm { title, message, reply }, Instant::now());
    let buf = draw(&mut app, 80, 24);
    for text in ["detail 01", "detail 13", "y/n"] {
        row_of(&buf, text);
    }
    assert!(
        !rows(&buf).iter().any(|row| row.contains("lines ")),
        "{:#?}",
        rows(&buf)
    );
    let top = rows(&draw(&mut app, 80, 60));
    press(&mut app, KeyCode::PageUp, NONE);
    assert_ne!(rows(&draw(&mut app, 80, 60)), top, "the conversation scrolled");
}

/// Approvals and inputs page their long text as a yes/no question does.
#[test]
fn a_long_approval_and_a_long_input_page_their_text() {
    let long = (1..=40)
        .map(|n| format!("detail {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let approval = Dialog::Approval(ApprovalDialog::new(&AskRequest {
        tool: "write".to_owned(),
        pattern: "write".to_owned(),
        summary: "write `a`".to_owned(),
        detail: long.clone(),
        offers_session: true,
        deny_focused: false,
        rule: None,
    }));
    let input = Dialog::Input(Input::new("Name").with_description(long));
    for dialog in [approval, input] {
        let mut app = App::new(Theme::default());
        app.dialogs.push_back((dialog, Reply::Report));
        draw(&mut app, 80, 24);
        press(&mut app, KeyCode::PageDown, NONE);
        let buf = draw(&mut app, 80, 24);
        assert!(
            !rows(&buf).iter().any(|row| row.contains("detail 01")),
            "{:#?}",
            rows(&buf)
        );
    }
}

/// In the Files list a letter with Alt held is not the list's move or fold, and `.` comes back to the session's folder.
#[test]
fn the_files_list_takes_its_plain_letters_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("sub")).expect("mkdir");
    fs::write(dir.path().join("sub/inner.txt"), "i\n").expect("write");
    for name in ["a.txt", "b.txt"] {
        fs::write(dir.path().join(name), "x\n").expect("write");
    }
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    app.side.select("files");
    app.side.set_focused(true);
    wait_for(&mut app, "b.txt");
    let files = |app: &mut App| {
        let view = app.side.view_mut::<FilesView>().expect("the files tab");
        (view.selected_file(), view.dir().to_path_buf())
    };
    press(&mut app, KeyCode::Char('g'), NONE);
    press(&mut app, KeyCode::Char('G'), KeyModifiers::ALT);
    assert_eq!(files(&mut app).0, None, "Alt+G moved nothing");
    press(&mut app, KeyCode::Char('G'), NONE);
    assert_eq!(files(&mut app).0, Some(dir.path().join("b.txt")));

    // The folder is the row under `..`: Alt+Space leaves it shut, Space opens it.
    press(&mut app, KeyCode::Char('g'), NONE);
    press(&mut app, KeyCode::Down, NONE);
    press(&mut app, KeyCode::Char(' '), KeyModifiers::ALT);
    assert!(
        !rows(&draw(&mut app, 100, 30))
            .iter()
            .any(|row| row.contains("inner.txt"))
    );
    press(&mut app, KeyCode::Char(' '), NONE);
    wait_for(&mut app, "inner.txt");

    press(&mut app, KeyCode::Char('\\'), NONE);
    assert_ne!(files(&mut app).1, dir.path());
    press(&mut app, KeyCode::Char('.'), NONE);
    assert_eq!(files(&mut app).1, dir.path());
}
