//! The panel views in the real app, for review screenshots: a scripted run whose answer holds a Mermaid flowchart.
//!
//! `cargo run -p spidair-tui --example panel_review -- [--edit-view [path]] [--files <dir>] [--notes <dir>]`
//!
//! The app is [`App::run`] itself (the terminal loop that writes the kitty images after each frame), so the screens
//! are the app's. The scripted run is the only source: the answer's ```` ```mermaid ```` fence
//! shows as the one-line placeholder in the transcript (panel closed). A left click on that row opens the diagram in
//! the viewer column, capped at 60% of the width.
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
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason, UserMessage};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// The scripted answer: a flowchart fence between two paragraphs.
const ANSWER: &str = "The request takes three steps before the page renders:\n\n```mermaid\nflowchart TD\n    \
A[Client request] --> B{Session valid?}\n    B -->|yes| C[Load session]\n    B -->|no| D[Redirect to sign-in]\n    \
C --> E[Render page]\n```\n\nOnly the session check reads the store.";
/// The same answer without the flowchart: what `--notes` shows, so no diagram opens over the Notes tab.
const PLAIN_ANSWER: &str = "The request takes three steps before the page renders: the session is checked, the \
session is loaded, and the page is rendered.\n\nOnly the session check reads the store.";

/// The command line: whether the edit pane opens at start (on `edit_path` when the flag was given one), the Files folder
/// and the notes folder the tab shows (`None`: the tab stays empty).
struct Options {
    edit_view: bool,
    edit_path: Option<PathBuf>,
    notes: Option<PathBuf>,
    /// `--files <dir>`: the folder the Files tab opens on at start.
    files: Option<PathBuf>,
}

fn main() -> io::Result<()> {
    let Options {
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

/// `--edit-view [path]` (the path is optional: the next argument, when it is not another flag) and `--notes <dir>`.
fn parse_args() -> io::Result<Options> {
    let usage = "usage: panel_review [--edit-view [path]] [--files <dir>] [--notes <dir>]";
    let mut args = std::env::args().skip(1).peekable();
    let mut options = Options {
        edit_view: false,
        edit_path: None,
        notes: None,
        files: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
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
    Ok(options)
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
