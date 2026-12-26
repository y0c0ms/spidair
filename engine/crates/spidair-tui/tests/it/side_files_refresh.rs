//! The Files tab's marks follow the agent: an `edit` or `write` call that ended (or a bash call, which can write any
//! file) scans the change list again and reads the shown folder again, so the row of the file the agent touched keeps
//! its `~`/`+` mark and its git letter, and a file that appeared outside any tool call is there when the tab is shown
//! again. The row's right edge carries the letter alone, so the rescan's `+N -M` counts are read from the view's change
//! list rather than from the frame. Driven through the app's agent events on a `TestBackend`; the tab reads a real git repository in a
//! temp directory.
//!
//! The tab is a browser of the whole filesystem now (SPEC §3): there is no diff pane inside it, so these tests assert
//! the marks and the counts of the rows, not diff lines. `enter` on a row leaves an `OpenEditView` request, which the
//! app hands to the edit pane (`side_files_local.rs` asserts that request).

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::Message;
use spidair_types::UserMessage;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use serde_json::json;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::files::icons::{self, Kind};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::files::FilesView;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, ToolOutput};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

fn quiet() -> App {
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
    leave_welcome(&mut app);
    app
}

fn run() -> RunNode {
    RunNode {
        pid: None,
        id: "scout".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: PathBuf::from("/w"),
        worktree: None,
        output: PathBuf::from("/w/out.md"),
        started_ms: 1_700_000_000_000,
        ended_ms: None,
        turns: 2,
        tool_calls: 4,
        tokens: 3_400,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: "reading src/lib.rs".into(),
        question: None,
        children: vec![],
    }
}

/// A git repository in a temp directory with `a.txt` and `b.txt` committed ("one" each).
struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("spidair-files-marks-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let repo = Self(dir);
        git(repo.path(), &["init", "-q", "-b", "main"]);
        fs::write(repo.path().join("a.txt"), "one\n").expect("write a.txt");
        fs::write(repo.path().join("b.txt"), "one\n").expect("write b.txt");
        git(repo.path(), &["add", "a.txt", "b.txt"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        repo
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Writes `body` to `name` in the repository, as a tool would.
    fn write(&self, name: &str, body: &str) {
        fs::write(self.0.join(name), body).expect("write file");
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An app with a run (so the column is drawn) and the session in `repo`; the baseline is taken now.
fn app_in(repo: &Repo) -> App {
    let mut app = quiet().with_session_cwd(repo.path().to_path_buf());
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    app
}

fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// Whether the screen shows `text` on some row.
fn shows(app: &mut App, text: &str) -> bool {
    rows(&draw(app)).iter().any(|r| r.contains(text))
}

/// Draws until the screen shows `text`. The tab reads its folder on a thread of its own, so a row can take a frame or
/// two to arrive; false when it never does.
fn wait_for(app: &mut App, text: &str) -> bool {
    for _ in 0..100 {
        if shows(app, text) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

/// The text of a plain file's row: the mark, a space, the one-cell type glyph, a space and the name (the Unicode glyph
/// set, which is what an app without a Nerd font draws).
fn row_text(mark: &str, name: &str) -> String {
    format!("{mark} {} {name}", icons::glyph(Kind::Plain, IconMode::Unicode))
}

/// The `+N -M` the change list holds for `name`: the rescan's proof, which the row no longer draws (its right edge
/// carries the git letter alone).
fn counts(app: &App, name: &str) -> Option<(u32, u32)> {
    app.side()
        .view::<FilesView>()?
        .changes()
        .iter()
        .find(|change| change.path.ends_with(name))
        .and_then(|change| Some((change.added?, change.removed?)))
}

/// Draws until the change list holds `want` for `name`: the scan runs beside the draw, like the folder read.
fn wait_for_counts(app: &mut App, name: &str, want: (u32, u32)) -> bool {
    for _ in 0..100 {
        if counts(app, name) == Some(want) {
            return true;
        }
        draw(app);
        thread::sleep(Duration::from_millis(10));
    }
    false
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

/// Ticks the app until git has answered the Files tab's scan, which runs on a thread.
fn git_answers(app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while app.side().view::<FilesView>().is_some_and(FilesView::is_scanning) {
        assert!(Instant::now() < deadline, "git answered in time");
        thread::sleep(Duration::from_millis(2));
        app.tick(Instant::now());
    }
}

/// Shows the Files tab: Alt+3 selects it (and refreshes it) and gives it the keys.
fn files_tab(app: &mut App) {
    draw(app);
    key(app, KeyCode::Char('3'), KeyModifiers::ALT);
    git_answers(app);
}

/// The transcript reports one call of `tool` with `args` starting and ending (`is_error` false), and the scan it asked for
/// has landed.
fn tool_call(app: &mut App, id: &str, tool: &str, args: serde_json::Value) {
    let now = Instant::now();
    app.handle_agent(
        &AgentEvent::ToolExecutionStart {
            tool_call_id: id.into(),
            tool_name: tool.into(),
            args,
        },
        now,
    );
    app.handle_agent(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: id.into(),
            tool_name: tool.into(),
            result: ToolOutput {
                content: vec![],
                details: None,
                is_error: false,
            },
            duration_ms: None,
        },
        now,
    );
    git_answers(app);
}

#[test]
fn an_edit_to_a_file_marks_its_row_and_updates_its_counts() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    let marked = row_text("~", "a.txt");
    assert!(wait_for(&mut app, &marked), "{:?}", rows(&draw(&mut app)));
    assert!(
        wait_for_counts(&mut app, "a.txt", (1, 1)),
        "one line added, one removed"
    );

    repo.write("a.txt", "three\nfour\n");
    tool_call(&mut app, "c2", "edit", json!({"path": "a.txt", "edits": []}));
    assert!(
        wait_for_counts(&mut app, "a.txt", (2, 1)),
        "the change list follows the second edit: {:?}",
        rows(&draw(&mut app))
    );
    assert!(shows(&mut app, &marked), "and the mark does not change");
}

#[test]
fn a_write_with_an_absolute_path_marks_the_same_row() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    let absolute = repo.path().join("a.txt");
    // The tab is shown while the repository is clean: only the write call's end can mark the row afterwards.
    files_tab(&mut app);
    assert!(wait_for(&mut app, "a.txt"), "{:?}", rows(&draw(&mut app)));
    assert_eq!(counts(&app, "a.txt"), None, "nothing changed yet");
    repo.write("a.txt", "two\n");
    tool_call(
        &mut app,
        "w1",
        "write",
        json!({"path": absolute.to_str().expect("utf8 path"), "content": "two\n"}),
    );
    assert!(
        wait_for(&mut app, &row_text("~", "a.txt")),
        "an absolute path names the row too: {:?}",
        rows(&draw(&mut app))
    );
    assert!(wait_for_counts(&mut app, "a.txt", (1, 1)));
}

#[test]
fn an_edit_to_another_file_leaves_this_rows_counts_alone() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    repo.write("b.txt", "bee\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")));
    tool_call(&mut app, "c2", "edit", json!({"path": "b.txt", "edits": []}));
    assert!(
        wait_for(&mut app, &row_text("~", "b.txt")),
        "the other file gets its own row"
    );
    assert!(
        wait_for_counts(&mut app, "a.txt", (1, 1)) && wait_for_counts(&mut app, "b.txt", (1, 1)),
        "a one-line change on each side: {:?}",
        rows(&draw(&mut app))
    );
}

#[test]
fn a_call_to_another_tool_leaves_the_marks_as_they_were() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")));
    // Two lines for one: a rescan now would count (2, 1).
    repo.write("a.txt", "x\ny\n");
    tool_call(&mut app, "r1", "read", json!({"path": "a.txt"}));
    assert!(shows(&mut app, &row_text("~", "a.txt")), "a read is not an edit");
    assert_eq!(
        counts(&app, "a.txt"),
        Some((1, 1)),
        "the change list of the last edit stays"
    );
}

#[test]
fn an_edit_with_no_change_to_the_repository_keeps_the_row_marked() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert_eq!(app.side().view::<FilesView>().map(FilesView::count), Some(1));
    assert!(
        wait_for(&mut app, &row_text("~", "a.txt")),
        "the row and its mark are there"
    );
    assert!(
        wait_for_counts(&mut app, "a.txt", (1, 1)),
        "with the counts of the edit"
    );

    // A second edit that writes nothing new.
    tool_call(&mut app, "c2", "edit", json!({"path": "a.txt", "edits": []}));
    assert_eq!(app.side().view::<FilesView>().map(FilesView::count), Some(1));
    assert_eq!(counts(&app, "a.txt"), Some((1, 1)));
    assert!(shows(&mut app, &row_text("~", "a.txt")), "{:?}", rows(&draw(&mut app)));
}

#[test]
fn a_file_outside_the_repository_does_not_mark_a_row() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")));
    let outside = std::env::temp_dir().join("spidair-files-marks-outside.txt");
    fs::write(&outside, "x\n").expect("write outside the repository");
    tool_call(
        &mut app,
        "c2",
        "write",
        json!({"path": outside.to_str().expect("utf8 path"), "content": "x\n"}),
    );
    assert!(
        shows(&mut app, &row_text("~", "a.txt")),
        "a file outside the repository does not touch the mark of a.txt"
    );
    assert_eq!(app.side().view::<FilesView>().map(FilesView::count), Some(1));
}

#[test]
fn a_bash_call_marks_whatever_file_it_changed() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")));

    // The command rewrites the file; no edit call names it.
    repo.write("a.txt", "three\nfour\n");
    tool_call(&mut app, "b1", "bash", json!({"command": "sed -i ... a.txt"}));
    assert!(
        wait_for_counts(&mut app, "a.txt", (2, 1)),
        "the bash call rescans, and the counts follow: {:?}",
        rows(&draw(&mut app))
    );
}

#[test]
fn a_bash_call_that_changes_nothing_leaves_the_marks_as_they_were() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    repo.write("a.txt", "two\n");
    tool_call(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}));
    files_tab(&mut app);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")));

    tool_call(&mut app, "b1", "bash", json!({"command": "true"}));
    assert!(
        shows(&mut app, &row_text("~", "a.txt")),
        "a silent command leaves the marks"
    );
    repo.write("b.txt", "bee\n");
    tool_call(&mut app, "b2", "bash", json!({"command": "echo bee > b.txt"}));
    assert!(
        wait_for(&mut app, &row_text("~", "b.txt")),
        "the other file gets its own mark"
    );
    assert!(shows(&mut app, &row_text("~", "a.txt")), "and this one keeps its own");
}

#[test]
fn a_file_created_outside_any_tool_call_shows_when_the_tab_is_shown_again() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    files_tab(&mut app);
    assert!(wait_for(&mut app, "b.txt"), "the folder as it is");

    // No tool call wrote c.txt: only showing the tab again (which reads the folder again) finds it. Esc gives the keys
    // back first, as the operator does before a tab key.
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    key(&mut app, KeyCode::Char('1'), KeyModifiers::ALT);
    repo.write("c.txt", "new\n");
    key(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert!(
        wait_for(&mut app, "c.txt"),
        "showing the tab again reads the folder: {:?}",
        rows(&draw(&mut app))
    );
}

#[test]
fn a_file_created_while_the_panel_was_hidden_shows_when_it_comes_back() {
    let repo = Repo::new();
    let mut app = app_in(&repo);
    files_tab(&mut app);
    assert!(wait_for(&mut app, "b.txt"), "the folder as it is");
    key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);
    assert!(!shows(&mut app, "b.txt"), "hidden");
    repo.write("c.txt", "new\n");
    key(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT);
    assert!(wait_for(&mut app, "c.txt"), "{:?}", rows(&draw(&mut app)));
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hi".to_owned()))),
        }]),
        Instant::now(),
    );
}
