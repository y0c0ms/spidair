//! The hosted PDF through the app: mouse events and the frame's kitty writes, as the UI loop delivers them
//! ([`App::handle_terminal`] and [`App::draw`]). The view is registered with [`App::with_side_views`] and hosted by the
//! Canvas tab, selected by the saved layout. Its pages are a PNG the view draws (no helper runs: see
//! `PdfView::open_test_document`), and its images use the kitty plan.

use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::app::App;
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::side::SideView;
use spidair_tui::theme::Theme;
use tempfile::TempDir;

use crate::highlight;
use crate::toolbar::Mode;
use crate::view::PdfView;

const WIDTH: u16 = 240;
const HEIGHT: u16 = 40;
/// Long enough for the column's slide to end.
const SETTLE: Duration = Duration::from_secs(10);
/// How long a page picture may take to decode on its worker thread.
const DECODE_WAIT: Duration = Duration::from_secs(10);

/// A small PNG for each page.
fn picture() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(64, 80, image::Rgb([250, 250, 248]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("a PNG");
    out.into_inner()
}

/// An app with the PDF tab selected and expanded, on a two-page `thesis.pdf` in `dir`. The terminal takes kitty graphics.
pub(crate) fn app_with_pdf(dir: &TempDir) -> App {
    app_with_pdf_view(dir, |_| {})
}

/// [`app_with_pdf`], with `prepare` set up the view before it is registered.
fn app_with_pdf_view(dir: &TempDir, prepare: impl FnOnce(&mut PdfView)) -> App {
    let caps = Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    let mut view = PdfView::new();
    view.set_image_caps(ImageMode::On, caps);
    view.open_test_document(&dir.path().join("thesis.pdf"), 2, picture());
    prepare(&mut view);
    let mut app = App::new(Theme::default())
        .with_side_layout(false, Some("pdf".into()), Box::new(|_, _| {}))
        .with_side_views(vec![Box::new(view)]);
    // The PDF is hosted by the Canvas tab: its file is the tab's shown entry.
    app.diagrams_mut()
        .expect("the diagrams view")
        .show_hosted("pdf", "thesis.pdf");
    // A restored expanded column is held as the rail on the empty welcome screen; the operator's own toggle (alt+\\,
    // twice: collapse, then expand) opens it for them.
    let now = Instant::now();
    for _ in 0..2 {
        let alt_backslash = KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT);
        assert_eq!(app.handle_terminal(Event::Key(alt_backslash), now), None);
    }
    // The tab switch slides the column in; the slide ends before the test looks at the toolbar's cells.
    app.tick(now + SETTLE);
    app
}

/// Draws the app into the terminal and returns its cells' symbols, row by row.
pub(crate) fn draw(app: &mut App) -> Vec<Vec<String>> {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buf[(x, y)].symbol().to_owned()).collect())
        .collect()
}

/// The cell `(column, row)` where `needle` starts on the screen, `None` when it is not there. A cell holds one symbol,
/// so the needle starts at a cell whose symbols, joined, begin with it.
fn find(rows: &[Vec<String>], needle: &str) -> Option<(u16, u16)> {
    rows.iter().enumerate().find_map(|(y, cells)| {
        let column = (0..cells.len()).find(|&x| cells[x..].concat().starts_with(needle))?;
        Some((u16::try_from(column).ok()?, u16::try_from(y).ok()?))
    })
}

/// The row of the toolbar: the one with the mode labels on it.
pub(crate) fn toolbar_row(rows: &[Vec<String>]) -> u16 {
    let dump: Vec<String> = rows.iter().map(|r| r.concat()).collect();
    find(rows, "Highlight")
        .unwrap_or_else(|| panic!("DUMP\n{}", dump.join("\n")))
        .1
}

/// The cell of a mode's label on the toolbar row.
pub(crate) fn segment(rows: &[Vec<String>], label: &str) -> (u16, u16) {
    let y = toolbar_row(rows);
    let (x, _) = find(&rows[usize::from(y)..=usize::from(y)], label).expect("the mode's segment on the toolbar");
    (x, y)
}

/// Sends one mouse event through the app, as the UI loop does, and checks it asks for no command.
pub(crate) fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
    let ev = MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(app.handle_terminal(Event::Mouse(ev), Instant::now()), None);
}

/// A click (a press and a release on one cell).
pub(crate) fn click(app: &mut App, cell: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), cell);
    mouse(app, MouseEventKind::Up(MouseButton::Left), cell);
}

/// The mode of the PDF tab.
fn mode(app: &App) -> Mode {
    app.side().view::<PdfView>().expect("the PDF tab").mode()
}

/// Draws until the frame writes a kitty placement, and returns the kitty writes of that frame.
fn kitty_placements(app: &mut App) -> Vec<u8> {
    let start = Instant::now();
    loop {
        draw(app);
        if let Some(bytes) = app.take_kitty_write()
            && String::from_utf8_lossy(&bytes).contains("a=p,")
        {
            return bytes;
        }
        assert!(start.elapsed() < DECODE_WAIT, "a page placement within the decode wait");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The 1-based rows of the kitty placements in `bytes`: each placement is written at the cursor position its escape
/// `ESC [ row ; col H` names, between `ESC 7` and `ESC 8`.
fn placement_rows(bytes: &[u8]) -> Vec<u16> {
    let text = String::from_utf8_lossy(bytes);
    text.split("\x1b7")
        .filter(|chunk| chunk.contains("a=p,"))
        .map(|chunk| {
            let at = chunk.find("\x1b[").expect("a cursor position before the placement");
            let rest = &chunk[at + 2..];
            let row = rest.split(';').next().expect("a row");
            row.parse::<u16>().expect("a numeric row")
        })
        .collect()
}

#[test]
fn a_drag_in_pen_mode_with_the_mouse_draws_a_stroke() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf(&dir);
    let rows = draw(&mut app);
    click(&mut app, segment(&rows, "Pen"));
    assert_eq!(mode(&app), Mode::Pen);
    // The page's first rows: a press, a drag across them and the release.
    let rows = draw(&mut app);
    let y = toolbar_row(&rows) + 2;
    let (x, _) = segment(&rows, "Pen");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), (x, y));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), (x + 6, y + 1));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), (x + 6, y + 1));
    let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads");
    assert_eq!(saved.marks.len(), 1, "the drag is one stroke on the page");
    let [left, _, right, _] = saved.marks[0].bounds();
    assert!(right > left, "the drag keeps its points");
}

#[test]
fn a_click_on_each_toolbar_segment_selects_its_mode_once() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf(&dir);
    for (label, expected) in [
        ("Erase", Mode::Erase),
        ("Highlight", Mode::Highlight),
        ("Scroll", Mode::Scroll),
        ("Pen", Mode::Pen),
    ] {
        let rows = draw(&mut app);
        click(&mut app, segment(&rows, label));
        assert_eq!(mode(&app), expected, "a click on {label}");
    }
}

#[test]
fn a_press_on_a_toolbar_segment_that_moves_before_the_release_still_selects_it() {
    // The side column's body press is a text selection unless the view takes it: a release on the same cell is then a
    // click, but a move to the next cell before the release makes the press a selection and the mode never changes.
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf(&dir);
    let rows = draw(&mut app);
    let (x, y) = segment(&rows, "Erase");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), (x, y));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), (x + 1, y));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), (x + 1, y));
    assert_eq!(mode(&app), Mode::Erase, "the press on Erase selects it");
}

#[test]
fn a_click_on_the_pen_mark_opens_the_picker_once() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf(&dir);
    let rows = draw(&mut app);
    click(&mut app, segment(&rows, "Erase"));
    let rows = draw(&mut app);
    let mark = find(&rows, "px").expect("the pen mark shows the width");
    click(&mut app, mark);
    assert_eq!(mode(&app), Mode::Pen, "the mark selects the pen");
    let rows = draw(&mut app);
    assert!(
        find(&rows, "colours").is_some(),
        "the picker is drawn after one click on the mark"
    );
}

#[test]
fn with_the_picker_open_no_page_placement_covers_its_rows() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf(&dir);
    let rows = draw(&mut app);
    click(&mut app, segment(&rows, "Pen"));
    // The page's picture is on the terminal before the picker opens; the writes of the frames before it are not the
    // picker's, so they are taken away.
    kitty_placements(&mut app);
    let rows = draw(&mut app);
    let mark = find(&rows, "px").expect("the pen mark");
    app.take_kitty_write();
    click(&mut app, mark);
    let bytes = kitty_placements(&mut app);
    let rows = draw(&mut app);
    let (_, picker_top) = find(&rows, "colours").expect("the picker is drawn");
    let picker_bottom = picker_top + 3;
    let covered: Vec<u16> = placement_rows(&bytes)
        .into_iter()
        .filter(|row| *row <= picker_bottom)
        .collect();
    assert!(
        covered.is_empty(),
        "no placement starts on the picker's rows (1-based {}..={}): {covered:?}",
        picker_top + 1,
        picker_bottom
    );
}

/// The page's two text columns: one line box down the left half of the page, one down the right half.
const LEFT_LINE: [f32; 4] = [0.0, 0.0, 306.0, 792.0];
const RIGHT_LINE: [f32; 4] = [306.0, 0.0, 612.0, 792.0];

/// An app with the PDF tab on a two-column page: the page's lines have their boxes, Highlight is the mode.
fn app_with_columns(dir: &TempDir) -> App {
    let mut app = app_with_pdf_view(dir, |view| {
        view.set_test_lines(0, &[("left line", LEFT_LINE), ("right line", RIGHT_LINE)]);
    });
    let rows = draw(&mut app);
    click(&mut app, segment(&rows, "Highlight"));
    assert_eq!(mode(&app), Mode::Highlight);
    app
}

/// The cells of the page's left and right edges, on the row under the toolbar (the page area's second row): the left one
/// is the page's first column, the right one is at the terminal's right edge, inside the page area.
fn page_cells(rows: &[Vec<String>]) -> ((u16, u16), (u16, u16)) {
    let (scroll_x, y) = segment(rows, "Scroll");
    let y = y + 2;
    ((scroll_x - 1, y), (WIDTH - 4, y))
}

#[test]
fn a_drag_in_highlight_mode_selects_the_lines_its_boxes_cover() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_columns(&dir);
    let rows = draw(&mut app);
    let (left, _) = page_cells(&rows);
    // A press in the left column and a drag that stays in it: the left line is picked, the right one is not.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), left);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        (left.0 + 2, left.1 + 1),
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        (left.0 + 2, left.1 + 1),
    );
    let rows = draw(&mut app);
    assert!(
        find(&rows, "p1.t1 ").is_some() || find(&rows, "p1.t1 ·").is_some(),
        "the hint names line 1 only"
    );
    assert!(find(&rows, "t1–t2").is_none(), "the right column's line is not picked");
    assert_eq!(
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
            Instant::now()
        ),
        None
    );
    let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads");
    assert_eq!(saved.highlights.len(), 1, "n keeps the selection");
    assert_eq!(saved.highlights[0].lines, vec![0]);
    assert_eq!(saved.highlights[0].quote, "left line");
}

#[test]
fn a_drag_across_both_columns_selects_both_lines_and_ask_names_them() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_columns(&dir);
    let rows = draw(&mut app);
    let (left, right) = page_cells(&rows);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), left);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), right);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), right);
    let rows = draw(&mut app);
    let hint: Vec<String> = rows.iter().map(|r| r.concat()).filter(|l| l.contains("ask")).collect();
    assert!(find(&rows, "p1.t1–t2").is_some(), "the hint names both lines: {hint:?}");
    assert_eq!(
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
            Instant::now()
        ),
        None
    );
    let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads");
    assert_eq!(saved.highlights[0].lines, vec![0, 1]);
    assert_eq!(saved.highlights[0].quote, "left line right line");
}

/// The agent's `document` call (pdf-agent) while the operator types in the prompt and another tab is shown: the PDF tab
/// comes to the front with the text found and marked, and the next letter he types goes on into the prompt (`h` would
/// switch the PDF tab to Highlight if the tab had the keys).
#[test]
fn an_agent_call_shows_the_pdf_and_the_keys_stay_in_the_prompt() {
    use spidair_tui::app::UiRequest;
    use spidair_tui::panel::side::document::{DocCall, DocRequest, Target};

    let dir = tempfile::tempdir().expect("a temp dir");
    let pdf = dir.path().join("thesis.pdf");
    std::fs::write(&pdf, b"%PDF-1.7").expect("a file to open");
    let mut app = app_with_pdf_view(&dir, |view| {
        view.set_test_lines(0, &[("Introduction", [72.0, 72.0, 200.0, 84.0])]);
        view.set_test_lines(1, &[("Results", [72.0, 72.0, 140.0, 84.0])]);
    });
    let (reply, _) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::OpenView {
            name: "git".into(),
            by_operator: false,
            reply,
        },
        Instant::now(),
    );
    assert_eq!(app.side().current_id(), Some("git"));
    let typed = |app: &mut App, c: char| {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert_eq!(app.handle_terminal(Event::Key(key), Instant::now()), None);
    };
    typed(&mut app, 'o');
    let request = DocRequest {
        open: Some(pdf),
        at: Some(Target::Text("results".into())),
        mark: Some(String::new()),
        ..DocRequest::default()
    };
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    app.handle_ui(UiRequest::Document(DocCall::new(request, reply)), Instant::now());
    let answer = answer.try_recv().expect("answered");
    assert_eq!(answer, "thesis.pdf p2/2 100% · found p2.t1 \"Results\" · marked");
    assert_eq!(
        app.side().current_id(),
        Some("diagrams"),
        "the tab that shows PDFs is in front"
    );
    assert!(!app.side().focused(), "the side panel did not take the keys");
    typed(&mut app, 'h');
    assert_eq!(mode(&app), Mode::Scroll, "the letter did not reach the PDF tab");
    assert_eq!(app.editor_mut().text(), "oh", "it went on into the prompt");
}

/// Review of 30 Dec, B1: the keys are in the Files tab's search while a call comes. The PDF stays behind (its tab gets the
/// dot and the answer says so), so what is typed on goes into the search: as keys of the PDF tab a `w` writes the PDF.
#[test]
fn an_agent_call_leaves_a_side_field_its_keys_and_the_typing_never_reaches_the_pdf() {
    use spidair_tui::app::UiRequest;
    use spidair_tui::panel::side::document::{DocCall, DocRequest, Target};

    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf_view(&dir, |view| {
        view.set_test_lines(0, &[("Introduction", [72.0, 72.0, 200.0, 84.0])]);
    });
    let press = |app: &mut App, code: KeyCode, modifiers: KeyModifiers| {
        app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    };
    draw(&mut app);
    press(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(app.side().modal(), "the search of the Files tab has the keys");
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let request = DocRequest {
        at: Some(Target::Text("introduction".into())),
        mark: Some(String::new()),
        ..DocRequest::default()
    };
    app.handle_ui(UiRequest::Document(DocCall::new(request, reply)), Instant::now());
    for c in "hp".chars() {
        press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    assert_eq!(mode(&app), Mode::Scroll, "the letters did not reach the PDF tab");
    assert_eq!(app.side().current_id(), Some("files"), "the search stays in front");
    assert!(app.side().modal(), "with its keys");
    assert!(app.side().is_unseen("diagrams"), "the Canvas tab has the dot");
    let answer = answer.try_recv().expect("answered");
    assert!(answer.contains("marked") && answer.contains("not in front"), "{answer}");
}

/// The keys on the Files tab's list, no field open: the PDF comes to the front, and the keys go to the prompt, not to it.
#[test]
fn an_agent_call_over_a_focused_list_shows_the_pdf_and_gives_the_keys_to_the_prompt() {
    use spidair_tui::app::UiRequest;
    use spidair_tui::panel::side::document::{DocCall, DocRequest, Target};

    let dir = tempfile::tempdir().expect("a temp dir");
    let mut app = app_with_pdf_view(&dir, |_| {});
    let press = |app: &mut App, c: char, modifiers: KeyModifiers| {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers)), Instant::now());
    };
    draw(&mut app);
    press(&mut app, '3', KeyModifiers::ALT);
    assert!(app.side().focused());
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let request = DocRequest {
        at: Some(Target::Page(1)),
        ..DocRequest::default()
    };
    app.handle_ui(UiRequest::Document(DocCall::new(request, reply)), Instant::now());
    assert_eq!(app.side().current_id(), Some("diagrams"));
    press(&mut app, 'h', KeyModifiers::NONE);
    assert_eq!(mode(&app), Mode::Scroll, "the letter did not reach the PDF tab");
    assert_eq!(app.editor_mut().text(), "h");
}

/// Writes the `SyncTeX` file of `thesis.pdf` in `dir`: line 40 of `thesis.tex` all down page 1, line 80 on page 2.
fn write_synctex(dir: &TempDir) -> std::path::PathBuf {
    let tex = dir.path().join("thesis.tex");
    let text = (1..=100)
        .map(|n| format!("SOURCE{n:03}\n"))
        .collect::<Vec<_>>()
        .concat();
    std::fs::write(&tex, text).expect("write");
    let mut synctex = format!("SyncTeX Version:1\nInput:1:{}\nContent:\n{{1\n", tex.display());
    synctex.extend((0..80_u32).map(|y| format!("x1,40:657817,{}\n", y * 657_817)));
    synctex.push_str("}1\n{2\nx1,80:657817,6578176\n}2\n");
    let file = std::fs::File::create(dir.path().join("thesis.synctex.gz")).expect("create");
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    std::io::Write::write_all(&mut gz, synctex.as_bytes()).expect("write");
    gz.finish().expect("finish");
    tex
}

fn text(rows: &[Vec<String>]) -> String {
    rows.iter().map(|r| r.concat()).collect::<Vec<_>>().join("\n")
}

/// Draws until the screen holds `needle`: the source is read on a thread of its own.
fn draw_until(app: &mut App, needle: &str) -> String {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let screen = text(&draw(app));
        if screen.contains(needle) {
            return screen;
        }
        assert!(start.elapsed() < DECODE_WAIT, "no {needle}:\n{screen}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn key(app: &mut App, code: KeyCode) {
    let _ = app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// A click on the page moves an open source to the line set there; `p` in the source moves the page back. A PDF that is
/// only read opens nothing.
#[test]
fn a_click_on_the_page_moves_the_open_source_and_p_moves_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let tex = write_synctex(&dir);
    let mut app = app_with_pdf(&dir);
    let rows = draw(&mut app);
    let (scroll_x, y) = segment(&rows, "Scroll");
    let page = (scroll_x + 4, y + 4);
    click(&mut app, page);
    assert!(!text(&draw(&mut app)).contains("SOURCE"), "nothing was open to move");

    // The operator opens the source and gives the prompt its keys back; then he clicks the page.
    key(&mut app, KeyCode::Esc);
    app.handle_ui(
        spidair_tui::app::UiRequest::PrefillEditor(format!("/edit {}", tex.display())),
        Instant::now(),
    );
    key(&mut app, KeyCode::Enter);
    draw_until(&mut app, "SOURCE001");
    key(&mut app, KeyCode::Esc);
    let rows = draw(&mut app);
    let (scroll_x, y) = segment(&rows, "Scroll");
    click(&mut app, (scroll_x + 4, y + 4));
    let shown = draw_until(&mut app, "SOURCE040");
    assert!(!shown.contains("SOURCE001"), "{shown}");

    // The pane takes the keys, goes to the end of the source and asks for that line's page.
    key(&mut app, KeyCode::F(7));
    key(&mut app, KeyCode::F(7));
    key(&mut app, KeyCode::Char('G'));
    draw_until(&mut app, "SOURCE100");
    let page = |app: &App| app.side().view::<PdfView>().expect("the PDF tab").test_page();
    assert_eq!(page(&app), 0);
    key(&mut app, KeyCode::Char('p'));
    app.tick(Instant::now());
    draw(&mut app);
    assert_eq!(page(&app), 1);
}

/// A chapter's page is the PDF of the main file that includes it: `document` shows it, and says why when there is none.
#[test]
fn an_agent_call_for_a_chapter_shows_the_main_files_pdf_or_says_why_there_is_no_page() {
    use spidair_tui::app::UiRequest;
    use spidair_tui::panel::side::document::{DocCall, DocRequest};

    let dir = tempfile::tempdir().expect("a temp dir");
    std::fs::create_dir(dir.path().join("chapters")).expect("folder");
    let chapter = dir.path().join("chapters/intro.tex");
    let orphan = dir.path().join("chapters/orphan.tex");
    std::fs::write(&chapter, "Text.\n").expect("write");
    std::fs::write(&orphan, "Text.\n").expect("write");
    std::fs::write(
        dir.path().join("main.tex"),
        "\\documentclass{report}\n\\input{chapters/intro}\n",
    )
    .expect("write");
    let mut app = app_with_pdf(&dir);
    let mut open = |path: &std::path::Path| {
        let request = DocRequest {
            open: Some(path.to_path_buf()),
            ..DocRequest::default()
        };
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        app.handle_ui(UiRequest::Document(DocCall::new(request, reply)), Instant::now());
        let answer = answer.try_recv().expect("answered");
        let shown = app.side().view::<PdfView>().expect("the PDF tab").open_document();
        (answer, shown.map(std::path::Path::to_path_buf))
    };
    let (answer, _) = open(&orphan);
    assert!(answer.contains("no page: no main .tex file"), "{answer}");
    let (answer, _) = open(&chapter);
    assert!(
        answer.contains("no page: main.tex is not built (no main.pdf beside it); thesis.pdf has no .synctex.gz"),
        "{answer}"
    );
    let pdf = dir.path().join("main.pdf");
    std::fs::write(&pdf, b"%PDF-1.7").expect("write");
    let (answer, shown) = open(&chapter);
    assert!(
        answer.starts_with("intro.tex is beside its page (main.pdf, in place of thesis.pdf"),
        "{answer}"
    );
    assert!(answer.contains("no main.synctex.gz"), "{answer}");
    assert_eq!(shown, Some(pdf));
}
