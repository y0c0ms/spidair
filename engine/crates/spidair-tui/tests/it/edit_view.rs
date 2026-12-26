//! The edit view in the app, whole screens: the pane in the transcript's rect on a changed file (diff mode), the same
//! file after `t` (file mode) and back in the transcript at the scroll it had after `ctrl+alt+e`, `enter` on a row of
//! the Git tab and of the Files tab landing in the pane, the Notes tab's modeline and one item, and `/edit <path>`
//! typed into the prompt.
//!
//! The fixtures are small `git init` repositories in a tempdir: the local user, the commit signature and git's own
//! environment are set, so the calls work anywhere and never reach the live repository. A file only becomes a change of
//! the session once it is written after the app's baseline was captured (`App::with_session_cwd`), as an edit call
//! would. Everything the views read from the disk comes back on their own threads, so a screen is drawn until the row
//! it waits for is there.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use spidair_types::UserMessage;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::app::{App, UiRequest};
use spidair_tui::panel::files::icons::{self, Kind};
use spidair_tui::panel::settings::{GitGraph, PanelSettings};
use spidair_tui::panel::side::files::FilesView;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message};

/// The screen of the small frames.
const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;
/// The screen of the Notes tab.
const WIDE: (u16, u16) = (136, 32);
/// The panel's own ceiling, as the app draws it (`App::draw` passes `panel.max_width_pct`).
const MAX_PCT: u16 = 60;

/// A fixture's git call: the commit signature is off, so a machine with `commit.gpgsign` on still commits, and git's
/// own environment is dropped, so a hook that sets `GIT_DIR` cannot point a test at the live repository.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent folder");
    }
    fs::write(path, body).expect("write file");
}

/// A repository with two files in one commit: `a.txt` (`one`, `two`, `three`) and `plain.txt`. Nothing is modified yet,
/// so the session's baseline (`changes::capture` at `App::with_session_cwd`) is that committed state: a file only
/// becomes a change of the session once [`changed`] runs, after the app was built. `plain.txt` never is one, and it
/// sorts last in the Files tab (folders come first, `.git` included, then the files by name).
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    write(dir.path(), "a.txt", "one\ntwo\nthree\n");
    write(dir.path(), "plain.txt", "a plain file\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

/// The change of the session: `a.txt` becomes `one`, `two changed`, `three`, `four` (+2 -1 against `HEAD`). Written
/// after the app's baseline was captured, as an edit call would.
fn changed(dir: &Path) {
    write(dir, "a.txt", "one\ntwo changed\nthree\nfour\n");
}

/// The settings the tests run with: low motion, so nothing slides, fades or spins under a fixed clock, and a column a
/// shade wider than the default, where the Git tab's hint rows end on whole words (a cut one would be a typo in the
/// snapshots, which `typos` reads). The Git graph is the text lanes: by default it is the picture on a terminal that
/// shows pictures, and the test host may be one (herdr sets `TERM_PROGRAM`).
fn settings() -> PanelSettings {
    PanelSettings {
        width_pct: 34,
        git_graph: GitGraph::Text,
        ..PanelSettings::default()
    }
    .with_low_motion(true)
}

/// A running run, so the side column is drawn from the first frame: the panel only takes its `alt+N` keys while a
/// column is on screen (`App::side_key`).
fn run() -> RunNode {
    RunNode {
        pid: None,
        id: "scout-1".into(),
        parent: None,
        agent: "runner".into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status: RunStatus::Running,
        depth: 0,
        cwd: "/w".into(),
        worktree: None,
        output: "/w/out.md".into(),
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

/// An app on `dir`: the session's folder is the repository, so the Files tab reads its changes, the Git tab its status
/// and the Notes tab `<dir>/.spidair/notes.md`.
fn app_in(dir: &Path) -> App {
    let mut app = App::new(Theme::default())
        .with_panel_settings(settings())
        .with_session_cwd(dir.to_path_buf());
    app.handle_ui(UiRequest::SetRuns(vec![run()]), Instant::now());
    leave_welcome(&mut app);
    // Drawn once, so the side column's rect is known before the first key.
    buffer(&mut app, WIDTH, HEIGHT);
    app
}

fn buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The whole screen of a buffer, trailing blanks trimmed.
fn screen(buf: &Buffer) -> String {
    rows(buf, 0, buf.area.width).join("\n")
}

/// The screen's rows from column `x0` on, trailing blanks trimmed.
fn rows(buf: &Buffer, x0: u16, width: u16) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            let row: String = (x0..width.min(buf.area.width)).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The screen at [`WIDTH`] x [`HEIGHT`].
fn small(app: &mut App) -> Buffer {
    buffer(app, WIDTH, HEIGHT)
}

/// The first column of the side column on a `width`-column screen, as the app drew it.
fn column_x(app: &App, width: u16) -> u16 {
    width - app.side().width(width, MAX_PCT)
}

/// The side column's rows.
fn column(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let buf = buffer(app, width, height);
    let x0 = column_x(app, width);
    rows(&buf, x0, width)
}

/// The screen's rows left of `x1`: the pane's rect and the prompt frame, without the side column beside them.
fn left_of(buf: &Buffer, x1: u16) -> Vec<String> {
    rows(buf, 0, x1)
}

/// A frame with the background jobs drained, until the screen shows `text`: the Files, Git and Notes views and the
/// pane read the disk on threads of their own, so a row can take a frame or two to arrive.
fn wait_for(app: &mut App, width: u16, height: u16, text: &str) -> String {
    wait_for_all(app, width, height, &[text])
}

/// [`wait_for`] for several texts at once: a pane's parts can arrive on different threads (its diff and its reload
/// stamp), so one of them showing does not mean the frame is settled.
fn wait_for_all(app: &mut App, width: u16, height: u16, texts: &[&str]) -> String {
    let mut drawn = String::new();
    for _ in 0..400 {
        app.tick(Instant::now());
        drawn = screen(&buffer(app, width, height));
        if texts.iter().all(|text| drawn.contains(text)) {
            return drawn;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("the screen never showed {texts:?}:\n{drawn}");
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

fn plain(app: &mut App, code: KeyCode) {
    key(app, code, KeyModifiers::NONE);
}

fn alt(app: &mut App, c: char) {
    key(app, KeyCode::Char(c), KeyModifiers::ALT);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        plain(app, KeyCode::Char(c));
    }
}

/// `ctrl+alt+e`, the edit view's toggle.
fn toggle(app: &mut App) {
    key(app, KeyCode::Char('e'), KeyModifiers::CONTROL | KeyModifiers::ALT);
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

/// Shows the Files tab, which scans the session's changed files (`App::after_view_change`): the list the pane reads as
/// "the changed files" and lists in `[`/`]`.
fn files_tab(app: &mut App) {
    alt(app, '3');
    git_answers(app);
}

/// Puts the column on the Git tab, whose frame holds no path and no clock: the snapshots stay the same on every
/// machine. It re-reads its status first, which lands on its own thread: the `CHANGES (n)` group header is drawn only
/// once that read shows the changed file (the `CHANGES ·` label is drawn before it, so it cannot be waited for).
fn git_tab(app: &mut App, width: u16, height: u16) {
    alt(app, '4');
    wait_for(app, width, height, "CHANGES (");
}

/// A finished assistant message of `lines` paragraphs, so the transcript has something to scroll and to replace.
fn transcript(lines: &[&str]) -> UiRequest {
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(lines.join("\n\n"))],
        ..AssistantMessage::default()
    };
    UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }])
}

/// `drawn` with the pane's reload age steadied (`reloaded 2s ago` becomes `reloaded Ns ago`) and the graph's HEAD hash
/// (`● 4f7ef4e` becomes `● 0000000`): the fixture commits when the test runs, so its hash is different on every run, and a
/// snapshot must not depend on how long the machine took to run the `git diff` behind the frame.
/// The fixture's folder as the Git tab shows it: its full path and its name are the temp dir's random ones, so both
/// read `<repo>` in the snapshots. Git prints the top with `/` and the long path (a Windows temp dir is 8.3-shortened
/// in `dir`), and a path wider than its column is cut with `…`: each of those reads `<repo>` too.
fn masked(drawn: &str, dir: &Path) -> String {
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let long = dir.canonicalize().map_or_else(
        |_| dir.display().to_string(),
        |path| path.to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "/"),
    );
    let mut out = drawn
        .replace(&dir.display().to_string(), "<repo>")
        .replace(&long, "<repo>");
    for (at, c) in long.char_indices() {
        out = out.replace(&format!("{}…", &long[..at + c.len_utf8()]), "<repo>");
    }
    out.replace(&name, "<repo>")
}

fn steady(drawn: &str) -> String {
    drawn
        .split('\n')
        .map(|line| steady_commit(&steady_reload(line)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn steady_reload(line: &str) -> String {
    let Some(from) = line.find("reloaded ") else {
        return line.to_owned();
    };
    let Some(at) = line.get(from..).and_then(|rest| rest.find(" ago")) else {
        return line.to_owned();
    };
    let to = from + at + " ago".len();
    format!("{}reloaded Ns ago{}", &line[..from], line.get(to..).unwrap_or_default())
}

/// The graph's first commit row with its seven-digit short hash zeroed; the other rows of the graph have none of these.
fn steady_commit(line: &str) -> String {
    let Some(at) = line.find("● ") else {
        return line.to_owned();
    };
    let from = at + "● ".len();
    match line.get(from..from + 7) {
        Some(hash) if hash.chars().all(|c| c.is_ascii_hexdigit()) => {
            format!("{}● 0000000{}", &line[..at], line.get(from + 7..).unwrap_or_default())
        }
        _ => line.to_owned(),
    }
}

/// The pane's title row: the first row of the main area that leads with a stage badge (` DIFF `, ` MARKED `, ` VIEW ` or
/// ` EDIT `), which is what the pane's title starts with.
fn title_row(pane: &[String]) -> &String {
    pane.iter()
        .find(|row| {
            [" DIFF ", " MARKED ", " VIEW ", " EDIT "]
                .iter()
                .any(|b| row.starts_with(b))
        })
        .unwrap_or_else(|| panic!("the pane's title is drawn:\n{}", pane.join("\n")))
}

/// Whether `row` is the pane's foot: the line count, the position and the stage's keys.
fn is_foot(row: &str) -> bool {
    row.contains(" lines · ") && row.contains('%')
}

/// Where the prompt frame's top border is (the footer's rows are inside the frame).
fn frame_top(drawn: &str) -> usize {
    drawn
        .lines()
        .position(|line| line.starts_with('╭'))
        .expect("the prompt frame is drawn")
}

#[test]
fn diff_mode_shows_the_pane_in_the_transcripts_rect() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    app.handle_ui(transcript(&["the conversation the pane covers"]), Instant::now());
    let before = screen(&small(&mut app));
    assert!(
        before.contains("the conversation the pane covers"),
        "the transcript is drawn before the pane opens:\n{before}"
    );

    files_tab(&mut app);
    git_tab(&mut app, WIDTH, HEIGHT);
    toggle(&mut app);
    let shown = wait_for(&mut app, WIDTH, HEIGHT, "+two changed");
    assert!(
        shown.contains("reloaded "),
        "the title's age is what the snapshot steadies:\n{shown}"
    );
    assert_snapshot!("diff_mode_100x30", steady(&masked(&shown, dir.path())));

    // The changed file, in diff mode, down to the row above the prompt frame: the transcript's rect, not a box.
    let frame = frame_top(&shown);
    assert_diff_frame(&left_of(&small(&mut app), column_x(&app, WIDTH)), frame);
    // The transcript is not drawn under it.
    assert!(
        !shown.contains("the conversation the pane covers"),
        "the pane takes the transcript's place:\n{shown}"
    );
    // The side column is still there, beside the pane.
    assert_git_column(&column(&mut app, WIDTH, HEIGHT), frame);
}

/// What a diff-mode frame of `a.txt` must show: the title row (the path, both chips, the counts of the change), the
/// diff itself and the foot, on the last row of the pane (the one above the prompt frame at `frame`).
fn assert_diff_frame(pane: &[String], frame: usize) {
    let title = title_row(pane);
    assert!(title.starts_with(" DIFF "), "the stage's badge leads: {title:?}");
    assert!(title.contains("a.txt"), "the title row names the file: {title:?}");
    assert!(title.contains("diff") && title.contains("file"), "{title:?}");
    assert!(title.contains("+2 -1"), "the counts of the change: {title:?}");
    let foot = pane.get(frame - 1).cloned().unwrap_or_default();
    assert!(
        is_foot(&foot) && foot.contains("t file"),
        "the pane's foot is the row above the frame, with diff mode's keys: {foot:?}"
    );
    // The removed line and the two added ones under the hunk header.
    assert!(pane.iter().any(|row| row.contains("-two")), "{pane:?}");
    assert!(pane.iter().any(|row| row.contains("+two changed")), "{pane:?}");
    assert!(pane.iter().any(|row| row.contains("+four")), "{pane:?}");
}

/// The Git tab beside the pane: its tab, the changed file's row, and its divider on every row of the pane's height.
fn assert_git_column(side: &[String], frame: usize) {
    assert!(side[0].contains("Git"), "the column keeps its tab: {:?}", side[0]);
    assert!(
        side.iter().any(|row| row.contains("CHANGES (1)")),
        "the changed file is still in the column: {side:?}"
    );
    assert!(
        side.iter()
            .any(|row| row.trim_start_matches(['┃']).trim_start().starts_with("M a.txt")),
        "its row: {side:?}"
    );
    assert!(
        side.get(..frame)
            .is_some_and(|pane| pane.iter().all(|row| row.starts_with('┃'))),
        "the column keeps its divider beside the pane: {side:?}"
    );
}

#[test]
fn t_switches_to_the_file_and_the_toggle_returns_to_the_transcript_at_its_scroll() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    let paragraphs: Vec<String> = (1..=40)
        .map(|n| format!("paragraph {n:02} of the conversation"))
        .collect();
    let lines: Vec<&str> = paragraphs.iter().map(String::as_str).collect();
    app.handle_ui(transcript(&lines), Instant::now());

    files_tab(&mut app);
    git_tab(&mut app, WIDTH, HEIGHT);
    // Scrolled up: the pane must not move the conversation's place.
    // One page only, to the middle: at the top, a toggle that jumped to the top would look the same.
    plain(&mut app, KeyCode::PageUp);
    let before = screen(&small(&mut app));
    assert!(
        !before.contains("paragraph 01 of the conversation") && !before.contains("paragraph 40 of"),
        "the transcript is scrolled to its middle:\n{before}"
    );
    let buffer_before = small(&mut app);

    toggle(&mut app);
    wait_for(&mut app, WIDTH, HEIGHT, "+two changed");
    plain(&mut app, KeyCode::Char('t'));
    let shown = wait_for(&mut app, WIDTH, HEIGHT, "i edit");
    assert_snapshot!("file_mode_100x30", steady(&masked(&shown, dir.path())));

    let pane = left_of(&small(&mut app), column_x(&app, WIDTH));
    let foot = &pane[frame_top(&shown) - 1];
    assert!(foot.contains("t file"), "file mode's keys: {foot:?}");
    assert!(foot.contains("i edit"), "the buffer can be edited: {foot:?}");
    assert!(
        pane.iter().any(|row| row.contains("1 one")),
        "the file's own lines, with the buffer's gutter:\n{shown}"
    );
    assert!(
        !shown.contains("+two changed"),
        "no diff markers in file mode:\n{shown}"
    );
    assert!(
        title_row(&pane).contains("+2 -1"),
        "still the changed file: {:?}",
        title_row(&pane)
    );

    // ctrl+alt+e closes it: the transcript is where it was, at the paragraph it was scrolled to. The main area's tab
    // strip stays (a second view was opened, so it no longer hides) and takes its first row.
    toggle(&mut app);
    // The words of each paragraph row: the scrollbar's cells beside them are the frame's own and move with its height.
    let paragraphs_in = |rows: &[String]| -> Vec<String> {
        rows.iter()
            .filter(|row| row.contains(" of the conversation"))
            .map(|row| {
                row.chars()
                    .filter(|c| c.is_alphanumeric() || *c == ' ')
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    };
    let after_left = left_of(&small(&mut app), column_x(&app, WIDTH));
    let before_left = left_of(&buffer_before, column_x(&app, WIDTH));
    // Row 0 of the main area is the strip now, so the transcript starts one row lower; it is one row shorter too, so
    // the last paragraph that fitted before may have gone. What it shows from the top is what it showed before.
    let after_paragraphs = paragraphs_in(&after_left[1..]);
    let before_paragraphs = paragraphs_in(&before_left);
    assert!(!after_paragraphs.is_empty(), "the transcript is drawn");
    assert_eq!(
        after_paragraphs,
        before_paragraphs[..after_paragraphs.len()],
        "the transcript's scroll survived the pane"
    );
}

#[test]
fn enter_in_the_git_tab_opens_the_file_in_the_pane() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    files_tab(&mut app);
    git_tab(&mut app, WIDTH, HEIGHT);
    let shown = screen(&small(&mut app));
    assert!(shown.contains("M a.txt"), "the changed file's row:\n{shown}");
    // Choosing the tab also hands it the keys (alt+4), so no alt+0 is needed here.
    assert!(app.side().focused(), "the panel takes the keys");
    // The row: the STAGED header, the CHANGES header, then the changed file.
    plain(&mut app, KeyCode::Char('j'));
    plain(&mut app, KeyCode::Char('j'));
    plain(&mut app, KeyCode::Enter);

    // The diff and the reload stamp of the pane come from two replies: wait until both are drawn.
    let shown = wait_for_all(&mut app, WIDTH, HEIGHT, &["~ two changed", "reloaded "]);
    assert_snapshot!("git_tab_enter_100x30", steady(&masked(&shown, dir.path())));

    // Enter opens the file marked (its whole text, the changes in the gutter), not the diff: that is the Git tab's
    // mode, where the changes are read in place.
    let pane = left_of(&small(&mut app), column_x(&app, WIDTH));
    assert!(
        title_row(&pane).starts_with(" MARKED ") && title_row(&pane).contains("a.txt"),
        "the pane's title: {:?}",
        title_row(&pane)
    );
    assert!(
        title_row(&pane).contains("change 1/2"),
        "the first of the two changes is selected: {:?}",
        title_row(&pane)
    );
    assert!(pane.iter().any(|row| row.contains("~ two changed")), "{pane:?}");
    assert!(
        pane.iter().any(|row| row.contains("- two")),
        "the removed line is marked: {pane:?}"
    );
    assert!(
        !pane.iter().any(|row| row.contains("CHANGES")),
        "the pane took the transcript's rect, not the column: {pane:?}"
    );
    assert!(
        shown.contains("CHANGES (1)"),
        "the Git tab stays in the column:\n{shown}"
    );
    assert_eq!(app.side().current_id(), Some("git"), "the tab did not change");
}

#[test]
fn the_git_tab_shows_one_mode_and_one_key_line_in_each() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    files_tab(&mut app);
    git_tab(&mut app, WIDTH, HEIGHT);
    let changes = screen(&small(&mut app));
    assert!(
        changes.contains("CHANGES ·"),
        "the changes mode is labelled:\n{changes}"
    );
    assert!(changes.contains("staged · "), "with the commit box:\n{changes}");
    assert!(!changes.contains("GRAPH all"), "and no graph:\n{changes}");
    assert_eq!(changes.matches("enter open").count(), 1, "one key line:\n{changes}");

    plain(&mut app, KeyCode::Char('g'));
    let graph = screen(&small(&mut app));
    assert!(graph.contains("GRAPH all"), "the graph mode is labelled:\n{graph}");
    assert!(
        !graph.contains("CHANGES ·") && !graph.contains("staged · "),
        "the changes and the commit box are not drawn with the graph:\n{graph}"
    );
    assert_eq!(graph.matches("j k move").count(), 1, "one key line:\n{graph}");

    plain(&mut app, KeyCode::Esc);
    let back = screen(&small(&mut app));
    assert!(back.contains("CHANGES ·"), "esc brings the changes back:\n{back}");
}

/// With the Git tab focused at 100 columns, the panel's foot names the way back to the prompt, then `enter open`: the
/// keys the Git tab answers first are the ones a narrow foot still shows (`g graph` needs a wider panel).
#[test]
fn the_focused_git_foot_names_the_way_back_and_enter_open_at_100_columns() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    files_tab(&mut app);
    git_tab(&mut app, WIDTH, HEIGHT);
    assert!(app.side().focused(), "the panel takes the keys");
    let shown = screen(&small(&mut app));
    let foot = shown.lines().find(|line| line.contains("esc back")).unwrap_or("");
    assert!(
        foot.contains("esc back to prompt") && foot.contains("enter open"),
        "the panel's foot:\n{shown}"
    );
}

#[test]
fn enter_in_the_files_tab_opens_a_plain_file_in_the_pane() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    files_tab(&mut app);
    let shown = wait_for(&mut app, WIDTH, HEIGHT, "plain.txt");
    let marked = format!("~ {} a.txt", icons::glyph(Kind::Plain, IconMode::Unicode));
    assert!(shown.contains(&marked), "the changed file's row:\n{shown}");
    // Choosing the tab also hands it the keys (alt+4), so no alt+0 is needed here.
    assert!(app.side().focused(), "the panel takes the keys");
    // `G`: the last row, which is `plain.txt` (folders first, then the files by name).
    plain(&mut app, KeyCode::Char('G'));
    plain(&mut app, KeyCode::Enter);

    wait_for(&mut app, WIDTH, HEIGHT, "a plain file");
    // The Files tab's bar shows this machine's path, so this frame is the pane's columns only.
    let frame = left_of(&small(&mut app), column_x(&app, WIDTH)).join("\n");
    assert_snapshot!("files_tab_enter_pane_100x30", steady(&frame));

    let pane = left_of(&small(&mut app), column_x(&app, WIDTH));
    assert!(
        title_row(&pane).contains("plain.txt"),
        "the pane's title: {:?}",
        title_row(&pane)
    );
    assert!(
        title_row(&pane).contains("not a changed file"),
        "it is no change of the session: {:?}",
        title_row(&pane)
    );
    assert!(pane.iter().any(|row| row.contains("a plain file")), "{pane:?}");
    // The column stays on Files, on the row it entered from.
    let side = column(&mut app, WIDTH, HEIGHT);
    assert!(side[0].contains("Files"), "the column keeps its tab: {:?}", side[0]);
    assert!(side.iter().any(|row| row.contains("plain.txt")), "{side:?}");
}

#[test]
fn the_notes_tab_shows_its_folder_and_one_note() {
    let dir = repo();
    let notes = dir.path().join(".spidair/notes");
    write(
        dir.path(),
        ".spidair/notes/ship-the-edit-view.md",
        "# ship the edit view\n- [ ] ship the edit view\n",
    );
    let mut app = app_in(dir.path());
    app.handle_ui(transcript(&["the conversation beside the notes"]), Instant::now());
    let (width, height) = WIDE;
    alt(&mut app, '5');
    let shown = wait_for(&mut app, width, height, "ship the edit view");

    let side = column(&mut app, width, height);
    assert!(side[0].contains("Notes"), "the Notes tab is current: {:?}", side[0]);
    assert!(
        side.iter().any(|row| row.contains("ship the edit view")),
        "the note's title is in the list: {side:?}"
    );
    // The modeline is the notes folder's absolute path (under the home directory it is shown with `~`), cut to the
    // column with an ellipsis when it does not fit: the agent can be pointed at the folder itself.
    let absolute = notes.display().to_string();
    // The column's header, its rule, then the modeline.
    let shown_path = side[2]
        .trim_start_matches(['┃'])
        .trim()
        .trim_end_matches('…')
        .to_owned();
    let tilde = std::env::var_os("HOME").and_then(|home| {
        notes
            .strip_prefix(&home)
            .ok()
            .map(|rest| format!("~/{}", rest.display()))
    });
    assert!(
        absolute.starts_with(&shown_path) || tilde.is_some_and(|path| path.starts_with(&shown_path)),
        "the modeline shows the folder: {shown_path:?} of {absolute:?}"
    );
    assert!(shown_path.len() > 1, "the modeline is not empty: {side:?}");
    assert!(
        shown.contains("the conversation beside the notes"),
        "the transcript is beside it"
    );
    // That path is this machine's temp folder: the snapshot shows it redacted (the assertion above is the path itself),
    // with the ellipsis of a cut path dropped too, so the frame is the same where the path fits.
    let redacted = shown
        .replace(&format!("{shown_path}…"), "<the notes file>")
        .replace(&shown_path, "<the notes file>");
    assert_ne!(redacted, shown, "the modeline was in the snapshot");
    assert_snapshot!("notes_tab_136x32", redacted);
}

#[test]
fn slash_edit_opens_the_path_it_names() {
    let dir = repo();
    let mut app = app_in(dir.path());
    changed(dir.path());
    files_tab(&mut app);
    // Selecting a tab hands it the keys, so the slash command needs them back first (Esc), which is also how the
    // operator types a message after visiting a tab.
    plain(&mut app, KeyCode::Esc);
    type_text(&mut app, "/edit a.txt");
    plain(&mut app, KeyCode::Enter);
    let shown = wait_for(&mut app, WIDTH, HEIGHT, "+two changed");

    let pane = left_of(&small(&mut app), column_x(&app, WIDTH));
    assert!(
        title_row(&pane).contains("a.txt"),
        "the pane's title: {:?}",
        title_row(&pane)
    );
    assert!(
        title_row(&pane).contains("+2 -1"),
        "the counts of the change: {:?}",
        title_row(&pane)
    );
    assert!(pane.iter().any(|row| row.contains("-two")), "{pane:?}");
    assert!(pane.iter().any(|row| row.contains("+four")), "{pane:?}");
    assert!(!shown.contains("/edit a.txt"), "the command left the prompt:\n{shown}");
}

/// A left click at `(x, y)` on a `width` x `HEIGHT` screen, a frame drawn between the press and the release: the app's
/// own loop draws between two mouse events, so the hit rectangles the release sees are the expanded panel's.
fn click_at(app: &mut App, x: u16, y: u16, width: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
        buffer(app, width, HEIGHT);
    }
}

#[test]
fn the_pane_stays_out_of_the_side_column_at_100_and_80_columns() {
    for width in [100u16, 80] {
        let dir = repo();
        let mut app = app_in(dir.path());
        changed(dir.path());
        app.handle_ui(transcript(&["the conversation the pane covers"]), Instant::now());
        files_tab(&mut app);
        let shown = wait_for(&mut app, width, HEIGHT, "a.txt");
        let side_x = column_x(&app, width);
        let row = u16::try_from(
            shown
                .lines()
                .position(|line| line.contains("a.txt"))
                .expect("the changed file's row"),
        )
        .expect("a row on screen");
        // The click the operator made: the Files row, twice (select, then open).
        click_at(&mut app, side_x + 3, row, width);
        click_at(&mut app, side_x + 3, row, width);
        let shown = wait_for(&mut app, width, HEIGHT, "reloaded ");

        let buf = buffer(&mut app, width, HEIGHT);
        let pane = left_of(&buf, side_x);
        // The reload age is the pane's only right-aligned text: it sits at the pane's right edge, so it is on screen
        // only when that edge is the side column's left edge (a pane at the body's width would draw it under the
        // column, out of sight).
        let title_at = title_row(&pane)
            .find("reloaded ")
            .unwrap_or_else(|| panic!("the pane's title status is left of the column at {width}:\n{shown}"));
        assert!(
            u16::try_from(title_at).unwrap_or(0) + 9 <= side_x,
            "the status ends before the column at {width}: {:?}",
            title_row(&pane)
        );
        assert!(
            title_row(&pane).contains("a.txt"),
            "the title is the pane's own: {:?}",
            title_row(&pane)
        );
        // The foot, on the row above the prompt frame, is the pane's too.
        let frame = frame_top(&shown);
        assert!(
            is_foot(&pane[frame - 1]),
            "the pane's foot is left of the column at {width}: {:?}",
            pane[frame - 1]
        );
        // Every row from the title down to the foot has the column's divider where the column starts: no pane cell is
        // drawn at or right of it.
        for y in 0..u16::try_from(frame).unwrap_or(u16::MAX) {
            assert_eq!(
                buf[(side_x, y)].symbol(),
                "┃",
                "row {y} at {width}: the column's divider, not the pane"
            );
        }
        // The column keeps its own tab beside the pane.
        let side = column(&mut app, width, HEIGHT);
        assert!(side[0].contains("Files"), "the column keeps its tab: {:?}", side[0]);
        assert!(
            !shown.contains("the conversation the pane covers"),
            "the pane took the transcript's place:\n{shown}"
        );
    }
}

/// The Notes tab's one note, on disk: its title line, an unchecked item (the list's hint) and a body line only the
/// pane shows.
const NOTE_TITLE: &str = "the side keys";
const NOTE_BODY: &str = "a body line only the pane draws";

fn one_note(dir: &Path) {
    write(
        dir,
        ".spidair/notes/the-side-keys.md",
        &format!("# {NOTE_TITLE}\n- [ ] a note to open\n{NOTE_BODY}\n"),
    );
}

/// A note in the pane: its title on the pane's title row and its markdown in the body. The argument is the frame left
/// of the column (the pane's own cells); the side column keeps the Notes tab.
fn the_note_is_open(app: &mut App, width: u16, height: u16) {
    wait_for(app, width, height, NOTE_BODY);
    let pane = left_of(&buffer(app, width, height), column_x(app, width));
    assert!(
        title_row(&pane).contains(NOTE_TITLE),
        "the pane's title is the note's: {:?}",
        title_row(&pane)
    );
    assert!(
        pane.iter().any(|row| row.contains("- [ ] a note to open")),
        "the note's markdown is the pane: {pane:?}"
    );
    let side = column(app, width, height);
    assert!(side[0].contains("Notes"), "the column stays on Notes: {:?}", side[0]);
}

/// The pane opens on the session's changed file, in File mode and editing, with one character typed into the buffer:
/// unsaved edits the next open would throw away.
fn dirty_pane(app: &mut App, dir: &Path, width: u16, height: u16) {
    changed(dir);
    toggle(app);
    wait_for(app, width, height, "+two changed");
    plain(app, KeyCode::Char('t'));
    plain(app, KeyCode::Char('i'));
    type_text(app, "x");
    let pane = left_of(&buffer(app, width, height), column_x(app, width));
    assert!(
        title_row(&pane).contains("a.txt"),
        "the pane is the file: {:?}",
        title_row(&pane)
    );
    assert!(pane.iter().any(|row| row.contains("xone")), "the edit landed: {pane:?}");
}

#[test]
fn enter_on_a_note_switches_the_pane_from_the_file_it_shows() {
    let dir = repo();
    one_note(dir.path());
    let mut app = app_in(dir.path());
    changed(dir.path());
    toggle(&mut app);
    wait_for(&mut app, WIDTH, HEIGHT, "+two changed");
    // The pane shows a.txt; the Notes tab has the keys (alt+5 hands them over), and `enter` is the note's.
    alt(&mut app, '5');
    wait_for(&mut app, WIDE.0, WIDE.1, "a note to open");
    plain(&mut app, KeyCode::Enter);
    the_note_is_open(&mut app, WIDE.0, WIDE.1);
}

#[test]
fn enter_on_a_note_with_the_pane_closed_still_opens_it() {
    let dir = repo();
    one_note(dir.path());
    let mut app = app_in(dir.path());
    alt(&mut app, '5');
    wait_for(&mut app, WIDE.0, WIDE.1, "a note to open");
    plain(&mut app, KeyCode::Enter);
    the_note_is_open(&mut app, WIDE.0, WIDE.1);
}

#[test]
fn enter_on_a_note_with_unsaved_edits_asks_before_discarding_them() {
    let dir = repo();
    one_note(dir.path());
    let mut app = app_in(dir.path());
    dirty_pane(&mut app, dir.path(), WIDTH, HEIGHT);
    alt(&mut app, '5');
    wait_for(&mut app, WIDE.0, WIDE.1, "a note to open");

    plain(&mut app, KeyCode::Enter);
    let asked = wait_for(
        &mut app,
        WIDE.0,
        WIDE.1,
        "Discard the changes to a.txt and open the side keys?",
    );
    assert!(asked.contains("Yes"), "the confirm dialog:\n{asked}");
    // `n`: the buffer stays, untouched, and the pane is still the file.
    plain(&mut app, KeyCode::Char('n'));
    let after = screen(&buffer(&mut app, WIDTH, HEIGHT));
    let pane = left_of(&buffer(&mut app, WIDTH, HEIGHT), column_x(&app, WIDTH));
    assert!(
        title_row(&pane).contains("a.txt"),
        "still the file: {:?}",
        title_row(&pane)
    );
    assert!(
        after.contains("xone"),
        "the unsaved edit is still in the buffer:\n{after}"
    );
    assert!(!after.contains(NOTE_BODY), "the note did not open:\n{after}");

    // `y` the next time: the note opens, and the file is gone.
    plain(&mut app, KeyCode::Enter);
    wait_for(
        &mut app,
        WIDE.0,
        WIDE.1,
        "Discard the changes to a.txt and open the side keys?",
    );
    plain(&mut app, KeyCode::Char('y'));
    the_note_is_open(&mut app, WIDE.0, WIDE.1);
}

/// The end column (exclusive) of the first `needle` on `row`: where it starts plus how many cells it takes.
fn end_of(row: &str, needle: &str) -> u16 {
    let cells: Vec<String> = row.chars().map(|c| c.to_string()).collect();
    let n = needle.chars().count();
    let at = (0..cells.len())
        .find(|&i| cells.get(i..i + n).is_some_and(|c| c.concat() == needle))
        .unwrap_or_else(|| panic!("{needle:?} is on the row: {row:?}"));
    u16::try_from(at + n).expect("a column")
}

/// Changes the side width from the divider: a press, a drag and a release, a frame between them as the loop draws.
fn drag_divider(app: &mut App, cols: i16) {
    let from = column_x(app, WIDTH);
    let to = u16::try_from(i32::from(from) - i32::from(cols)).expect("a column on the screen");
    for (kind, x) in [
        (MouseEventKind::Down(MouseButton::Left), from),
        (MouseEventKind::Drag(MouseButton::Left), to),
        (MouseEventKind::Up(MouseButton::Left), to),
    ] {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind,
                column: x,
                row: 7,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
        buffer(app, WIDTH, HEIGHT);
    }
}

#[test]
fn the_pane_re_derives_its_rect_when_the_side_width_changes() {
    for (route, wider) in [("keys", true), ("drag", true), ("keys", false), ("drag", false)] {
        let dir = repo();
        let mut app = app_in(dir.path());
        changed(dir.path());
        files_tab(&mut app);
        plain(&mut app, KeyCode::Esc);
        type_text(&mut app, "/edit a.txt");
        plain(&mut app, KeyCode::Enter);
        let shown = wait_for(&mut app, WIDTH, HEIGHT, "reloaded ");
        let side_before = column_x(&app, WIDTH);
        let pane = left_of(&buffer(&mut app, WIDTH, HEIGHT), side_before);
        // The reload age is the pane's only right-aligned text: it ends exactly on the pane's right edge, which is the
        // column's left edge. A pane that kept the width it had puts it further right, out of sight under the column.
        assert_eq!(
            end_of(title_row(&pane), "ago"),
            side_before,
            "{route} wider {wider}: the status ends on the pane's right edge before the resize:\n{shown}"
        );
        match (route, wider) {
            ("keys", true) => {
                alt(&mut app, '>');
                alt(&mut app, '>');
            }
            ("keys", false) => alt(&mut app, '<'),
            ("drag", true) => drag_divider(&mut app, 12),
            _ => drag_divider(&mut app, -6),
        }
        let shown = wait_for(&mut app, WIDTH, HEIGHT, "reloaded ");
        let side_after = column_x(&app, WIDTH);
        assert!(
            if wider {
                side_after < side_before
            } else {
                side_after > side_before
            },
            "{route} wider {wider}: the column moved ({side_before} -> {side_after})"
        );
        let buf = buffer(&mut app, WIDTH, HEIGHT);
        let pane = left_of(&buf, side_after);
        assert_eq!(
            end_of(title_row(&pane), "ago"),
            side_after,
            "{route} wider {wider}: the status followed the pane's right edge:\n{shown}"
        );
        // The foot is the pane's too, and every row of the pane stops at the column: no cell of it lands at or right
        // of the column's left edge.
        let frame = frame_top(&shown);
        // The row above the frame is the pane's foot, unless a notice (the drag's own `Side panel 40%`) took the rows
        // above it: a notice is drawn full width, and the pane's foot sits under it.
        let rows: Vec<&str> = shown.lines().collect();
        let mut foot = frame.saturating_sub(1);
        while foot > 0 && rows.get(foot).is_some_and(|r| r.contains("Side panel")) {
            foot = foot.saturating_sub(1);
        }
        assert!(
            is_foot(&pane[foot]),
            "{route} wider {wider}: the pane's foot is left of the column: {:?}",
            pane[foot]
        );
        assert!(
            u16::try_from(pane[foot].chars().count()).unwrap_or(0) <= side_after,
            "{route} wider {wider}: the foot ends before the column"
        );
        for y in 0..u16::try_from(frame).unwrap_or(u16::MAX) {
            // A notice (the drag's own `Side panel 40%`) is a full-width row: it covers the divider for one frame.
            if shown
                .lines()
                .nth(usize::from(y))
                .unwrap_or_default()
                .contains("Side panel")
            {
                continue;
            }
            assert_eq!(
                buf[(side_after, y)].symbol(),
                "┃",
                "{route} wider {wider}: row {y} at the divider, not the pane"
            );
        }
    }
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
