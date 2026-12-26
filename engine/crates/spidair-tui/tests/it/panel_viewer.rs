//! The side panel as a diagram viewer, driven through the app: placeholders in the transcript, clicks, keys, the
//! column width, scrolling and the diagram cache.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::Theme;
use spidair_tui::app::UiRequest;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::panel::diagram;
use spidair_tui::panel::diagram::Kind;
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::panel::viewer::{self, InvalidWidthPct, Viewer, ViewerConfig, panel_width};
use spidair_types::{AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Message};

/// The Diagrams view's viewer of `app`: the diagrams the session opened and the shown one.
#[expect(clippy::expect_used, reason = "test helper: the app always has its Diagrams view")]
fn viewer(app: &App) -> &Viewer {
    app.diagrams().expect("diagrams view").viewer()
}

const FLOW: &str = "```mermaid\nflowchart TD\n  A[Start run] --> B[Done]\n```\n";
const SECOND: &str = "```mermaid\nflowchart TD\n  A[Second diagram] --> B[x]\n```\n";
const TALL: &str = "```mermaid\nflowchart TD\n  A[Step one] --> B[Step two]\n  B --> C[Step three]\n  C --> D[Step four]\n  D --> E[Step five]\n  E --> F[Step six]\n  F --> G[Step seven]\n  G --> H[Step eight]\n  H --> I[Step nine]\n  I --> J[Step ten]\n  J --> K[Step eleven]\n  K --> L[Step twelve]\n```\n";
const WIDE: &str = "```mermaid\nflowchart LR\n  A[Ingest the raw events] --> B[Normalise each record] --> C[Write to the store] --> D[Notify the subscribers]\n```\n";

/// An app whose assistant message `md` (the text of the fences) has ended.
fn app_ended_with(md: &str) -> App {
    let mut app = quiet_app();
    message_end(&mut app, md);
    app
}

/// Ends an assistant message with `md` in `app`.
fn message_end(app: &mut App, md: &str) {
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(md)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(msg)),
        },
        Instant::now(),
    );
}

/// An app with low motion: a view switch is instant, so a draw right after a click shows the new view.
fn quiet_app() -> App {
    App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true))
}

/// An app that shows the assistant message `md` in its transcript without opening its diagram (a replayed
/// transcript does not open the Diagrams view), so a click opens the diagram.
fn app_with(md: &str) -> App {
    let mut app = quiet_app();
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(md)],
        ..AssistantMessage::default()
    };
    let events = vec![AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(msg)),
    }];
    app.handle_ui(UiRequest::ReplaceTranscript(events), Instant::now());
    app
}

/// Alt+`key`: a side panel key (alt+2 is the Diagrams tab, which gives it the keys).
fn press_alt(app: &mut App, key: char) {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT)),
        Instant::now(),
    );
}

/// Whether a diagram's own rows (not the transcript's placeholder) on `screen` have `text`.
fn diagram_rows_have(screen: &[String], text: &str) -> bool {
    screen.iter().any(|r| r.contains(text) && !r.contains("◆"))
}

/// Whether a row has `text` in the side panel (after its first `┃` divider), where a transcript placeholder beside it
/// cannot count.
fn panel_rows_have(screen: &[String], text: &str) -> bool {
    screen
        .iter()
        .any(|r| r.split_once('┃').is_some_and(|(_, panel)| panel.contains(text)))
}

/// Draws `app` on a `width` x `height` terminal; the screen rows, trailing blanks trimmed.
fn draw(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// Rows of the screen that show a diagram placeholder.
fn placeholder_rows(screen: &[String]) -> Vec<usize> {
    screen
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains("◆ diagram:"))
        .map(|(y, _)| y)
        .collect()
}

fn click(app: &mut App, row: usize) {
    let ev = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: u16::try_from(row).unwrap_or(u16::MAX),
        modifiers: KeyModifiers::NONE,
    });
    app.handle_terminal(ev, Instant::now());
}

/// A wheel notch over the side column (the transcript is left of it).
fn wheel(app: &mut App, kind: MouseEventKind) {
    let ev = Event::Mouse(MouseEvent {
        kind,
        column: 95,
        row: 2,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_terminal(ev, Instant::now());
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now())
}

/// The diagram title shown in the viewer, when it is open.
fn shown_title(app: &App) -> Option<String> {
    viewer(app).diagram().map(|d| d.title.clone())
}

/// Opens the placeholder at screen row `row` and redraws.
fn open_at(app: &mut App, row: usize) {
    draw(app, 100, 30);
    click(app, row);
    draw(app, 100, 30);
}

#[test]
fn placeholder_text_is_exact_and_replaces_the_fence() {
    let mut app = app_with(FLOW);
    let screen = draw(&mut app, 100, 30);
    let rows = placeholder_rows(&screen);
    assert_eq!(rows.len(), 1, "{screen:#?}");
    assert!(
        screen[rows[0]].contains("◆ diagram: Start run — in the side panel; click to reopen"),
        "{:?}",
        screen[rows[0]]
    );
    assert!(
        !screen.iter().any(|r| r.contains("flowchart")),
        "the fence is not drawn inline"
    );
}

#[test]
fn click_on_placeholder_opens_the_diagram_with_its_id() {
    let mut app = app_with(FLOW);
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    assert!(!viewer(&app).is_open());
    click(&mut app, rows[0]);
    let viewer = viewer(&app);
    assert!(viewer.is_open());
    assert_eq!(viewer.count(), 1);
    let id = viewer.current_id().expect("the opened diagram has an id");
    assert!(viewer.diagram().is_some_and(|d| d.title == "Start run"));
    assert!(viewer::stats(id).is_some(), "the id is the cache key");
    let screen = draw(&mut app, 100, 30);
    assert!(diagram_rows_have(&screen, "Start run"), "{screen:#?}");
}

#[test]
fn click_elsewhere_does_nothing() {
    let mut app = app_with(FLOW);
    let screen = draw(&mut app, 100, 30);
    let text_row = screen.iter().position(|r| r.contains("◆ diagram:")).unwrap() + 1;
    click(&mut app, text_row);
    click(&mut app, 29);
    assert!(!viewer(&app).is_open());
}

#[test]
fn the_column_is_drawn_only_while_a_diagram_is_open() {
    let mut app = app_with(FLOW);
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    let diagrams_header = |screen: &[String]| screen.iter().any(|r| r.contains("Diagrams") || r.contains("D…"));
    assert!(!diagrams_header(&draw(&mut app, 100, 30)), "closed: no column");
    click(&mut app, rows[0]);
    assert!(
        diagrams_header(&draw(&mut app, 100, 30)),
        "opened: the Diagrams tab takes the column"
    );
}

#[test]
fn panel_width_is_min_of_natural_and_cap() {
    let d = diagram::render(&FLOW[FLOW.find('\n').unwrap() + 1..FLOW.rfind("```").unwrap()]).unwrap();
    let natural = d.width + 2;
    let cfg = ViewerConfig::default();
    assert_eq!(panel_width(&d, 200, cfg), natural.min(120));
    assert_eq!(panel_width(&d, 100, cfg), natural.min(60));
    assert_eq!(panel_width(&d, 10, cfg), natural.min(6));
    let tight = ViewerConfig::new(10).unwrap();
    assert_eq!(panel_width(&d, 100, tight), natural.min(10));
}

#[test]
fn width_config_default_is_60_and_validates_1_to_100() {
    assert_eq!(ViewerConfig::default().max_width_pct(), 60);
    assert_eq!(ViewerConfig::new(1).unwrap().max_width_pct(), 1);
    assert_eq!(ViewerConfig::new(100).unwrap().max_width_pct(), 100);
    assert_eq!(ViewerConfig::new(0), Err(InvalidWidthPct(0)));
    assert_eq!(ViewerConfig::new(101), Err(InvalidWidthPct(101)));
    assert!(
        InvalidWidthPct(0).to_string().contains("1 and 100"),
        "{}",
        InvalidWidthPct(0)
    );
}

#[test]
fn scroll_clamps_at_both_ends_and_wheel_goes_to_the_viewer() {
    let mut app = app_with(TALL);
    let rows = placeholder_rows(&draw(&mut app, 100, 12));
    click(&mut app, rows[0]);
    draw(&mut app, 100, 12);
    press_alt(&mut app, '2');
    draw(&mut app, 100, 12);
    let total = viewer(&app).diagram().unwrap().lines.len();
    assert!(total > 12, "the probe diagram is taller than the viewer: {total}");
    for _ in 0..50 {
        press(&mut app, KeyCode::PageDown);
        draw(&mut app, 100, 12);
    }
    let bottom = viewer(&app).scroll();
    assert!(bottom > 0 && bottom < total, "scrolled to {bottom} of {total}");
    press(&mut app, KeyCode::PageDown);
    assert_eq!(viewer(&app).scroll(), bottom, "no scroll past the last row");
    for _ in 0..50 {
        press(&mut app, KeyCode::PageUp);
    }
    assert_eq!(viewer(&app).scroll(), 0, "no scroll above the first row");
    wheel(&mut app, MouseEventKind::ScrollDown);
    assert_eq!(viewer(&app).scroll(), 1, "the wheel scrolls the viewer by one row");
    wheel(&mut app, MouseEventKind::ScrollUp);
    wheel(&mut app, MouseEventKind::ScrollUp);
    assert_eq!(viewer(&app).scroll(), 0);
}

#[test]
fn brackets_cycle_and_wrap() {
    let mut app = app_with(&format!("{FLOW}\nbetween\n\n{SECOND}"));
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    assert_eq!(rows.len(), 2, "two placeholders");
    open_at(&mut app, rows[0]);
    let first = viewer(&app).current_id();
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    open_at(&mut app, rows[1]);
    let second = viewer(&app).current_id();
    assert_ne!(first, second);
    assert_eq!(viewer(&app).count(), 2);
    press_alt(&mut app, '2');
    press(&mut app, KeyCode::Right);
    assert_eq!(
        viewer(&app).current_id(),
        first,
        "→ (the next older) wraps to the first"
    );
    press(&mut app, KeyCode::Left);
    assert_eq!(
        viewer(&app).current_id(),
        second,
        "← (the next newer) wraps to the last"
    );
    press(&mut app, KeyCode::Left);
    assert_eq!(viewer(&app).current_id(), first);
    assert!(viewer(&app).diagram().is_some_and(|d| d.title == "Start run"));
}

#[test]
fn reopening_a_diagram_does_not_add_it_again() {
    let mut app = app_with(&format!("{FLOW}\n\n{SECOND}"));
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    open_at(&mut app, rows[0]);
    open_at(&mut app, rows[1]);
    assert_eq!(viewer(&app).count(), 2);
    let screen = draw(&mut app, 100, 30);
    let rows = placeholder_rows(&screen);
    click(&mut app, rows[0]);
    assert_eq!(viewer(&app).count(), 2, "the same diagram is shown again");
    assert!(viewer(&app).diagram().is_some_and(|d| d.title == "Start run"));
}

#[test]
fn keys_are_ordinary_while_the_viewer_is_closed() {
    let mut app = app_with(FLOW);
    draw(&mut app, 100, 30);
    let before = viewer(&app).count();
    assert_eq!(press(&mut app, KeyCode::Char(']')), None);
    assert!(!viewer(&app).is_open());
    assert_eq!(viewer(&app).count(), before, "no diagram was shown by the key");
}

#[test]
fn esc_gives_the_panel_back_and_aborts_only_on_a_second_press_at_the_prompt() {
    let mut app = app_with(FLOW);
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    app.handle_agent(&AgentEvent::AgentStart, Instant::now());
    click(&mut app, rows[0]);
    draw(&mut app, 100, 30);
    press_alt(&mut app, '2');
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        None,
        "focused: Esc gives the keys back and does not abort"
    );
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(AppCommand::InterruptTools),
        "at the prompt, the first Esc interrupts the tool and shows the stop hint"
    );
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(AppCommand::Abort),
        "at the prompt, the second Esc aborts the run"
    );
}

#[test]
fn esc_aborts_a_run_on_the_second_press_when_nothing_is_open() {
    let mut app = app_with(FLOW);
    app.handle_agent(&AgentEvent::AgentStart, Instant::now());
    assert_eq!(press(&mut app, KeyCode::Esc), Some(AppCommand::InterruptTools));
    assert_eq!(press(&mut app, KeyCode::Esc), Some(AppCommand::Abort));
}

#[test]
fn a_fence_that_does_not_fit_keeps_the_raw_code_block() {
    let mut app = app_with(WIDE);
    let screen = draw(&mut app, 60, 40);
    assert!(placeholder_rows(&screen).is_empty(), "{screen:#?}");
    assert!(screen.iter().any(|r| r.contains("flowchart LR")), "{screen:#?}");
    assert!(screen.iter().any(|r| r.contains("Ingest the raw events")));
}

#[test]
fn a_fence_that_is_not_closed_yet_is_not_a_diagram() {
    let mut app = app_with("```mermaid\nflowchart TD\n  A[Partial] --> B[");
    let screen = draw(&mut app, 100, 30);
    assert!(placeholder_rows(&screen).is_empty(), "{screen:#?}");
}

#[test]
fn per_frame_draws_do_not_render_the_diagram_again() {
    let mut app = app_with(FLOW);
    let rows = placeholder_rows(&draw(&mut app, 100, 30));
    click(&mut app, rows[0]);
    draw(&mut app, 100, 30);
    let id = viewer(&app).current_id().unwrap();
    let before = viewer::stats(id).unwrap();
    assert_eq!(before.renders, 1);
    for _ in 0..5 {
        draw(&mut app, 100, 30);
    }
    let after = viewer::stats(id).unwrap();
    assert_eq!(after.renders, 1, "rendered once");
    assert_eq!(after.hits, before.hits, "frames do not even look the cache up");
    // A new layout (a resize) is answered by the cache, not by rendering again.
    draw(&mut app, 90, 30);
    let resized = viewer::stats(id).unwrap();
    assert_eq!(resized.renders, 1);
    assert!(resized.hits > after.hits, "the relayout asks the cache");
}

#[test]
fn a_streamed_fence_becomes_a_placeholder_that_opens() {
    use spidair_types::AssistantEvent;
    let text = format!("Intro paragraph.\n\n{FLOW}\nAfter the diagram.\n\n{SECOND}");
    let mut app = quiet_app();
    let mut now = Instant::now();
    app.handle_agent(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextStart { content_index: 0 },
        },
        now,
    );
    for chunk in text.as_bytes().chunks(7) {
        now += std::time::Duration::from_millis(40);
        let delta = String::from_utf8_lossy(chunk).into_owned();
        app.handle_agent(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta {
                    content_index: 0,
                    delta,
                },
            },
            now,
        );
        app.tick(now);
        draw(&mut app, 100, 30);
    }
    let msg = AssistantMessage {
        content: vec![ContentBlock::text(&text)],
        ..AssistantMessage::default()
    };
    app.handle_agent(
        &AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(msg)),
        },
        now,
    );
    now += std::time::Duration::from_mins(1);
    app.tick(now);
    let screen = draw(&mut app, 100, 30);
    let rows = placeholder_rows(&screen);
    assert_eq!(rows.len(), 2, "{screen:#?}");
    assert!(screen.iter().any(|r| r.contains("After the diagram.")), "{screen:#?}");
    open_at(&mut app, rows[1]);
    assert!(viewer(&app).diagram().is_some_and(|d| d.title == "Second diagram"));
}

/// A fence 49 columns wide (a 51-column box): while the viewer is open the transcript is narrower than that.
const MID: &str = "```mermaid\nflowchart LR\n  A[Read config] --> B[Parse settings] --> C[Go]\n```\n";

/// Rows of the screen that show the first line of a raw mermaid fence.
fn raw_fence_rows(screen: &[String]) -> usize {
    screen.iter().filter(|r| r.contains("flowchart")).count()
}

/// The decisions a screen shows: the placeholder rows and the raw fences.
fn decisions(screen: &[String]) -> (usize, usize) {
    (placeholder_rows(screen).len(), raw_fence_rows(screen))
}

#[test]
fn opening_the_viewer_leaves_every_placeholder_decision_unchanged() {
    // Two fences that fit the 60 % cap of a 100-column terminal, one that does not.
    let mut app = app_with(&format!("{FLOW}\n\n{MID}\n\n{WIDE}"));
    let closed = draw(&mut app, 100, 40);
    assert_eq!(decisions(&closed), (2, 1), "{closed:#?}");
    let rows = placeholder_rows(&closed);
    click(&mut app, rows[0]);
    let open = draw(&mut app, 100, 40);
    assert!(viewer(&app).is_open());
    assert_eq!(decisions(&open), (2, 1), "viewer open on the first: {open:#?}");
    // The transcript is narrower now; the decision for the 49-column fence must not follow it.
    let closed_again = draw(&mut app, 100, 40);
    assert_eq!(decisions(&closed_again), (2, 1), "{closed_again:#?}");
    let rows = placeholder_rows(&closed_again);
    click(&mut app, rows[1]);
    let open_mid = draw(&mut app, 100, 40);
    assert_eq!(
        decisions(&open_mid),
        (2, 1),
        "viewer open on the 49-column one: {open_mid:#?}"
    );
}

#[test]
fn a_fence_wider_than_the_cap_stays_raw_with_the_viewer_open_or_closed() {
    let mut app = app_with(&format!("{WIDE}\n\n{FLOW}"));
    let closed = draw(&mut app, 100, 40);
    assert!(
        closed.iter().any(|r| r.contains("Ingest the raw events")),
        "{closed:#?}"
    );
    assert_eq!(decisions(&closed), (1, 1), "{closed:#?}");
    click(&mut app, placeholder_rows(&closed)[0]);
    let open = draw(&mut app, 100, 40);
    assert!(
        open.iter().any(|r| r.contains("flowchart")),
        "still raw while open: {open:#?}"
    );
    assert_eq!(decisions(&open), (1, 1), "{open:#?}");
}

#[test]
fn placeholders_stay_placeholders_after_a_click() {
    let mut app = app_with(&format!("{FLOW}\n\n{MID}"));
    let rows = placeholder_rows(&draw(&mut app, 100, 40));
    click(&mut app, rows[0]);
    draw(&mut app, 100, 40);
    assert!(viewer(&app).is_open());
    assert_eq!(decisions(&draw(&mut app, 100, 40)), (2, 0));
    let rows = placeholder_rows(&draw(&mut app, 100, 40));
    click(&mut app, rows[1]);
    assert_eq!(decisions(&draw(&mut app, 100, 40)), (2, 0), "after the second click");
}

#[test]
fn a_terminal_resize_recomputes_the_cap_and_the_viewer_state_does_not_matter() {
    // Terminal 100: cap 60 (diagram 58 wide). Terminal 40: cap 24 (diagram 22 wide): the 49-column fence goes raw.
    let mut app = app_with(&format!("{FLOW}\n\n{MID}"));
    assert_eq!(decisions(&draw(&mut app, 100, 40)), (2, 0));
    assert_eq!(
        decisions(&draw(&mut app, 40, 40)),
        (1, 1),
        "the decision follows the new width"
    );
    assert!(!viewer(&app).is_open(), "the viewer was closed for both frames");
    assert_eq!(
        decisions(&draw(&mut app, 100, 40)),
        (2, 0),
        "and back at the wide terminal"
    );
    // The same holds with the viewer open: the width decides, not the viewer.
    let rows = placeholder_rows(&draw(&mut app, 100, 40));
    click(&mut app, rows[0]);
    assert_eq!(decisions(&draw(&mut app, 100, 40)), (2, 0));
    assert_eq!(decisions(&draw(&mut app, 40, 40)), (1, 1));
}

#[test]
fn diagram_cap_is_the_viewer_box_less_its_border() {
    let default = ViewerConfig::default();
    assert_eq!(viewer::box_cap(100, default), 60);
    let settings = PanelSettings::default();
    assert_eq!(viewer::diagram_cap(100, &settings), 58);
    assert_eq!(viewer::diagram_cap(40, &settings), 22);
    assert_eq!(viewer::diagram_cap(1, &settings), 0, "no room for a diagram");
    // The fit gate: a diagram exactly as wide as the cap is a placeholder, one column more is raw.
    let d = diagram::render(&FLOW[FLOW.find('\n').unwrap() + 1..FLOW.rfind("```").unwrap()]).unwrap();
    assert!(diagram::fits(&d, d.width));
    assert!(!diagram::fits(&d, d.width - 1));
}

#[test]
fn finished_message_opens_its_diagram_in_the_panel() {
    let mut app = app_ended_with(FLOW);
    assert!(viewer(&app).is_open(), "the panel shows the diagram without a click");
    assert_eq!(viewer(&app).count(), 1);
    assert_eq!(shown_title(&app).as_deref(), Some("Start run"));
    let screen = draw(&mut app, 100, 30);
    assert!(diagram_rows_have(&screen, "Start run"), "{screen:#?}");
    // The transcript still shows the placeholder, now pointing at the panel.
    let rows = placeholder_rows(&screen);
    assert_eq!(rows.len(), 1, "{screen:#?}");
    assert!(
        screen[rows[0]].contains("◆ diagram: Start run — in the side panel; click to reopen"),
        "{:?}",
        screen[rows[0]]
    );
}

#[test]
fn a_second_message_with_a_diagram_replaces_the_shown_one() {
    let mut app = app_ended_with(FLOW);
    message_end(&mut app, SECOND);
    assert!(viewer(&app).is_open());
    assert_eq!(shown_title(&app).as_deref(), Some("Second diagram"));
    assert_eq!(viewer(&app).count(), 2);
    let screen = draw(&mut app, 100, 30);
    assert!(panel_rows_have(&screen, "Second diagram"), "{screen:#?}");
}

#[test]
fn the_newest_fence_of_a_finished_message_is_the_one_shown() {
    let app = app_ended_with(&format!("{FLOW}\n\nbetween\n\n{SECOND}"));
    assert_eq!(shown_title(&app).as_deref(), Some("Second diagram"));
    assert_eq!(viewer(&app).count(), 1, "only the newest one is opened");
}

#[test]
fn a_streaming_message_does_not_open_the_panel() {
    let mut app = quiet_app();
    let now = Instant::now();
    app.handle_agent(
        &AgentEvent::MessageStart {
            message: Box::new(Message::Assistant(AssistantMessage::default())),
        },
        now,
    );
    app.handle_agent(
        &AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::TextDelta {
                content_index: 0,
                delta: FLOW.to_owned(),
            },
        },
        now,
    );
    assert!(!viewer(&app).is_open(), "the message has not ended");
    assert_eq!(viewer(&app).count(), 0);
}

#[test]
fn a_message_without_a_closed_mermaid_fence_leaves_the_panel_closed() {
    assert!(!viewer(&app_ended_with("plain text, no diagram")).is_open());
    assert!(!viewer(&app_ended_with("```mermaid\nflowchart TD\n  A[Partial] --> B[")).is_open());
}

#[test]
fn a_diagram_wider_than_the_cap_does_not_open_the_panel() {
    let mut app = quiet_app();
    // The cap comes from the terminal width the app last drew at: 60 % of 60 columns, less the border.
    draw(&mut app, 60, 40);
    message_end(&mut app, WIDE);
    assert!(!viewer(&app).is_open());
    let screen = draw(&mut app, 60, 40);
    assert_eq!(placeholder_rows(&screen), Vec::<usize>::new(), "{screen:#?}");
}

#[test]
fn a_diagram_that_does_not_render_shows_the_error_in_the_panel() {
    let mut app = app_ended_with("```mermaid\nnot a diagram at all\n```\n");
    assert!(viewer(&app).is_open());
    assert_eq!(viewer(&app).diagram().map(|d| d.kind), Some(Kind::Error));
    let screen = draw(&mut app, 100, 30);
    assert!(diagram_rows_have(&screen, "unsupported diagram type"), "{screen:#?}");
    // The transcript keeps the fence as a code block: no placeholder.
    assert!(placeholder_rows(&screen).is_empty(), "{screen:#?}");
}

// ---- Diagrams tab model: new-diagram queue, per-diagram scroll, newest first, body rendering ----

/// A closed mermaid body (no fences) with `label` in its first node and enough rows to scroll.
fn tall_src(label: &str) -> String {
    let mut s = format!("flowchart TD\n  A[{label}] --> B[b]\n");
    let rows: Vec<String> = (0..12).map(|i| format!("  B --> N{i}[row {i}]")).collect();
    s.push_str(&rows.join("\n"));
    s.push('\n');
    s
}

/// Renders the mermaid `src` (a fence body) in the cache through a throwaway viewer and returns its id.
fn id_of_src(src: &str) -> viewer::DiagramId {
    let mut v = Viewer::new(ViewerConfig::default());
    v.open_newest(&format!("```mermaid\n{src}```\n"), 200);
    let Some(id) = v.current_id() else {
        panic!("the fixture renders")
    };
    assert_eq!(v.diagram().map(|d| d.kind), Some(Kind::Flowchart), "fixture renders");
    id
}

#[test]
fn take_new_yields_each_successful_first_render_once() {
    let src = "flowchart TD\n  A[Queue probe one] --> B[x]\n";
    let id = id_of_src(src);
    let first = viewer::take_new();
    assert!(first.contains(&id), "{first:?}");
    assert!(!viewer::take_new().contains(&id), "drained: not yielded again");
    // A cache hit is not a new render.
    assert_eq!(id_of_src(src), id);
    assert!(!viewer::take_new().contains(&id), "a repeat lookup is not new");
}

#[test]
fn take_new_does_not_queue_a_failed_render() {
    let mut v = Viewer::new(ViewerConfig::default());
    v.open_newest("```mermaid\nnot a diagram queue probe\n```\n", 100);
    let id = v.current_id().expect("the error view is opened");
    assert_eq!(v.diagram().map(|d| d.kind), Some(Kind::Error));
    assert!(!viewer::take_new().contains(&id), "a failed render is not queued");
}

#[test]
fn per_diagram_scroll_survives_next_and_prev() {
    let a = id_of_src(&tall_src("Scroll A"));
    let b = id_of_src(&tall_src("Scroll B"));
    let mut v = Viewer::new(ViewerConfig::default());
    v.show(a);
    let mut buf = Buffer::empty(Rect::new(0, 0, 40, 4));
    v.render_body(Rect::new(0, 0, 40, 4), &mut buf, &Theme::default());
    v.scroll_by(3);
    assert_eq!(v.scroll(), 3);
    v.show(b);
    assert_eq!(v.scroll(), 0, "a new diagram starts at its first row");
    v.render_body(Rect::new(0, 0, 40, 4), &mut buf, &Theme::default());
    v.scroll_by(2);
    v.next();
    assert_eq!(v.current_id(), Some(a));
    assert_eq!(v.scroll(), 3, "A kept its scroll");
    v.prev();
    assert_eq!(v.current_id(), Some(b));
    assert_eq!(v.scroll(), 2, "B kept its scroll");
    v.next();
    v.next();
    assert_eq!(v.scroll(), 2, "back to B after wrapping keeps it too");
}

#[test]
fn newest_first_after_three_shows() {
    let a = id_of_src(&tall_src("Order A"));
    let b = id_of_src(&tall_src("Order B"));
    let c = id_of_src(&tall_src("Order C"));
    let mut v = Viewer::new(ViewerConfig::default());
    assert_eq!(v.newest_first(), Vec::<viewer::DiagramId>::new());
    v.show(a);
    v.show(b);
    v.show(c);
    assert_eq!(v.newest_first(), vec![c, b, a]);
    v.show(a);
    assert_eq!(v.newest_first(), vec![c, b, a], "reshowing does not reorder");
}

#[test]
fn step_newest_wraps_both_ways() {
    let a = id_of_src(&tall_src("Step A"));
    let b = id_of_src(&tall_src("Step B"));
    let c = id_of_src(&tall_src("Step C"));
    let mut v = Viewer::new(ViewerConfig::default());
    v.show(a);
    v.show(b);
    v.show(c);
    // Newest first: c, b, a. Shown: c.
    v.step_newest(1);
    assert_eq!(v.current_id(), Some(b));
    v.step_newest(1);
    assert_eq!(v.current_id(), Some(a));
    v.step_newest(1);
    assert_eq!(v.current_id(), Some(c), "wraps from the oldest to the newest");
    v.step_newest(-1);
    assert_eq!(v.current_id(), Some(a), "wraps from the newest back to the oldest");
    v.step_newest(-1);
    assert_eq!(v.current_id(), Some(b));
    v.step_newest(-4);
    assert_eq!(v.current_id(), Some(c), "a larger step wraps too");
}

#[test]
fn select_id_unknown_is_false_and_changes_nothing() {
    let a = id_of_src(&tall_src("Select A"));
    let b = id_of_src(&tall_src("Select B"));
    let mut v = Viewer::new(ViewerConfig::default());
    assert!(!v.select_id(a), "nothing opened yet");
    v.show(a);
    v.show(b);
    let stranger = id_of_src(&tall_src("Select never opened"));
    assert!(!v.select_id(stranger));
    assert_eq!(v.current_id(), Some(b));
    assert!(v.is_open());
    assert_eq!(v.count(), 2);
}

#[test]
fn select_id_makes_it_current_and_keeps_open_state() {
    let a = id_of_src(&tall_src("Pick A"));
    let b = id_of_src(&tall_src("Pick B"));
    let mut v = Viewer::new(ViewerConfig::default());
    v.show(a);
    v.show(b);
    v.close();
    assert!(v.select_id(a));
    assert_eq!(v.current_id(), Some(a));
    assert!(!v.is_open(), "closed stays closed");
    assert_eq!(v.diagram().map(|d| d.title.as_str()), Some("Pick A"));
}

#[test]
fn render_body_draws_rows_from_the_offset_clipped_without_border() {
    let id = id_of_src(&tall_src("Body probe"));
    let mut v = Viewer::new(ViewerConfig::default());
    v.show(id);
    let area = Rect::new(1, 2, 12, 3);
    let mut buf = Buffer::empty(Rect::new(0, 0, 30, 8));
    let theme = Theme::default();
    v.render_body(area, &mut buf, &theme);
    let lines = v.diagram().unwrap().lines.clone();
    let row = |buf: &Buffer, y: u16| -> String { (1..13).map(|x| buf[(x, y)].symbol()).collect::<String>() };
    for (k, line) in lines.iter().take(3).enumerate() {
        let want: String = line.chars().take(12).collect();
        assert_eq!(row(&buf, 2 + u16::try_from(k).unwrap()).trim_end(), want.trim_end());
    }
    // Nothing outside the area, no border glyph at the area's corner.
    assert_eq!(buf[(0, 2)].symbol(), " ");
    assert_eq!(buf[(1, 2)].symbol(), lines[0].chars().next().unwrap().to_string());
    // Scrolled by one row: the rows start at the second line.
    v.scroll_by(1);
    v.render_body(area, &mut buf, &theme);
    let want: String = lines[1].chars().take(12).collect();
    assert_eq!(row(&buf, 2).trim_end(), want.trim_end());
}

#[test]
fn render_body_draws_nothing_without_a_diagram() {
    let mut v = Viewer::new(ViewerConfig::default());
    let area = Rect::new(0, 0, 10, 4);
    let mut buf = Buffer::empty(area);
    v.render_body(area, &mut buf, &Theme::default());
    assert!((0..4).all(|y| (0..10).all(|x| buf[(x, y)].symbol() == " ")));
}

#[test]
fn a_scroll_right_mouse_event_over_the_diagrams_body_scrolls_it() {
    let mut app = quiet_app();
    // A wide terminal first: the cap for a fence to open is the last frame's width.
    draw(&mut app, 200, 30);
    message_end(&mut app, WIDE);
    draw(&mut app, 100, 30);
    assert_eq!(viewer(&app).hscroll(), 0);
    wheel(&mut app, MouseEventKind::ScrollRight);
    assert_eq!(viewer(&app).hscroll(), 4);
    wheel(&mut app, MouseEventKind::ScrollLeft);
    assert_eq!(viewer(&app).hscroll(), 0);
}

#[test]
fn viewer_scroll_cols_clamps_and_cuts_rows_by_display_width() {
    let id =
        id_of_src("flowchart LR\n  A[Ingest the raw events] --> B[Normalise each record] --> C[Write to the store]\n");
    let mut v = Viewer::new(ViewerConfig::default());
    v.show(id);
    let area = Rect::new(0, 0, 20, 8);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    v.render_body(area, &mut buf, &theme);
    let widest = usize::from(v.diagram().unwrap().width);
    assert_eq!(v.hidden_cols(), (false, true));
    v.scroll_cols(-5);
    assert_eq!(v.hscroll(), 0);
    v.scroll_cols(1000);
    assert_eq!(v.hscroll(), widest - 20, "never past the widest row");
    v.render_body(area, &mut buf, &theme);
    assert_eq!(v.hidden_cols(), (true, false));
    let lines = v.diagram().unwrap().lines.clone();
    let row: String = (0..20).map(|x| buf[(x, 1)].symbol()).collect();
    let want: String = lines[1].chars().skip(widest - 20).collect();
    assert_eq!(row.trim_end(), want.trim_end());
}
