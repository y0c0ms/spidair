//! The Files tab outside a git repository: the files `edit` and `write` calls changed are marked against their content
//! before the first change. The non-repo folder has a `.git` file that points nowhere, so git fails in it whatever the
//! machine's own folders are.
//!
//! The tab is a browser of the whole filesystem now (SPEC §3): it shows the folder's path bar and a tree, marks the
//! changed rows with `~`/`+`/`?` on the left and their git letter at the right edge, says `(empty folder)` when there is
//! nothing to list, and `enter` on a file leaves a `ViewRequest::OpenEditView` for the app — the diff itself lives in
//! the edit pane, so there is none inside the tab to assert. The `+N -M` counts are held by the change list, not drawn.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::Message;
use spidair_types::UserMessage;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::json;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::changes::Baseline;
use spidair_tui::panel::files::icons::{self, Kind};
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::side::files::FilesView;
use spidair_tui::panel::side::{RenderCtx, SideView, ViewRequest};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::{EditBaselines, Theme};
use spidair_types::{AgentEvent, ToolOutput};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

/// A folder that is not a git repository (and neither is any folder it could fall back to).
fn non_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join(".git"), "gitdir: /nonexistent/not-a-repo\n").expect("write .git");
    dir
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

fn run() -> RunNode {
    RunNode {
        pid: None,
        id: "scout".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "t".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: "/w".into(),
        worktree: None,
        output: "/w/out.md".into(),
        started_ms: 1_700_000_000_000,
        ended_ms: None,
        turns: 1,
        tool_calls: 1,
        tokens: 1,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: "x".into(),
        question: None,
        children: vec![],
    }
}

fn app_in(dir: &Path, baselines: &EditBaselines) -> App {
    let mut app = App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_low_motion(true))
        .with_session_cwd(dir.to_path_buf())
        .with_edit_baselines(baselines.clone());
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    app
}

fn tool(app: &mut App, id: &str, name: &str, args: serde_json::Value, end: bool) {
    let now = Instant::now();
    if !end {
        app.handle_agent(
            &AgentEvent::ToolExecutionStart {
                tool_call_id: id.into(),
                tool_name: name.into(),
                args,
            },
            now,
        );
        return;
    }
    app.handle_agent(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: id.into(),
            tool_name: name.into(),
            result: ToolOutput {
                content: vec![],
                details: None,
                is_error: false,
            },
            duration_ms: None,
        },
        now,
    );
}

fn rows(app: &mut App) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    let buf = term.backend().buffer().clone();
    (0..HEIGHT)
        .map(|y| {
            (0..WIDTH)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn shows(app: &mut App, text: &str) -> bool {
    rows(app).iter().any(|r| r.contains(text))
}

/// Draws until the screen shows `text`: the tab reads its folder on a thread of its own, so a row can take a frame or
/// two to arrive.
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

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

/// Shows and focuses the Files tab (alt+3 gives the tab the keys).
fn files_tab(app: &mut App) {
    rows(app);
    key(app, KeyCode::Char('3'), KeyModifiers::ALT);
}

/// The tab's body as text, drawn until it shows `text` (the folder read is a thread).
fn view_screen(view: &mut FilesView, wait: &str) -> String {
    let mut screen = String::new();
    for _ in 0..100 {
        screen = draw_view(view, 70, 16);
        if screen.contains(wait) {
            return screen;
        }
        thread::sleep(Duration::from_millis(10));
    }
    screen
}

fn draw_view(view: &mut FilesView, w: u16, h: u16) -> String {
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
    view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn non_repo_cwd_and_an_edit_give_one_marked_row() {
    let dir = non_repo();
    fs::write(dir.path().join("a.txt"), "a\nb\nc\n").expect("write");
    let baselines = EditBaselines::default();
    let mut app = app_in(dir.path(), &baselines);

    baselines.record(dir.path(), "a.txt");
    tool(&mut app, "c1", "edit", json!({"path": "a.txt", "edits": []}), false);
    fs::write(dir.path().join("a.txt"), "a\nB\nc\nd\n").expect("write");
    tool(&mut app, "c1", "edit", json!({"path": "a.txt"}), true);

    files_tab(&mut app);
    assert!(
        wait_for(&mut app, &row_text("~", "a.txt")),
        "one modified row: {:?}",
        rows(&mut app)
    );
    assert_eq!(
        counts(&app, "a.txt"),
        Some((2, 1)),
        "with the counts of the edit: {:?}",
        rows(&mut app)
    );
    assert!(
        !shows(&mut app, "-b"),
        "the tab is a list, not a diff: {:?}",
        rows(&mut app)
    );
}

#[test]
fn a_new_file_is_added() {
    let dir = non_repo();
    let baselines = EditBaselines::default();
    let mut app = app_in(dir.path(), &baselines);
    tool(
        &mut app,
        "w1",
        "write",
        json!({"path": "new.txt", "content": "x\ny\n"}),
        false,
    );
    fs::write(dir.path().join("new.txt"), "x\ny\n").expect("write");
    tool(&mut app, "w1", "write", json!({}), true);
    files_tab(&mut app);
    assert!(
        wait_for(&mut app, &row_text("+", "new.txt")),
        "a written file is added: {:?}",
        rows(&mut app)
    );
    assert_eq!(
        counts(&app, "new.txt"),
        Some((2, 0)),
        "with the counts of the write: {:?}",
        rows(&mut app)
    );
}

#[test]
fn a_change_in_a_subfolder_marks_the_folder_and_shows_inside_it() {
    let dir = non_repo();
    let nested = dir.path().join("repo");
    fs::create_dir_all(nested.join("src")).expect("mkdir");
    git(&nested, &["init", "-q"]);
    fs::write(nested.join("src/a.rs"), "one\n").expect("write");
    let baselines = EditBaselines::default();
    let mut app = app_in(dir.path(), &baselines);
    baselines.record(dir.path(), "repo/src/a.rs");
    fs::write(nested.join("src/a.rs"), "two\n").expect("write");
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    tool(&mut app, "c1", "edit", json!({"path": "repo/src/a.rs"}), false);
    tool(&mut app, "c1", "edit", json!({}), true);
    files_tab(&mut app);
    let folder = format!(
        "{} {} repo",
        icons::chevron(false, IconMode::Unicode),
        icons::folder_glyph(IconMode::Unicode, false)
    );
    assert!(
        wait_for(&mut app, &folder),
        "the folder holding the change is a row: {:?}",
        rows(&mut app)
    );
    assert!(
        shows(&mut app, &format!("{folder} ")),
        "and it is marked on its right edge, dimly: {:?}",
        rows(&mut app)
    );
    let marked = rows(&mut app)
        .into_iter()
        .find(|row| row.contains(&folder))
        .expect("the folder row");
    assert!(marked.trim_end().ends_with('●'), "{marked:?}");

    // Inside the folder, the changed file is the row that carries the mark (and, at the right edge, the letter).
    let mut view = FilesView::local(dir.path().to_path_buf(), baselines);
    view.refresh();
    assert!(view.take_moved(), "the edit shows in the baseline scan");
    assert!(view.go(nested.join("src")));
    let screen = view_screen(&mut view, "a.rs");
    assert!(screen.contains(&row_text("~", "a.rs")), "{screen}");
}

#[test]
fn the_nerd_glyphs_reach_the_tab_opened_after_the_icon_mode_was_set() {
    // The Files view is made when the session folder is known, after the app picked its icon set: its glyphs have to
    // follow that choice, not their own unicode default.
    let dir = non_repo();
    fs::write(dir.path().join("main.rs"), "fn main() {}\n").expect("write");
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
    app.set_icon_mode(IconMode::Nerd);
    let mut app = app.with_session_cwd(dir.path().to_path_buf());
    leave_welcome(&mut app);
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    files_tab(&mut app);
    let row = format!("  {} main.rs", icons::glyph(Kind::Rust, IconMode::Nerd));
    assert!(
        wait_for(&mut app, &row),
        "the nerd glyph of a Rust file: {:?}",
        rows(&mut app)
    );
}

#[test]
fn enter_on_a_file_leaves_an_open_edit_view_request() {
    // A folder with one file and nothing else, so the row under `..` is that file.
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("a.txt"), "a\n").expect("write");
    let mut view = FilesView::local(dir.path().to_path_buf(), EditBaselines::default());
    let screen = view_screen(&mut view, "a.txt");
    assert!(screen.contains(" a.txt"), "the row is there: {screen}");
    // Row 0 is `..`, so one step down is the file; Enter asks the app for the edit pane instead of a diff.
    assert!(view.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
    assert!(view.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::OpenEditView {
            path: dir.path().join("a.txt"),
            line: None
        })
    );
}

#[test]
fn an_empty_folder_says_so_in_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut local = FilesView::local(dir.path().to_path_buf(), EditBaselines::default());
    let screen = view_screen(&mut local, "(empty folder)");
    assert!(screen.contains("(empty folder)"), "{screen}");
    assert_eq!(local.meta(), "0 entries", "the header counts none");
    assert!(screen.contains("search"), "the search field stays: {screen}");

    let mut git_view = FilesView::new(dir.path().to_path_buf(), Baseline::default());
    let screen = view_screen(&mut git_view, "(empty folder)");
    assert!(screen.contains("(empty folder)"), "{screen}");
    assert!(
        !screen.contains("no files changed yet"),
        "the retired empty-state line is gone: {screen}"
    );
}

#[test]
fn edit_baselines_can_be_set_before_the_cwd() {
    let dir = non_repo();
    fs::write(dir.path().join("a.txt"), "1\n").expect("write");
    let baselines = EditBaselines::default();
    let mut app = App::new(Theme::default())
        .with_edit_baselines(baselines.clone())
        .with_session_cwd(dir.path().to_path_buf());
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    baselines.record(dir.path(), "a.txt");
    fs::write(dir.path().join("a.txt"), "2\n").expect("write");
    tool(&mut app, "c1", "edit", json!({"path": "a.txt"}), false);
    tool(&mut app, "c1", "edit", json!({}), true);
    rows(&mut app);
    key(&mut app, KeyCode::Char('3'), KeyModifiers::ALT);
    assert!(wait_for(&mut app, &row_text("~", "a.txt")), "{:?}", rows(&mut app));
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
