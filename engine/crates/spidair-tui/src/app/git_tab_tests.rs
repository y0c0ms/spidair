//! The Git tab, shown the way the operator shows it (`alt+4`), in an app whose session folder is a git repository: the
//! branch line and the group headers must reach the screen, from a read on the tab's own thread.
//!
//! Everything goes through [`App::handle_terminal`] and [`App::tick_side`] on real time, as the UI loop does, and the
//! assertions read the drawn screen.

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::App;
use crate::app::UiRequest;
use crate::theme::Theme;
use spidair_types::{AgentEvent, Message, UserMessage};

/// Runs `git args` in `dir` with the operator's identity and no inherited repository.
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .stderr(std::process::Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

/// A clean repository on `main` with one commit.
pub(super) fn clean_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), "a\n").expect("write");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

/// What the tab says of [`clean_repo`], which has no remote.
const CLEAN: &str = "branch is only on this PC";

/// A conversation is open, so `alt+1`..`alt+4` are the side tabs' keys (as the operator has them).
pub(super) fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hello".to_owned()))),
        }]),
        Instant::now(),
    );
}

/// Draws the app once into a `width` x `height` screen and returns its text.
pub(super) fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = term.backend().buffer();
    let area = *buffer.area();
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Shows the Git tab the way the operator does (`alt+4`), then ticks on real time until `text` is on the screen or
/// the wait runs out. Returns the last screen.
fn show_git_until(app: &mut App, text: &str) -> String {
    leave_welcome(app);
    screen(app, 120, 40);
    let now = Instant::now();
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::ALT)), now);
    assert_eq!(app.side.current_id(), Some("git"), "alt+4 shows the Git tab");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.tick_side(Instant::now());
        let shown = screen(app, 120, 40);
        if shown.contains(text) || Instant::now() >= deadline {
            return shown;
        }
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn alt_four_in_a_clean_session_repository_shows_the_branch_and_its_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    clean_repo(dir.path());
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let shown = show_git_until(&mut app, "· main");
    assert!(shown.contains("main"), "the branch line names main:\n{shown}");
    assert!(shown.contains(CLEAN), "the state in words:\n{shown}");
    assert!(!shown.contains("STAGED"), "nothing is there to stage:\n{shown}");
}

#[test]
fn alt_four_in_a_folder_outside_any_repository_names_the_folder() {
    // The sentence wraps after the folder's name, so where it breaks depends on how long the temp dir's path is.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    let shown = show_git_until(
        &mut app,
        "git init here (asks first)", // the whole row: the panel slides in, and an earlier frame is cut at the edge
    );
    // While the column slides in, a frame can hold the welcome screen's words beside the tab's: the frame that is
    // judged is one where the column has arrived.
    let mut shown = shown;
    let deadline = Instant::now() + Duration::from_secs(10);
    // Every word of the sentence: a letter of the welcome screen stood right before "repository." on Windows (27 Dec 2026).
    let arrived = |shown: &str| {
        ["not", "inside", "repository."]
            .iter()
            .all(|word| shown.split_whitespace().any(|w| w == *word))
    };
    while !arrived(&shown) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(30));
        app.tick_side(Instant::now());
        shown = screen(&mut app, 120, 40);
    }
    for word in ["not", "inside", "repository."] {
        assert!(
            shown.split_whitespace().any(|w| w == word),
            "the empty state says {word:?}:\n{shown}"
        );
    }
    let name = dir.path().file_name().expect("a name").to_string_lossy();
    // A long path wraps where the column ends, also inside the name.
    let unwrapped: String = shown.chars().filter(|c| !c.is_whitespace() && *c != '┃').collect();
    assert!(unwrapped.contains(&*name), "the empty state names the folder:\n{shown}");
}

#[test]
fn the_files_tab_moved_outside_any_repository_keeps_the_session_repository() {
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    let outside = tempfile::tempdir().expect("tempdir");
    let mut app = App::new(Theme::default()).with_session_cwd(repo.path().to_path_buf());
    leave_welcome(&mut app);
    app.side
        .view_mut::<crate::panel::side::files::FilesView>()
        .expect("the Files tab")
        .go(outside.path());
    let shown = show_git_until(&mut app, "· main");
    assert!(shown.contains("· main"), "the branch line:\n{shown}");
}

#[test]
fn the_side_panel_collapsed_then_shown_keeps_the_git_tab_read() {
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    let mut app = App::new(Theme::default()).with_session_cwd(repo.path().to_path_buf());
    let shown = show_git_until(&mut app, "· main");
    assert!(shown.contains("· main"), "shown first:\n{shown}");
    app.side.set_collapsed(true);
    app.tick_side(Instant::now());
    app.side.set_collapsed(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::new();
    while Instant::now() < deadline {
        app.tick_side(Instant::now());
        last = screen(&mut app, 120, 40);
        if last.contains("· main") {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert!(last.contains("· main"), "shown again after the collapse:\n{last}");
}

#[test]
fn a_saved_layout_on_the_git_tab_reads_it_at_startup_without_a_key() {
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    let mut app = App::new(Theme::default())
        .with_side_layout(false, Some("git".to_owned()), Box::new(|_, _| {}))
        .with_session_cwd(repo.path().to_path_buf());
    leave_welcome(&mut app);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last = String::new();
    while Instant::now() < deadline {
        screen(&mut app, 120, 40);
        app.tick_side(Instant::now());
        last = screen(&mut app, 120, 40);
        if last.contains("· main") {
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(app.side.current_id(), Some("git"));
    assert!(
        last.contains("· main"),
        "the saved Git tab shows its branch at startup:\n{last}"
    );
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// Ticks on real time until `done` holds for the drawn screen.
fn tick_until(app: &mut App, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.tick_side(Instant::now());
        let shown = screen(app, 120, 40);
        if done(&shown) || Instant::now() >= deadline {
            return shown;
        }
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn esc_closes_the_repository_list_the_branch_overlay_and_the_picker() {
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    let mut app = App::new(Theme::default()).with_session_cwd(repo.path().to_path_buf());
    show_git_until(&mut app, CLEAN);
    for (open, shows) in [
        ('R', "no repository below here"),
        ('b', "STASHES"),
        ('B', "+ new branch"),
    ] {
        press(&mut app, KeyCode::Char(open));
        let shown = tick_until(&mut app, |shown| shown.contains(shows));
        assert!(shown.contains(shows), "{open} opens it:\n{shown}");
        press(&mut app, KeyCode::Esc);
        // The words above the list stay while the branches are open: the line of the ways on does not.
        let back = |shown: &str| shown.contains("b branches · g history") && !shown.contains(shows);
        let shown = tick_until(&mut app, back);
        assert!(back(&shown), "esc closes what {open} opened:\n{shown}");
        assert!(app.side.focused(), "and the tab keeps the keys");
    }
}

#[test]
fn a_paste_goes_to_the_commit_box_the_filter_and_the_branch_name_and_not_to_the_prompt() {
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    // The commit box opens only where there is something to commit.
    std::fs::write(repo.path().join("a.txt"), "changed\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(repo.path().to_path_buf());
    // The branch line, not the header: the header is drawn before the status is read, and `c` needs it.
    show_git_until(&mut app, "· main");
    let paste = |app: &mut App, open: &[KeyCode], text: &str| {
        for &code in open {
            press(app, code);
        }
        app.handle_terminal(Event::Paste(text.to_owned()), Instant::now());
        let shown = screen(app, 120, 40);
        assert!(shown.contains(text), "{text:?} is in its field:\n{shown}");
        assert_eq!(app.editor.text(), "", "and not in the prompt");
        press(app, KeyCode::Esc);
    };
    paste(&mut app, &[KeyCode::Char('c')], "pasted-message");
    paste(&mut app, &[KeyCode::Char('/')], "pasted-filter");
    paste(&mut app, &[KeyCode::Char('B'), KeyCode::Enter], "pasted-name");
    // The panel gave the keys back with the commit box still chosen: the paste is the prompt's.
    press(&mut app, KeyCode::Char('c'));
    app.side.set_focused(false);
    app.handle_terminal(Event::Paste("for-the-agent".to_owned()), Instant::now());
    assert_eq!(app.editor.text(), "for-the-agent");
}

/// Presses and releases the left button on the first cell of `text`.
fn click(app: &mut App, text: &str) {
    let shown = screen(app, 120, 40);
    let (column, row) = shown
        .lines()
        .enumerate()
        .find_map(|(y, line)| line.split_once(text).map(|(before, _)| (before.chars().count(), y)))
        .unwrap_or_else(|| panic!("no {text:?} on the screen:\n{shown}"));
    click_at(
        app,
        u16::try_from(column).expect("a column"),
        u16::try_from(row).expect("a row"),
    );
}

fn click_at(app: &mut App, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_terminal(Event::Mouse(event), Instant::now());
    }
}

/// The push box lies over the chat, outside the side column: its buttons take the click there, a click beside them does
/// nothing, and without a box a click on the chat is the chat's again.
#[test]
fn the_buttons_of_the_push_box_take_a_click_over_the_chat() {
    let origin = tempfile::tempdir().expect("tempdir");
    git(origin.path(), &["init", "-q", "--bare"]);
    let repo = tempfile::tempdir().expect("tempdir");
    clean_repo(repo.path());
    git(
        repo.path(),
        &["remote", "add", "origin", &origin.path().to_string_lossy()],
    );
    git(repo.path(), &["push", "-q", "-u", "origin", "main"]);
    git(repo.path(), &["commit", "-q", "--allow-empty", "-m", "second"]);
    let mut app = App::new(Theme::default()).with_session_cwd(repo.path().to_path_buf());
    show_git_until(&mut app, "[ Push 1 commit  P ]");

    click(&mut app, "[ Push 1 commit");
    let open = |shown: &str| shown.contains("enter push · esc cancel");
    let shown = tick_until(&mut app, open);
    assert!(open(&shown), "the button opens the box:\n{shown}");
    // The first row of the chat: beside the box.
    click_at(&mut app, 1, 1);
    assert!(app.side.focused(), "the box keeps the keys");
    assert!(open(&screen(&mut app, 120, 40)), "and stays");
    // A column that is not drawn has no box to click.
    let area = std::mem::take(&mut app.side_area);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!app.side_box_mouse(press));
    app.side_area = area;
    // Only the press is the box's: a wheel is not.
    assert!(!app.side_box_mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        ..press
    }));

    click(&mut app, "[ Cancel ]");
    assert!(!open(&screen(&mut app, 120, 40)), "Cancel closes it");
    click(&mut app, "[ Push 1 commit");
    tick_until(&mut app, open);
    click(&mut app, "[ Push ]");
    let shown = tick_until(&mut app, |shown| shown.contains("✓ Pushed 1 commit"));
    assert!(shown.contains("✓ Pushed 1 commit"), "{shown}");
    click_at(&mut app, 1, 1);
    assert!(!app.side.focused(), "a click on the chat gives the prompt the keys");
}
