//! The Files tab's tests: the tree, the marks, the history and the bars' buttons, driven through the view's own keys and
//! clicks, with the folder reads done here instead of on their threads so every assertion is deterministic.

use std::fs;
use std::time::{Duration, SystemTime};

use crossterm::event::{KeyCode, KeyModifiers};

use super::*;
use crate::panel::changes::ChangeKind;
use crate::panel::files::bars::{Target, fit};
use crate::panel::files::icons;
use crate::panel::files::render::{Edit, fit_left, sanitize};
use crate::settings::SaveKey;
use crate::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

/// A temp folder with `files` (path, content) written under it; the folders are made as needed.
fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (path, content) in files {
        let p = dir.path().join(path);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(p, content).expect("write");
    }
    dir
}

fn ch(path: &str, kind: ChangeKind, added: Option<u32>, removed: Option<u32>) -> Change {
    Change {
        path: path.into(),
        kind,
        added,
        removed,
    }
}

/// A view on `dir` whose folder is read here, not on a thread, with no home folder, the filesystem root `/` only and no
/// drive probe, so the roots row is the same on every machine.
fn view_at(dir: &Path, changes: Vec<Change>) -> FilesView {
    // A local view: its change paths are relative to the session folder itself, so the fixture means the same
    // thing whatever repository the temp folder happens to sit in.
    let mut view = FilesView::local(dir.to_path_buf(), EditBaselines::default());
    view.set_icon_mode(IconMode::Nerd);
    view.home = None;
    view.filesystem = vec![PathBuf::from("/")];
    view.drives = None;
    view.folders = folders::Folders::instant(|path| Some(path.is_dir()));
    view.rebuild_roots();
    view.set_changes(changes);
    read_here(&mut view);
    view
}

/// Points the view at a fixed folder for a snapshot, and drops any folder read still in flight: a temp path changes
/// every run, and a late listing would put it back.
fn freeze(view: &mut FilesView, shown: &str) {
    view.list_gen = view.new_ticket();
    view.dir = PathBuf::from(shown);
}

/// Applies a folder read synchronously (the walk the view would have done on its thread). The generation is bumped
/// too, so the read the view started itself is stale and cannot replace what the test set up.
fn read_here(view: &mut FilesView) {
    let dir = view.dir.clone();
    let open = view.open.clone();
    let listing = walk::read(&dir, view.listing.sort_mode(), dir.parent().is_some(), &open).expect("read");
    view.apply_listing(dir, listing, None);
    view.list_gen = view.new_ticket();
}

/// Ticks `view` until the folder read it started itself has landed.
fn loaded(view: &mut FilesView) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while SideView::loading(view) {
        assert!(Instant::now() < deadline, "the folder was read in time");
        std::thread::sleep(Duration::from_millis(5));
        view.tick(Instant::now(), true);
    }
}

/// Gives the view the paths of `dir`, its project, read here, so the search never waits for its threads.
fn indexed(view: &mut FilesView, dir: &Path) {
    view.root = dir.to_path_buf();
    view.index = index::build(dir);
}

fn render(view: &mut FilesView, w: u16, h: u16) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
    buf
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn screen(buf: &Buffer) -> String {
    (0..buf.area.height).map(|y| row(buf, y)).collect::<Vec<_>>().join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn typed(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn press_at(view: &mut FilesView, column: u16, row: u16) -> bool {
    view.on_mouse(
        mouse(MouseEventKind::Down(MouseButton::Left), column, row),
        Rect::new(0, 0, 60, 16),
        Wheel::default(),
    )
}

/// The column the bars drew the first button of `target` at (the roots row, the breadcrumb or the act row).
fn root_x(view: &FilesView, target: Target) -> u16 {
    view.bars
        .roots
        .iter()
        .find(|(_, _, t)| *t == target)
        .map(|(from, _, _)| *from)
        .expect("the button is drawn")
}

#[test]
fn an_index_that_lands_while_the_view_is_not_drawn_is_taken_by_a_tick() {
    // The walk sends nothing that wakes the app: the view's tick takes the index and reports it, so the screen is drawn
    // (and the search stops saying "searching…").
    let dir = tree(&[("a.txt", "a")]);
    let mut view = FilesView::local(dir.path().to_path_buf(), EditBaselines::default());
    let until = Instant::now() + Duration::from_secs(10);
    while SideView::loading(&view) && Instant::now() < until {
        view.tick(Instant::now(), true);
        std::thread::sleep(Duration::from_millis(5));
    }
    view.focus_search();
    assert!(view.walk.is_some(), "the search starts the walk");
    assert!(
        view.next_deadline(Instant::now(), false).is_some(),
        "an index in flight asks for a tick, even on a hidden view"
    );
    let mut changed = false;
    while view.walk.is_some() && Instant::now() < until {
        changed |= view.tick(Instant::now(), true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(view.walk.is_none(), "the index landed without a render");
    assert!(changed, "the tick reported the index, so the screen is drawn again");
    assert!(view.index.entries.iter().any(|e| e.rel == "a.txt"));
    assert_eq!(
        view.next_deadline(Instant::now(), true),
        None,
        "nothing in flight, no tick"
    );
}

/// The app sleeps until the deadline the view gives and draws when its tick says so: with neither, the results of a
/// contents search stayed on "searching the project… 0 matches" until the next key.
#[test]
fn contents_results_are_asked_for_and_drawn_without_a_key() {
    let dir = tree(&[("a.txt", "needle"), ("b/c.txt", "one\nneedle")]);
    let mut view = view_at(dir.path(), vec![]);
    view.query = Edit::new("needle");
    view.set_mode(Mode::Contents);
    let start = Instant::now();
    let mut drawn = 0;
    while let Some(due) = view.next_deadline(Instant::now(), true) {
        assert!(
            due <= Instant::now() + LOADING_POLL,
            "a search in flight is looked at soon"
        );
        assert!(start.elapsed() < Duration::from_secs(10), "the search never ended");
        std::thread::sleep(Duration::from_millis(5));
        if view.tick(Instant::now(), true) {
            drawn = view.hits.len();
        }
    }
    assert_eq!(drawn, 2, "the last tick that asked for a draw had both matches");
    assert!(
        !view.tick(Instant::now(), true),
        "a search that ended draws nothing more"
    );
}

#[test]
fn a_listing_that_lands_while_the_view_is_not_drawn_ends_the_loading_state() {
    // The collapsed rail draws no view: the shimmer under the Files icon must stop on a tick, not on a click.
    let dir = tree(&[("a.txt", "a")]);
    let mut view = FilesView::local(dir.path().to_path_buf(), EditBaselines::default());
    // The folders answer at once, so the root bar's questions cannot still be out when "nothing in flight" is asserted.
    view.folders = folders::Folders::instant(|path| Some(path.is_dir()));
    view.rebuild_roots();
    assert!(SideView::loading(&view), "the first read is in flight");
    assert!(
        view.next_deadline(Instant::now(), true).is_some(),
        "a read in flight asks for a tick"
    );
    let until = Instant::now() + Duration::from_secs(10);
    let mut changed = false;
    while SideView::loading(&view) && Instant::now() < until {
        changed |= view.tick(Instant::now(), true);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!SideView::loading(&view), "the listing landed without a render");
    assert!(changed, "the tick reported the change, so the rail is drawn again");
    assert_eq!(
        view.next_deadline(Instant::now(), true),
        None,
        "nothing in flight, no tick"
    );
}

#[test]
fn identity_meta_and_badge() {
    let d = tree(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let mut v = view_at(d.path(), vec![ch("a.txt", ChangeKind::Modified, Some(2), Some(1))]);
    assert_eq!(v.id(), "files");
    assert_eq!(v.title(), "Files");
    assert_eq!(v.icon(), ViewIcon::Files);
    assert_eq!(v.badge(), Badge::Dot, "a dot the panel shows only while unseen");
    assert_eq!(v.count(), 1, "the changed files, which the app counts");
    assert_eq!(v.meta(), "2 entries");
    assert!(v.is_local(), "the fixture marks edit and write calls, not git");
    assert!(!FilesView::new(d.path().to_path_buf(), Baseline::default()).is_local());
    assert_eq!(v.changes().len(), 1);
    assert!(!v.modal(), "no field, so the panel's keys are the panel's");
    assert_eq!(v.take_request(), None);
}

#[test]
fn the_kept_hooks_keep_their_meaning() {
    let d = tree(&[("a.txt", "a\n")]);
    let mut v = view_at(d.path(), vec![ch("a.txt", ChangeKind::Modified, Some(1), Some(0))]);
    v.tool_started("c1", "edit", &serde_json::json!({"path": "a.txt"}));
    assert_eq!(v.take_edited_path("c1"), Some(PathBuf::from("a.txt")));
    assert_eq!(v.take_edited_path("c1"), None, "taken once");
    v.tool_started("c2", "bash", &serde_json::json!({"path": "a.txt"}));
    assert_eq!(v.take_edited_path("c2"), None, "only edit and write are kept");
    // The file changes after the edit call recorded it: the recorded baselines would list it as modified.
    fs::write(d.path().join("a.txt"), "b\n").expect("write");
    v.set_baselines(EditBaselines::default());
    // A local view rescans the files edit and write calls changed, and says whether the list moved.
    v.files_written();
    assert!(v.take_moved(), "the list lost its row");
    assert!(!v.take_moved(), "said once");
    assert_eq!(v.count(), 0);
    v.files_written();
    v.refresh();
    assert!(!v.take_moved());
    assert_eq!(v.dir(), d.path(), "and the folder stays");
    // A git view outside a repository fails the scan, and keeps its list through the failure.
    let mut missing = FilesView::new(PathBuf::from("/nonexistent/spidair-files-w2"), Baseline::default());
    missing.set_changes(vec![ch("a.txt", ChangeKind::Modified, Some(1), Some(0))]);
    missing.refresh();
    scanned(&mut missing);
    assert!(!missing.take_moved());
    assert_eq!(missing.count(), 1, "a failed scan keeps the list");
}

/// Ticks `view` until its git threads have answered.
fn scanned(view: &mut FilesView) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while view.is_scanning() {
        assert!(Instant::now() < deadline, "git answered in time");
        std::thread::sleep(Duration::from_millis(5));
        view.tick(Instant::now(), true);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

/// The start and the scans ask git on a thread: the view answers its caller at once and lists the folder meanwhile, a scan
/// asked for before the start's answer or during another scan is not lost, and what was changed before the start is no change
/// of the session.
#[test]
fn git_is_asked_on_a_thread_and_no_scan_is_lost() {
    let d = tree(&[("before.txt", "1\n"), ("clean.txt", "1\n"), ("later.txt", "1\n")]);
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["add", "."]);
    git(d.path(), &["commit", "-qm", "all"]);
    fs::write(d.path().join("before.txt"), "2\n").unwrap();
    let mut v = FilesView::starting(d.path().to_path_buf(), EditBaselines::default());
    assert!(matches!(v.source, Source::Starting(..)), "it does not wait for git");
    assert!(v.next_deadline(Instant::now(), false).is_some(), "it asks to be ticked");
    scanned(&mut v);
    assert!(!v.is_local());
    fs::write(d.path().join("clean.txt"), "2\n").unwrap();
    v.files_written();
    assert_eq!(v.count(), 0, "the scan runs on its thread");
    // That scan's answer is held back, so it has looked at the folder before the second file is written.
    let first = v
        .scans
        .rx
        .recv_timeout(Duration::from_secs(20))
        .expect("git answered in time");
    assert_eq!(first.as_ref().map(Vec::len), Ok(1), "it saw the first file only");
    // A second file while the view still waits for that scan: one of its own follows.
    fs::write(d.path().join("later.txt"), "2\n").unwrap();
    v.files_written();
    v.scans.tx.send(first).expect("the view holds the receiver");
    scanned(&mut v);
    assert!(v.take_moved());
    let names: Vec<&str> = v.changes().iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        names,
        ["clean.txt", "later.txt"],
        "not the file changed before the start"
    );
}

#[test]
fn a_start_outside_a_repository_marks_the_edit_calls() {
    let d = tree(&[("a.txt", "a\n")]);
    let mut v = FilesView::starting(d.path().to_path_buf(), EditBaselines::default());
    // Asked for before git has answered.
    v.tool_started("c1", "edit", &serde_json::json!({"path": "a.txt"}));
    fs::write(d.path().join("a.txt"), "b\n").unwrap();
    v.files_written();
    scanned(&mut v);
    assert!(v.is_local());
    assert!(v.take_moved());
    assert_eq!(v.count(), 1);
}

#[test]
fn marks_follow_the_change_list_and_a_folder_holding_one_shows_a_dim_mark() {
    let d = tree(&[
        ("src/a.rs", "fn a() {}\n"),
        ("README.md", "r\n"),
        ("keep.txt", "k\n"),
        ("img.png", ""),
    ]);
    let mut v = view_at(
        d.path(),
        vec![
            ch("src/a.rs", ChangeKind::Modified, Some(12), Some(3)),
            ch("README.md", ChangeKind::Added, Some(10), Some(0)),
            ch("gone.rs", ChangeKind::Deleted, Some(0), Some(41)),
        ],
    );
    let folder = icons::folder_glyph(IconMode::Nerd, false);
    let chevron = icons::chevron(false, IconMode::Nerd);
    // The list starts on row 5: the roots, the breadcrumb, the search field, the filters and the rule come first.
    let buf = render(&mut v, 44, 14);
    assert_eq!(row(&buf, 5), "  ..");
    assert!(
        row(&buf, 6).starts_with(&format!("{chevron} {folder} src")),
        "{:?}",
        row(&buf, 6)
    );
    assert!(
        row(&buf, 6).ends_with('●'),
        "a folder holding a change: {:?}",
        row(&buf, 6)
    );
    assert_eq!(
        row(&buf, 7),
        format!("  {} img.png", icons::glyph(icons::Kind::Image, IconMode::Nerd)),
        "an unchanged file has no mark and no git letter"
    );
    let readme = row(&buf, 9);
    assert!(
        readme.starts_with(&format!(
            "+ {} README.md",
            icons::glyph(icons::Kind::Markdown, IconMode::Nerd)
        )),
        "{readme:?}"
    );
    assert!(readme.ends_with('A'), "{readme:?}");
    // Inside the folder, the changed file keeps its name and its modified letter.
    v.go(d.path().join("src"));
    read_here(&mut v);
    let buf = render(&mut v, 44, 14);
    let changed = row(&buf, 6);
    assert!(
        changed.starts_with(&format!("~ {} a.rs", icons::glyph(icons::Kind::Rust, IconMode::Nerd))),
        "{changed:?}"
    );
    assert!(changed.ends_with('M'), "{changed:?}");
    // A change outside the shown folder marks nothing.
    v.go(d.path());
    read_here(&mut v);
    v.set_changes(vec![ch("keep.txt", ChangeKind::Untracked, None, None)]);
    let buf = render(&mut v, 44, 14);
    let keep = row(&buf, 8);
    assert!(
        keep.starts_with(&format!(
            "+ {} keep.txt",
            icons::glyph(icons::Kind::Plain, IconMode::Nerd)
        )),
        "a new file wears the status line's + mark: {keep:?}"
    );
    assert!(keep.ends_with('U'), "untracked files carry the U letter: {keep:?}");
}

/// A visit starts on the first real entry, not on `..`, and `..` is not an entry: the header and the footer range
/// count the same 60 files.
#[test]
fn the_visit_starts_on_the_first_entry_and_the_count_leaves_up_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..60 {
        fs::write(dir.path().join(format!("f{i:02}.txt")), "").expect("write");
    }
    let mut v = view_at(dir.path(), vec![]);
    assert_eq!(v.selected, 1, "row 0 is `..`; the cursor starts on f00");
    assert!(matches!(v.pick(), Some(Pick::File(_))), "enter opens the first entry");
    assert_eq!(v.meta(), "60 entries");
    let buf = render(&mut v, 44, 16);
    let text = screen(&buf);
    assert!(
        text.contains("1–") && text.contains("/ 60") && !text.contains("/ 61"),
        "{text}"
    );
}

#[test]
fn ctrl_l_types_a_path_in_the_breadcrumb_and_a_missing_one_keeps_the_field() {
    let d = tree(&[("one/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let ctrl_l = KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL);
    assert!(v.on_key(ctrl_l));
    assert_eq!(v.focus, Focus::Path);
    assert!(v.modal(), "the path field keeps every key");
    let buf = render(&mut v, 44, 8);
    assert!(
        row(&buf, 1).contains('[') && row(&buf, 1).contains(']'),
        "framed: {:?}",
        row(&buf, 1)
    );
    v.edit = Edit::new("nope");
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(v.focus, Focus::Path, "the field stays open");
    assert_eq!(v.error.as_deref(), Some("no such path: nope"));
    assert_eq!(v.dir, d.path(), "and the folder does not move");
    let buf = render(&mut v, 44, 8);
    assert!(screen(&buf).contains("no such path: nope"), "{}", screen(&buf));
    assert!(v.on_key(key(KeyCode::Esc)), "esc cancels");
    assert_eq!(v.focus, Focus::None);
    assert_eq!(v.error, None);
}

#[test]
fn the_path_field_goes_to_a_relative_home_and_session_path() {
    let d = tree(&[("one/a.txt", ""), ("two/b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new("two");
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(v.focus, Focus::None);
    assert_eq!(
        v.dir,
        d.path().join("two"),
        "a relative path is relative to the session"
    );
    assert!(v.on_key(typed('.')));
    assert_eq!(v.dir, d.path(), "`.` is the session folder");
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new("~");
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(v.dir, home_dir().expect("a home folder"), "`~` is the home folder");
    assert!(v.on_key(typed('\\')));
    assert_eq!(v.dir.parent(), None, "`\\` is the root");
}

/// `Tab`, and what it completes to once the folder has answered: on a busy machine that takes more than the glance a key
/// waits.
fn press_tab(v: &mut FilesView) {
    v.on_key(key(KeyCode::Tab));
    let deadline = Instant::now() + Duration::from_secs(20);
    while v.tab_waits.is_some() {
        assert!(Instant::now() < deadline, "the folder answered in time");
        std::thread::sleep(Duration::from_millis(5));
        v.tick(Instant::now(), true);
    }
}

/// A view with nothing in flight: its folders answer at once, and no read, scan or search is left running, so only what a
/// test sets puts a deadline or a change there.
fn quiet_view(dir: &Path) -> FilesView {
    let mut v = view_at(dir, vec![]);
    v.folders = folders::Folders::instant(|_| Some(true));
    v.drives = None;
    v.walk = None;
    v.refresh = None;
    v.tab_waits = None;
    v.live = None;
    v.scans.running = false;
    v.scans.again = false;
    v
}

/// A folder that answers only after a minute; a test that only needs it to have asked does not wait for it.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a stand-in for the disk has the Option of Folders::asking"
)]
fn answer_after_a_long_time(path: &Path) -> Option<bool> {
    std::thread::sleep(Duration::from_secs(60));
    Some(path.is_dir())
}

/// A folder that answers after 2 s, as one on a network drive or a busy disk does: long enough that the test can
/// change the field or hand it another answer first, however busy the machine is.
#[expect(
    clippy::unnecessary_wraps,
    reason = "a stand-in for the disk has the Option of Folders::asking"
)]
fn answer_after_2_s(path: &Path) -> Option<bool> {
    std::thread::sleep(Duration::from_secs(2));
    Some(path.is_dir())
}

/// A view whose folders answer through `look`.
fn slow_folders(dir: &Path, look: fn(&Path) -> Option<bool>) -> FilesView {
    let mut v = view_at(dir, vec![]);
    v.folders = folders::Folders::asking(look);
    v
}

/// Types `text` in the path field and presses `Tab`, leaving the completion waiting for the folder.
fn tab_waiting(v: &mut FilesView, text: String) {
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(text);
    v.on_key(key(KeyCode::Tab));
    assert!(v.tab_waits.is_some(), "the folder has not answered yet");
}

/// Ticks until every folder asked has answered.
fn folders_answer(v: &mut FilesView) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while v.folders.waits() {
        assert!(Instant::now() < deadline, "the folder answered in time");
        std::thread::sleep(Duration::from_millis(5));
        v.tick(Instant::now(), true);
    }
}

/// The folder a waiting Tab asked is the only answer that may complete it: another folder that answers first is taken,
/// and the Tab still waits for its own folder, then completes when that one answers.
#[test]
fn a_waiting_tab_completes_only_when_the_folder_it_asked_answers() {
    let d = tree(&[("alpha.txt", ""), ("other/x.txt", "")]);
    let root = d.path().display().to_string();
    let mut v = slow_folders(d.path(), answer_after_2_s);
    tab_waiting(&mut v, format!("{root}/al"));
    let other = d.path().join("other");
    v.folders.arrives(&other, Some(true));
    v.tick(Instant::now(), true);
    assert_eq!(
        v.edit.text,
        format!("{root}/al"),
        "another folder's answer changed nothing"
    );
    assert!(v.tab_waits.is_some(), "the Tab still waits for the folder it asked");
    folders_answer(&mut v);
    assert_eq!(
        v.edit.text,
        format!("{root}/alpha.txt"),
        "its own folder's answer completes it"
    );
    assert!(v.tab_waits.is_none());
}

/// The completion of a waiting Tab says that it changed the field, and a second call has nothing left to do.
#[test]
fn a_waiting_tab_reports_the_field_it_changed() {
    let d = tree(&[("alpha.txt", "")]);
    let root = d.path().display().to_string();
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root}/al"));
    let folder = d.path().to_path_buf();
    v.folders.arrives(&folder, Some(true));
    v.folders.pump(Instant::now());
    assert_eq!(
        v.folders.is_there(&folder),
        There::Yes,
        "the folder is known to be there"
    );
    v.tab_waits = Some((v.edit.text.clone(), v.edit.at));
    assert!(v.complete_waiting(), "the completion changed the field");
    assert_eq!(v.edit.text, format!("{root}/alpha.txt"));
    assert!(!v.complete_waiting(), "nothing waits any more");
}

/// `folder_typed` names the folder the name under the cursor is in, and no folder when there is no name (a trailing
/// separator or an empty field).
#[test]
fn the_folder_under_the_cursor_stops_at_a_trailing_separator() {
    let d = tree(&[("alpha.txt", "")]);
    let root = d.path().display().to_string();
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root}/"));
    assert_eq!(v.folder_typed(), None, "a trailing separator names no file");
    v.edit = Edit::new(String::new());
    assert_eq!(v.folder_typed(), None, "an empty field names no folder");
    v.edit = Edit::new(format!("{root}/al"));
    assert_eq!(
        v.folder_typed(),
        Some(d.path().to_path_buf()),
        "a name under the cursor is in the folder before it"
    );
}

/// Each wait a view can have gives the time it asks to be ticked at: a folder read in flight or one that does not answer,
/// the matching of paths not matched yet, a drive probe, a folder being asked and a waiting Tab.
#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "every wait's exact deadline is checked in one place"
)]
fn the_next_deadline_gives_the_time_of_each_wait() {
    let d = tree(&[("a.txt", ""), ("b.txt", "")]);
    let root = d.path().to_path_buf();
    let now = Instant::now();
    assert_eq!(
        quiet_view(&root).next_deadline(now, true),
        None,
        "a view with nothing in flight asks for no tick"
    );

    let mut v = quiet_view(&root);
    v.loading = true;
    v.clock = now;
    v.loading_since = now;
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + LOADING_POLL),
        "a folder read in flight is polled at LOADING_POLL while shown"
    );
    assert_eq!(
        v.next_deadline(now, false),
        Some(now + LOADING_POLL),
        "and also while hidden"
    );

    let mut v = quiet_view(&root);
    v.loading = true;
    v.clock = now;
    v.loading_since = now.checked_sub(folders::LIMIT).unwrap();
    assert!(v.does_not_answer(), "the folder took too long to answer");
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + SILENT_POLL),
        "a folder that does not answer is looked for at SILENT_POLL while shown"
    );
    assert_eq!(v.next_deadline(now, false), None, "and not at all while hidden");

    let mut v = quiet_view(&root);
    v.index = index::Index {
        root: root.clone(),
        entries: (0..600)
            .map(|i| index::Entry::new(format!("e{i}.txt"), false))
            .collect(),
        read_at: Some(now),
        ..index::Index::default()
    };
    v.ranking = fuzzy::Ranking::new("e");
    assert!(v.names_unranked(), "paths wait to be matched");
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + RANKING_POLL),
        "shown: paths not matched yet at RANKING_POLL"
    );
    assert_eq!(
        v.next_deadline(now, false),
        Some(now + LOADING_POLL),
        "hidden: paths not matched yet at LOADING_POLL"
    );

    let mut v = quiet_view(&root);
    let (_tx, rx) = channel();
    v.drives = Some(rx);
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + LOADING_POLL),
        "a drive probe alone is polled when shown"
    );
    assert_eq!(
        v.next_deadline(now, false),
        None,
        "a drive probe is not polled while hidden"
    );

    let mut v = quiet_view(&root);
    v.folders = folders::Folders::asking(answer_after_a_long_time);
    v.folders.ask([root.as_path()]);
    assert!(v.folders.waits(), "a folder is being asked");
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + LOADING_POLL),
        "a folder being asked alone is polled when shown"
    );

    let mut v = quiet_view(&root);
    v.tab_waits = Some(("x".to_owned(), 1));
    assert_eq!(
        v.next_deadline(now, true),
        Some(now + LOADING_POLL),
        "a waiting Tab alone is polled when shown"
    );
    assert_eq!(
        v.next_deadline(now, false),
        None,
        "a waiting Tab is not polled while hidden"
    );
}

/// The pump reports a change for each reason alone: the drives arriving, paths matched, a folder answered, a waiting
/// Tab completed.
#[test]
fn the_pump_reports_each_reason_alone() {
    let d = tree(&[("alpha.txt", ""), ("beta.txt", "")]);
    let root = d.path().to_path_buf();
    let now = Instant::now();

    let mut v = quiet_view(&root);
    let (tx, rx) = channel();
    tx.send(vec![root.clone()]).unwrap();
    v.drives = Some(rx);
    assert!(v.pump(now), "the drives arrived");

    let mut v = quiet_view(&root);
    v.index = index::Index {
        root: root.clone(),
        entries: (0..600)
            .map(|i| index::Entry::new(format!("e{i}.txt"), false))
            .collect(),
        read_at: Some(Instant::now()),
        ..index::Index::default()
    };
    v.ranking = fuzzy::Ranking::new("e");
    assert!(v.pump(now), "paths were matched");

    let mut v = quiet_view(&root);
    v.folders = folders::Folders::asking(|_| Some(true));
    v.folders.arrives(&root, Some(true));
    assert!(v.pump(now), "a folder answered");

    let mut v = quiet_view(&root);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{}/al", root.display()));
    // The folder's answer is taken before the pump under test, so only the completed Tab can make it report a change.
    v.folders.arrives(&root, Some(true));
    v.folders.pump(now);
    assert_eq!(v.folders.is_there(&root), There::Yes, "the folder is known to be there");
    v.tab_waits = Some((v.edit.text.clone(), v.edit.at));
    assert!(v.pump(now), "the waiting Tab completed");
    assert_eq!(v.edit.text, format!("{}/alpha.txt", root.display()));
}

/// A folder that answers later than a key waits for, as one on a network drive: every `Tab` asked it anew and gave up, so
/// nothing was ever completed there.
#[test]
fn tab_completes_in_a_folder_that_answers_slowly() {
    let d = tree(&[("alpha.txt", "")]);
    let root = d.path().display().to_string();
    let mut v = view_at(d.path(), vec![]);
    v.folders = folders::Folders::asking(|path| {
        std::thread::sleep(Duration::from_millis(200));
        Some(path.is_dir())
    });
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root}/al"));
    press_tab(&mut v);
    assert_eq!(v.edit.text, format!("{root}/alpha.txt"));

    // A field changed while the folder was asked is left as it is. A fresh view, whose folder takes 2 s: on a busy
    // machine the glance a key waits can pass its 50 ms, but the answer must not already be there before the key returns.
    let mut v = view_at(d.path(), vec![]);
    v.folders = folders::Folders::asking(answer_after_2_s);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root}/al"));
    v.on_key(key(KeyCode::Tab));
    v.on_key(typed('x'));
    let deadline = Instant::now() + Duration::from_secs(20);
    while v.folders.waits() {
        assert!(Instant::now() < deadline, "the folder answered in time");
        std::thread::sleep(Duration::from_millis(5));
        v.tick(Instant::now(), true);
    }
    assert_eq!(v.edit.text, format!("{root}/alx"));
}

#[test]
fn tab_completes_the_name_under_the_cursor() {
    let d = tree(&[("alpha.txt", ""), ("beta.txt", ""), ("sub/x.txt", "")]);
    let root = d.path().display().to_string();
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root}/al"));
    press_tab(&mut v);
    assert_eq!(v.edit.text, format!("{root}/alpha.txt"), "the one match completes");
    v.edit = Edit::new(format!("{root}/su"));
    press_tab(&mut v);
    assert_eq!(
        v.edit.text,
        format!("{root}/sub/"),
        "a folder completes with its separator"
    );
    v.edit = Edit::new(format!("{root}/sub"));
    press_tab(&mut v);
    assert_eq!(
        v.edit.text,
        format!("{root}/sub/"),
        "a folder whose full name is already typed still gets its separator"
    );
    v.edit = Edit::new(format!("{root}/alpha.txt"));
    press_tab(&mut v);
    assert_eq!(v.edit.text, format!("{root}/alpha.txt"), "a file gets no separator");
    v.edit = Edit::new(format!("{root}/zz"));
    press_tab(&mut v);
    assert_eq!(v.edit.text, format!("{root}/zz"), "nothing matches: nothing changes");
}

#[test]
fn tab_completes_a_bare_name_against_the_session_folder_and_takes_the_case_of_the_disk() {
    let d = tree(&[
        ("Docs/a.txt", ""),
        ("Makefile", ""),
        ("Make.toml", ""),
        ("make-old/x", ""),
        ("Ünit/x", ""),
    ]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    let mut tab = |text: &str| {
        v.edit = Edit::new(text);
        press_tab(&mut v);
        v.edit.text.clone()
    };
    assert_eq!(
        tab("Do"),
        "Docs/",
        "a name with no folder before it is the session folder's"
    );
    assert_eq!(
        tab("doc"),
        "Docs/",
        "the case is the one on the disk, or the path is not there"
    );
    assert_eq!(tab("Mak"), "Make", "the names in the typed case win over `make-old`");
    assert_eq!(tab("make"), "make-old/");
    assert_eq!(
        tab("MAK"),
        "MAK",
        "nothing common to `Makefile` and `make-old`: what was typed stays"
    );
    assert_eq!(tab("ün"), "Ünit/");
    let absolute = format!("{}/doc", d.path().display());
    assert_eq!(tab(&absolute), format!("{}/Docs/", d.path().display()));
    v.on_key(key(KeyCode::Enter));
    assert_eq!(v.dir(), d.path().join("Docs"), "the completed path is there");
}

/// `ctrl+l`, then the paste of a path copied from elsewhere: the field took no paste, so the path went into the prompt
/// behind it.
#[test]
fn a_paste_goes_into_the_path_field_and_its_line_end_goes_there() {
    let d = tree(&[("sub/x.txt", "")]);
    let sub = d.path().join("sub");
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::default();
    assert!(v.on_paste(&sub.display().to_string()), "the field takes the paste");
    assert_eq!(v.edit.text, sub.display().to_string());
    assert_eq!(v.dir(), d.path(), "nothing moves before enter");
    v.edit = Edit::default();
    assert!(v.on_paste(&format!("{}\r\n", sub.display())));
    assert_eq!(v.dir(), sub, "the line end is the enter");
    assert_eq!(v.focus, Focus::None);
    assert!(!v.on_paste("x"), "the list takes no paste: it is the prompt's");
}

/// Presses `c` and returns the folder the view is in afterwards.
fn press(v: &mut FilesView, c: char) -> PathBuf {
    assert!(v.on_key(typed(c)), "`{c}` is the tab's key");
    v.dir.clone()
}

#[test]
fn history_walks_back_and_forward() {
    let d = tree(&[("one/a.txt", ""), ("two/b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.go(d.path().join("one")));
    assert!(v.go(d.path().join("two")));
    assert!(!v.go(d.path().join("missing")), "not a folder: nothing moves");
    assert_eq!(v.dir, d.path().join("two"));
    assert_eq!(press(&mut v, '['), d.path().join("one"), "back");
    assert_eq!(press(&mut v, '['), d.path(), "back to the start");
    assert_eq!(press(&mut v, '['), d.path(), "the start keeps the key and stays");
    assert_eq!(press(&mut v, ']'), d.path().join("one"), "forward");
    assert_eq!(press(&mut v, ']'), d.path().join("two"));
    press(&mut v, '[');
    v.go(d.path());
    assert_eq!(v.history.len(), 3, "the forward entry is gone");
}

#[test]
fn h_and_backspace_go_up_and_the_root_stops_them() {
    let d = tree(&[("one/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.go(d.path().join("one"));
    assert!(v.on_key(typed('h')));
    assert_eq!(v.dir, d.path());
    let above = d.path().parent().expect("a temp folder has a parent");
    assert!(v.on_key(key(KeyCode::Backspace)));
    assert_eq!(v.dir, above, "Backspace goes up");
    assert!(v.on_key(key(KeyCode::Left)));
    assert_eq!(v.dir, above.parent().expect("and that one too"), "Left goes up");
    assert!(v.on_key(typed('\\')));
    assert!(v.on_key(typed('h')), "the root is the tab's key too");
    assert_eq!(v.dir.parent(), None);
}

#[test]
fn enter_toggles_a_folder_and_opens_a_file_in_the_edit_view() {
    let d = tree(&[("one/a.txt", ""), ("b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    // Rows: `..`, `▸ one`, `b.txt`. The cursor starts on `one`; `enter` on the folder toggles it open in place.
    assert!(v.on_key(key(KeyCode::Enter)));
    assert!(v.open.contains(&d.path().join("one")));
    read_here(&mut v);
    assert_eq!(v.len(), 4, "`..`, `one`, its child `a.txt`, and `b.txt`");
    assert!(v.on_key(typed('l')));
    assert!(!v.open.contains(&d.path().join("one")));
    read_here(&mut v);
    assert_eq!(v.len(), 3, "the child is hidden again");
    assert!(v.on_key(typed(' ')));
    assert!(v.open.contains(&d.path().join("one")));
    v.on_key(key(KeyCode::Down));
    v.on_key(key(KeyCode::Down));
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: d.path().join("b.txt"),
            line: None
        })
    );
}

#[test]
fn h_collapses_an_open_folder_before_it_goes_up() {
    let d = tree(&[("one/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(key(KeyCode::Down));
    assert!(v.on_key(key(KeyCode::Enter)));
    read_here(&mut v);
    assert!(v.open.contains(&d.path().join("one")));
    assert!(v.on_key(typed('h')));
    assert!(!v.open.contains(&d.path().join("one")));
    assert_eq!(v.dir, d.path(), "`h` collapsed the folder, it did not go up");
    assert!(v.on_key(typed('h')));
    assert_ne!(v.dir, d.path());
}

#[test]
fn slash_focuses_the_search_field_and_every_key_is_its_own_until_esc() {
    let d = tree(&[("alpha.txt", ""), ("beta.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    assert!(v.on_key(typed('/')));
    assert_eq!(v.focus, Focus::Search);
    assert!(v.modal(), "the field keeps every key, esc included");
    // `c` is the changed-only key of the list, but while the field has the keys it is typed text.
    assert!(v.on_key(typed('c')));
    assert!(!v.changed_only, "the field took the `c`");
    assert_eq!(v.query.text, "c");
    assert!(v.on_key(key(KeyCode::Esc)), "esc gives the keys back");
    assert_eq!(v.focus, Focus::None);
    assert_eq!(v.query.text, "c", "the query stays");
    assert!(!v.modal());
}

#[test]
fn the_search_is_fuzzy_over_the_whole_project_with_the_name_matches_first() {
    let d = tree(&[
        ("engine/src/app/approval.rs", ""),
        ("engine/src/predicted_bust.rs", ""),
        ("docs/approval-notes.md", ""),
        ("engine/src/approval_bust/mod.rs", ""),
    ]);
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    v.on_key(typed('/'));
    for c in "approval".chars() {
        v.on_key(typed(c));
    }
    assert_eq!(v.showing(), Showing::Names);
    let paths: Vec<&str> = v.found.iter().map(|f| v.index.entries[f.at].rel.as_str()).collect();
    assert_eq!(
        paths,
        [
            "docs/approval-notes.md",
            "engine/src/approval_bust",
            "engine/src/app/approval.rs",
            "engine/src/approval_bust/mod.rs"
        ],
        "the name matches first (the shorter path first), then the whole word inside a folder's name"
    );
    let buf = render(&mut v, 60, 12);
    assert!(screen(&buf).contains("approval.rs"), "{}", screen(&buf));
    assert!(
        screen(&buf).contains("4 matches in "),
        "the counts say what was searched: {}",
        screen(&buf)
    );
}

#[test]
fn tab_flips_the_search_between_names_and_contents_and_enter_opens_the_match() {
    let d = tree(&[("notes/todo.md", "needs_approval here\n"), ("app.rs", "x\n")]);
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    v.focus_search();
    v.on_key(typed('t'));
    v.on_key(typed('o'));
    assert_eq!(v.mode, Mode::Name);
    assert!(v.on_key(key(KeyCode::Tab)));
    assert_eq!(v.mode, Mode::Contents, "tab flips to contents");
    assert_eq!(v.showing(), Showing::Contents);
    assert!(v.live.is_some(), "a contents search runs over the project");
    assert!(v.on_key(key(KeyCode::Tab)));
    assert_eq!(v.mode, Mode::Name, "and back");
    // Enter on the first match opens its file and gives the keys back.
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(v.focus, Focus::None, "the list has the keys again");
    let opened = v.take_request();
    assert!(matches!(opened, Some(ViewRequest::OpenEditView { .. })), "{opened:?}");
}

#[test]
fn the_contents_search_hits_open_their_file_at_the_matching_line() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let _keep = searching(
        &mut v,
        "hit",
        3,
        vec![hit("a.txt", 4, "a hit"), hit("b.txt", 42, "hit too")],
    );
    assert!(v.on_key(key(KeyCode::Down)));
    assert_eq!(v.hit_at, 1);
    assert!(v.on_key(key(KeyCode::Enter)));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: d.path().join("b.txt"),
            line: Some(42)
        })
    );
}

/// The state of a contents search that found `hits`, still running with `files` files read.
fn searching(view: &mut FilesView, query: &str, files: usize, hits: Vec<search::Hit>) -> Sender<search::Msg> {
    // The sender stays alive in the caller, so the render sees a running search and not a dead channel.
    let (running, tx) = search::Running::stub(Some(files), false);
    view.focus = Focus::Search;
    view.mode = Mode::Contents;
    view.query = Edit::new(query);
    view.hits = hits;
    view.live = Some(running);
    tx
}

fn hit(path: &str, line: u32, text: &str) -> search::Hit {
    search::Hit {
        path: path.into(),
        line,
        text: text.into(),
    }
}

#[test]
fn the_changed_only_filter_keeps_the_marked_rows_of_the_tree_and_of_the_matches() {
    let d = tree(&[("src/a.rs", ""), ("docs/readme.md", ""), ("keep.txt", "")]);
    let mut v = view_at(d.path(), vec![ch("src/a.rs", ChangeKind::Modified, Some(1), Some(1))]);
    assert_eq!(v.len(), 4, "`..`, docs, keep.txt and src");
    assert!(v.on_key(typed('c')));
    assert!(v.changed_only);
    assert_eq!(v.len(), 2, "`..` and the folder holding the change");
    indexed(&mut v, d.path());
    v.focus_search();
    for c in "a".chars() {
        v.on_key(typed(c));
    }
    v.on_key(key(KeyCode::Esc));
    let paths: Vec<&str> = v.found.iter().map(|f| v.index.entries[f.at].rel.as_str()).collect();
    assert_eq!(paths, ["src/a.rs"], "only the changed match survives the filter");
}

#[test]
fn the_pin_button_pins_the_folder_shown_and_asks_the_app_to_save_the_list() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.go(d.path().join("sub"));
    read_here(&mut v);
    assert!(v.on_key(typed('+')));
    assert_eq!(v.pins(), [d.path().join("sub")], "the folder is a pin now");
    assert!(
        v.roots
            .iter()
            .any(|root| root.kind == roots::Kind::Pin && root.path == d.path().join("sub"))
    );
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::SaveSetting {
            save: SaveKey::Pins { before: Vec::new() },
            value: serde_json::json!([d.path().join("sub").to_string_lossy()]),
        })
    );
    assert!(
        v.on_key(typed('+')),
        "a folder that is pinned already is not pinned twice, and the foot says so"
    );
    assert_eq!(v.pins().len(), 1);
}

#[test]
fn x_and_a_right_click_unpin_and_alt_arrows_move_the_lit_pin() {
    let d = tree(&[("alpha/a.txt", ""), ("bravo/b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let alpha = d.path().join("alpha");
    let bravo = d.path().join("bravo");
    v.set_pins(vec![alpha.clone(), bravo.clone()]);
    v.open_root(v.roots.iter().position(|r| r.path == alpha).expect("alpha is a root"));
    let alt_right = KeyEvent::new(KeyCode::Right, KeyModifiers::ALT);
    assert!(v.on_key(alt_right));
    assert_eq!(v.pins(), [bravo.clone(), alpha.clone()], "alpha moved one place later");
    assert!(v.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT)));
    assert_eq!(v.pins(), [alpha, bravo.clone()], "alpha moved back");
    assert!(v.on_key(typed('x')));
    assert_eq!(v.pins(), std::slice::from_ref(&bravo), "x unpins the lit pin");
    render(&mut v, 60, 12);
    let right = mouse(MouseEventKind::Down(MouseButton::Right), root_x_of(&v, &bravo), 0);
    assert!(v.on_mouse(right, Rect::new(0, 0, 60, 16), Wheel::default()));
    assert!(v.pins().is_empty(), "a right press on the pinned button unpins it");
}

/// The column of the roots-row button that opens `path`, from the last frame's click map.
fn root_x_of(view: &FilesView, path: &Path) -> u16 {
    let at = view
        .roots
        .iter()
        .position(|root| root.path == path)
        .expect("the root is listed");
    let item = view
        .items
        .iter()
        .position(|item| *item == roots::Item::Root(at))
        .expect("the root has a button");
    view.bars
        .roots
        .iter()
        .find(|(_, _, t)| *t == Target::Item(item))
        .map(|(from, _, _)| *from)
        .expect("the button is drawn")
}

#[test]
fn a_digit_opens_its_root_and_the_row_lights_it() {
    let d = tree(&[("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![d.path().join("notes")]);
    assert!(v.on_key(typed('3')), "the third button is the pinned folder");
    assert_eq!(v.dir, d.path().join("notes"));
    assert_eq!(v.lit.as_deref(), Some(d.path().join("notes").as_path()));
    let selected = Theme::default().color(Token::SelectedBg);
    // Whether the button `item` of the roots row is drawn lit.
    let lit = |v: &FilesView, buf: &Buffer, item| buf[(root_x(v, Target::Item(item)), 0)].bg == selected;
    let buf = render(&mut v, 60, 12);
    assert!(
        lit(&v, &buf, 2),
        "the pinned folder's button is lit: {:?}",
        row(&buf, 0)
    );
    assert!(!lit(&v, &buf, 0), "only that one");
    assert!(v.on_key(typed('1')));
    assert_eq!(v.dir, d.path(), "1 is the session folder");
    let buf = render(&mut v, 60, 12);
    assert!(lit(&v, &buf, 0), "the session's button is lit: {:?}", row(&buf, 0));
    assert!(!lit(&v, &buf, 2), "only that one");
}

#[test]
fn a_row_too_narrow_for_its_roots_puts_the_rest_behind_the_overflow_button() {
    let d = tree(&[
        ("alpha-folder-name/a.txt", ""),
        ("bravo-folder-name/b.txt", ""),
        ("charlie-folder-name/c.txt", ""),
    ]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![
        d.path().join("alpha-folder-name"),
        d.path().join("bravo-folder-name"),
        d.path().join("charlie-folder-name"),
    ]);
    render(&mut v, 44, 12);
    assert!(v.visible_items < v.items.len(), "some roots do not fit in 44 columns");
    let x = root_x(&v, Target::Overflow);
    assert!(press_at(&mut v, x, 0), "the overflow button answers a click");
    assert_eq!(v.menu, Some(Menu::Overflow));
    let buf = render(&mut v, 44, 12);
    assert!(screen(&buf).contains("charlie-folder-name"), "{}", screen(&buf));
    assert!(v.on_key(key(KeyCode::Enter)), "enter opens the selected root");
    assert_eq!(v.menu, None, "and the menu closes");
    assert!(v.dir.ends_with("alpha-folder-name"), "{:?}", v.dir);
}

#[test]
fn the_breadcrumb_folders_are_buttons() {
    let d = tree(&[("one/two/a.txt", "")]);
    let mut v = view_at(d.path().join("one/two").as_path(), vec![]);
    let buf = render(&mut v, 60, 12);
    assert!(row(&buf, 1).contains("two"), "{:?}", row(&buf, 1));
    let target = d.path().join("one");
    let x = v
        .bars
        .crumbs
        .iter()
        .find(|(_, _, path)| *path == target)
        .map(|(from, _, _)| *from)
        .expect("the folder `one` is a crumb");
    assert!(press_at(&mut v, x, 1));
    assert_eq!(v.dir, target, "a click on the crumb goes to its folder");
}

#[test]
fn the_names_and_contents_buttons_and_the_search_field_take_a_click() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let buf = render(&mut v, 60, 12);
    assert!(screen(&buf).contains(" Names "), "{}", screen(&buf));
    let contents = v.bars.contents.0;
    assert!(press_at(&mut v, contents, 2));
    assert_eq!(v.mode, Mode::Contents, "the Contents button sets the mode");
    assert_eq!(v.focus, Focus::Search, "and takes the keys");
    v.on_key(key(KeyCode::Esc));
    let names = v.bars.names.0;
    assert!(press_at(&mut v, names, 2));
    assert_eq!(v.mode, Mode::Name);
    assert_eq!(v.focus, Focus::Search);
}

#[test]
fn the_changed_toggle_and_the_sort_label_take_a_click() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    render(&mut v, 60, 12);
    let at = v.bars.changed.0;
    assert!(press_at(&mut v, at, 3));
    assert!(v.changed_only, "the toggle is on");
    render(&mut v, 60, 12);
    let sort = v.bars.sort.0;
    assert!(sort > 0, "the sort label is drawn at 60 columns");
    assert!(press_at(&mut v, sort, 3));
    assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime, "the sort label cycles");
}

#[test]
fn attach_puts_the_selected_file_in_the_prompt_as_an_at_path() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(typed('@')));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::InsertPrompt(format!(
            "@{}",
            d.path().join("a.txt").display()
        )))
    );
}

#[test]
fn a_click_selects_and_a_second_click_opens() {
    let d = tree(&[("one/a.txt", ""), ("b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    render(&mut v, 44, 12);
    // The list starts on row 5: `..`, `▸ one/`, `b.txt`. Row 7 is the third row.
    assert!(press_at(&mut v, 3, 7));
    assert_eq!(v.selected, 2);
    assert_eq!(v.take_request(), None);
    assert!(press_at(&mut v, 3, 7));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: d.path().join("b.txt"),
            line: None
        })
    );
}

#[test]
fn a_click_on_a_contents_hit_selects_the_hit_that_is_drawn_there() {
    let d = tree(&[("a.txt", "hit\n"), ("b.txt", "hit\n")]);
    let mut v = view_at(d.path(), vec![]);
    let _tx = searching(
        &mut v,
        "hit",
        2,
        vec![hit("a.txt", 3, "hit one"), hit("b.txt", 9, "hit two")],
    );
    // The frame the click lands on: the four bars, the rule, then the search's own rows (two status rows, the hits).
    render(&mut v, 44, 14);
    // The two status rows above the hits select nothing.
    assert!(!press_at(&mut v, 3, 5), "the counts row is not a hit");
    assert!(!press_at(&mut v, 3, 6), "nor the row under it");
    assert_eq!(v.hit_at, 0, "the selection did not move");
    // The first drawn hit is two rows under the status, and the row under it is its own line.
    assert!(press_at(&mut v, 3, 7));
    assert_eq!(v.hit_at, 0, "the row the first hit is drawn on is the first hit");
    assert!(press_at(&mut v, 3, 9));
    assert_eq!(v.hit_at, 1, "and the second one is the second");
    // A second click on the row of the selected hit opens that hit's file at its line.
    assert!(press_at(&mut v, 3, 9));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: d.path().join("b.txt"),
            line: Some(9)
        })
    );
}

#[test]
fn a_folder_read_is_sorted_again_only_when_the_sort_moved_meanwhile() {
    let d = tree(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    // `a.txt` older than `b.txt`, so the mtime sort puts them in the order the name sort does not.
    let old = fs::OpenOptions::new()
        .write(true)
        .open(d.path().join("a.txt"))
        .expect("open");
    old.set_modified(SystemTime::now() - Duration::from_mins(1))
        .expect("set mtime");
    let mut v = view_at(d.path(), vec![]);
    let up = d.path().parent().is_some();
    let open = v.open.clone();
    let first = |v: &mut FilesView| row(&render(v, 44, 12), 6);
    assert!(first(&mut v).contains("a.txt"), "the name sort puts `a.txt` first");
    assert!(v.on_key(typed('s')));
    assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime);
    let stale = walk::read(d.path(), walk::Sort::Name, up, &open).expect("read");
    assert_eq!(
        stale.sort_mode(),
        walk::Sort::Name,
        "the read sorted with the mode it was given"
    );
    v.apply_listing(d.path().to_path_buf(), stale, None);
    assert_eq!(
        v.listing.sort_mode(),
        walk::Sort::Mtime,
        "the tab keeps the mode it shows"
    );
    assert!(first(&mut v).contains("b.txt"), "and the rows follow it");
}

#[test]
fn slots_keep_the_bars_and_the_foot_and_give_the_list_up_first() {
    let tall = Slots::of(Rect::new(0, 0, 40, 16));
    assert_eq!(
        (tall.roots.y, tall.crumbs.y, tall.search.y, tall.filters.y),
        (0, 1, 2, 3)
    );
    assert_eq!(tall.rule.y, 4);
    assert_eq!((tall.list.y, tall.list.height), (5, 8));
    assert_eq!(tall.act.y, 13);
    assert_eq!((tall.foot[0].y, tall.foot[1].y), (14, 15));
    let short = Slots::of(Rect::new(0, 0, 40, 7));
    assert_eq!(short.list.height, 2, "no act row or foot without the rows for them");
    assert_eq!(short.foot[0].height, 0);
    let tiny = Slots::of(Rect::new(0, 0, 40, 3));
    assert_eq!(tiny.filters.height, 0, "the filters row goes last of the bars");
    assert_eq!(tiny.list.height, 0);
}

#[test]
fn the_overflow_fit_counts_the_gaps_and_keeps_room_for_the_button() {
    assert_eq!(fit(&[5, 5, 5], 12, 3), 1, "the second root would leave no room for `…`");
    assert_eq!(
        fit(&[5, 5], 11, 3),
        2,
        "two roots fit exactly, and nothing is left over"
    );
    assert_eq!(fit(&[9], 8, 3), 0, "a root too wide is left out");
}

#[test]
fn fit_left_and_sanitize_keep_the_end_and_the_cursor() {
    assert_eq!(fit_left("abcdef", 6), "abcdef");
    assert_eq!(fit_left("abcdef", 4), "…def");
    assert_eq!(fit_left("abc", 0), "");
    assert_eq!(fit_left("ab中文", 4), "…文", "a wide character is never split");
    let (text, at) = sanitize("a\tb\u{7}c", 2);
    assert_eq!(text, "a    bc");
    assert_eq!(at, 5, "the cursor follows the tab it widened");
    let (text, at) = sanitize("abc", 9);
    assert_eq!((text.as_str(), at), ("abc", 3), "a cursor past the end clamps");
}

#[test]
fn a_folder_still_being_read_is_not_called_empty() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.go(d.path().join("sub"));
    // The read never answers: its ticket is not the last one asked for.
    v.list_gen = v.new_ticket();
    let shown = screen(&render(&mut v, 44, 16));
    assert!(!shown.contains("(empty folder)"), "{shown}");
    assert!(
        !shown.contains("reading"),
        "a read that just started says nothing: {shown}"
    );
    // It takes a while: the tick asks for the frame that says so, once.
    let later = v.loading_since + SIGN_AFTER;
    assert!(v.tick(later, true));
    assert!(!v.tick(later, true));
    v.loading_since -= SIGN_AFTER;
    let shown = screen(&render(&mut v, 44, 16));
    assert!(shown.contains("reading the folder…"), "{shown}");
}

#[test]
fn the_empty_folder_keeps_its_row() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    assert_eq!(v.len(), 0, "no rows, and no `..` row either");
    assert!(v.is_empty());
    assert_eq!(v.meta(), "0 entries");
    let buf = render(&mut v, 44, 10);
    assert!(screen(&buf).contains("(empty folder)"), "{}", screen(&buf));
    assert!(!screen(&buf).contains(".."), "the state row is not the way up");
}

#[test]
fn a_long_folder_windows_and_counts_the_visible_range() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..200 {
        fs::write(dir.path().join(format!("f{i:03}.txt")), "").expect("write");
    }
    let mut v = view_at(dir.path(), vec![]);
    v.selected = 120;
    let buf = render(&mut v, 44, 16);
    assert_eq!(v.window.start, 120 - 7, "the selection is revealed");
    assert_eq!(v.window.counter_below(1), "113–120 / 200");
    assert!(screen(&buf).contains("113–120 / 200"), "{}", screen(&buf));
    assert!(v.on_key(typed('G')));
    assert_eq!(v.selected, 200);
    assert!(v.on_key(typed('g')));
    assert_eq!(v.selected, 0);
}

#[test]
fn the_wheel_moves_one_row_and_the_sort_cycles_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(dir.path().join(name), "x").expect("write");
    }
    // Set times, so that the newest-first order is not the name order.
    for (name, seconds) in [("a.txt", 1000), ("b.txt", 4000), ("c.txt", 2000), ("d.txt", 3000)] {
        fs::File::options()
            .write(true)
            .open(dir.path().join(name))
            .expect("open")
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .expect("set the time");
    }
    let mut v = view_at(dir.path(), vec![]);
    render(&mut v, 44, 12);
    let area = Rect::new(0, 0, 44, 12);
    let wheel = |kind| mouse(kind, 1, 7);
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown), area, Wheel::default()));
    assert_eq!(
        v.selected, 2,
        "one wheel event is one row: from the first file to the second"
    );
    let rows = Wheel { lines: 1, rows: 3 };
    assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown), area, rows));
    assert_eq!(v.selected, 4, "the `panel.wheelRows` setting is the step");
    assert!(v.on_key(typed('s')));
    assert_eq!(v.listing.sort_mode(), walk::Sort::Mtime);
    assert!(!SideView::loading(&v), "the sort re-ordered, it did not re-read");
    let names: Vec<String> = v
        .rows
        .iter()
        .map(|&row| match v.listing.row(row) {
            Some(walk::Row::Entry(entry)) => entry.name.clone(),
            _ => "..".to_owned(),
        })
        .collect();
    assert_eq!(names, ["..", "b.txt", "d.txt", "c.txt", "a.txt"], "newest first");
}

#[test]
fn the_type_glyph_is_one_cell_and_the_name_starts_at_the_expected_column() {
    let d = tree(&[("main.rs", "fn main() {}\n")]);
    let mut v = view_at(d.path(), vec![]);
    let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);
    assert_eq!(rust.width(), 1, "the type glyph is exactly one cell");
    for cols in [44, 30] {
        let buf = render(&mut v, cols, 10);
        // The list starts on row 5; row 5 is `..`, main.rs is row 6.
        let y = 6;
        assert_eq!(
            buf.cell((4, y)).map(ratatui::buffer::Cell::symbol),
            Some("m"),
            "name at column 4 at {cols}"
        );
        assert_eq!(
            buf.cell((2, y)).map(ratatui::buffer::Cell::symbol),
            Some(rust),
            "glyph at column 2 at {cols}"
        );
    }
}

#[test]
fn a_deep_tree_stops_indenting_at_30_columns_rather_than_losing_the_name() {
    // Ten folders deep: two cells a level would be twenty, and the name would start at column 24 of 30.
    let deep: String = (0..10).fold(String::new(), |mut path, i| {
        path.push('d');
        path.push(char::from(b'0' + u8::try_from(i).expect("0..10")));
        path.push('/');
        path
    });
    let d = tree(&[(format!("{deep}leaf.rs").as_str(), "fn main() {}\n")]);
    let mut v = view_at(d.path(), vec![]);
    let mut folder = d.path().to_path_buf();
    for i in 0..10 {
        folder = folder.join(format!("d{i}"));
        v.open.insert(folder.clone());
    }
    read_here(&mut v);
    assert_eq!(v.len(), 12, "`..`, ten folders and the file: nothing is dropped");
    let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);
    // The leaf is the last row: row 5 `..`, then ten folders, then the file on row 16.
    let wide = render(&mut v, 44, 22);
    assert_eq!(wide.cell((22, 16)).map(ratatui::buffer::Cell::symbol), Some(rust));
    assert_eq!(wide.cell((24, 16)).map(ratatui::buffer::Cell::symbol), Some("l"));
    let narrow = render(&mut v, 30, 22);
    assert_eq!(
        narrow.cell((17, 16)).map(ratatui::buffer::Cell::symbol),
        Some(rust),
        "the glyph keeps its column"
    );
    assert_eq!(narrow.cell((19, 16)).map(ratatui::buffer::Cell::symbol), Some("l"));
    assert!(row(&narrow, 16).contains("leaf.rs"), "{:?}", row(&narrow, 16));
}

#[test]
fn a_long_name_is_cut_on_the_right_and_the_type_glyph_and_git_letter_stay() {
    let name = "a-very-long-file-name-that-does-not-fit.rs";
    let d = tree(&[(name, "")]);
    let mut v = view_at(d.path(), vec![ch(name, ChangeKind::Modified, Some(1), Some(1))]);
    let buf = render(&mut v, 30, 8);
    let y = 6;
    let rust = icons::glyph(icons::Kind::Rust, IconMode::Nerd);
    assert_eq!(
        buf.cell((2, y)).map(ratatui::buffer::Cell::symbol),
        Some(rust),
        "the type glyph is never dropped"
    );
    assert_eq!(
        buf.cell((29, y)).map(ratatui::buffer::Cell::symbol),
        Some("M"),
        "the git letter keeps its column"
    );
    assert_eq!(
        buf.cell((28, y)).map(ratatui::buffer::Cell::symbol),
        Some(" "),
        "a one-cell gutter keeps the name off the git letter"
    );
    assert_eq!(
        buf.cell((4, y)).map(ratatui::buffer::Cell::symbol),
        Some("a"),
        "cut on the right: the name keeps its start"
    );
    assert_eq!(
        buf.cell((27, y)).map(ratatui::buffer::Cell::symbol),
        Some("…"),
        "cut on the right: the ellipsis is at the end"
    );
}

#[test]
fn an_unknown_extension_gets_the_plain_file_glyph() {
    let d = tree(&[("mystery.zzz", "")]);
    let mut v = view_at(d.path(), vec![]);
    let buf = render(&mut v, 44, 8);
    assert_eq!(
        buf.cell((2, 6)).map(ratatui::buffer::Cell::symbol),
        Some(icons::glyph(icons::Kind::Plain, IconMode::Nerd)),
    );
}

#[test]
fn a_folders_open_state_survives_a_reload_and_a_walk() {
    let d = tree(&[("src/a.txt", ""), ("docs/b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(key(KeyCode::Down)); // `docs`
    v.on_key(key(KeyCode::Down)); // `src`
    assert!(v.on_key(key(KeyCode::Enter)));
    read_here(&mut v);
    assert_eq!(v.len(), 4, "`..`, `docs`, `src` and its child `a.txt`");
    assert!(v.open.contains(&d.path().join("src")));
    // From here the view's own reads are waited for: they are what has to carry the open folders.
    assert!(v.on_key(typed('r')));
    loaded(&mut v);
    assert_eq!(v.len(), 4, "the reload kept `src` open");
    v.go(d.path().join("docs"));
    loaded(&mut v);
    assert_eq!(v.len(), 2, "`..`, `b.txt`");
    v.go(d.path());
    loaded(&mut v);
    assert_eq!(v.len(), 4, "`src` is still open after walking out and back");
}

/// The fixture of the snapshots: a small project with one change, shown in a fixed folder.
fn snapshot_view(icons: IconMode) -> FilesView {
    let d = tree(&[
        ("src/main.rs", "fn main() {}\n"),
        ("src/lib.go", "package main\n"),
        ("docs/README.md", "# readme\n"),
        ("Cargo.toml", "[package]\n"),
        ("config.yaml", "a: 1\n"),
        ("photo.png", ""),
    ]);
    let mut v = view_at(d.path(), vec![ch("Cargo.toml", ChangeKind::Modified, Some(2), Some(2))]);
    v.set_icon_mode(icons);
    v.set_pins(vec![d.path().join("docs")]);
    v.open.insert(d.path().join("src"));
    read_here(&mut v);
    v.selected = v.listing.row_of(&d.path().join("Cargo.toml")).expect("Cargo.toml");
    freeze(&mut v, "/work/spidair-dev/engine");
    v
}

#[test]
fn snapshot_the_whole_body_in_the_nerd_tier_at_56_columns() {
    let mut v = snapshot_view(IconMode::Nerd);
    insta::assert_snapshot!("files_body_nerd_56", screen(&render(&mut v, 56, 16)));
}

#[test]
fn snapshot_the_whole_body_in_the_unicode_tier_at_56_columns() {
    let mut v = snapshot_view(IconMode::Unicode);
    insta::assert_snapshot!("files_body_unicode_56", screen(&render(&mut v, 56, 16)));
}

#[test]
fn snapshot_the_whole_body_in_the_ascii_tier_at_44_columns() {
    let mut v = snapshot_view(IconMode::Ascii);
    insta::assert_snapshot!("files_body_ascii_44", screen(&render(&mut v, 44, 16)));
}

#[test]
fn snapshot_the_roots_row_at_30_columns_in_the_ascii_tier() {
    let mut v = snapshot_view(IconMode::Ascii);
    let buf = render(&mut v, 30, 6);
    insta::assert_snapshot!("files_roots_ascii_30", row(&buf, 0));
}

#[test]
fn snapshot_the_project_matches_at_44_columns() {
    let d = tree(&[
        ("engine/src/app/approval.rs", ""),
        ("engine/src/predicted_bust.rs", ""),
        ("docs/approval-notes.md", ""),
    ]);
    let mut v = view_at(
        d.path(),
        vec![ch("docs/approval-notes.md", ChangeKind::Added, Some(3), None)],
    );
    indexed(&mut v, d.path());
    v.focus_search();
    for c in "approval".chars() {
        v.on_key(typed(c));
    }
    freeze(&mut v, "/work/spidair-dev/engine");
    v.root = v.dir.clone();
    insta::assert_snapshot!("files_names_nerd_44", screen(&render(&mut v, 44, 14)));
}

#[test]
fn snapshot_the_overflow_menu_at_44_columns() {
    let mut v = snapshot_view(IconMode::Unicode);
    // Made-up folders, so that the menu's rows read the same on every run; each one answers as there.
    v.folders = folders::Folders::asking(|_| Some(true));
    v.set_pins(vec![
        PathBuf::from("/work/notes/meeting-minutes"),
        PathBuf::from("/work/design/drawings"),
        PathBuf::from("/srv/reports/quarterly"),
    ]);
    let deadline = Instant::now() + Duration::from_secs(20);
    while v.roots.iter().any(|root| root.there != There::Yes) {
        assert!(Instant::now() < deadline, "the folders answered in time");
        std::thread::sleep(Duration::from_millis(5));
        v.tick(Instant::now(), true);
    }
    v.open_menu(Menu::Overflow);
    let shown = screen(&render(&mut v, 44, 10));
    assert_eq!(
        (v.visible_items, v.items.len()),
        (2, 5),
        "the three pins did not fit the row"
    );
    insta::assert_snapshot!("files_menu_unicode_44", shown);
}

#[test]
fn snapshot_an_empty_folder_at_40_columns() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    freeze(&mut v, "/work/spidair-dev/engine/empty");
    insta::assert_snapshot!("files_empty_40", screen(&render(&mut v, 40, 9)));
}

#[test]
fn a_contents_search_draws_its_status_and_hits_at_56_columns() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    let _keep = searching(
        &mut v,
        "needs_approval",
        312,
        vec![
            hit(
                "src/app/approval.rs",
                118,
                "pub fn needs_approval(call: &ToolCall) -> bool {",
            ),
            hit(
                "src/app/approval.rs",
                204,
                "if needs_approval(call) && !self.allow_all {",
            ),
        ],
    );
    freeze(&mut v, "/work/spidair-dev/engine");
    insta::assert_snapshot!("files_contents_56", screen(&render(&mut v, 56, 15)));
}

#[test]
fn the_roots_row_keeps_the_pin_button_at_the_right_edge_whatever_the_width() {
    let mut v = snapshot_view(IconMode::Unicode);
    for width in [24, 40, 60] {
        let buf = render(&mut v, width, 8);
        assert!(
            row(&buf, 0).trim_end().ends_with("+ pin"),
            "{width}: {:?}",
            row(&buf, 0)
        );
    }
}

#[test]
fn a_path_wider_than_its_room_keeps_its_end_and_its_highlight() {
    let d = tree(&[("engine/src/app/approval-with-a-long-name.rs", "")]);
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    v.focus_search();
    for c in "approval".chars() {
        v.on_key(typed(c));
    }
    let buf = render(&mut v, 30, 10);
    let line = row(&buf, 5);
    assert!(line.ends_with("name.rs"), "the end of the path stays: {line:?}");
    assert!(line.contains('…'), "{line:?}");
    // The glyph in column 0 of the selected row is in the accent too, so the path starts at column 2.
    let accent = Theme::default().color(Token::Accent);
    let highlighted: String = (2..30)
        .filter(|&x| buf[(x, 5)].fg == accent)
        .map(|x| buf[(x, 5)].symbol())
        .collect();
    assert_eq!(
        highlighted, "pproval",
        "what is left of the match is drawn in the accent"
    );
}

#[test]
fn the_search_field_shows_its_placeholder_until_it_is_typed_in() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let buf = render(&mut v, 60, 12);
    assert!(row(&buf, 2).contains("search in "), "{:?}", row(&buf, 2));
    v.focus_search();
    v.on_key(typed('q'));
    let buf = render(&mut v, 60, 12);
    assert!(
        row(&buf, 2).contains("[q"),
        "the focused field is framed with the query: {:?}",
        row(&buf, 2)
    );
}

#[test]
fn a_fresh_tab_pins_the_folder_shown_by_a_click_on_pin() {
    // The tab just opened shows the session folder, which is the first root already: the pin must still happen.
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    render(&mut v, 60, 12);
    let pin_x = root_x(&v, Target::Pin);
    assert!(press_at(&mut v, pin_x, 0), "the `+ pin` button answers a click");
    assert_eq!(v.pins(), [d.path().to_path_buf()], "the session folder is pinned");
    let buf = render(&mut v, 60, 12);
    assert!(
        v.roots
            .iter()
            .any(|root| root.kind == roots::Kind::Pin && root.path == d.path()),
        "the pin is a root entry at once"
    );
    let label = v
        .roots
        .iter()
        .find(|r| r.kind == roots::Kind::Pin)
        .expect("the pin")
        .label
        .clone();
    assert!(
        row(&buf, 0).contains(&label),
        "the pin button shows its folder: {:?}",
        row(&buf, 0)
    );
}

#[test]
fn a_fresh_tab_pins_the_folder_shown_by_the_plus_key() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(typed('+')), "`+` pins from the list");
    assert_eq!(v.pins(), [d.path().to_path_buf()]);
}

#[test]
fn alt_p_pins_from_the_search_field_where_plus_is_text() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.go(d.path().join("sub"));
    read_here(&mut v);
    assert!(v.on_key(typed('/')));
    assert!(v.on_key(typed('+')));
    assert_eq!(v.query.text, "+", "in the search field `+` is text");
    assert_eq!(v.pins(), &[] as &[PathBuf]);
    assert!(
        v.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT)),
        "alt+p pins from the field"
    );
    assert_eq!(v.pins(), [d.path().join("sub")]);
    assert_eq!(v.focus, Focus::Search, "the field keeps the keys");
}

#[test]
fn a_folder_pinned_twice_is_not_pinned_twice_and_says_so() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(typed('+')));
    render(&mut v, 60, 12);
    assert!(
        v.on_key(typed('+')),
        "already pinned: the press is answered with the notice"
    );
    assert_eq!(v.pins().len(), 1);
    assert!(screen(&render(&mut v, 60, 12)).contains("already pinned · x unpins"));
}

#[test]
fn the_pin_button_unpins_a_pinned_folder_and_flips_back() {
    let d = tree(&[("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let button = |v: &mut FilesView| row(&render(v, 60, 12), 0).trim_end().to_owned();
    assert!(button(&mut v).ends_with(" + pin"), "nothing is pinned");
    let pin = root_x(&v, Target::Pin);
    assert!(press_at(&mut v, pin, 0));
    assert_eq!(v.pins(), [d.path().to_path_buf()], "the folder shown is pinned");
    assert!(button(&mut v).ends_with(" − unpin"), "{:?}", button(&mut v));
    // The same place on screen: a second click takes the first one back.
    assert!(press_at(&mut v, pin, 0));
    assert_eq!(v.pins(), &[] as &[PathBuf], "a click on `− unpin` unpins");
    assert!(button(&mut v).ends_with(" + pin"), "and the button flips back");
    assert!(
        matches!(&v.request, Some(ViewRequest::SaveSetting { value, .. }) if *value == serde_json::json!([])),
        "the change is saved"
    );
    v.set_icon_mode(IconMode::Unicode);
    press_at(&mut v, pin, 0);
    assert!(
        button(&mut v).ends_with(" - unpin"),
        "the console fonts have no minus sign: {:?}",
        button(&mut v)
    );
}

#[test]
fn the_button_and_x_unpin_the_selected_folder_when_the_one_shown_is_not_pinned() {
    let d = tree(&[("alpha/a.txt", ""), ("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![d.path().join("notes")]);
    let select = |v: &mut FilesView, name: &str| {
        let path = d.path().join(name);
        v.reselect(Some(path.clone()));
        assert_eq!(v.selected_path(), Some(path));
    };
    select(&mut v, "alpha");
    let buf = render(&mut v, 90, 14);
    assert!(row(&buf, 0).trim_end().ends_with("+ pin"), "{:?}", row(&buf, 0));
    assert!(screen(&buf).contains("+ or alt+p pins"), "{}", screen(&buf));
    assert!(
        !screen(&buf).contains("unpin"),
        "only the key that applies: {}",
        screen(&buf)
    );
    select(&mut v, "notes");
    let buf = render(&mut v, 90, 14);
    assert!(row(&buf, 0).trim_end().ends_with("− unpin"), "{:?}", row(&buf, 0));
    assert!(screen(&buf).contains("x unpins notes"), "{}", screen(&buf));
    assert!(!screen(&buf).contains("alt+p pins"), "{}", screen(&buf));
    // `+` still pins the folder shown, and then the button is about that one.
    assert!(v.on_key(typed('+')));
    assert_eq!(v.pins(), [d.path().join("notes"), d.path().to_path_buf()]);
    assert!(v.on_key(typed('x')));
    assert_eq!(v.pins(), [d.path().join("notes")], "the folder shown first");
    assert!(v.on_key(typed('x')));
    assert_eq!(v.pins(), &[] as &[PathBuf], "then the selected one");
}

#[test]
fn a_pin_key_on_a_pinned_folder_says_already_pinned_until_the_next_key() {
    let d = tree(&[("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![d.path().to_path_buf()]);
    assert!(v.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT)));
    assert_eq!(v.pins().len(), 1, "alt+p adds nothing");
    assert!(screen(&render(&mut v, 60, 12)).contains("already pinned · x unpins"));
    assert!(v.on_key(key(KeyCode::Down)));
    assert!(
        !screen(&render(&mut v, 60, 12)).contains("already pinned"),
        "the next key clears the notice"
    );
}

/// Gives the view the paths of the folder `dir`, without moving the project.
fn index_of(view: &mut FilesView, dir: &Path) {
    view.index = index::build(dir);
}

/// Moves the selection onto the tree row named `name`.
fn select_named(view: &mut FilesView, name: &str) {
    let at = (0..view.rows.len())
        .find(|&at| matches!(view.listing.row(view.rows[at]), Some(walk::Row::Entry(entry)) if entry.name == name))
        .expect("the row is listed");
    view.selected = at;
}

#[test]
fn shift_enter_on_a_folder_makes_it_the_view_root_and_enter_only_opens_it() {
    let d = tree(&[("sub/x.txt", "")]);
    let sub = d.path().join("sub");
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(key(KeyCode::Enter)));
    assert!(v.open.contains(&sub), "enter toggles the folder in the tree");
    assert_eq!(v.view_root, None, "and sets no root");
    let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(v.on_key(shift_enter));
    assert_eq!(v.view_root.as_deref(), Some(sub.as_path()));
    assert_eq!(v.dir, sub, "the view goes to the root");
    assert_eq!(v.lit.as_deref(), Some(sub.as_path()), "the row lights it");
    let buf = render(&mut v, 60, 12);
    assert!(
        v.roots.iter().any(|r| r.kind == roots::Kind::View && r.path == sub),
        "the roots row lists it as a view root"
    );
    assert!(!v.pins().contains(&sub), "it is not a pin");
    assert!(row(&buf, 0).contains("sub"), "the row shows it: {:?}", row(&buf, 0));
    assert_eq!(
        v.bars.crumbs.first().map(|c| c.2.clone()),
        Some(sub),
        "the breadcrumb starts at it"
    );
}

#[test]
fn alt_enter_sets_the_view_root_for_a_terminal_that_sends_plain_enter_for_shift_enter() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)));
    assert_eq!(v.view_root.as_deref(), Some(d.path().join("sub").as_path()));
}

#[test]
fn a_file_under_shift_enter_opens_it_as_enter_does() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)));
    assert_eq!(v.view_root, None);
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: d.path().join("a.txt"),
            line: None
        })
    );
}

#[test]
fn dot_clears_the_view_root_and_goes_back_to_the_session_folder() {
    let d = tree(&[("sub/x.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(v.view_root.is_some());
    assert!(v.on_key(typed('.')));
    assert_eq!(v.view_root, None);
    assert_eq!(v.dir, d.path(), "the session folder");
    assert_eq!(v.lit.as_deref(), Some(d.path()));
    render(&mut v, 60, 12);
    assert!(
        !v.roots.iter().any(|r| r.kind == roots::Kind::View),
        "the view root's entry goes with it"
    );
}

#[test]
fn the_name_search_covers_the_view_root_shown() {
    let d = tree(&[("a/x.rs", ""), ("sub/y.rs", "")]);
    let sub = d.path().join("sub");
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    select_named(&mut v, "sub");
    v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    index_of(&mut v, &sub);
    v.on_key(typed('/'));
    for c in "rs".chars() {
        v.on_key(typed(c));
    }
    let paths: Vec<&str> = v.found.iter().map(|f| v.index.entries[f.at].rel.as_str()).collect();
    assert_eq!(paths, ["y.rs"], "only the view root's files match, relative to it");
    v.on_key(key(KeyCode::Enter));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: sub.join("y.rs"),
            line: None
        }),
        "the match opens at its path under the view root"
    );
}

#[test]
fn the_contents_search_covers_the_view_root_shown() {
    let d = tree(&[("a/x.txt", "needle here\n"), ("sub/y.txt", "needle there\n")]);
    let sub = d.path().join("sub");
    let mut v = view_at(d.path(), vec![]);
    select_named(&mut v, "sub");
    v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    v.on_key(typed('/'));
    v.on_key(key(KeyCode::Tab));
    assert_eq!(v.mode, Mode::Contents);
    for c in "needle".chars() {
        v.on_key(typed(c));
    }
    for _ in 0..500 {
        v.pump_search();
        if v.hits.len() == 1 && v.live.as_ref().is_some_and(|live| !live.running()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let paths: Vec<&str> = v.hits.iter().map(|h| h.path.as_str()).collect();
    assert_eq!(paths, ["y.txt"], "the contents search reads only the view root");
    v.on_key(key(KeyCode::Enter));
    assert_eq!(
        v.take_request(),
        Some(ViewRequest::OpenEditView {
            path: sub.join("y.txt"),
            line: Some(1)
        })
    );
}

#[test]
fn a_changed_only_name_search_under_the_view_root_keeps_the_changed_files_of_it() {
    let d = tree(&[("sub/x.rs", ""), ("sub/z.rs", "")]);
    let sub = d.path().join("sub");
    let mut v = view_at(d.path(), vec![ch("sub/x.rs", ChangeKind::Modified, Some(1), Some(1))]);
    select_named(&mut v, "sub");
    v.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    index_of(&mut v, &sub);
    v.on_key(typed('c'));
    assert!(v.changed_only, "`c` in the list");
    v.on_key(typed('/'));
    for c in "rs".chars() {
        v.on_key(typed(c));
    }
    let paths: Vec<&str> = v.found.iter().map(|f| v.index.entries[f.at].rel.as_str()).collect();
    assert_eq!(
        paths,
        ["x.rs"],
        "the change list is the project's: x.rs under the view root is the changed one"
    );
}

/// The paths of the matches, in the order of the list.
fn matches_of(view: &FilesView) -> Vec<&str> {
    view.found
        .iter()
        .map(|found| view.index.entries[found.at].rel.as_str())
        .collect()
}

/// Types `text` into the search field, which `/` opens.
fn search_for(view: &mut FilesView, text: &str) {
    view.on_key(typed('/'));
    for c in text.chars() {
        view.on_key(typed(c));
    }
}

/// Ticks until the walk and the matching are done.
fn searched(view: &mut FilesView) {
    let until = Instant::now() + Duration::from_secs(20);
    while view.names_busy() {
        assert!(Instant::now() < until, "the search never ended");
        view.tick(Instant::now(), true);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_search_covers_the_folder_shown_and_follows_it() {
    let d = tree(&[
        ("top.pdf", ""),
        ("papers/2025/thesis/draft.pdf", ""),
        ("music/cover.pdf", ""),
    ]);
    let mut v = view_at(d.path(), vec![]);
    let papers = d.path().join("papers");
    v.go(papers.clone());
    search_for(&mut v, ".pdf");
    searched(&mut v);
    assert_eq!(matches_of(&v), ["2025/thesis/draft.pdf"], "only below the folder shown");
    let shown = screen(&render(&mut v, 60, 14));
    assert!(shown.contains("1 match in papers"), "it says which folder: {shown}");
    v.on_key(key(KeyCode::Enter));
    assert_eq!(
        v.take_request(),
        Some(crate::panel::side::open_request(papers.join("2025/thesis/draft.pdf"))),
        "and the match opens at its place below it"
    );
    // The folder above: the next search is there.
    v.go(d.path().to_path_buf());
    search_for(&mut v, ".pdf");
    searched(&mut v);
    assert_eq!(matches_of(&v).len(), 3, "{:?}", matches_of(&v));
    // Back: the paths read before are used again, no walk starts.
    v.on_key(key(KeyCode::Esc));
    v.go(papers);
    search_for(&mut v, ".pdf");
    assert!(v.walk.is_none(), "the folder's paths were kept");
    assert_eq!(matches_of(&v), ["2025/thesis/draft.pdf"]);
}

#[test]
fn matches_show_while_the_walk_goes_on_and_a_chosen_one_keeps_the_selection() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    let (walk, found) = index::Walk::stub(d.path().to_path_buf());
    v.index = index::Index::of(d.path().to_path_buf());
    v.walk = Some(walk);
    search_for(&mut v, "report");
    let shown = screen(&render(&mut v, 60, 14));
    assert!(shown.contains("0 scanned"), "{shown}");
    assert!(
        !shown.contains("no path matches"),
        "nothing is said to be missing yet: {shown}"
    );

    found.found(&["a/x.txt", "a/my-report.txt", "a/old-report.txt"]);
    assert!(v.tick(Instant::now(), true), "the matches are drawn at once");
    assert_eq!(matches_of(&v), ["a/my-report.txt", "a/old-report.txt"]);
    let shown = screen(&render(&mut v, 60, 14));
    assert!(shown.contains("3 scanned · 2 matches"), "{shown}");

    v.on_key(key(KeyCode::Down));
    found.found(&["report.txt"]);
    v.tick(Instant::now(), true);
    assert_eq!(
        matches_of(&v),
        ["report.txt", "a/my-report.txt", "a/old-report.txt"],
        "a better match goes first"
    );
    assert_eq!(v.selected, 2, "the selection stays on the match that was chosen");

    found.end(true);
    v.tick(Instant::now(), true);
    let shown = screen(&render(&mut v, 90, 14));
    assert!(
        shown.contains("cut at 4 paths · 3 matches in") && shown.contains("open a subfolder"),
        "a search that was cut short says so: {shown}"
    );
}

/// An `Enter` before the results: the walk can send what is below a folder before the folder itself, and the folder, the
/// better match, is what opens.
#[test]
fn an_early_enter_waits_for_a_match_in_a_name() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    let (walk, found) = index::Walk::stub(d.path().to_path_buf());
    v.index = index::Index::of(d.path().to_path_buf());
    v.walk = Some(walk);
    search_for(&mut v, "drafts");
    v.on_key(key(KeyCode::Enter));
    found.found(&["drafts/quarterly.txt"]);
    v.tick(Instant::now(), true);
    assert_eq!(v.take_request(), None, "a word of the path is not it yet");
    found.found(&["drafts.txt"]);
    v.tick(Instant::now(), true);
    assert_eq!(
        v.take_request(),
        Some(crate::panel::side::open_request(d.path().join("drafts.txt")))
    );
}

#[test]
fn esc_stops_the_walk_and_the_next_search_starts_it_again() {
    let d = tree(&[("deep/down/report.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let (walk, found) = index::Walk::stub(d.path().to_path_buf());
    v.index = index::Index::of(d.path().to_path_buf());
    v.walk = Some(walk);
    search_for(&mut v, "report");
    v.on_key(key(KeyCode::Esc));
    assert!(!found.found(&["late-report.txt"]), "the walk is gone");
    let shown = screen(&render(&mut v, 60, 14));
    assert!(shown.contains("the search was stopped"), "{shown}");
    assert!(shown.contains("r searches again"), "{shown}");
    assert_eq!(v.next_deadline(Instant::now(), true), None, "nothing runs");
    v.on_key(typed('r'));
    searched(&mut v);
    assert_eq!(matches_of(&v), ["deep/down/report.txt"]);
}

/// A key while a million paths are there and none is matched yet: the frame's slice, not the whole of them.
#[test]
fn a_key_never_waits_for_every_path_to_be_matched() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    v.index = index::Index {
        root: d.path().to_path_buf(),
        entries: (0..300_000)
            .map(|i| {
                index::Entry::new(
                    format!("Users/someone/Documents/folder-{}/Some-File-{i}.txt", i % 977),
                    false,
                )
            })
            .collect(),
        read_at: Some(Instant::now()),
        ..index::Index::default()
    };
    v.on_key(typed('/'));
    v.on_key(typed('e'));
    assert!(v.names_unranked(), "the key came back before the end");
    assert!(!v.found.is_empty(), "with the first matches");
    assert!(
        v.next_deadline(Instant::now(), true)
            .is_some_and(|at| at < Instant::now() + LOADING_POLL),
        "and the rest is matched at the next ticks"
    );
    searched(&mut v);
    assert_eq!(v.names_total(), 300_000);
    assert_eq!(v.found.len(), fuzzy::KEEP);
}

#[test]
fn the_changes_of_the_project_are_marked_in_a_search_above_it() {
    let d = tree(&[("work/app/src/a.rs", ""), ("work/other/a.rs", "")]);
    let mut v = view_at(d.path(), vec![ch("src/a.rs", ChangeKind::Modified, Some(1), Some(1))]);
    v.root = d.path().join("work/app");
    assert_eq!(v.change_key("work/app/src/a.rs").as_deref(), Some("src/a.rs"));
    assert_eq!(v.change_key("work/other/a.rs"), None);
    assert_eq!(v.change_key("work/app2/src/a.rs"), None);
    indexed(&mut v, d.path());
    v.root = d.path().join("work/app");
    v.focus_search();
    for c in "a.rs".chars() {
        v.on_key(typed(c));
    }
    let shown = screen(&render(&mut v, 44, 14));
    let line = |path: &str| {
        shown
            .lines()
            .find(|line| line.contains(path))
            .unwrap_or_else(|| panic!("{path} is listed: {shown}"))
    };
    assert!(line("work/app/src/a.rs").ends_with('M'), "{shown}");
    assert!(!line("work/other/a.rs").ends_with('M'), "{shown}");
}

/// A view hidden for ten minutes drops its project index (the largest thing it keeps); a shown one keeps it, and the
/// next search walks the project again. The deadline of the drop is the one wake a hidden view asks for.
#[test]
fn a_view_hidden_for_ten_minutes_drops_its_project_index() {
    let dir = tree(&[("a.txt", "x")]);
    let mut view = view_at(dir.path(), Vec::new());
    let t0 = Instant::now();
    view.index.entries = vec![index::Entry::new("a.txt".to_owned(), false)];
    view.tick(t0, false);
    view.tick(t0 + Duration::from_mins(9), false);
    assert_eq!(view.index.entries.len(), 1, "hidden for nine minutes: the index stays");
    assert_eq!(view.next_deadline(t0, false), Some(t0 + Duration::from_mins(10)));
    view.tick(t0 + Duration::from_mins(10), false);
    assert!(
        view.index.entries.is_empty(),
        "hidden for ten minutes: the index is dropped"
    );
    assert_eq!(view.next_deadline(t0 + Duration::from_mins(10), false), None);
    view.index.entries = vec![index::Entry::new("a.txt".to_owned(), false)];
    view.tick(t0 + Duration::from_mins(11), true);
    view.tick(t0 + Duration::from_mins(30), true);
    assert_eq!(view.index.entries.len(), 1, "shown: the index is kept");
}

/// The query outlives the index: back on the tab, the matches are looked up again instead of drawn as blank rows.
#[test]
fn a_query_left_in_a_view_hidden_for_ten_minutes_is_answered_again_when_it_is_shown() {
    let dir = tree(&[("needle.txt", "x")]);
    let mut view = view_at(dir.path(), Vec::new());
    indexed(&mut view, dir.path());
    view.query = Edit::new("needle");
    view.refind();
    assert_eq!(view.found.len(), 1);
    let t0 = Instant::now();
    view.tick(t0, false);
    view.tick(t0 + Duration::from_mins(10), false);
    assert_eq!(view.found.len(), 0, "the matches point into the index that is gone");
    view.tick(t0 + Duration::from_mins(11), true);
    let start = Instant::now();
    while view.found.is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the index is never read again"
        );
        std::thread::sleep(Duration::from_millis(5));
        view.tick(t0 + Duration::from_mins(11), true);
    }
    assert!(screen(&render(&mut view, 44, 16)).contains("needle.txt"));
}

/// Six files, the tree's selection on `d.txt`.
fn on_d() -> (tempfile::TempDir, FilesView) {
    let d = tree(&[
        ("a.txt", ""),
        ("b.txt", ""),
        ("c.txt", ""),
        ("d.txt", ""),
        ("e.txt", ""),
        ("sub/x.txt", ""),
    ]);
    let mut v = view_at(d.path(), vec![ch("d.txt", ChangeKind::Modified, Some(1), Some(1))]);
    select_named(&mut v, "d.txt");
    (d, v)
}

fn selected_name(v: &FilesView) -> String {
    v.selected_path()
        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// The project index is read behind the tree (`/` starts it, `r` too): when it lands, the row the operator is on stays.
/// It went back to `..`, so the next `enter` left the folder.
#[test]
fn an_index_that_lands_behind_the_tree_leaves_its_selection_alone() {
    let (_d, mut v) = on_d();
    v.on_key(typed('/'));
    v.on_key(key(KeyCode::Esc));
    assert_eq!(selected_name(&v), "d.txt", "a search left without a query");
    land_index(&mut v);
    assert_eq!(selected_name(&v), "d.txt", "the index landed");
    v.on_key(typed('c'));
    assert_eq!(
        selected_name(&v),
        "d.txt",
        "changed only keeps the changed file selected"
    );
    v.on_key(typed('c'));
    assert_eq!(selected_name(&v), "d.txt", "and so does showing everything again");
}

/// An edit or a command of the agent ends while the operator walks the matches: the folder is read again behind them.
#[test]
fn a_listing_that_lands_behind_the_matches_leaves_their_selection_alone() {
    let files: Vec<(String, &str)> = (0..30).map(|n| (format!("sub/hit-{n:02}.txt"), "")).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), *text)).collect();
    let d = tree(&files);
    let mut v = view_at(d.path(), vec![]);
    indexed(&mut v, d.path());
    v.on_key(typed('/'));
    for c in "hit".chars() {
        v.on_key(typed(c));
    }
    for _ in 0..20 {
        v.on_key(key(KeyCode::Down));
    }
    assert_eq!(v.selected, 20);
    v.on_key(key(KeyCode::Esc));
    read_here(&mut v);
    assert_eq!(v.selected, 20, "the listing has two rows, the matches thirty");
    v.on_key(typed('s'));
    assert_eq!(v.selected, 20, "the sort is the folder's");
    v.on_key(key(KeyCode::Enter));
    let opened = v.take_request();
    assert!(
        matches!(&opened, Some(ViewRequest::OpenEditView { path, .. }) if path.ends_with("sub/hit-20.txt")),
        "{opened:?}"
    );
}

/// With matches (or a menu) in the list, the tree's row of the same number is not on screen: no key may act on it.
#[test]
fn space_and_h_on_the_matches_do_not_fold_a_folder_nobody_sees() {
    let d = tree(&[("sub/needle.txt", ""), ("sub/needle2.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let sub = d.path().join("sub");
    v.open.insert(sub.clone());
    read_here(&mut v);
    indexed(&mut v, d.path());
    v.query = Edit::new("needle");
    v.refind();
    v.selected = 1;
    v.on_key(typed(' '));
    assert!(v.open.contains(&sub), "space is no fold there");
    v.on_key(typed('h'));
    assert!(v.open.contains(&sub), "h goes up, it folds nothing");
    assert_eq!(Some(v.dir()), d.path().parent());
}

/// The matches stand in place of the folder: a digit, a breadcrumb, `h` or the history moved the breadcrumb and left them.
#[test]
fn going_to_a_folder_with_a_query_in_the_field_shows_the_folder() {
    let d = tree(&[("sub/needle.txt", ""), ("top.txt", "")]);
    let search = |v: &mut FilesView| {
        indexed(v, d.path());
        v.query = Edit::new("needle");
        v.refind();
        assert_eq!(v.showing(), Showing::Names);
    };
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![d.path().join("sub")]);
    search(&mut v);
    v.on_key(typed('1'));
    assert_eq!(
        v.showing(),
        Showing::Tree,
        "1 is the folder already shown, behind the matches"
    );
    assert!(screen(&render(&mut v, 60, 16)).contains("top.txt"));
    let pin = v
        .roots
        .iter()
        .position(|root| root.kind == roots::Kind::Pin)
        .expect("a pin");
    search(&mut v);
    v.on_key(typed(
        char::from_digit(u32::try_from(pin + 1).expect("small"), 10).expect("a digit"),
    ));
    assert_eq!((v.showing(), v.dir()), (Showing::Tree, d.path().join("sub").as_path()));
    search(&mut v);
    v.on_key(typed('['));
    assert_eq!((v.showing(), v.dir()), (Showing::Tree, d.path()));
}

/// The search field's keys go to what is on screen: an open roots menu closes first.
#[test]
fn a_search_closes_the_roots_menu() {
    let (d, mut v) = on_d();
    v.set_pins(vec![d.path().join("sub")]);
    v.open_menu(Menu::Overflow);
    let lit = v.lit.clone();
    v.focus_search();
    assert_eq!(v.menu, None);
    v.on_key(typed('d'));
    v.on_key(key(KeyCode::Enter));
    assert_eq!(v.lit, lit, "enter opened no root");
}

#[test]
fn esc_closes_a_menu_on_the_row_the_list_had() {
    let (d, mut v) = on_d();
    v.set_pins(vec![d.path().join("sub")]);
    let before = v.selected;
    v.open_menu(Menu::Overflow);
    v.on_key(key(KeyCode::Down));
    v.on_key(typed(' '));
    assert_eq!(v.open.len(), 0, "space on a menu folds no folder under it");
    v.on_key(key(KeyCode::Esc));
    assert_eq!((v.selected, selected_name(&v)), (before, "d.txt".to_owned()));
}

/// The reason a folder shows no rows is the folder's: opening and leaving a field over it does not turn it into an empty
/// one.
#[test]
fn an_unreadable_folder_says_so_after_a_field_was_opened_and_left() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.apply_listing(
        d.path().to_path_buf(),
        walk::Listing::default(),
        Some("no permission".to_owned()),
    );
    for open in [typed('/'), KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)] {
        v.on_key(open);
        v.on_key(key(KeyCode::Esc));
        let shown = screen(&render(&mut v, 44, 16));
        assert!(shown.contains("no permission"), "{shown}");
    }
}

#[test]
fn roots_sharing_a_name_get_their_parent_for_every_kind() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let session = tmp.path().join("session");
    let repo = tmp.path().join("repo/engine");
    let extension = tmp.path().join("ext/engine");
    let pin = tmp.path().join("pin/engine");
    let view_root = tmp.path().join("view/engine");
    for dir in [&session, &repo, &extension, &pin, &view_root] {
        fs::create_dir_all(dir).expect("mkdir");
    }
    let mut view = FilesView::local(session, EditBaselines::default());
    view.root = repo;
    view.home = None;
    view.filesystem = Vec::new();
    view.drives = None;
    view.pins = vec![pin];
    view.view_root = Some(view_root);
    view.extensions = vec![roots::ExtensionRoot {
        label: "engine".to_owned(),
        path: extension,
    }];
    view.rebuild_roots();
    let labels: Vec<&str> = view.roots.iter().map(|root| root.label.as_str()).collect();
    assert_eq!(
        labels,
        ["session", "repo/engine", "pin/engine", "ext/engine", "view/engine"],
        "every root sharing a name gets its parent, the pin, the extension and the view root too"
    );
}

#[test]
fn marks_and_the_changed_only_filter_match_rows_by_path_not_by_name() {
    let d = tree(&[
        ("root-changed.txt", "changed\n"),
        ("keep.txt", "keep\n"),
        ("sub/root-changed.txt", "unchanged same name\n"),
        ("sub/deep/deep-changed.txt", "changed deeper\n"),
    ]);
    let mut v = view_at(
        d.path(),
        vec![
            ch("root-changed.txt", ChangeKind::Modified, Some(1), Some(0)),
            ch("sub/deep/deep-changed.txt", ChangeKind::Modified, Some(2), Some(0)),
        ],
    );
    for folder in ["sub", "sub/deep"] {
        v.open.insert(d.path().join(folder));
    }
    read_here(&mut v);
    let buf = render(&mut v, 44, 16);
    let lines: Vec<String> = screen(&buf).lines().map(str::to_owned).collect();
    let same_name: Vec<&String> = lines.iter().filter(|line| line.contains("root-changed.txt")).collect();
    assert_eq!(same_name.len(), 2, "{lines:#?}");
    let top = same_name
        .iter()
        .find(|line| line.starts_with("~ "))
        .copied()
        .cloned()
        .unwrap_or_default();
    assert!(
        top.ends_with('M'),
        "the changed top-level file has its mark and letter: {lines:#?}"
    );
    let deeper = same_name
        .iter()
        .find(|line| !line.starts_with("~ "))
        .copied()
        .cloned()
        .unwrap_or_default();
    assert!(
        !deeper.contains('~') && !deeper.ends_with('M'),
        "the unchanged same-named file under sub has no mark or letter: {deeper:?}"
    );
    let deep = lines
        .iter()
        .find(|line| line.contains("deep-changed.txt"))
        .cloned()
        .unwrap_or_default();
    assert!(
        deep.starts_with("    ~ ") && deep.ends_with('M'),
        "the changed file under open folders carries its mark and letter: {deep:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("deep") && line.ends_with('●')),
        "a folder under an open folder holding a change shows the dim dot: {lines:#?}"
    );
    assert!(v.on_key(typed('c')), "changed only on");
    let shown = screen(&render(&mut v, 44, 16));
    assert!(!shown.contains("keep.txt"), "the unchanged file is hidden: {shown}");
    assert!(
        shown.contains("deep-changed.txt"),
        "a changed file under an open folder stays: {shown}"
    );
    assert_eq!(
        shown.matches("root-changed.txt").count(),
        1,
        "only the changed one of the two same-named files stays: {shown}"
    );
}

#[test]
fn replacing_the_change_list_keeps_the_selected_child() {
    let d = tree(&[("a.txt", ""), ("b.txt", "b\n"), ("c.txt", "c\n")]);
    let mut v = view_at(
        d.path(),
        vec![
            ch("a.txt", ChangeKind::Modified, Some(1), Some(0)),
            ch("b.txt", ChangeKind::Modified, Some(1), Some(0)),
            ch("c.txt", ChangeKind::Modified, Some(1), Some(0)),
        ],
    );
    assert!(v.on_key(typed('c')), "changed only on");
    // Rows: `..`, a.txt, b.txt, c.txt: select b.txt.
    select_named(&mut v, "b.txt");
    assert_eq!(v.selected_path(), Some(d.path().join("b.txt")));
    v.set_changes(vec![
        ch("b.txt", ChangeKind::Modified, Some(1), Some(0)),
        ch("c.txt", ChangeKind::Modified, Some(1), Some(0)),
    ]);
    assert_eq!(
        v.selected_path(),
        Some(d.path().join("b.txt")),
        "the selection stays on b.txt when a.txt leaves the changed-only list"
    );
}

/// The text of the search field on screen row 2: the cells between its frame's start and the gap before `Names`.
fn search_field(buf: &Buffer, v: &FilesView) -> String {
    let end = v.bars.names.0.saturating_sub(1);
    (2..end)
        .map(|x| buf[(x, 2)].symbol().to_owned())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn attach_is_offered_only_where_a_file_is_selected() {
    let d = tree(&[("main.rs", "fn main() {}\n"), ("src/lib.rs", "")]);
    let mut v = view_at(d.path(), vec![]);
    let folder = v.listing.row_of(&d.path().join("src")).expect("src");
    let file = v.listing.row_of(&d.path().join("main.rs")).expect("main.rs");
    v.selected = file;
    let buf = render(&mut v, 40, 16);
    assert!(
        row(&buf, v.slots.act.y).contains("@ attach"),
        "{:?}",
        row(&buf, v.slots.act.y)
    );
    v.selected = folder;
    let buf = render(&mut v, 40, 16);
    let act = row(&buf, v.slots.act.y);
    assert!(
        act.contains("open") && !act.contains("@ attach"),
        "a folder takes no attach: {act:?}"
    );
    let _keep = searching(&mut v, "main", 2, vec![hit("main.rs", 1, "fn main() {}")]);
    let buf = render(&mut v, 40, 16);
    let act = row(&buf, v.slots.act.y);
    assert!(
        act.contains("open") && !act.contains("@ attach"),
        "a contents hit takes no attach: {act:?}"
    );
}

#[test]
fn the_roots_buttons_sit_on_a_button_surface() {
    let d = tree(&[("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![d.path().join("notes")]);
    let buf = render(&mut v, 60, 12);
    let surface = Theme::default().color(Token::TabStripBg);
    // The first chip is the session folder, which is lit; the second one is a plain button.
    let (chip, _, _) = v.bars.roots[1];
    assert_eq!(buf[(chip, 0)].bg, surface, "an unlit chip has the button surface");
    let pin = root_x(&v, Target::Pin);
    assert_eq!(buf[(pin, 0)].bg, surface, "`+ pin` has the button surface");
}

#[test]
fn the_overflow_button_sits_right_before_the_pin_button() {
    let d = tree(&[
        ("alpha-folder-name/a.txt", ""),
        ("bravo-folder-name/b.txt", ""),
        ("charlie-folder-name/c.txt", ""),
    ]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![
        d.path().join("alpha-folder-name"),
        d.path().join("bravo-folder-name"),
        d.path().join("charlie-folder-name"),
    ]);
    render(&mut v, 44, 12);
    assert!(v.visible_items < v.items.len(), "some roots do not fit in 44 columns");
    let overflow = root_x(&v, Target::Overflow);
    let (_, overflow_end, _) = *v
        .bars
        .roots
        .iter()
        .find(|(_, _, t)| *t == Target::Overflow)
        .expect("the overflow button");
    let pin = root_x(&v, Target::Pin);
    assert_eq!(overflow_end + 1, pin, "one blank cell between `…` and `+ pin`");
    assert!(overflow < pin, "the overflow button comes before the pin");
}

#[test]
fn a_fresh_tab_pin_button_is_normal_and_pins_the_session_folder() {
    let d = tree(&[("notes/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let theme = Theme::default();
    let buf = render(&mut v, 60, 12);
    let pin = root_x(&v, Target::Pin);
    assert_eq!(
        buf[(pin + 1, 0)].fg,
        theme.color(Token::Text),
        "the session folder is pinnable"
    );
    assert!(press_at(&mut v, pin, 0));
    assert_eq!(v.pins(), [d.path().to_path_buf()], "the session folder is pinned");
}

#[test]
fn a_menu_label_too_wide_for_the_menu_ends_with_an_ellipsis() {
    let d = tree(&[("alpha-folder-name/a.txt", ""), ("bravo-folder-name/b.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_pins(vec![
        d.path().join("alpha-folder-name"),
        d.path().join("bravo-folder-name"),
    ]);
    render(&mut v, 44, 12);
    v.menu = Some(Menu::Overflow);
    let buf = render(&mut v, 16, 12);
    let lines: Vec<String> = (0..12)
        .map(|y| row(&buf, y))
        .filter(|l| l.contains("folder-"))
        .collect();
    assert!(!lines.is_empty(), "the menu lists the pinned folders: {}", screen(&buf));
    for line in lines {
        assert!(line.ends_with('…'), "the cut label ends with an ellipsis: {line:?}");
    }
}

#[test]
fn the_search_placeholder_is_a_whole_word_or_ends_with_an_ellipsis() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    // 30 columns leave the field eight cells: the whole word `search` fits, `search t` does not.
    let buf = render(&mut v, 30, 12);
    assert_eq!(search_field(&buf, &v), "search", "{:?}", row(&buf, 2));
    // Seven columns leave five cells and no mode buttons: the word is cut.
    let buf = render(&mut v, 7, 10);
    let field: String = (2..7).map(|x| buf[(x, 2)].symbol()).collect();
    assert_eq!(field, "sear…", "{:?}", row(&buf, 2));
}

#[test]
fn an_unfocused_query_longer_than_its_field_ends_with_an_ellipsis() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.query = Edit::new("approval-with-a-very-long-query");
    let buf = render(&mut v, 30, 12);
    assert_eq!(search_field(&buf, &v), "approval…", "{:?}", row(&buf, 2));
}

#[test]
fn the_breadcrumb_separators_are_one_cell() {
    let d = tree(&[("one/two/a.txt", "")]);
    let mut v = view_at(d.path().join("one/two").as_path(), vec![]);
    render(&mut v, 60, 12);
    let crumbs = v.bars.crumbs.clone();
    assert!(crumbs.len() >= 3, "the path has folders: {crumbs:?}");
    for pair in crumbs.windows(2) {
        assert_eq!(
            pair[1].0 - pair[0].1,
            1,
            "one cell between {:?} and {:?}",
            pair[0].2,
            pair[1].2
        );
    }
}

#[test]
fn a_long_last_crumb_ends_with_an_ellipsis() {
    let name = "a-very-long-folder-name-that-does-not-fit-in-the-breadcrumb-row";
    let d = tree(&[(format!("{name}/a.txt").as_str(), "")]);
    let mut v = view_at(d.path().join(name).as_path(), vec![]);
    let buf = render(&mut v, 40, 12);
    let crumbs = row(&buf, 1);
    assert!(
        crumbs.ends_with('…'),
        "the cut last folder ends with an ellipsis: {crumbs:?}"
    );
}

#[test]
fn the_unicode_and_ascii_tiers_draw_folders_and_files_with_their_own_glyphs() {
    let d = tree(&[("src/x.rs", ""), ("main.rs", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.set_icon_mode(IconMode::Unicode);
    let buf = render(&mut v, 40, 12);
    // The list's first row is `..`; `src` and `main.rs` follow it.
    let top = v.slots.list.y + 1;
    assert_eq!(buf[(2, top)].symbol(), "▄", "the folder row: {:?}", row(&buf, top));
    assert_eq!(
        buf[(2, top + 1)].symbol(),
        "¶",
        "the file row: {:?}",
        row(&buf, top + 1)
    );
    v.set_icon_mode(IconMode::Ascii);
    let buf = render(&mut v, 40, 12);
    assert_eq!(buf[(2, top)].symbol(), "d", "the folder row: {:?}", row(&buf, top));
    assert_eq!(
        buf[(2, top + 1)].symbol(),
        ".",
        "the file row: {:?}",
        row(&buf, top + 1)
    );
}

/// What happens to the view in [`background_events_never_move_the_selection`]: a key of the operator, or something that
/// lands by itself.
#[derive(Debug, Clone)]
enum Event {
    Key(KeyEvent),
    Listing,
    Index,
    Changes(Vec<usize>),
    Draw(u16, u16),
}

const RACED: [&str; 7] = [
    "a.txt",
    "b/needle.rs",
    "b/c/needle.txt",
    "b/c/x.md",
    "d/needle/y.txt",
    "needle.txt",
    "z.txt",
];

fn event() -> impl proptest::strategy::Strategy<Value = Event> {
    use proptest::prelude::*;

    let keys = prop::sample::select(
        "jkgGlh [].1cs+x@e/ned"
            .chars()
            .map(typed)
            .chain(
                [
                    KeyCode::Up,
                    KeyCode::Down,
                    KeyCode::PageUp,
                    KeyCode::PageDown,
                    KeyCode::Enter,
                    KeyCode::Esc,
                    KeyCode::Tab,
                    KeyCode::Backspace,
                    KeyCode::Left,
                    KeyCode::Right,
                ]
                .map(key),
            )
            .chain([
                KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
                KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT),
            ])
            .collect::<Vec<_>>(),
    );
    prop_oneof![
        6 => keys.prop_map(Event::Key),
        1 => Just(Event::Listing),
        1 => Just(Event::Index),
        1 => prop::collection::vec(0..RACED.len(), 0..4).prop_map(Event::Changes),
        1 => (0u16..70, 0u16..24).prop_map(|(w, h)| Event::Draw(w, h)),
    ]
}

/// A walk of the folder shown that finds nothing until [`land_index`]: no real one starts, and it lasts as long as the
/// other end that is returned.
fn hold_index(v: &mut FilesView) -> index::Stub {
    let (walk, stub) = index::Walk::stub(v.scope().to_path_buf());
    v.walk = Some(walk);
    v.refresh = None;
    stub
}

/// The paths of the folder shown land at once, in place of the ones the view has.
fn land_index(v: &mut FilesView) {
    let stub = hold_index(v);
    v.refresh = Some(index::Index::of(v.scope().to_path_buf()));
    stub.entries(index::build(v.scope()).entries);
    stub.end(false);
    v.tick(Instant::now(), true);
}

/// What the selection is on, whatever the list shows.
fn under_selection(v: &FilesView) -> Option<String> {
    match v.showing() {
        Showing::Tree => v.selected_path().map(|path| path.display().to_string()),
        Showing::Menu => v.menu_roots().get(v.selected).map(|&at| v.roots[at].label.clone()),
        Showing::Names => v
            .found
            .get(v.selected)
            .map(|found| v.index.entries[found.at].rel.clone()),
        Showing::Contents => v.hits.get(v.hit_at).map(|hit| format!("{}:{}", hit.path, hit.line)),
    }
}

/// Every row the list shows, named as [`under_selection`] names it.
fn all_rows(v: &FilesView) -> Vec<String> {
    match v.showing() {
        Showing::Tree => v
            .rows
            .iter()
            .filter_map(|&row| match v.listing.row(row) {
                Some(walk::Row::Entry(entry)) => Some(entry.path.display().to_string()),
                _ => None,
            })
            .collect(),
        Showing::Menu => v.menu_roots().iter().map(|&at| v.roots[at].label.clone()).collect(),
        Showing::Names => v
            .found
            .iter()
            .map(|found| v.index.entries[found.at].rel.clone())
            .collect(),
        Showing::Contents => v.hits.iter().map(|hit| format!("{}:{}", hit.path, hit.line)).collect(),
    }
}

proptest::proptest! {
    #![proptest_config(spidair_testkit::hostile::cases())]

    /// Folder reads, the index and the change list land whenever their threads finish. In any interleaving with the
    /// operator's keys the row under the selection stays the same row while it is still listed, and the selection is
    /// always a row of the list.
    #[test]
    fn background_events_never_move_the_selection(events in proptest::collection::vec(event(), 1..60)) {
        let files: Vec<(&str, &str)> = RACED.iter().map(|path| (*path, "needle")).collect();
        let d = tree(&files);
        let mut v = view_at(d.path(), vec![]);
        let mut held = vec![hold_index(&mut v)]; // the index lands when the test says so
        for event in events {
            // Above the project (`h` goes there) lie the machine's own folders: an index of them takes minutes.
            if !v.scope().starts_with(d.path()) || !v.dir().starts_with(d.path()) {
                v.on_key(key(KeyCode::Esc));
                v.on_key(key(KeyCode::Esc));
                v.view_root = None;
                v.go(d.path());
                read_here(&mut v);
            }
            let before = under_selection(&v);
            let landed = !matches!(event, Event::Key(_));
            match &event {
                Event::Key(key) => {
                    v.on_key(*key);
                    v.take_request();
                    held.push(hold_index(&mut v));
                }
                Event::Listing => {
                    // The first listing of a visit has no selection to keep.
                    let dir = v.dir.clone();
                    let up = dir.parent().is_some();
                    if let Ok(listing) = walk::read(&dir, v.listing.sort_mode(), up, &v.open) {
                        v.apply_listing(dir, listing, None);
                    }
                    v.list_gen = v.new_ticket();
                }
                Event::Index => {
                    land_index(&mut v);
                    held.push(hold_index(&mut v));
                }
                Event::Changes(at) => v.set_changes(
                    at.iter().map(|&at| ch(RACED[at], ChangeKind::Modified, None, None)).collect(),
                ),
                Event::Draw(w, h) => {
                    render(&mut v, *w, *h);
                }
            }
            let len = v.seen();
            proptest::prop_assert!(v.index() < len.max(1), "{event:?}: row {} of {len}", v.index());
            if landed && let Some(before) = before && all_rows(&v).contains(&before) {
                proptest::prop_assert_eq!(under_selection(&v), Some(before), "moved by {:?}", event);
            }
        }
    }
}

#[test]
fn esc_in_the_search_field_stops_a_contents_search_and_keeps_what_it_found() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    let hit = search::Hit {
        path: "a.rs".to_owned(),
        line: 1,
        text: "a needle".to_owned(),
    };
    let tx = searching(&mut v, "needle", 3, vec![hit]);
    v.focus = Focus::Search;
    v.tick(Instant::now(), true);
    assert!(v.searching());
    let shown = screen(&render(&mut v, 60, 16));
    assert!(shown.contains("esc stops the search"), "{shown}");
    assert!(
        !shown.contains("stopped"),
        "a running search is not said to be stopped: {shown}"
    );
    v.on_key(key(KeyCode::Esc));
    assert!(!v.searching(), "stopped");
    assert_eq!(v.hits.len(), 1, "what was found stays");
    tx.send(search::Msg::Hit(v.hits[0].clone())).ok();
    v.tick(Instant::now(), true);
    assert_eq!(v.hits.len(), 1, "and nothing more is taken");
    let shown = screen(&render(&mut v, 60, 16));
    assert!(
        shown.contains("stopped") && !shown.contains("esc stops the search"),
        "{shown}"
    );
}

/// A long text pasted by mistake: the fields take its start, and drawing measures them once.
#[test]
fn a_paste_is_cut_to_what_a_field_can_mean() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    v.focus_search();
    assert!(v.paste_search(&"x".repeat(100_000)));
    assert_eq!(v.query.text.len(), 500);
    let shown = screen(&render(&mut v, 60, 16));
    assert!(shown.contains("xxxxxxxxxx"), "{shown}");
    // A field too short for its text shows the end, where the cursor is.
    v.query = Edit::new("");
    v.paste_search(&format!("{}END", "z".repeat(200)));
    let shown = screen(&render(&mut v, 60, 16));
    assert!(shown.contains("zzzzzEND"), "{shown}");
    v.edit.text.clear();
    v.edit.at = 0;
    v.paste_path(&"y".repeat(100_000));
    assert_eq!(v.edit.text.len(), 4096);
}

/// Back to a folder whose first read is still on its way, then on to a third: the read of the second folder, which comes last, is
/// not taken for the third's.
#[test]
fn a_late_read_of_a_folder_that_was_left_is_dropped() {
    let d = tree(&[("one/a.txt", ""), ("two/b.txt", ""), ("three/c.txt", "")]);
    let [one, two, three] = ["one", "two", "three"].map(|name| d.path().join(name));
    let mut v = view_at(d.path(), vec![]);
    v.show(one.clone());
    v.show(two.clone());
    let ticket = v.list_gen;
    v.show(one);
    v.show(three.clone());
    assert_ne!(v.list_gen, ticket, "each read has a number of its own");
    loaded(&mut v);
    let read = Read {
        ticket,
        path: two.clone(),
        listing: Box::new(walk::read(&two, v.listing.sort_mode(), true, &v.open).expect("read")),
        error: None,
    };
    v.tx.send(read).expect("the view listens");
    v.tick(Instant::now(), true);
    assert_eq!(v.dir(), three);
    assert_eq!(all_rows(&v), [three.join("c.txt").display().to_string()]);
}

/// The listing of a folder whose share is gone never comes: one thread waits for it, nothing animates, and a hidden
/// tab asks for no wake-up.
#[test]
fn a_folder_that_never_lists_is_read_once_and_costs_nothing_hidden() {
    let d = tree(&[("sub/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    let sub = d.path().join("sub");
    v.dir = sub.clone();
    v.tickets = 7;
    v.reading.insert(sub.clone(), 7);
    v.list_gen = 99;
    v.refresh();
    v.refresh();
    v.refresh();
    assert_eq!(
        (v.list_gen, v.read_again),
        (7, true),
        "the read in flight is the one waited for"
    );
    let later = Instant::now() + folders::LIMIT * 2;
    v.loading = true;
    v.loading_since = Instant::now();
    v.tick(later, false);
    assert!(!SideView::loading(&v), "nothing animates");
    v.drives = None;
    assert_eq!(v.next_deadline(later, false), None, "hidden: no wake-up");
    let shown = v.next_deadline(later, true).expect("shown: still looked for");
    assert!(shown >= later + Duration::from_secs(1), "slowly");
    // It answers after all: taken, and read once more for the changes asked meanwhile.
    v.tx.send(Read {
        ticket: 7,
        path: sub,
        listing: Box::default(),
        error: None,
    })
    .unwrap();
    v.tick(later, true);
    assert_eq!((v.list_gen, v.read_again), (8, false));
}

/// A dead share: the folder named `pinned` never answers on its own.
fn dead_share(path: &Path) -> Option<bool> {
    if path.ends_with("pinned") {
        std::thread::park();
    }
    fs::metadata(path).ok().map(|meta| meta.is_dir())
}

/// A view with three pins, the first on a share that has not answered, drawn; then the share answers "nothing there",
/// which nothing has taken yet.
fn late_answer(d: &tempfile::TempDir) -> (FilesView, [PathBuf; 3]) {
    let pins = ["pinned", "one", "two"].map(|name| d.path().join(name));
    let mut v = view_at(d.path(), vec![]);
    v.folders = folders::Folders::asking(dead_share);
    v.set_pins(pins.to_vec());
    let later = Instant::now() + folders::LIMIT * 2;
    v.tick(later, true);
    render(&mut v, 80, 12);
    v.folders.arrives(&pins[0], Some(false));
    (v, pins)
}

#[test]
fn a_digit_and_a_right_click_mean_the_button_on_the_screen_when_an_answer_is_waiting() {
    let d = tree(&[("pinned/p.txt", ""), ("one/a.txt", ""), ("two/b.txt", "")]);
    let (mut v, pins) = late_answer(&d);
    let at = v.roots.iter().position(|r| r.path == pins[1]).expect("one is listed");
    let button = v
        .items
        .iter()
        .position(|i| *i == roots::Item::Root(at))
        .expect("one has a button");
    let digit = char::from_digit(u32::try_from(button + 1).unwrap(), 10).expect("a digit button");
    assert!(v.on_key(typed(digit)));
    assert_eq!(
        v.lit.as_deref(),
        Some(pins[1].as_path()),
        "the folder the button showed"
    );

    let (mut v, pins) = late_answer(&d);
    let right = mouse(MouseEventKind::Down(MouseButton::Right), root_x_of(&v, &pins[1]), 0);
    assert!(v.on_mouse(right, Rect::new(0, 0, 80, 16), Wheel::default()));
    assert_eq!(
        v.pins(),
        [pins[0].clone(), pins[2].clone()],
        "that pin went, and no other"
    );
    // The next tick takes the answer: the missing folder's button goes then.
    v.tick(Instant::now(), true);
    assert!(!v.roots.iter().any(|r| r.path == pins[0]));
}

/// While the names are still being walked, the search field says how to stop.
#[test]
fn a_name_search_under_way_says_that_esc_stops_it() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    search_for(&mut v, "a");
    assert!(v.names_busy(), "nothing was taken from the walk yet");
    let now = Instant::now();
    assert_eq!(
        v.next_deadline(now, false),
        Some(now + LOADING_POLL),
        "the walk is looked at again"
    );
    let shown = screen(&render(&mut v, 60, 16));
    assert!(shown.contains("esc stops the search"), "{shown}");
    searched(&mut v);
    let shown = screen(&render(&mut v, 60, 16));
    assert!(!shown.contains("esc stops the search"), "{shown}");
}

/// A hidden view asks to be woken when its paths are due to be dropped, not before.
#[test]
fn a_hidden_view_with_names_wakes_up_when_they_are_due() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    search_for(&mut v, "a");
    searched(&mut v);
    let now = Instant::now();
    v.tick(now, false);
    assert_eq!(v.next_deadline(now, false), Some(now + INDEX_HIDDEN_TTL));
}

/// A contents search that read to the end says its counts and no more.
#[test]
fn a_search_that_ran_to_the_end_is_not_said_to_be_stopped() {
    let d = tree(&[]);
    let mut v = view_at(d.path(), vec![]);
    let tx = searching(&mut v, "needle", 3, vec![]);
    tx.send(search::Msg::Done {
        matches: 0,
        capped: false,
    })
    .unwrap();
    v.tick(Instant::now(), true);
    assert!(!v.searching(), "over");
    let shown = screen(&render(&mut v, 60, 16));
    assert!(shown.contains("0 matches") && !shown.contains("stopped"), "{shown}");
}

/// A terminal that ends a pasted line with a lone CR: the field takes the words, not a space for the line end.
#[test]
fn a_pasted_line_end_of_a_lone_cr_is_no_part_of_the_query() {
    let d = tree(&[("a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.focus_search();
    assert!(v.paste_search("a.txt\r"));
    assert_eq!(v.query.text, "a.txt");
}

#[test]
fn ctrl_u_clears_the_search_field_while_a_plain_u_is_text() {
    let dir = tree(&[("a.txt", "hello")]);
    let mut v = view_at(dir.path(), Vec::new());
    v.focus_search();
    for c in "hello".chars() {
        v.on_key(typed(c));
    }
    assert_eq!(v.query.text, "hello");
    v.on_key(typed('u'));
    assert_eq!(v.query.text, "hellou", "a plain u is typed into the query");
    v.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(v.query.text, "", "ctrl+u clears the query");
    assert_eq!(
        v.query.at, 0,
        "and the cursor goes to its start, so the next letter is the start"
    );
    // A ctrl key that is no ctrl+u stays the field's own: it types nothing.
    for c in "abc".chars() {
        v.on_key(typed(c));
    }
    v.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert_eq!(v.query.text, "abc", "ctrl+a is not a letter typed in");
}

/// The waiting Tab completes only in the path field, with the same text and the same cursor; any other of the three
/// drops it and leaves the field as it is, although the folder is known to be there.
#[test]
fn complete_waiting_needs_the_path_field_the_same_text_and_the_same_cursor() {
    let d = tree(&[("alpha.txt", ""), ("beta.txt", "")]);
    let root = d.path().to_path_buf();
    let root_text = root.display().to_string();
    let known = |v: &mut FilesView| {
        let now = Instant::now();
        v.folders.arrives(&root, Some(true));
        v.folders.pump(now);
        assert_eq!(v.folders.is_there(&root), There::Yes, "the folder is known to be there");
    };

    // The same text and cursor in another field: no completion, the Tab is dropped.
    let mut v = view_at(&root, vec![]);
    known(&mut v);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root_text}/al"));
    v.on_key(key(KeyCode::Esc));
    v.tab_waits = Some((v.edit.text.clone(), v.edit.at));
    assert!(!v.complete_waiting(), "the path field does not have the keys");
    assert_eq!(v.edit.text, format!("{root_text}/al"));
    assert!(v.tab_waits.is_none());

    // In the path field with a matching cursor but other text of the same length: no completion.
    let mut v = view_at(&root, vec![]);
    known(&mut v);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root_text}/be"));
    let at = v.edit.at;
    v.edit = Edit::new(format!("{root_text}/al"));
    v.edit.at = at;
    v.tab_waits = Some((format!("{root_text}/be"), at));
    assert!(!v.complete_waiting(), "the text changed since the Tab was pressed");
    assert_eq!(v.edit.text, format!("{root_text}/al"));
    assert!(v.tab_waits.is_none());

    // In the path field with the same text but another cursor: no completion.
    let mut v = view_at(&root, vec![]);
    known(&mut v);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new(format!("{root_text}/al"));
    let at = v.edit.at;
    v.edit.at = at - 1;
    v.tab_waits = Some((v.edit.text.clone(), at));
    assert!(!v.complete_waiting(), "the cursor moved since the Tab was pressed");
    assert_eq!(v.edit.text, format!("{root_text}/al"));
    assert!(v.tab_waits.is_none());
}

/// A path whose only separator is the first character names the root folder, not the session folder.
#[cfg(unix)]
#[test]
fn a_name_after_the_root_separator_is_in_the_root_folder() {
    let d = tree(&[("alpha.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    v.edit = Edit::new("/al".to_owned());
    assert_eq!(
        v.folder_typed(),
        Some(PathBuf::from("/")),
        "the folder before the name is the root, not the session folder"
    );
    assert_ne!(v.folder_typed(), Some(d.path().to_path_buf()));
}

#[test]
fn the_path_field_keeps_what_is_typed_and_lets_other_keys_pass() {
    let d = tree(&[("one/a.txt", "")]);
    let mut v = view_at(d.path(), vec![]);
    assert!(v.on_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)));
    v.edit = Edit::new("");
    v.error = Some("old".into());
    assert!(v.on_key(key(KeyCode::Char('o'))), "the key is the field's");
    assert_eq!((v.edit.text.as_str(), v.error.as_deref()), ("o", None));
    v.error = Some("old".into());
    assert!(!v.on_key(key(KeyCode::F(5))));
    assert_eq!(v.error.as_deref(), Some("old"));
}
