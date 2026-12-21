//! The Browser tab's unseen dot: a bare connect does not mark it, a page that arrives does. The tab is opt-in
//! (`panel.browserTab`), so every app here turns it on.

use std::sync::mpsc;
use std::time::Instant;

use spidair_browser_view::{Frame, PauseReason};

use super::super::App;
use crate::panel::browser::{BrowserView, ViewEvent};
use crate::panel::browser_feed::BrowserFeed;
use crate::panel::settings::PanelSettings;
use crate::panel::side::{RenderCtx, SideView, ViewIcon};
use crate::theme::Theme;

fn hello(driving: bool, reason: Option<PauseReason>) -> ViewEvent {
    ViewEvent::Hello {
        protocol: 2,
        driving,
        tab_id: None,
        reason,
    }
}

fn frame(seq: u64) -> ViewEvent {
    ViewEvent::Frame(Frame {
        seq,
        tab_id: 1,
        url: "https://example.test/".to_owned(),
        title: "example".to_owned(),
        ts: 0,
        width: 1,
        height: 1,
        css_width: Some(1280),
        css_height: Some(800),
        jpeg: Vec::new(),
    })
}

/// An app with the browser feed mounted and the Agents tab current; returns the app, the event sender and the command
/// receiver (kept so the feed's commands do not fail).
fn app_with_feed() -> (
    App,
    mpsc::Sender<ViewEvent>,
    tokio::sync::mpsc::UnboundedReceiver<crate::panel::browser_feed::FeedCommand>,
) {
    let (tx, rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let app = App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_browser_tab(true))
        .with_browser_feed(BrowserFeed::from_channels(rx, cmd_tx));
    (app, tx, cmd_rx)
}

#[test]
fn a_bare_hello_leaves_the_browser_tab_unmarked() {
    let (mut app, tx, _cmd) = app_with_feed();
    tx.send(hello(false, None)).ok();
    app.poll_browser(Instant::now());
    assert!(app.browser().is_some_and(BrowserView::is_active), "the stream started");
    assert!(!app.side.is_unseen("browser"), "a connect with no page is not unseen");
}

#[test]
fn a_frame_marks_the_browser_tab() {
    let (mut app, tx, _cmd) = app_with_feed();
    tx.send(hello(false, None)).ok();
    tx.send(frame(1)).ok();
    app.poll_browser(Instant::now());
    assert!(app.side.is_unseen("browser"), "a page that arrives is unseen");
}

#[test]
fn a_drive_or_a_takeover_opens_the_browser_tab() {
    // A shown stream selects its tab, so the tab needs no dot: the column opened on it.
    let (mut app, tx, _cmd) = app_with_feed();
    tx.send(hello(true, None)).ok();
    app.poll_browser(Instant::now());
    assert_eq!(app.side.current_id(), Some("browser"), "the agent drives");

    let (mut app, tx, _cmd) = app_with_feed();
    tx.send(hello(false, Some(PauseReason::User))).ok();
    app.poll_browser(Instant::now());
    assert_eq!(app.side.current_id(), Some("browser"), "the operator took over");
}

#[test]
fn a_saved_built_in_tab_is_shown_after_start() {
    for tab in ["inbox", "jobs"] {
        let app = App::new(Theme::default()).with_side_layout(false, Some(tab.to_owned()), Box::new(|_, _| {}));
        assert_eq!(app.side.current_id(), Some(tab), "the saved {tab} tab starts shown");
    }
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
    fn render(&mut self, _area: ratatui::layout::Rect, _buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {}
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

/// A view that opens `.pdf` files and records the image mode and capabilities it is given (the PDF pack's view).
struct PdfLike {
    got: std::sync::Arc<std::sync::Mutex<Option<(crate::panel::image::ImageMode, crate::panel::image::Caps)>>>,
}

impl SideView for PdfLike {
    fn id(&self) -> &'static str {
        "pdf"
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
    fn set_image_caps(&mut self, mode: crate::panel::image::ImageMode, caps: crate::panel::image::Caps) {
        *self.got.lock().unwrap() = Some((mode, caps));
    }
    fn render(&mut self, _area: ratatui::layout::Rect, _buf: &mut ratatui::buffer::Buffer, _cx: &RenderCtx<'_>) {}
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
    let caps = crate::panel::image::Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    let got = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut app = App::new(Theme::default()).with_browser_caps(caps);
    app.side.register(Box::new(PdfLike { got: got.clone() }));
    *got.lock().unwrap() = None;
    app.open_tab_file(std::path::Path::new("/tmp/report.pdf"), Instant::now());
    let (mode, given) = got
        .lock()
        .unwrap()
        .expect("the view was given capabilities when its file opened");
    assert_eq!(given, caps);
    assert_ne!(mode, crate::panel::image::ImageMode::Off);
    assert_eq!(app.side.current_id(), Some("pdf"));
}
