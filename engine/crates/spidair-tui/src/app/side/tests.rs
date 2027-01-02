//! The Browser tab and the agent: it opens when the agent drives, and Ctrl+X makes the agent wait. The tab is opt-in
//! (`panel.browserTab`), so every app here turns it on.

use std::io::Cursor;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use ratatui::layout::Rect;
use spidair_browser_view::{PauseReason, ViewEvent};

use super::super::{App, AppCommand};
use crate::panel::browser_feed::{BrowserFeed, BrowserRequest, FeedCommand};
use crate::panel::image::{Caps, ImageMode};
use crate::panel::settings::PanelSettings;
use crate::panel::side::board::{BoardView, CHANGES_DIR};
use crate::panel::side::diagrams::{DiagramsView, Shown};
use crate::panel::side::document::{DocCall, DocRequest, Read};
use crate::panel::side::{RenderCtx, SideView, ViewIcon};
use crate::panel::zoom;
use crate::theme::Theme;
use spidair_types::ImageContent;

fn hello(driving: bool, reason: Option<PauseReason>) -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving,
        tab_id: None,
        reason,
    }
}

/// An app with the browser feed mounted and the Agents tab current; returns the app, the event sender and the command
/// receiver (kept so the feed's commands do not fail).
fn app_with_feed() -> (
    App,
    mpsc::Sender<ViewEvent>,
    tokio::sync::mpsc::UnboundedReceiver<FeedCommand>,
) {
    let (tx, rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_browser_tab(true))
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx));
    (app, tx, cmd_rx)
}

#[test]
fn a_browser_that_is_only_connected_keeps_the_tab_that_is_shown() {
    let (mut app, tx, _cmd) = app_with_feed();
    let before = app.side.current_id();
    tx.send(hello(false, None)).ok();
    app.poll_browser();
    assert_eq!(app.side.current_id(), before);
}

#[test]
fn an_agent_that_starts_to_drive_opens_the_browser_tab_and_can_be_stopped() {
    let (mut app, tx, mut cmd) = app_with_feed();
    tx.send(hello(true, None)).ok();
    app.poll_browser();
    assert_eq!(app.side.current_id(), Some("browser"), "the agent drives");
    assert!(
        app.browser_request(BrowserRequest::Status)
            .contains("driving the browser")
    );

    let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    app.side_area = Rect::new(60, 0, 60, 30);
    assert!(app.browser_key(ctrl_x));
    app.live_browser_wants();
    assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::TakeOver));
    tx.send(hello(false, Some(PauseReason::User))).ok();
    app.poll_browser();
    assert!(app.browser_key(ctrl_x));
    app.live_browser_wants();
    assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Resume));
    drop(tx);
    app.poll_browser();
    assert!(!app.browser_key(ctrl_x), "the agent's side is gone: nothing to stop");
}

#[test]
fn f6_opens_the_tab_and_asks_for_the_browser() {
    let (mut app, _tx, _cmd) = app_with_feed();
    assert!(app.browser_key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE)));
    assert_eq!(app.side.current_id(), Some("browser"));
    // Where there is no hidden display there is no browser to start: the tab says so.
    let asked = matches!(app.live_browser_wants(), Some(AppCommand::OpenBrowser(_)));
    assert_eq!(asked, cfg!(target_os = "linux"));
}

#[test]
fn a_saved_built_in_tab_is_shown_after_start() {
    for tab in ["board", "jobs"] {
        let app = App::new(Theme::default()).with_side_layout(false, Some(tab.to_owned()), Box::new(|_, _| {}));
        assert_eq!(app.side.current_id(), Some(tab), "the saved {tab} tab starts shown");
    }
    let old = App::new(Theme::default()).with_side_layout(false, Some("inbox".to_owned()), Box::new(|_, _| {}));
    assert_eq!(
        old.side.current_id(),
        Some("board"),
        "a layout saved with the Inbox tab opens the Board"
    );
}

/// A view an extension adds after the built-ins (the tab the saved layout names).
struct LateView;

impl SideView for LateView {
    fn id(&self) -> &'static str {
        "late"
    }
    fn title(&self) -> &'static str {
        "Late"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn render(&mut self, _area: Rect, _buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[test]
fn a_saved_extension_tab_is_shown_once_the_tab_registers() {
    let mut app = App::new(Theme::default()).with_side_layout(false, Some("late".to_owned()), Box::new(|_, _| {}));
    assert_eq!(app.side.current_id(), Some("agents"), "the tab is not there yet");
    app.side.register(Box::new(LateView));
    assert_eq!(app.side.current_id(), Some("late"), "the saved tab starts shown");
}

#[test]
fn a_saved_tab_that_no_view_has_is_not_shown() {
    let app = App::new(Theme::default()).with_side_layout(false, Some("gone".to_owned()), Box::new(|_, _| {}));
    assert_eq!(app.side.current_id(), Some("agents"));
}

/// A view the PDF pack's stand-in: hosted by the Canvas tab, it opens `.pdf` files, keeps a page that `j` moves, and
/// records the image mode and capabilities it is given.
struct PdfLike {
    got: std::sync::Arc<std::sync::Mutex<Option<(ImageMode, Caps)>>>,
    page: u32,
    zoom: usize,
    file: Option<String>,
}

/// A view that opens `.pdf` and `.docx` files and answers the agent's calls with the name of the file it was asked to open.
struct AnswersCalls;

impl SideView for AnswersCalls {
    fn id(&self) -> &'static str {
        "pdf"
    }
    fn host(&self) -> Option<&'static str> {
        Some("diagrams")
    }
    fn title(&self) -> &'static str {
        "PDF"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn accepts(&self, path: &std::path::Path) -> bool {
        path.extension().is_some_and(|e| e == "pdf" || e == "docx")
    }
    fn agent_call(&mut self, call: DocCall) -> Option<DocCall> {
        let shown = if call.request.open.is_some() { "opened" } else { "read" };
        call.answer(shown);
        None
    }
    fn render(&mut self, _area: Rect, _buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// The agent's `document` call reaches the view that shows documents, and its tab comes to the front only for a call that
/// shows something; what cannot be shown is said, and changes nothing.
#[test]
fn a_document_call_is_answered_by_its_view_or_says_why_not() {
    let dir = tempfile::tempdir().unwrap();
    let (pdf, text) = (dir.path().join("a.pdf"), dir.path().join("a.txt"));
    std::fs::write(&pdf, "%PDF").unwrap();
    std::fs::write(&text, "x").unwrap();
    let call = |app: &mut App, request: DocRequest| {
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        app.document_call(DocCall::new(request, reply));
        answer.try_recv().expect("answered")
    };
    let open = |path: &std::path::Path| DocRequest {
        open: Some(path.to_path_buf()),
        ..DocRequest::default()
    };
    let read = DocRequest {
        read: Some(Read::Screen),
        ..DocRequest::default()
    };

    let mut app = App::new(Theme::default());
    assert!(call(&mut app, read.clone()).starts_with("no tab shows documents here"));
    assert!(call(&mut app, open(&pdf)).contains("`spidair ext install pdf`"));

    app.side.register(Box::new(AnswersCalls));
    assert_eq!(call(&mut app, open(&text)), "only PDF files open in the tab for now");
    assert_eq!(call(&mut app, read), "read");
    assert_eq!(app.side.current_id(), Some("agents"), "reading leaves the tab in front");
    assert_eq!(call(&mut app, open(&pdf)), "opened");
    assert_eq!(app.side.current_id(), Some("diagrams"));
    assert!(!app.side.focused(), "the keys stay in the prompt");
}

/// Keys that were for another tab must not become the document's: the prompt takes them, and a field he types in keeps them.
#[test]
fn a_document_call_never_hands_his_keys_to_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("a.pdf");
    std::fs::write(&pdf, "%PDF").unwrap();
    let call = |app: &mut App| {
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let request = DocRequest {
            open: Some(pdf.clone()),
            ..DocRequest::default()
        };
        app.document_call(DocCall::new(request, reply));
        answer.try_recv().expect("answered")
    };
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(AnswersCalls));
    app.select_view("files");
    app.side.set_focused(true);
    assert_eq!(call(&mut app), "opened");
    assert_eq!(app.side.current_id(), Some("diagrams"));
    assert!(!app.side.focused());
    // Keys he gave to the document stay there.
    app.side.set_focused(true);
    assert_eq!(call(&mut app), "opened");
    assert!(app.side.focused());

    // A proposal for a Word file waits behind a column that has the keys on another tab.
    app.select_view("files");
    app.side.set_focused(true);
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    let docx = dir.path().join("a.docx");
    let request = DocRequest {
        open: Some(docx.clone()),
        propose: Some(crate::panel::side::document::Change {
            file: docx,
            proposal: crate::panel::edit::Proposal {
                old: "a".into(),
                new: "b".into(),
            },
            line: 0,
            whole: false,
        }),
        ..DocRequest::default()
    };
    app.document_call(DocCall::new(request, reply));
    assert_eq!(answer.try_recv().expect("answered"), "opened");
    assert!(app.side.focused() && app.side.current_id() == Some("files"));
    assert!(app.side.is_unseen("diagrams"));

    app.select_view("files");
    app.side.set_focused(true);
    app.side.handle_key(KeyEvent::from(KeyCode::Char('/')));
    assert!(app.side.modal(), "the search field has the keys");
    let answer = call(&mut app);
    assert!(
        answer.contains("not in front: the operator types in the Files tab"),
        "{answer}"
    );
    assert_eq!(app.side.current_id(), Some("files"));
    assert!(app.side.modal() && app.side.is_unseen("diagrams"));
}

impl SideView for PdfLike {
    fn id(&self) -> &'static str {
        "pdf"
    }
    fn host(&self) -> Option<&'static str> {
        Some("diagrams")
    }
    fn title(&self) -> &'static str {
        "PDF"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn accepts(&self, path: &std::path::Path) -> bool {
        path.extension().is_some_and(|e| e == "pdf")
    }
    fn open_file(&mut self, path: &std::path::Path) {
        self.file = path.file_name().map(|n| n.to_string_lossy().into_owned());
        self.page = 1;
    }
    fn set_image_caps(&mut self, mode: ImageMode, caps: Caps) {
        *self.got.lock().unwrap() = Some((mode, caps));
    }
    fn zoom_label(&self) -> Option<String> {
        Some(zoom::label(self.zoom))
    }
    fn on_key(&mut self, key: KeyEvent) -> bool {
        if let Some(change) = zoom::from_key(key) {
            self.zoom = zoom::next(self.zoom, change);
            return true;
        }
        if key.code == KeyCode::Char('j') {
            self.page += 1;
            return true;
        }
        false
    }
    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, _wheel: crate::panel::wheel::Wheel) -> bool {
        if let Some(change) = zoom::from_wheel(ev) {
            self.zoom = zoom::next(self.zoom, change);
            return true;
        }
        false
    }
    fn render(&mut self, area: Rect, buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {
        buf.set_string(
            area.x,
            area.y,
            format!("pdf page {}", self.page),
            ratatui::style::Style::default(),
        );
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[test]
fn a_file_opened_in_an_extension_tab_gets_the_terminals_image_caps() {
    // Before: the probe's capabilities reached only Diagrams, the Git graph and the browser, so the PDF pack's view kept
    // its blank default and drew every page as the `[image]` placeholder.
    let caps = Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    let got = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut app = App::new(Theme::default()).with_browser_caps(caps);
    app.side.register(Box::new(PdfLike {
        got: got.clone(),
        page: 1,
        zoom: zoom::DEFAULT_STEP,
        file: None,
    }));
    *got.lock().unwrap() = None;
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    let (mode, given) = got
        .lock()
        .unwrap()
        .expect("the view was given capabilities when its file opened");
    assert_eq!(given, caps);
    assert_ne!(mode, ImageMode::Off);
    assert_eq!(
        app.side.current_id(),
        Some("diagrams"),
        "the PDF is shown in the Canvas tab"
    );
}

#[test]
fn a_file_opened_with_images_off_asks_the_terminal_nothing() {
    let got = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings {
        images: ImageMode::Off,
        ..PanelSettings::default()
    });
    app.side.register(Box::new(PdfLike {
        got: got.clone(),
        ..pdf_view()
    }));
    *got.lock().unwrap() = None;
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    assert_eq!(app.side.current_id(), Some("diagrams"), "it opened");
    assert_eq!(*got.lock().unwrap(), None);
}

#[test]
fn the_first_picture_opened_from_a_file_is_drawn() {
    // Before: the tab learned what the terminal shows only after it had opened the file, and said that it shows no images.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("photo.png");
    RgbImage::from_pixel(40, 40, Rgb([200, 40, 40])).save(&file).unwrap();
    let mut app = App::new(Theme::default());
    app.browser_caps = Some(Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    });
    app.open_tab_file(&file, Instant::now());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let screen = terminal.backend().to_string();
    assert!(screen.contains("photo.png"), "{screen}");
    assert!(!screen.contains("shows no images"), "{screen}");
}

/// A picture opened from the Files tab is named by its file; a file that is no picture inside says so.
#[test]
fn a_picture_is_named_by_its_file_and_a_broken_one_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut png = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(4, 4)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    std::fs::write(dir.path().join("chart.png"), png.into_inner()).unwrap();
    std::fs::write(dir.path().join("broken.png"), "no picture").unwrap();
    let mut app = App::new(Theme::default());
    // What the terminal answers when it is asked; no view has been told yet.
    app.browser_caps = Some(Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    });
    let mut shown = |name: &str| {
        app.open_tab_file(&dir.path().join(name), Instant::now());
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal.backend().to_string()
    };
    let chart = shown("chart.png");
    assert!(chart.contains("chart.png · "), "{chart}");
    let broken = shown("broken.png");
    assert!(broken.contains("cannot be read"), "{broken}");
}

/// A PDF stand-in, not yet opened, as the pack registers it.
fn pdf_view() -> PdfLike {
    PdfLike {
        got: std::sync::Arc::default(),
        page: 1,
        zoom: zoom::DEFAULT_STEP,
        file: None,
    }
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// The body row of the side panel `app` draws, as text, joined.
fn side_text(app: &mut App) -> String {
    let area = Rect::new(0, 0, 60, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.side.render(area, &mut buf, &Theme::default(), Instant::now());
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_hosted_view_has_no_tab_of_its_own() {
    let mut app = App::new(Theme::default());
    let diagrams = app.side.view_ids().iter().position(|id| *id == "diagrams");
    assert_eq!(
        app.side.register(Box::new(pdf_view())),
        diagrams,
        "registered into its host's index"
    );
    assert!(!app.side.view_ids().contains(&"pdf"), "no tab, so no icon in the strip");
    assert!(!app.side.tab_order().contains("PDF"), "no number key either");
}

#[test]
fn opening_a_pdf_selects_diagrams_and_lists_the_file() {
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(pdf_view()));
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    assert_eq!(app.side.current_id(), Some("diagrams"));
    let diagrams = app.side.view::<DiagramsView>().expect("the diagrams view");
    assert_eq!(diagrams.shown(), Some(Shown::Hosted("pdf")));
    assert_eq!(
        diagrams.meta(),
        "report.pdf 1/1",
        "the PDF is the one entry, named by its file"
    );
    let rows = side_text(&mut app);
    assert!(rows.contains("pdf page 1"), "the PDF is drawn in the tab: {rows}");
}

#[test]
fn switching_to_a_diagram_and_back_keeps_the_pdf_page() {
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(pdf_view()));
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    app.side.set_focused(true);
    app.side.handle_key(press(KeyCode::Char('j')));
    app.side.handle_key(press(KeyCode::Char('j')));
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.page), Some(3));

    // An image is listed after the PDF and shown: the tab draws it, not the PDF.
    app.side
        .view_mut::<DiagramsView>()
        .expect("the diagrams view")
        .show_image(&ImageContent {
            data: "AA==".into(),
            mime_type: "image/gif".into(),
        });
    assert!(!side_text(&mut app).contains("pdf page"), "the image is drawn instead");

    // Left goes to the newer entry, which is the PDF; Right back to the image.
    assert!(app.side.handle_key(press(KeyCode::Left)));
    assert_eq!(
        app.side.view::<DiagramsView>().and_then(DiagramsView::shown),
        Some(Shown::Hosted("pdf"))
    );
    assert!(app.side.handle_key(press(KeyCode::Right)));
    assert!(!side_text(&mut app).contains("pdf page"));
    assert!(app.side.handle_key(press(KeyCode::Left)));
    let rows = side_text(&mut app);
    assert!(rows.contains("pdf page 3"), "back on the PDF, on its page: {rows}");
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.page), Some(3));
}

#[test]
fn keys_reach_the_hosted_view_while_it_is_shown() {
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(pdf_view()));
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    app.side.set_focused(true);
    assert!(app.side.handle_key(press(KeyCode::Char('j'))));
    assert_eq!(
        app.side.view::<PdfLike>().map(|p| p.page),
        Some(2),
        "the PDF took the key"
    );
    assert_eq!(
        app.side.view::<DiagramsView>().map(DiagramsView::count),
        Some(1),
        "and the tab listed nothing new"
    );
    assert!(app.side.handle_key(press(KeyCode::Esc)));
    assert!(!app.side.focused(), "Esc gives the keys back, as on any tab");
}

#[test]
fn a_saved_pdf_tab_opens_diagrams() {
    let app = App::new(Theme::default()).with_side_layout(false, Some("pdf".to_owned()), Box::new(|_, _| {}));
    assert_eq!(app.side.current_id(), Some("diagrams"));
}

/// A flowchart that renders, as a finished answer's fence opens it in the Canvas tab.
const ZOOM_FLOW: &str =
    "```mermaid\nflowchart TD\n  A[Start] --> B{Choose}\n  B -->|yes| C[Left]\n  B -->|no| D[Right]\n```\n";

/// Draws `app` into a 120 x 40 screen (the column's place is then known to the mouse) and returns the screen as text.
fn draw_screen(app: &mut App) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..40)
        .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The Canvas tab's header meta (`1/1 · 100%`).
fn diagrams_meta(app: &App) -> String {
    app.side.view::<DiagramsView>().expect("the diagrams view").meta()
}

/// An app with one flowchart open in the Canvas tab, the tab shown and the column focused (`focused`), drawn once.
fn zoom_app(focused: bool) -> App {
    let mut app = App::new(Theme::default());
    app.side
        .view_mut::<DiagramsView>()
        .expect("the diagrams view")
        .open_newest(ZOOM_FLOW, 400);
    app.select_view("diagrams");
    app.side.set_focused(focused);
    let _ = draw_screen(&mut app);
    app
}

fn ctrl_key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// A ctrl+wheel step over the middle of the column's body.
fn ctrl_wheel(app: &App, kind: MouseEventKind) -> MouseEvent {
    MouseEvent {
        kind,
        column: app.side_area.x + 5,
        row: app.side_area.y + 5,
        modifiers: KeyModifiers::CONTROL,
    }
}

#[test]
fn ctrl_plus_zooms_the_diagram_in_the_diagrams_tab() {
    let mut app = zoom_app(true);
    assert_eq!(diagrams_meta(&app), "1/1 · 100%");
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    assert_eq!(diagrams_meta(&app), "1/1 · 125%");
    let screen = draw_screen(&mut app);
    assert!(screen.contains("125%"), "the header shows the level: {screen}");
    let _ = app.handle_key(ctrl_key('0'), Instant::now());
    assert_eq!(diagrams_meta(&app), "1/1 · 100%", "ctrl+0 resets");
}

#[test]
fn ctrl_wheel_zooms_the_diagram_only_while_the_column_has_the_keys() {
    let mut app = zoom_app(true);
    let up = ctrl_wheel(&app, MouseEventKind::ScrollUp);
    let _ = app.side_mouse(up, Instant::now());
    assert_eq!(diagrams_meta(&app), "1/1 · 125%", "ctrl+wheel up zooms in");

    app.side.set_focused(false);
    let _ = app.side_mouse(up, Instant::now());
    assert_eq!(
        diagrams_meta(&app),
        "1/1 · 125%",
        "with the prompt focused nothing zooms"
    );
}

// Ghostty sends three wheel events for one notch: the Canvas zoom jumped three levels (live test, 2 January 2027).
#[test]
fn one_wheel_notch_of_several_events_zooms_one_step() {
    let mut app = zoom_app(true);
    let up = Event::Mouse(ctrl_wheel(&app, MouseEventKind::ScrollUp));
    let start = Instant::now();
    for _ in 0..3 {
        let _ = app.handle_terminal(up.clone(), start);
    }
    assert_eq!(diagrams_meta(&app), "1/1 · 125%");
    let _ = app.handle_terminal(up, start + Duration::from_millis(100));
    assert_eq!(diagrams_meta(&app), "1/1 · 150%", "the next notch is a step of its own");
}

#[test]
fn the_zoom_keys_do_nothing_with_the_prompt_focused() {
    let mut app = zoom_app(false);
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    assert_eq!(diagrams_meta(&app), "1/1 · 100%");
}

#[test]
fn the_zoom_keys_do_nothing_on_another_tab() {
    let mut app = zoom_app(true);
    app.select_view("files");
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    let zoom = app
        .side
        .view::<DiagramsView>()
        .expect("the diagrams view")
        .viewer()
        .zoom_step();
    assert_eq!(zoom, zoom::DEFAULT_STEP, "the Canvas zoom did not change");
}

/// A half-block colour terminal without graphics.
const HALF_BLOCKS: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};

/// A `w x h` PNG in which the left half of the columns is red and the right half blue, base64 as the transcript holds
/// it.
fn striped_png(w: u32, h: u32) -> String {
    let img = RgbImage::from_fn(w, h, |x, _| {
        if x < w / 2 {
            Rgb([220, 30, 30])
        } else {
            Rgb([30, 30, 220])
        }
    });
    let mut bytes = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("encode");
    STANDARD.encode(bytes)
}

/// Draws `app` at 120 x 40 until `done` holds on the screen text, then returns that screen.
fn settle_screen(app: &mut App, mut done: impl FnMut(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let screen = draw_screen(app);
        if done(&screen) {
            return screen;
        }
        assert!(Instant::now() < deadline, "timed out waiting for the screen:\n{screen}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// The count of screen rows holding half-block image cells.
fn image_rows(screen: &str) -> usize {
    screen.lines().filter(|l| l.contains('\u{2580}')).count()
}

/// An app at the default column width with a focused Canvas tab showing one `64 x 32` striped image.
fn image_app() -> App {
    let settings = PanelSettings {
        images: ImageMode::On,
        ..PanelSettings::default()
    }
    .with_low_motion(true);
    let mut app = App::new(Theme::default())
        .with_panel_settings(settings)
        .with_browser_caps(HALF_BLOCKS);
    app.side
        .view_mut::<DiagramsView>()
        .expect("the diagrams view")
        .show_image(&ImageContent {
            data: striped_png(64, 32),
            mime_type: "image/png".into(),
        });
    app.select_view("diagrams");
    app.side.set_focused(true);
    app
}

#[test]
fn ctrl_plus_zooms_an_image_wider_and_taller_in_the_diagrams_tab() {
    let mut app = image_app();
    let at_100 = settle_screen(&mut app, |s| image_rows(s) > 0);
    assert!(
        at_100.contains("100%"),
        "the default-width header shows the level: {at_100}"
    );
    let rows_100 = image_rows(&at_100);
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    assert_eq!(diagrams_meta(&app), "1/1 · 125%");
    let at_125 = settle_screen(&mut app, |s| image_rows(s) > rows_100);
    assert!(at_125.contains("125%"), "the header follows the level: {at_125}");
    assert!(
        image_rows(&at_125) > rows_100,
        "the picture is scaled up with its level"
    );
}

#[test]
fn an_image_wider_than_the_body_pans_sideways_with_the_shared_keys() {
    let mut app = image_app();
    let at_100 = settle_screen(&mut app, |s| image_rows(s) > 0);
    assert!(!at_100.contains('\u{25c2}'), "nothing hidden on the left at 100 %");
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    let zoomed = settle_screen(&mut app, |s| s.contains('\u{25b8}'));
    assert!(zoomed.contains("125%"), "{zoomed}");
    assert!(!zoomed.contains('\u{25c2}'));
    assert!(app.side.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT,)));
    let panned = settle_screen(&mut app, |s| s.contains('\u{25c2}'));
    assert!(
        panned.contains('\u{25c2}'),
        "shift+right pans the picture right: {panned}"
    );
    assert_eq!(diagrams_meta(&app), "1/1 · 125%");
}

#[test]
fn zooming_a_top_down_flowchart_makes_it_wider_as_well_as_taller() {
    let mut app = zoom_app(true);
    let size = |app: &App| {
        app.side
            .view::<DiagramsView>()
            .expect("the diagrams view")
            .viewer()
            .diagram()
            .map_or((0, 0), |d| (d.width, d.height))
    };
    let (w0, h0) = size(&app);
    let _ = app.handle_key(ctrl_key('='), Instant::now());
    let (w1, h1) = size(&app);
    assert!(w1 > w0, "zoomed in, the top-down chart is wider: {w0} -> {w1} columns");
    assert!(h1 > h0, "and taller: {h0} -> {h1} rows");
}

#[test]
fn the_hosted_pdf_zooms_through_the_shared_level_and_keeps_the_level_in_the_default_header() {
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(pdf_view()));
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    app.side.set_focused(true);
    let at_100 = draw_screen(&mut app);
    assert!(
        at_100.contains("100%"),
        "the default-width header names the level: {at_100}"
    );
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.zoom), Some(zoom::DEFAULT_STEP));

    let _ = app.handle_key(ctrl_key('='), Instant::now());
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.zoom), Some(zoom::DEFAULT_STEP + 1));
    let at_125 = draw_screen(&mut app);
    assert!(at_125.contains("125%"), "the header follows the PDF's level: {at_125}");

    let _ = app
        .side
        .handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.zoom), Some(zoom::DEFAULT_STEP));

    let up = ctrl_wheel(&app, MouseEventKind::ScrollUp);
    let _ = app.side_mouse(up, Instant::now());
    assert_eq!(app.side.view::<PdfLike>().map(|p| p.zoom), Some(zoom::DEFAULT_STEP + 1));
    let at_125_again = draw_screen(&mut app);
    assert!(at_125_again.contains("125%"), "{at_125_again}");
}

/// An app with the Board shown on a repository of one backlog card, drawn once; and where the card and the Approved row
/// are on its screen (column, row).
fn board_app() -> (tempfile::TempDir, App, (u16, u16), u16) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let out = std::process::Command::new("git")
        .current_dir(dir.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["init", "-q"])
        .output()
        .expect("git runs");
    assert!(out.status.success());
    let changes = dir.path().join(CHANGES_DIR);
    std::fs::create_dir_all(&changes).expect("the changes folder");
    std::fs::write(changes.join("a.md"), "# Alpha\n\nstatus: backlog\n").expect("a card");
    let mut app = App::new(Theme::default());
    let board = app.side.view_mut::<BoardView>().expect("the Board");
    board.set_cwd(dir.path().to_path_buf());
    board.tick_shown(Instant::now(), true);
    board.settle();
    app.select_view("board");
    // With the keys, so the welcome screen of a new session does not hold the column back.
    app.side.set_focused(true);
    let screen = draw_screen(&mut app);
    let at = |needle: &str| {
        screen
            .lines()
            .enumerate()
            .find_map(|(y, line)| {
                let x = line.split_once(needle)?.0.chars().count();
                Some((u16::try_from(x).expect("a column"), u16::try_from(y).expect("a row")))
            })
            .unwrap_or_else(|| panic!("{needle} is on the screen:\n{screen}"))
    };
    let card = at("Alpha");
    let approved = at("Approved").1;
    (dir, app, card, approved)
}

/// Sends the left button at a cell, as the terminal reports it, and draws.
fn left(app: &mut App, kind: fn(MouseButton) -> MouseEventKind, column: u16, row: u16) {
    let event = MouseEvent {
        kind: kind(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let _ = app.handle_terminal(Event::Mouse(event), Instant::now());
    let _ = draw_screen(app);
}

fn card_on_disk(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(dir.path().join(CHANGES_DIR).join("a.md")).expect("the card")
}

#[test]
fn a_card_held_out_of_the_column_and_back_drops_where_it_is_released() {
    let (dir, mut app, (column, row), approved) = board_app();
    left(&mut app, MouseEventKind::Down, column, row);
    // Over the transcript: the Board still has the drag.
    left(&mut app, MouseEventKind::Drag, 2, approved);
    assert!(draw_screen(&mut app).contains("Release here to cancel"));
    left(&mut app, MouseEventKind::Drag, column, approved);
    left(&mut app, MouseEventKind::Up, column, approved);
    assert!(
        card_on_disk(&dir).contains("status: approved"),
        "{}",
        card_on_disk(&dir)
    );
}

#[test]
fn a_release_over_the_transcript_reaches_the_board_and_moves_nothing() {
    let (dir, mut app, (column, row), approved) = board_app();
    left(&mut app, MouseEventKind::Down, column, row);
    left(&mut app, MouseEventKind::Drag, column, approved);
    left(&mut app, MouseEventKind::Up, 2, approved);
    assert!(card_on_disk(&dir).contains("status: backlog"));
    // The Board let go: a later move over its rows drags nothing.
    assert!(draw_screen(&mut app).contains("Drag a card"));
}

#[test]
fn a_new_press_elsewhere_ends_a_drag_whose_release_was_lost() {
    let (dir, mut app, (column, row), approved) = board_app();
    left(&mut app, MouseEventKind::Down, column, row);
    // The release never arrives. A selection in the transcript is dragged over to the Board and released there.
    left(&mut app, MouseEventKind::Down, 2, 3);
    left(&mut app, MouseEventKind::Drag, column, approved);
    left(&mut app, MouseEventKind::Up, column, approved);
    assert!(card_on_disk(&dir).contains("status: backlog"), "{}", card_on_disk(&dir));
}

#[test]
fn a_press_on_an_empty_part_of_the_column_ends_a_drag_whose_release_was_lost() {
    let (dir, mut app, (column, row), approved) = board_app();
    left(&mut app, MouseEventKind::Down, column, row);
    // The release never arrives; the next press is below the rows, and is dragged up to Approved.
    let below = app.side_area.bottom() - 6;
    left(&mut app, MouseEventKind::Down, column, below);
    left(&mut app, MouseEventKind::Drag, column, approved);
    left(&mut app, MouseEventKind::Up, column, approved);
    assert!(card_on_disk(&dir).contains("status: backlog"), "{}", card_on_disk(&dir));
}

#[test]
fn the_divider_is_still_dragged_beside_a_board() {
    let (_dir, mut app, (_, row), _) = board_app();
    let divider = app.side_area.x;
    left(&mut app, MouseEventKind::Down, divider, row);
    left(&mut app, MouseEventKind::Drag, divider - 20, row);
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: divider - 20,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let command = app.handle_terminal(Event::Mouse(release), Instant::now());
    assert!(matches!(command, Some(AppCommand::SetPanelWidth(_))), "{command:?}");
    let _ = draw_screen(&mut app);
    assert!(app.side_area.x < divider, "the column is wider");
}

/// Card canvas-steals-view: an image the agent read took the place of the PDF the operator had open.
#[test]
fn an_image_the_agent_reads_is_listed_behind_the_document_on_show() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("a.pdf");
    std::fs::write(&pdf, "%PDF").unwrap();
    let mut app = App::new(Theme::default());
    app.side.register(Box::new(AnswersCalls));
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let open = DocRequest {
        open: Some(pdf),
        ..DocRequest::default()
    };
    app.document_call(DocCall::new(open, reply));
    let mut png = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(4, 4, Rgb([9, 9, 9])))
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    app.show_images(&[spidair_types::ContentBlock::Image(ImageContent {
        data: STANDARD.encode(png.into_inner()),
        mime_type: "image/png".into(),
    })]);
    let canvas = app.diagrams().unwrap();
    assert_eq!((canvas.shown(), canvas.count()), (Some(Shown::Hosted("pdf")), 2));
    // It is reachable: the Canvas tab's entry keys step to it.
    app.side.set_focused(true);
    app.side.handle_key(KeyEvent::from(KeyCode::Right));
    if app.diagrams().unwrap().shown() == Some(Shown::Hosted("pdf")) {
        app.side.handle_key(KeyEvent::from(KeyCode::Left));
    }
    assert!(matches!(app.diagrams().unwrap().shown(), Some(Shown::Image(_))));
}

/// A PDF view with `notes.pdf` on show.
struct ShowsNotes(std::path::PathBuf);

impl SideView for ShowsNotes {
    fn id(&self) -> &'static str {
        "pdf"
    }
    fn host(&self) -> Option<&'static str> {
        Some("diagrams")
    }
    fn title(&self) -> &'static str {
        "PDF"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Server
    }
    fn open_document(&self) -> Option<&std::path::Path> {
        Some(&self.0)
    }
    fn render(&mut self, _area: Rect, _buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Review of 31 Dec: with `notes.pdf` on show, a chapter's `y` built `notes.tex`, which only shares its folder.
#[test]
fn the_pdf_on_show_is_a_chapters_root_only_when_its_source_includes_the_chapter() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("chapters")).unwrap();
    std::fs::write(at("chapters/ch1.tex"), "a\n").unwrap();
    std::fs::write(at("notes.tex"), "\\documentclass{article} notes\n").unwrap();
    std::fs::write(at("thesis.tex"), "\\documentclass{book}\n\\include{chapters/ch1}\n").unwrap();
    let propose = |pdf: &str| {
        let mut app = App::new(Theme::default());
        app.side.register(Box::new(ShowsNotes(at(pdf))));
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        let change = crate::panel::side::document::Change {
            file: at("chapters/ch1.tex"),
            proposal: crate::panel::edit::Proposal {
                old: "a".into(),
                new: "b".into(),
            },
            line: 1,
            whole: false,
        };
        let request = DocRequest {
            propose: Some(change),
            ..DocRequest::default()
        };
        app.document_call(DocCall::new(request, reply));
        answer.try_recv().expect("answered")
    };
    let found = propose("notes.pdf");
    assert!(found.contains("thesis.tex is not built"), "never notes.tex: {found}");
    assert!(!propose("thesis.pdf").contains("will not be built"));
}

/// The cell rows `(top, rows)` of each kitty picture on the terminal after `write` (`a=p` places at the cursor, `a=d`
/// removes), over those already `on` it.
fn follow_pictures(on: &mut std::collections::HashMap<u32, (u16, u16)>, write: &str) {
    let mut row = 0;
    for escape in write.split('\x1b') {
        if let Some(at) = escape.strip_prefix('[').and_then(|e| e.strip_suffix('H')) {
            row = at.split_once(';').and_then(|(y, _)| y.parse().ok()).unwrap_or(1) - 1;
        }
        let Some(keys) = escape.strip_prefix("_G") else {
            continue;
        };
        let keys = keys.split(';').next().unwrap_or_default();
        let value = |key: &str| keys.split(',').find_map(|k| k.strip_prefix(key));
        let Some(id) = value("i=").and_then(|v| v.parse().ok()) else {
            continue;
        };
        match value("a=") {
            Some("p") => {
                let rows = value("r=").and_then(|v| v.parse().ok()).unwrap_or(0);
                on.insert(id, (row, rows));
            }
            Some("d") => {
                on.remove(&id);
            }
            _ => {}
        }
    }
}

/// An approval asked while voice is on: its popup.
fn ask_in_a_popup(app: &mut App) {
    let (reply, _answer) = tokio::sync::oneshot::channel();
    let request = spidair_approve::AskRequest {
        tool: "bash".into(),
        pattern: String::new(),
        summary: String::new(),
        detail: "echo".into(),
        offers_session: false,
        deny_focused: false,
        rule: None,
    };
    let question = crate::dialog::ApprovalDialog::new(&request).with_voice(true);
    app.dialogs.push_back((
        crate::dialog::Dialog::Approval(question),
        super::super::Reply::Confirm(reply),
    ));
}

/// A picture is not in the cells: one left on the terminal under a dialog shows through the dialog's blank cells.
#[test]
fn no_picture_stays_on_the_terminal_under_a_dialog_or_the_key_list() {
    const ROWS: u16 = 30;
    let settings = PanelSettings {
        images: ImageMode::On,
        ..PanelSettings::default()
    }
    .with_low_motion(true);
    let kitty = Caps {
        kitty: true,
        ..HALF_BLOCKS
    };
    let mut app = App::new(Theme::default())
        .with_panel_settings(settings)
        .with_browser_caps(kitty);
    app.side
        .view_mut::<DiagramsView>()
        .expect("the diagrams view")
        .show_image(&ImageContent {
            data: striped_png(64, 320),
            mime_type: "image/png".into(),
        });
    app.select_view("diagrams");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, ROWS)).expect("test terminal");
    let mut on = std::collections::HashMap::new();
    let mut draw = |app: &mut App, on: &mut std::collections::HashMap<u32, (u16, u16)>| {
        term.draw(|frame| app.draw(frame)).expect("draw");
        let write = app.take_kitty_write().unwrap_or_default();
        follow_pictures(on, &String::from_utf8_lossy(&write));
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while on.is_empty() {
        assert!(Instant::now() < deadline, "the picture was not placed");
        draw(&mut app, &mut on);
        thread::sleep(Duration::from_millis(5));
    }

    // Approval questions from a few lines to more than the screen holds.
    for lines in 0..40 {
        let request = spidair_approve::AskRequest {
            tool: "bash".into(),
            pattern: String::new(),
            summary: String::new(),
            detail: "echo\n".repeat(lines),
            offers_session: true,
            deny_focused: false,
            rule: None,
        };
        let (reply, _answer) = tokio::sync::oneshot::channel();
        app.dialogs.push_back((
            crate::dialog::Dialog::Approval(crate::dialog::ApprovalDialog::new(&request)),
            super::super::Reply::Confirm(reply),
        ));
        draw(&mut app, &mut on);
        let above_dialog = app.input_area.y;
        assert!(
            on.values().all(|&(top, rows)| top + rows <= above_dialog),
            "{lines} lines: a picture at {on:?} reaches the dialog at row {above_dialog}"
        );
        app.dialogs.clear();
        draw(&mut app, &mut on);
        assert!(!on.is_empty(), "the picture is back once the dialog is closed");
    }

    // The popup of a question asked while voice is on hides the column as the panels' popups do.
    ask_in_a_popup(&mut app);
    draw(&mut app, &mut on);
    assert!(on.is_empty(), "the popup covers the picture: {on:?}");
    app.dialogs.clear();
    draw(&mut app, &mut on);

    // A column that is not on screen at all: the panel still remembers the layout of its last frame.
    let column = app.side_area;
    app.side_area = Rect::default();
    assert!(!app.side_body_shown(), "no column, so no body to hold a picture");
    app.side_area = column;

    app.side.set_focused(true);
    app.side.handle_key(press(KeyCode::Char('?')));
    draw(&mut app, &mut on);
    assert!(on.is_empty(), "the key list covers the body: {on:?}");
}
