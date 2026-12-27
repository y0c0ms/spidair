//! The `/mcp` command at the App level: typing `/mcp` and Enter opens the MCP panel over the chat, which asks the host for
//! the servers; the host's rows show in it (state, tools, last error); its keys send the enable, reconnect and sign-in
//! commands. Everything goes through [`App::handle_terminal`] and [`App::handle_ui`], as the UI loop does, so the
//! assertions are the ones the operator would see.
//!
//! Before `/mcp` was a command, Enter on `/mcp` sent the text to the model as a prompt; `slash_mcp_is_a_command_not_a_prompt`
//! is the test of that line.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::AppCommand;
use crate::app::{App, UiRequest};
use crate::overlay::mcp::{McpData, McpServerRow, McpState};
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;

/// A key press through the terminal, as the UI loop delivers it.
fn press(app: &mut App, code: KeyCode, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), now)
}

/// Types `text` into the prompt, one key at a time.
fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), now), None, "typing {c}");
    }
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let (width, height) = (110, 30);
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Two servers as a fixture `mcp.json` gives them: `broken` (stdio, failed with its last error) and `web` (HTTP,
/// connected, two tools).
fn fixture_rows() -> McpData {
    McpData {
        servers: vec![
            McpServerRow {
                name: "broken".into(),
                transport: "stdio".into(),
                state: McpState::Failed,
                tools: Vec::new(),
                error: Some("cannot start /nonexistent/never-run: No such file or directory".into()),
                busy: false,
            },
            McpServerRow {
                name: "web".into(),
                transport: "http".into(),
                state: McpState::Connected,
                tools: vec!["mcp__web__search".into(), "mcp__web__fetch".into()],
                error: None,
                busy: false,
            },
        ],
        notice: None,
    }
}

/// `/mcp` typed and submitted, with the panel open and its rows answered by the host.
fn open_with_rows(now: Instant) -> App {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/mcp", now);
    assert_eq!(
        press(&mut app, KeyCode::Enter, now),
        Some(AppCommand::McpData),
        "/mcp opens the panel, which asks the host for the servers"
    );
    app.handle_ui(UiRequest::SetMcp(Box::new(fixture_rows())), now);
    app
}

#[test]
fn slash_mcp_is_a_command_not_a_prompt() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "/mcp", now);
    let sent = press(&mut app, KeyCode::Enter, now);
    assert_ne!(
        sent,
        Some(AppCommand::Prompt("/mcp".into())),
        "/mcp is not sent to the model"
    );
    assert_eq!(sent, Some(AppCommand::McpData));
}

#[test]
fn slash_mcp_opens_the_overlay_listing_the_configured_servers() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    let shown = screen(&mut app);
    assert!(shown.contains("MCP servers"), "{shown}");
    assert!(shown.contains("broken") && shown.contains("failed"), "{shown}");
    assert!(shown.contains("web") && shown.contains("connected"), "{shown}");
    assert!(shown.contains("2 configured"), "{shown}");
}

#[test]
fn a_failed_server_shows_its_last_error_and_a_connected_one_its_tools() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    let on_broken = screen(&mut app);
    assert!(
        on_broken.contains("last error: cannot start /nonexistent/never-run"),
        "{on_broken}"
    );
    press(&mut app, KeyCode::Down, now);
    let on_web = screen(&mut app);
    assert!(
        on_web.contains("mcp__web__search") && on_web.contains("mcp__web__fetch"),
        "{on_web}"
    );
    assert!(!on_web.contains("last error"), "{on_web}");
}

#[test]
fn e_turns_the_highlighted_server_off_and_on() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    assert_eq!(
        press(&mut app, KeyCode::Char('e'), now),
        Some(AppCommand::McpSetEnabled {
            server: "broken".into(),
            enabled: false,
        }),
        "a server that is on is turned off"
    );
    let mut off = fixture_rows();
    off.servers[0].state = McpState::Disabled;
    app.handle_ui(UiRequest::SetMcp(Box::new(off)), now);
    assert_eq!(
        press(&mut app, KeyCode::Char('e'), now),
        Some(AppCommand::McpSetEnabled {
            server: "broken".into(),
            enabled: true,
        }),
        "a disabled server is turned on"
    );
}

#[test]
fn r_reconnects_but_not_a_disabled_server() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    assert_eq!(
        press(&mut app, KeyCode::Char('r'), now),
        Some(AppCommand::McpReconnect("broken".into()))
    );
    let mut off = fixture_rows();
    off.servers[0].state = McpState::Disabled;
    app.handle_ui(UiRequest::SetMcp(Box::new(off)), now);
    assert_eq!(press(&mut app, KeyCode::Char('r'), now), None);
    assert!(
        screen(&mut app).contains("broken is disabled: press e to turn it on"),
        "a disabled server is not reconnected, and the panel says what to press"
    );
}

#[test]
fn a_running_action_shows_working_until_the_answer() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    let mut busy = fixture_rows();
    busy.servers[1].busy = true;
    app.handle_ui(UiRequest::SetMcp(Box::new(busy)), now);
    let shown = screen(&mut app);
    assert!(shown.contains("working…"), "{shown}");
    app.handle_ui(UiRequest::SetMcp(Box::new(fixture_rows())), now);
    assert!(!screen(&mut app).contains("working…"));
}

#[test]
fn l_signs_in_to_an_http_server_only() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    assert_eq!(
        press(&mut app, KeyCode::Char('l'), now),
        None,
        "broken is a local server"
    );
    assert!(screen(&mut app).contains("a local server: it has no sign-in"));
    press(&mut app, KeyCode::Down, now);
    assert_eq!(
        press(&mut app, KeyCode::Char('l'), now),
        Some(AppCommand::McpSignIn("web".into()))
    );
}

#[test]
fn esc_closes_the_panel() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    press(&mut app, KeyCode::Esc, now);
    assert!(!screen(&mut app).contains("MCP servers"));
}

/// The notice is the only answer to `r`, `l` and `e`: it stays on screen below a long tool list, and the list pages.
#[test]
fn a_long_tool_list_keeps_the_notice_and_pages() {
    let now = Instant::now();
    let mut app = open_with_rows(now);
    let mut data = fixture_rows();
    data.servers[0].tools = (0..20).map(|i| format!("mcp__broken__tool{i:02}")).collect();
    data.notice = Some("reconnected: 20 tools".into());
    app.handle_ui(UiRequest::SetMcp(Box::new(data)), now);
    let at = |app: &mut App| {
        let mut term = Terminal::new(TestBackend::new(80, 24)).expect("test terminal");
        term.draw(|frame| app.draw(frame)).expect("draw");
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    };
    let shown = at(&mut app);
    assert!(shown.contains("reconnected: 20 tools"), "{shown}");
    assert!(shown.contains("page down") && !shown.contains("tool19"), "{shown}");
    app.handle_ui(
        UiRequest::SetMcp(Box::new({
            let mut data = fixture_rows();
            data.servers[0].tools = (0..20).map(|i| format!("mcp__broken__tool{i:02}")).collect();
            data
        })),
        now,
    );
    for _ in 0..6 {
        press(&mut app, KeyCode::PageDown, now);
    }
    let shown = at(&mut app);
    assert!(shown.contains("tool19"), "the end of the list: {shown}");
    press(&mut app, KeyCode::PageUp, now);
    assert!(!at(&mut app).contains("tool19"), "and back");
    for _ in 0..6 {
        press(&mut app, KeyCode::PageUp, now);
    }
    let top = at(&mut app);
    press(&mut app, KeyCode::PageDown, now);
    assert_ne!(at(&mut app), top);
    press(&mut app, KeyCode::PageUp, now);
    assert_eq!(at(&mut app), top, "one page back is where it was");
}

/// A reconnect can take as long as its server does: the row says so from the key press on, not only when it answers.
#[test]
fn an_action_shows_its_row_as_working_before_the_host_answers() {
    for code in [KeyCode::Char('r'), KeyCode::Char('e'), KeyCode::Char('l')] {
        let now = Instant::now();
        let mut app = open_with_rows(now);
        press(&mut app, KeyCode::Down, now);
        assert!(!screen(&mut app).contains("working"));
        assert!(
            press(&mut app, code, now).is_some(),
            "{code:?}: the command goes to the host"
        );
        let shown = screen(&mut app);
        assert!(shown.contains("working"), "{code:?}: {shown}");
    }
}
