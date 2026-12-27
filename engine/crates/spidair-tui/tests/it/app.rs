//! The app shell driven headlessly: whole-screen snapshots on a `TestBackend`, key routing, the dialog queue,
//! the dirty flag and animation deadlines.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::text::Line;
use serde_json::json;
use spidair_subagents::{RunNode, RunStatus};
use spidair_todo::{Action, NewItem, TOOL_NAME, TodoParams, TodoStatus, TodoStore};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::panel::image::Caps;
use spidair_tui::panel::settings::PanelSettings;
use spidair_tui::source::demo_script;
use spidair_tui::widgets::{Level, Placement};
use spidair_types::{AgentEvent, ToolOutput};
use tokio::sync::oneshot;

/// Draws `app` on a `width` x `height` test terminal; returns the screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

/// An app after the whole demo run, all text revealed; returns it and the time after the run.
fn demo_app() -> (App, Instant) {
    // Explicit caps: the demo's images are drawn for these, not for whatever terminal the test runs in.
    demo_app_with(App::new(Theme::default()).with_browser_caps(Caps::default()))
}

/// The demo conversation on `app` (built with its panel settings).
fn demo_app_with(mut app: App) -> (App, Instant) {
    let mut now = Instant::now();
    for (pause, ev) in demo_script() {
        now += pause;
        app.handle_agent(&ev, now);
    }
    now += Duration::from_secs(5);
    app.tick(now);
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "~/src/spidair".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    (app, now)
}

/// The top border of the prompt frame in a screen dump.
fn frame_top(screen: &str) -> &str {
    screen.lines().find(|l| l.starts_with('╭')).unwrap_or_default()
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(key(code, modifiers), now)
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), KeyModifiers::NONE, now), None);
    }
}

fn enter(app: &mut App, now: Instant) -> Option<AppCommand> {
    press(app, KeyCode::Enter, KeyModifiers::NONE, now)
}

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

#[test]
fn demo_screen_100x30() {
    let (mut app, _) = demo_app();
    assert_snapshot!(screen(&mut app, 100, 30));
}

#[test]
fn dialog_replaces_editor() {
    let (mut app, now) = demo_app();
    let (reply, _rx) = oneshot::channel();
    app.handle_ui(
        UiRequest::Select {
            title: "Select model".into(),
            items: vec!["claude-sonnet-4-5".into(), "gpt-5".into()],
            reply,
        },
        now,
    );
    assert_snapshot!(screen(&mut app, 100, 30));
}

#[test]
fn report_dialog_is_read_only() {
    let (mut app, now) = demo_app();
    app.handle_ui(
        UiRequest::Report {
            title: "Provider Usage".into(),
            lines: vec![
                String::new(),
                "▸ Anthropic".into(),
                "  Extra usage: $3.50 / $50.00".into(),
            ],
        },
        now,
    );
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Provider Usage") && shown.contains("▸ Anthropic"),
        "{shown}"
    );
    assert!(!shown.contains("filter"), "{shown}");
    // Letters are not a filter: the report and the editor keep their state.
    type_text(&mut app, "extra", now);
    assert_eq!(screen(&mut app, 100, 30), shown);
    assert_eq!(app.dialogs(), 1);
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), None);
    assert_eq!(app.dialogs(), 0);
    assert!(!screen(&mut app, 100, 30).contains("Provider Usage"));
}

#[test]
fn resize_to_50x20_and_tiny() {
    let (mut app, now) = demo_app();
    screen(&mut app, 100, 30);
    app.handle_terminal(Event::Resize(50, 20), now);
    assert!(app.needs_draw());
    assert_snapshot!("resize_50x20", screen(&mut app, 50, 20));
    assert_snapshot!("resize_10x3", screen(&mut app, 10, 3));
    screen(&mut app, 1, 1);
    screen(&mut app, 0, 0);
    type_text(&mut app, "hello there", now);
    screen(&mut app, 1, 1);
    screen(&mut app, 3, 2);
}

#[test]
fn chrome_around_the_editor() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(UiRequest::SetHeader(Some(vec![Line::raw("HEADER")])), now);
    app.handle_ui(
        UiRequest::SetWidget {
            key: "w".into(),
            lines: Some(vec![Line::raw("above")]),
            placement: Placement::AboveEditor,
        },
        now,
    );
    app.handle_ui(
        UiRequest::SetWidget {
            key: "b".into(),
            lines: Some(vec![Line::raw("below")]),
            placement: Placement::BelowEditor,
        },
        now,
    );
    app.handle_ui(
        UiRequest::Notify {
            text: "hello".into(),
            level: Level::Warning,
        },
        now,
    );
    app.handle_ui(
        UiRequest::SetStatus {
            key: "lint".into(),
            text: Some("lint ok".into()),
        },
        now,
    );
    app.handle_ui(UiRequest::SetWorking(Some("Thinking hard".into())), now);
    app.handle_agent(&AgentEvent::AgentStart, now);
    type_text(&mut app, "hi", now);
    assert_snapshot!(screen(&mut app, 40, 12));
    app.handle_ui(UiRequest::SetFooter(Some(vec![Line::raw("custom footer")])), now);
    app.handle_ui(
        UiRequest::SetStatus {
            key: "lint".into(),
            text: None,
        },
        now,
    );
    assert!(screen(&mut app, 40, 12).contains("custom footer"));
}

#[test]
fn enter_prompts_when_idle_and_steers_while_running() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(enter(&mut app, now), None, "empty editor submits nothing");
    type_text(&mut app, "hello", now);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt("hello".into())));
    app.handle_agent(&AgentEvent::AgentStart, now);
    assert!(app.is_running());
    type_text(&mut app, "steer", now);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Steer("steer".into())));
    type_text(&mut app, "later", now);
    let alt_enter = press(&mut app, KeyCode::Enter, KeyModifiers::ALT, now);
    assert_eq!(alt_enter, Some(AppCommand::FollowUp("later".into())));
    // Esc at the prompt interrupts the running tool and shows the stop hint; the second one within the window stops the run.
    assert_eq!(
        press(&mut app, KeyCode::Esc, NONE, now),
        Some(AppCommand::InterruptTools)
    );
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), Some(AppCommand::Abort));
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, now);
    assert!(!app.is_running());
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), None);
    // Idle, Alt+Enter is a newline in the editor.
    type_text(&mut app, "a", now);
    assert_eq!(press(&mut app, KeyCode::Enter, KeyModifiers::ALT, now), None);
    type_text(&mut app, "b", now);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt("a\nb".into())));
}

/// Node's rule: the first Ctrl+C keeps the prompt and asks for a second; a second within two seconds quits.
#[test]
fn ctrl_c_keeps_the_text_then_quits_on_a_second_press_within_two_seconds() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    type_text(&mut app, "draft", t0);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None);
    assert_eq!(app.editor_mut().text(), "draft", "the first Ctrl+C keeps the text");
    assert!(screen(&mut app, 60, 12).contains("press ctrl+c again to quit"));
    let late = t0 + Duration::from_secs(2);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, late),
        None,
        "two seconds is too late: counts as the first again"
    );
    assert!(!app.should_quit());
    let soon = late + Duration::from_millis(1500);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, soon), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn masked_input_shows_bullets_and_sends_the_value_only_on_reply() {
    let now = Instant::now();
    let type_keys = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
        }
    };
    let mut app = App::new(Theme::default());
    let (reply, mut answer) = oneshot::channel();
    app.handle_ui(
        UiRequest::Input {
            title: "API key".into(),
            placeholder: None,
            masked: true,
            reply,
        },
        now,
    );
    type_keys(&mut app, "sk-secret");
    let shown = screen(&mut app, 80, 20);
    assert!(!shown.contains("sk-secret"), "the value is not echoed:\n{shown}");
    assert!(shown.contains("•••••••••"), "one bullet per character:\n{shown}");
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);
    assert_eq!(answer.try_recv().unwrap(), Some("sk-secret".to_owned()));

    let (reply, mut answer) = oneshot::channel();
    app.handle_ui(
        UiRequest::Input {
            title: "Name".into(),
            placeholder: None,
            masked: false,
            reply,
        },
        now,
    );
    type_keys(&mut app, "plain");
    assert!(screen(&mut app, 80, 20).contains("plain"), "an unmasked input echoes");
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now);
    assert_eq!(answer.try_recv().unwrap(), Some("plain".to_owned()));
}

#[test]
fn ctrl_d_quits_only_on_empty_editor() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "x", now);
    assert_eq!(press(&mut app, KeyCode::Home, NONE, now), None);
    assert_eq!(press(&mut app, KeyCode::Char('d'), CTRL, now), None, "deletes the char");
    assert!(!app.should_quit());
    assert_eq!(press(&mut app, KeyCode::Char('d'), CTRL, now), Some(AppCommand::Quit));
}

/// The transcript's columns of a 100-wide screen dump: the side panel (from column 71) is left out.
fn transcript_columns(screen: &str) -> Vec<String> {
    screen.lines().map(|line| line.chars().take(70).collect()).collect()
}

/// One wheel event over the transcript scrolls one line by default: the screen moves by one row.
#[test]
fn one_wheel_event_moves_the_transcript_one_line() {
    let (mut app, now) = demo_app();
    let bottom = transcript_columns(&screen(&mut app, 100, 30));
    app.handle_terminal(wheel_at(MouseEventKind::ScrollUp), now);
    let one = transcript_columns(&screen(&mut app, 100, 30));
    assert_eq!(one[1], bottom[0], "the top row moved down one row");
    assert_eq!(one[2], bottom[1], "the rest of the screen moved down with it");
}

/// `panel.wheelLines` sets the transcript's step per wheel event.
#[test]
fn the_wheel_step_is_the_panel_setting() {
    let settings = PanelSettings::from_json(&json!({ "panel": { "wheelLines": 4 } })).unwrap();
    let (mut app, now) = demo_app_with(App::new(Theme::default()).with_panel_settings(settings));
    let bottom = transcript_columns(&screen(&mut app, 100, 30));
    app.handle_terminal(wheel_at(MouseEventKind::ScrollUp), now);
    let four = transcript_columns(&screen(&mut app, 100, 30));
    assert_eq!(four[4], bottom[0], "the top row moved down four rows");
}

fn wheel_at(kind: MouseEventKind) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn scrolling_keys_and_wheel_move_the_transcript() {
    let (mut app, now) = demo_app();
    let bottom = screen(&mut app, 100, 30);
    press(&mut app, KeyCode::PageUp, NONE, now);
    let up = screen(&mut app, 100, 30);
    assert_ne!(up, bottom);
    press(&mut app, KeyCode::PageDown, NONE, now);
    assert_eq!(screen(&mut app, 100, 30), bottom);
    press(&mut app, KeyCode::Up, KeyModifiers::SHIFT, now);
    let one = screen(&mut app, 100, 30);
    assert_ne!(one, bottom);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT, now);
    assert_eq!(screen(&mut app, 100, 30), bottom);
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: NONE,
        })
    };
    app.handle_terminal(wheel(MouseEventKind::ScrollUp), now);
    let wheeled = screen(&mut app, 100, 30);
    assert_ne!(wheeled, bottom);
    app.handle_terminal(wheel(MouseEventKind::ScrollDown), now);
    assert_eq!(screen(&mut app, 100, 30), bottom);
    app.handle_terminal(wheel(MouseEventKind::Moved), now);
    assert!(!app.needs_draw(), "mouse moves change nothing");
}

#[test]
fn ctrl_t_and_ctrl_o_toggle_thinking_and_tools() {
    let (mut app, now) = demo_app();
    // Thinking starts collapsed to its line; the screens are compared once a toggle's status line has gone.
    let later = now + Duration::from_secs(10);
    let collapsed = screen(&mut app, 100, 60);
    assert!(!collapsed.contains("List the crates first") && collapsed.contains("thought"));
    press(&mut app, KeyCode::Char('t'), CTRL, now);
    app.tick(later);
    let expanded = screen(&mut app, 100, 60);
    assert!(expanded.contains("List the crates first"));
    press(&mut app, KeyCode::Char('t'), CTRL, now);
    app.tick(later);
    assert_eq!(screen(&mut app, 100, 60), collapsed);
    app.handle_ui(UiRequest::SetThinkingLabel(Some("Pondering".into())), now);
    assert!(screen(&mut app, 100, 60).contains("Pondering"));
    // A line from the middle of the `ls` output, which only the expanded card shows.
    assert!(!screen(&mut app, 100, 90).contains("spidair-session"));
    press(&mut app, KeyCode::Char('o'), CTRL, now);
    app.tick(later);
    let tools = screen(&mut app, 100, 90);
    assert!(tools.contains("spidair-session"), "{tools}");
    press(&mut app, KeyCode::Char('o'), CTRL, now);
    app.handle_ui(UiRequest::SetThinkingLabel(None), now);
    app.tick(later);
    assert_eq!(screen(&mut app, 100, 60), collapsed);
}

#[test]
fn dialogs_queue_and_reply() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let (tx1, mut rx1) = oneshot::channel();
    let (tx2, mut rx2) = oneshot::channel();
    let (tx3, mut rx3) = oneshot::channel();
    let (tx4, mut rx4) = oneshot::channel();
    let (tx5, mut rx5) = oneshot::channel();
    let items = vec!["one".to_owned(), "two".to_owned()];
    let select = |title: &str, reply| UiRequest::Select {
        title: title.into(),
        items: items.clone(),
        reply,
    };
    app.handle_ui(select("First", tx1), now);
    app.handle_ui(select("Second", tx2), now);
    app.handle_ui(
        UiRequest::Input {
            title: "Name".into(),
            placeholder: None,
            masked: false,
            reply: tx3,
        },
        now,
    );
    let confirm = |reply| UiRequest::Confirm {
        title: "Sure?".into(),
        message: String::new(),
        reply,
    };
    app.handle_ui(confirm(tx4), now);
    app.handle_ui(confirm(tx5), now);
    assert_eq!(app.dialogs(), 5);
    let shown = screen(&mut app, 60, 20);
    assert!(shown.contains("First") && !shown.contains("Second"));

    press(&mut app, KeyCode::Down, NONE, now);
    assert_eq!(enter(&mut app, now), None, "Enter answers the dialog, not the editor");
    assert_eq!(rx1.try_recv(), Ok(Some(1)));
    assert!(screen(&mut app, 60, 20).contains("Second"));
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), None);
    assert_eq!(rx2.try_recv(), Ok(None));
    type_text(&mut app, "abc", now);
    app.handle_terminal(Event::Paste("de".into()), now);
    enter(&mut app, now);
    assert_eq!(rx3.try_recv(), Ok(Some("abcde".into())));
    type_text(&mut app, "y", now);
    assert_eq!(rx4.try_recv(), Ok(true));
    press(&mut app, KeyCode::Esc, NONE, now);
    assert_eq!(rx5.try_recv(), Ok(false), "cancel answers no");
    assert_eq!(app.dialogs(), 0);
    type_text(&mut app, "back", now);
    assert_eq!(enter(&mut app, now), Some(AppCommand::Prompt("back".into())));
}

#[test]
fn a_host_notice_is_painted_at_once() {
    // The failed /compact notice on a short session: nothing else changed, so it must still reach the screen.
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    screen(&mut app, 60, 10);
    assert!(!app.needs_draw());
    app.handle_ui(
        UiRequest::Notify {
            text: "Compaction failed: session: Nothing to compact (session too small)".into(),
            level: Level::Error,
        },
        now,
    );
    assert!(app.needs_draw(), "a notice from the host is drawn without a key press");
    assert!(screen(&mut app, 100, 10).contains("Nothing to compact (session too small)"));
}

#[test]
fn draws_only_when_something_changed() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert!(app.needs_draw(), "the first frame");
    screen(&mut app, 40, 10);
    assert!(!app.needs_draw());
    app.tick(now + Duration::from_secs(1));
    assert!(!app.needs_draw(), "idle tick changes nothing");
    app.handle_terminal(Event::FocusGained, now);
    assert!(!app.needs_draw());
    type_text(&mut app, "x", now);
    assert!(app.needs_draw());
    screen(&mut app, 40, 10);
    app.handle_terminal(Event::Paste("y".into()), now);
    assert!(app.needs_draw());
}

#[test]
fn deadlines_only_while_something_moves() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(app.next_deadline(now), None, "idle: no timer");
    app.handle_agent(&AgentEvent::AgentStart, now);
    let due = app.next_deadline(now).expect("the frame's spinner animates");
    assert!(due >= now && due <= now + Duration::from_secs(1));
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, now);
    assert_eq!(app.next_deadline(now), None);
    app.handle_ui(
        UiRequest::Notify {
            text: "note".into(),
            level: Level::Info,
        },
        now,
    );
    assert!(app.next_deadline(now).is_some(), "the notification expires");
    let later = now + Duration::from_secs(10);
    app.tick(later);
    assert!(app.needs_draw());
    assert_eq!(app.next_deadline(later), None);
}

#[test]
fn footer_counts_jobs_and_keeps_them_over_new_data() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let started = |id: &str| AgentEvent::JobStarted {
        job_id: id.into(),
        tool_call_id: "c".into(),
        summary: "s".into(),
        log: None,
    };
    app.handle_agent(&started("a"), now);
    app.handle_agent(&started("b"), now);
    app.handle_ui(UiRequest::SetFooterData(Box::default()), now);
    assert!(screen(&mut app, 60, 10).contains("2 jobs"));
    app.handle_agent(
        &AgentEvent::JobFinished {
            job_id: "a".into(),
            result: ToolOutput::text("done"),
            exit_code: None,
            cancelled: false,
        },
        now,
    );
    assert!(screen(&mut app, 60, 10).contains("1 job"));
}

#[test]
fn footer_redraws_as_streamed_usage_arrives() {
    // The relay (the host's footer copy) counts each event and sends the footer its values when they change.
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let mut relay = FooterData {
        context_window: 1000,
        ..FooterData::default()
    };
    screen(&mut app, 120, 8);
    let usage = |input, output, cost: f64| spidair_types::Usage {
        input,
        output,
        total_tokens: input + output,
        cost: spidair_types::Cost {
            total: cost,
            ..Default::default()
        },
        ..Default::default()
    };
    let streamed = |u| AgentEvent::MessageUpdate {
        assistant_message_event: spidair_types::AssistantEvent::Usage { usage: u },
    };
    let events = [
        streamed(usage(400, 0, 0.0004)),
        streamed(usage(400, 60, 0.0006)),
        streamed(usage(400, 60, 0.0006)),
        AgentEvent::MessageEnd {
            message: Box::new(spidair_types::Message::Assistant(spidair_types::AssistantMessage {
                usage: usage(400, 64, 0.00064),
                ..Default::default()
            })),
        },
    ];
    let mut shown = Vec::new();
    for ev in &events {
        app.handle_agent(ev, now);
        if relay.add_event(ev) {
            app.handle_ui(UiRequest::SetFooterData(Box::new(relay.clone())), now);
        }
        shown.push(screen(&mut app, 120, 8));
        assert!(!app.needs_draw(), "drawn after the step");
    }
    // The prompt frame shows the totals in its bottom border (its own cost format; the footer lines are gone).
    assert!(shown[0].contains("↑ 400"), "{}", shown[0]);
    assert!(shown[1].contains("↓ 60"), "{}", shown[1]);
    assert_eq!(shown[1], shown[2], "a repeated usage event changes nothing on screen");
    assert!(shown[3].contains("↓ 64"), "{}", shown[3]);
    assert!(!shown[3].contains("↓ 124"), "the message end does not count twice");
}

#[test]
fn working_row_shows_only_an_extension_message() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    app.tick(now);
    let s = screen(&mut app, 60, 10);
    assert!(!s.contains("Working..."), "the frame's spinner is the indicator: {s}");
    let now = now + Duration::from_millis(100);
    app.handle_ui(UiRequest::SetWorking(Some("Compacting".into())), now);
    app.tick(now + Duration::from_millis(100));
    assert!(screen(&mut app, 60, 10).contains("Compacting"));
    app.handle_ui(UiRequest::SetWorking(None), now);
    app.tick(now + Duration::from_millis(200));
    let s = screen(&mut app, 60, 10);
    assert!(!s.contains("Compacting") && !s.contains("Working..."), "{s}");
}

#[test]
fn editor_history_is_reachable() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "first", now);
    enter(&mut app, now);
    assert_eq!(app.editor_mut().history().len(), 1);
    assert_eq!(app.editor_mut().text(), "");
    press(&mut app, KeyCode::Up, NONE, now);
    assert_eq!(app.editor_mut().text(), "first");
}

/// The end of a `todo` tool call that leaves `items` (`(text, status)`) as the list, the way the tool reports it.
fn todo_end(items: &[(&str, TodoStatus)]) -> AgentEvent {
    let items = items
        .iter()
        .map(|(text, status)| NewItem {
            text: (*text).into(),
            status: Some(*status),
        })
        .collect();
    let p = TodoParams {
        action: Action::Set,
        items: Some(items),
        id: None,
        text: None,
        status: None,
    };
    let state = TodoStore::default().apply(&p).state;
    let details = json!({"action": "set", "state": state});
    AgentEvent::ToolExecutionEnd {
        tool_call_id: "todo-1".into(),
        tool_name: TOOL_NAME.into(),
        result: ToolOutput::text("list updated").with_details(details),
        duration_ms: None,
    }
}

fn run(agent: &str, status: RunStatus) -> RunNode {
    RunNode {
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        pid: None,
        id: format!("run-{agent}"),
        parent: None,
        agent: agent.into(),
        model: None,
        thinking: None,
        task: "map the crate".into(),
        status,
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
        activity: "reading src/lib.rs".into(),
        question: None,
        children: vec![],
    }
}

#[test]
fn todo_result_goes_to_the_todo_tab_not_above_the_prompt() {
    use spidair_tui::panel::side::SideView;
    use spidair_tui::panel::side::todo::TodoView;
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(
        &todo_end(&[("ship it", TodoStatus::InProgress), ("docs", TodoStatus::Pending)]),
        now,
    );
    let tab = |app: &App| app.side().view::<TodoView>().map(SideView::meta).unwrap_or_default();
    assert_eq!(tab(&app), "2 open", "the Todo tab has the list");
    // No copy of the list above the prompt: the tab is the one place it is shown (operator, 2026-12-04).
    let main = screen(&mut app, 60, 12);
    assert!(!main.contains("Todo 0/2"), "no todo widget above the prompt: {main}");
    // A result without a list (a failed call) leaves the tab as it was.
    app.handle_agent(
        &AgentEvent::ToolExecutionEnd {
            tool_call_id: "bash-1".into(),
            tool_name: "bash".into(),
            result: ToolOutput::text("ok"),
            duration_ms: None,
        },
        now,
    );
    assert_eq!(tab(&app), "2 open");
    app.handle_agent(&todo_end(&[("ship it", TodoStatus::Done)]), now);
    assert_eq!(tab(&app), "0 open", "all done");
}

// ---- the prompt frame's values ----

#[test]
fn prompt_frame_shows_the_folder_with_home_as_tilde() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let home = std::env::var("HOME").unwrap_or_default();
    let cwd = if home.is_empty() {
        "/srv/x".to_owned()
    } else {
        format!("{home}/src/spidair")
    };
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd,
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    let s = screen(&mut app, 100, 6);
    let first = frame_top(&s);
    assert!(first.starts_with("╭─ claude-demo | / "), "{first:?}");
    if !home.is_empty() {
        assert!(first.contains("/ ~/src/spidair"), "{first:?}");
    }
    assert!(first.ends_with("─╮"), "{first:?}");
}

#[test]
fn run_timer_moves_while_running_and_freezes_after() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, now);
    let later = now + Duration::from_millis(3200);
    app.tick(later);
    let s = screen(&mut app, 100, 6);
    assert!(s.lines().last().is_some_and(|l| l.contains("3s")), "{s}");
    app.handle_agent(&AgentEvent::AgentEnd { messages: Vec::new() }, later);
    let end = later + Duration::from_mins(1);
    app.tick(end);
    let s = screen(&mut app, 100, 6);
    let bottom = s.lines().last().unwrap_or_default();
    assert!(bottom.starts_with("╰─ @ 3s"), "frozen at the run's length: {bottom:?}");
}

#[test]
fn ctrl_c_shows_the_quit_hint_for_the_quit_window() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL, now);
    let s = screen(&mut app, 100, 6);
    assert!(frame_top(&s).contains("ctrl+c again to quit · prompt kept"), "{s}");
    // The hint lasts the double-press window (QUIT_WINDOW, 2 s as Node's): the second press within it quits.
    let later = now + Duration::from_millis(2100);
    app.tick(later);
    let s = screen(&mut app, 100, 6);
    assert!(!frame_top(&s).contains("ctrl+c again"), "{s}");
}

/// A frame wide enough for the hint carries it alone: no second "press ctrl+c again" notice above the frame.
#[test]
fn a_wide_frame_shows_the_quit_hint_once() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    screen(&mut app, 120, 12);
    press(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL, now);
    let s = screen(&mut app, 120, 12);
    assert!(frame_top(&s).contains("ctrl+c again to quit · prompt kept"), "{s}");
    assert!(!s.contains("press ctrl+c again to quit"), "{s}");
}

#[test]
fn scrolled_up_shows_the_jump_hint_on_the_frame() {
    let (mut app, now) = demo_app();
    screen(&mut app, 100, 30);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE, now);
    let s = screen(&mut app, 100, 30);
    let top = frame_top(&s);
    assert!(top.contains("scrolled up · ctrl+end"), "{top:?}");
    assert!(
        s.lines().last().is_some_and(|l| l.starts_with('╰')),
        "the footer lines are replaced: nothing is under the frame\n{s}"
    );
}

#[test]
fn a_click_on_the_jump_hint_goes_to_the_end_and_the_hint_goes() {
    let (mut app, now) = demo_app();
    screen(&mut app, 100, 30);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE, now);
    let s = screen(&mut app, 100, 30);
    let (row, top) = s
        .lines()
        .enumerate()
        .find(|(_, l)| l.starts_with('╭'))
        .expect("the frame's top border");
    let byte = top.find("scrolled up").expect("the hint");
    let col = top[..byte].chars().count();
    let click = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: u16::try_from(col).unwrap(),
            row: u16::try_from(row).unwrap(),
            modifiers: KeyModifiers::NONE,
        })
    };
    app.handle_terminal(click(MouseEventKind::Down(crossterm::event::MouseButton::Left)), now);
    app.handle_terminal(click(MouseEventKind::Up(crossterm::event::MouseButton::Left)), now);
    let after = screen(&mut app, 100, 30);
    assert!(!frame_top(&after).contains("scrolled up"), "back at the end: {after}");
}

#[test]
fn run_panel_sits_beside_the_transcript_only_while_there_are_runs() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let idle = screen(&mut app, 120, 16);
    app.handle_ui(UiRequest::SetRuns(vec![run("map the crate", RunStatus::Running)]), now);
    let shown = screen(&mut app, 120, 16);
    assert!(!idle.contains("map the crate"));
    assert!(shown.contains("map the crate"), "{shown}");
    assert!(app.next_deadline(now).is_some(), "the running run's spinner moves");
    assert!(
        !screen(&mut app, 60, 12).contains("map the crate"),
        "below 80 columns the panel is hidden"
    );
    app.handle_ui(UiRequest::SetRuns(vec![]), now);
    assert_eq!(screen(&mut app, 120, 16), idle, "no runs, no panel");
}

/// Node's rule: Ctrl+C does not abort a running turn (Esc does); the second press quits.
#[test]
fn ctrl_c_does_not_abort_a_running_agent_then_quits_on_the_second() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, t0);
    type_text(&mut app, "draft", t0);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None, "no abort");
    assert!(!app.should_quit());
    assert_eq!(
        enter(&mut app, t0),
        Some(AppCommand::Steer("draft".into())),
        "Ctrl+C kept the text"
    );
    let soon = t0 + Duration::from_millis(300);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, soon), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn ctrl_c_while_idle_asks_for_a_second_press() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, t0);
    app.handle_agent(&AgentEvent::AgentEnd { messages: vec![] }, t0);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None, "idle: no abort");
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, t0 + Duration::from_millis(100)),
        Some(AppCommand::Quit)
    );
}

#[test]
fn ascii_icons_draw_the_frame_with_plain_characters() {
    let mut app = App::new(Theme::default());
    app.set_icon_mode(spidair_tui::prompt_frame::icons::IconMode::Ascii);
    let now = Instant::now();
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            model: Some("m".into()),
            ..FooterData::default()
        })),
        now,
    );
    let s = screen(&mut app, 60, 4);
    let first = s.lines().find(|l| l.starts_with('+')).unwrap_or_default();
    assert!(first.starts_with("+- m | "), "{first:?}");
    assert!(first.ends_with("-+"), "{first:?}");
}

#[test]
fn editor_cursor_stays_visible_after_an_answer() {
    let mut app = App::new(Theme::default());
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut now = Instant::now();
    let mut draw = |app: &mut App| {
        term.draw(|f| app.draw(f)).unwrap();
        term.backend().cursor_visible()
    };
    assert!(draw(&mut app), "the editor cursor on the first frame");
    type_text(&mut app, "What is in this repo?", now);
    assert!(draw(&mut app), "the editor cursor while typing");
    assert!(matches!(enter(&mut app, now), Some(AppCommand::Prompt(_))));
    assert!(draw(&mut app), "the editor cursor after submitting");
    for (pause, ev) in demo_script() {
        now += pause;
        app.handle_agent(&ev, now);
        assert!(draw(&mut app), "the editor cursor after {ev:?}");
    }
    now += Duration::from_secs(5);
    app.tick(now);
    assert!(draw(&mut app), "the editor cursor after the answer completes");
    type_text(&mut app, "next", now);
    assert!(draw(&mut app), "the editor cursor after typing again");
}

/// An extension's `set_status` (`UiRequest::SetStatus`) lands in the footer's statuses and is drawn on the native
/// prompt frame's status line; a host footer push keeps it; clearing it (text None) removes it from the screen.
#[test]
fn extension_set_status_reaches_the_footer_line_under_the_prompt_frame() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "/srv/x".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    app.handle_ui(
        UiRequest::SetStatus {
            key: "ext-lint".into(),
            text: Some("lint  ok".into()),
        },
        now,
    );
    let shown = screen(&mut app, 100, 12);
    assert!(shown.contains("lint ok"), "status line missing:\n{shown}");
    assert!(frame_top(&shown).starts_with("╭─ claude-demo"), "{shown}");

    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "/srv/x".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    assert!(
        screen(&mut app, 100, 12).contains("lint ok"),
        "host push dropped the status"
    );

    app.handle_ui(
        UiRequest::SetStatus {
            key: "ext-lint".into(),
            text: None,
        },
        now,
    );
    assert!(!screen(&mut app, 100, 12).contains("lint ok"));
}

/// The host's loop status (`↻ loop 3/10`, `↻ loop 4m left`, `↻ loop paused`) is one `set_status` segment under the
/// prompt frame; the footer collapses its whitespace, and clearing the key removes it. The wording is the host's: this
/// only proves the segment draws.
#[test]
fn loop_status_reaches_the_footer_line_under_the_prompt_frame() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "/srv/x".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    for text in ["↻ loop 3/10", "↻ loop 4m left", "↻ loop paused"] {
        app.handle_ui(
            UiRequest::SetStatus {
                key: "loop".into(),
                text: Some(text.into()),
            },
            now,
        );
        let shown = screen(&mut app, 100, 12);
        assert!(shown.contains(text), "loop status {text:?} missing:\n{shown}");
    }

    app.handle_ui(
        UiRequest::SetStatus {
            key: "loop".into(),
            text: None,
        },
        now,
    );
    let shown = screen(&mut app, 100, 12);
    assert!(!shown.contains("↻ loop"), "loop status survived text: None:\n{shown}");
}

#[test]
fn a_cache_bust_stays_in_the_transcript_after_its_toast_fades() {
    let (mut app, now) = demo_app();
    let text = "Prompt cache will be busted: request settings changed (model: \"a\" → \"b\"). About 9 tokens will be reprocessed.";
    app.handle_ui(UiRequest::CacheBust { text: text.into() }, now);
    assert!(screen(&mut app, 120, 30).contains("! Prompt cache will be busted"));
    let later = now + Duration::from_mins(1);
    app.tick(later);
    let after = screen(&mut app, 120, 30);
    assert!(
        after.contains("! Prompt cache will be busted"),
        "the transcript line stays: {after}"
    );
}
