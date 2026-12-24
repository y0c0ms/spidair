//! The panel views in the real app, for review screenshots: a scripted run whose answer holds a Mermaid flowchart,
//! and the browser live view on a fake frame stream.
//!
//! `cargo run -p spidair-tui --example panel_review -- [--browser] [--browser-plan detect|halfblock]
//! [--edit-view [path]] [--files <dir>] [--notes <dir>]`
//!
//! The app is [`App::run`] itself (the terminal loop that writes the kitty images after each frame), so the screens
//! are the app's. Without `--browser` the scripted run is the only source: the answer's ```` ```mermaid ```` fence
//! shows as the one-line placeholder in the transcript (panel closed). A left click on that row opens the diagram in
//! the viewer column, capped at 60% of the width.
//!
//! With `--browser` the app mounts a [`BrowserFeed`] on a fake wire-v1 stream ([`BrowserFeed::from_channels`]): a
//! hello, a status with `driving: true` (which opens the browser column), a caption `agent is clicking ...`, and
//! frames of JPEGs generated here at 4 fps. The column shows the URL and title, the `driving` indicator, the caption and
//! the image. Ctrl+X sends the stream's stop: the fake stream then ends and the column closes.
//!
//! `--browser-plan detect` (default) lets the app probe the terminal (kitty on Ghostty). `--browser-plan halfblock`
//! sets the half-block capabilities with [`App::with_browser_caps`]: no probe, the frames draw as half-block cells.
//!
//! `--edit-view [path]` opens the edit pane before the loop starts, on `path` (else on the file the pane showed last,
//! else on the session's first changed one), by running the `/edit <path>` the operator would type — so the pane can be
//! reviewed without the key dance. The pane reads the file on its own thread: the first frames are empty.
//!
//! `--notes <dir>` points the Notes tab at a notes folder (the folder itself, normally `<cwd>/.spidair/notes`), expands
//! the side column and selects the tab; the notes are scanned on the tab's own thread, so the first frames are empty.
//! With `--notes` the scripted answer is prose with no flowchart, so nothing takes the column away from Notes.
//! Prompts are not answered: there is no agent. Ctrl+C twice or Ctrl+D quits.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, Rgb, RgbImage};
use spidair_browser_view::{CaptionPhase, Frame, ViewEvent};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::panel::browser_feed::{BrowserFeed, FeedCommand};
use spidair_tui::panel::image::Caps;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Frame size of the fake page, in pixels.
const WIDTH: u32 = 960;
const HEIGHT: u32 = 600;
/// Frames per second of the fake stream.
const FPS: u64 = 4;
/// Pages generated for the stream; the stream cycles through them.
const PAGES: u32 = 12;
const URL: &str = "https://shop.example.test/checkout";
const TITLE: &str = "Checkout - Example Shop";
const TAB: u64 = 7;

/// The scripted answer: a flowchart fence between two paragraphs.
const ANSWER: &str = "The request takes three steps before the page renders:\n\n```mermaid\nflowchart TD\n    \
A[Client request] --> B{Session valid?}\n    B -->|yes| C[Load session]\n    B -->|no| D[Redirect to sign-in]\n    \
C --> E[Render page]\n```\n\nOnly the session check reads the store.";
/// The same answer without the flowchart: what `--notes` shows, so no diagram opens over the Notes tab.
const PLAIN_ANSWER: &str = "The request takes three steps before the page renders: the session is checked, the \
session is loaded, and the page is rendered.\n\nOnly the session check reads the store.";

/// The command line: whether the browser feed is mounted, the terminal capabilities it draws with (`None`: detect),
/// whether the edit pane opens at start (on `edit_path` when the flag was given one), the Files folder and the notes
/// folder the
/// tab shows (`None`: the tab stays empty).
struct Options {
    browser: bool,
    caps: Option<Caps>,
    edit_view: bool,
    edit_path: Option<PathBuf>,
    notes: Option<PathBuf>,
    /// `--files <dir>`: the folder the Files tab opens on at start.
    files: Option<PathBuf>,
}

/// The half-block plan: no kitty, no sixel, colours on (what the browser column draws without graphics).
const HALFBLOCK: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};

fn main() -> io::Result<()> {
    let Options {
        browser,
        caps,
        edit_view,
        edit_path,
        notes,
        files,
    } = parse_args()?;
    let (agent_tx, agent_rx) = unbounded_channel::<AgentEvent>();
    let (_ui_tx, ui_rx) = unbounded_channel::<UiRequest>();
    let (out_tx, _out_rx) = unbounded_channel::<AppCommand>();
    // The notes review is about the tab: its answer has no diagram, so the diagrams never take the column.
    let diagram = notes.is_none();
    thread::spawn(move || run_script(&agent_tx, diagram));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async move {
        if browser {
            let (view_tx, view_rx) = mpsc::channel();
            let (cmd_tx, cmd_rx) = unbounded_channel::<FeedCommand>();
            thread::spawn(move || fake_stream(&view_tx, cmd_rx));
            let feed = BrowserFeed::from_channels(view_rx, cmd_tx);
            let build = move || {
                let app = with_notes(
                    with_files_view(with_edit_view(build_app(), edit_view, edit_path), files),
                    notes,
                )
                .with_browser_feed(feed);
                match caps {
                    Some(caps) => app.with_browser_caps(caps),
                    None => app,
                }
            };
            App::run(build, agent_rx, ui_rx, out_tx).await
        } else {
            App::run(
                move || {
                    with_notes(
                        with_files_view(with_edit_view(build_app(), edit_view, edit_path), files),
                        notes,
                    )
                },
                agent_rx,
                ui_rx,
                out_tx,
            )
            .await
        }
    })
}

/// The app as the review shows it: the footer's values set, nothing else.
fn build_app() -> App {
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::SetFooterData(Box::new(footer())), Instant::now());
    app
}

/// `--edit-view [path]`: opens the edit pane before the loop starts. The route is the operator's own — `/edit <path>`
/// in the prompt and Enter — so the flag shows exactly what `/edit` shows, and without a path it opens on the file the
/// pane showed last (else on the session's first changed one), as the bare `/edit` does. Nothing happens without the
/// flag.
fn with_edit_view(mut app: App, flag: bool, path: Option<PathBuf>) -> App {
    if !flag {
        return app;
    }
    let now = Instant::now();
    let text = match path {
        Some(path) => format!("/edit {}", path.display()),
        None => "/edit".to_owned(),
    };
    app.handle_ui(UiRequest::PrefillEditor(text), now);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);
    app
}

/// `--files <dir>`: opens the Files tab on `dir`, with the Nerd glyphs the review page pins. The route is the
/// operator's own — `alt+4` selects the Files tab — so the flag shows exactly what the tab shows.
fn with_files_view(mut app: App, files: Option<PathBuf>) -> App {
    let Some(dir) = files else {
        return app;
    };
    let now = Instant::now();
    app = app.with_session_cwd(dir);
    app.set_icon_mode(IconMode::Nerd);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::ALT)), now);
    app
}

/// `--notes <dir>`: the Notes tab shows `dir`, the notes folder itself (normally `<cwd>/.spidair/notes`), with the
/// Nerd state glyphs the review page pins (as `--files` does for its type glyphs).
fn with_notes(mut app: App, notes: Option<PathBuf>) -> App {
    match notes {
        Some(dir) => {
            app = app.with_notes_dir(dir);
            app.set_icon_mode(IconMode::Nerd);
            app
        }
        None => app,
    }
}

/// `--browser`, `--browser-plan detect|halfblock` (default `detect`), `--edit-view [path]` (the path is optional:
/// the next argument, when it is not another flag) and `--notes <dir>`.
fn parse_args() -> io::Result<Options> {
    let usage = "usage: panel_review [--browser] [--browser-plan detect|halfblock] [--edit-view [path]] \
                 [--notes <dir>]";
    let mut args = std::env::args().skip(1).peekable();
    let mut options = Options {
        browser: false,
        caps: None,
        edit_view: false,
        edit_path: None,
        notes: None,
        files: None,
    };
    let mut plan = String::from("detect");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--browser" => options.browser = true,
            "--browser-plan" => plan = args.next().ok_or(usage).map_err(io::Error::other)?,
            "--edit-view" => {
                options.edit_view = true;
                if args.peek().is_some_and(|next| !next.starts_with("--")) {
                    options.edit_path = args.next().map(PathBuf::from);
                }
            }
            "--files" => {
                options.files = Some(PathBuf::from(args.next().ok_or(usage).map_err(io::Error::other)?));
            }
            "--notes" => {
                let dir = args.next().ok_or_else(|| io::Error::other(usage))?;
                options.notes = Some(PathBuf::from(dir));
            }
            _ => return Err(io::Error::other(usage)),
        }
    }
    match plan.as_str() {
        "detect" => Ok(options),
        "halfblock" => {
            options.caps = Some(HALFBLOCK);
            Ok(options)
        }
        other => Err(io::Error::other(format!("unknown browser plan {other:?}; {usage}"))),
    }
}

/// The footer's values: a checkout in the shop's repo, the model of the scripted run.
fn footer() -> FooterData {
    FooterData {
        cwd: "~/src/spidair".into(),
        git_branch: Some("main".into()),
        model: Some("claude-demo".into()),
        provider: Some("anthropic".into()),
        thinking_level: Some("medium".into()),
        context_window: 200_000,
        ..FooterData::default()
    }
}

/// The scripted run: a prompt, then the answer (with the flowchart unless `diagram` is off), each at its time from the
/// start.
fn run_script(to_app: &UnboundedSender<AgentEvent>, diagram: bool) {
    let start = Instant::now();
    for (at, ev) in script(diagram) {
        thread::sleep(at.saturating_sub(start.elapsed()));
        if to_app.send(ev).is_err() {
            return;
        }
    }
}

/// The scripted events, each with its time from the start.
fn script(diagram: bool) -> Vec<(Duration, AgentEvent)> {
    let at = Duration::from_millis;
    let prompt = Message::User(UserMessage::new("Explain the request flow, with a diagram."));
    let answer = Message::Assistant(AssistantMessage {
        content: vec![ContentBlock::text(if diagram { ANSWER } else { PLAIN_ANSWER })],
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: "claude-demo".into(),
        stop_reason: StopReason::Stop,
        timestamp: 2_000,
        ..AssistantMessage::default()
    });
    vec![
        (at(300), AgentEvent::AgentStart),
        (
            at(300),
            AgentEvent::MessageEnd {
                message: Box::new(prompt),
            },
        ),
        (at(400), AgentEvent::TurnStart),
        (
            at(500),
            AgentEvent::MessageEnd {
                message: Box::new(answer.clone()),
            },
        ),
        (
            at(500),
            AgentEvent::TurnEnd {
                message: Box::new(answer),
                tool_results: Vec::new(),
            },
        ),
        (at(600), AgentEvent::AgentEnd { messages: Vec::new() }),
    ]
}

/// The browser's wire-v1 stream: a hello, a status that starts the driving, a caption, then a frame every 1/FPS
/// seconds. Ctrl+X (the stop command) ends the stream, which closes the column.
fn fake_stream(to_app: &Sender<ViewEvent>, mut commands: UnboundedReceiver<FeedCommand>) {
    let jpegs: Vec<Vec<u8>> = (0..PAGES).filter_map(|i| jpeg(&page(i))).collect();
    let hello = ViewEvent::Hello {
        protocol: 2,
        driving: false,
        tab_id: Some(TAB),
        reason: None,
    };
    let status = ViewEvent::Status {
        driving: true,
        tab_id: Some(TAB),
        reason: None,
    };
    let caption = ViewEvent::Caption {
        tab_id: Some(TAB),
        phase: CaptionPhase::Start,
        text: "agent is clicking \"Place order\"".to_owned(),
    };
    for event in [hello, status, caption] {
        if to_app.send(event).is_err() {
            return;
        }
    }
    let mut seq = 0_u64;
    loop {
        // The fake browser answers the operator's inputs with an ack (the app times them); stop ends the stream.
        match commands.try_recv() {
            Ok(FeedCommand::Stop) => return,
            Ok(FeedCommand::Input { id, .. }) => {
                let ack = ViewEvent::Ack {
                    id,
                    ok: true,
                    error: None,
                };
                if to_app.send(ack).is_err() {
                    return;
                }
            }
            // The fake browser has no viewport: its size is not what the review shows. It has no picker either.
            Ok(FeedCommand::Resume | FeedCommand::Viewport { .. } | FeedCommand::Pick { .. }) | Err(_) => {}
        }
        seq += 1;
        let index = usize::try_from(seq - 1).unwrap_or(0) % jpegs.len().max(1);
        let Some(jpeg) = jpegs.get(index) else {
            return;
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
        let frame = ViewEvent::Frame(Frame {
            seq,
            tab_id: TAB,
            url: URL.to_owned(),
            title: TITLE.to_owned(),
            ts,
            width: WIDTH,
            height: HEIGHT,
            // The fake page's layout size is the frame's pixel size.
            css_width: Some(WIDTH),
            css_height: Some(HEIGHT),
            jpeg: jpeg.clone(),
        });
        if to_app.send(frame).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(1000 / FPS));
    }
}

/// A fake shop page: a top bar, a heading, text bars, and a blue button the cursor moves to.
fn page(i: u32) -> RgbImage {
    let mut img = RgbImage::from_pixel(WIDTH, HEIGHT, Rgb([250, 250, 252]));
    fill(&mut img, 0, 0, WIDTH, 56, [36, 41, 52]);
    for k in 0..4 {
        fill(&mut img, 24 + k * 96, 20, 72, 16, [96, 104, 120]);
    }
    fill(&mut img, 60, 96, 420, 30, [30, 34, 44]);
    for row in 0..11_u32 {
        let width = 360 + (row * 97 + 41) % 480;
        fill(&mut img, 60, 150 + row * 30, width, 12, [150, 156, 168]);
    }
    let pressed = i >= PAGES * 2 / 3;
    let button = if pressed { [29, 78, 216] } else { [37, 99, 235] };
    fill(&mut img, 60, 480, 240, 56, button);
    fill(&mut img, 92, 500, 176, 16, [255, 255, 255]);
    // The cursor walks from the list to the button over the cycle.
    let (x0, y0, x1, y1) = (480, 260, 210, 510);
    let x = x0 - (x0 - x1) * i / PAGES;
    let y = y0 + (y1 - y0) * i / PAGES;
    fill(&mut img, x, y, 14, 22, [17, 17, 17]);
    img
}

/// Fills a `w x h` rectangle at `(x, y)`, clipped to the image.
fn fill(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, colour: [u8; 3]) {
    for py in y..y.saturating_add(h).min(HEIGHT) {
        for px in x..x.saturating_add(w).min(WIDTH) {
            img.put_pixel(px, py, Rgb(colour));
        }
    }
}

fn jpeg(img: &RgbImage) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 85)
        .encode_image(&DynamicImage::ImageRgb8(img.clone()))
        .ok()?;
    Some(bytes)
}
