//! `/mcp` panel: the MCP servers of `mcp.json`, their state, their tools and last error, and what the operator can do with one.
//!
//! The panel holds no file access and no connection. It asks the host for the rows with [`AppCommand::McpData`] (the
//! answer comes back as `UiRequest::SetMcp`) and sends each key's action as a command: enable or disable a server
//! ([`AppCommand::McpSetEnabled`], which the host writes to `mcp.json`), reconnect it, or sign in to it. Every text in
//! the rows is free of values: names, tool names, counts and error messages (the host and the client keep query strings
//! and header values out of every message).
//!
//! Keys: up and down move, `e` or Space turns the highlighted server on or off, `r` reconnects it, `l` signs in (HTTP
//! servers), Esc closes.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::{Panel, PanelOutcome, scrolled};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// The state of one server as the panel shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpState {
    /// Turned off in `mcp.json` or for this session: no connection, no calls.
    Disabled,
    /// A connection is up.
    Connected,
    /// Not connected; its tools come from the cache and the server starts on the first call.
    Idle,
    /// The last connect or list failed.
    Failed,
    /// The server needs an OAuth sign-in (`l`).
    NeedsLogin,
}

impl McpState {
    /// The word the row shows.
    fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Connected => "connected",
            Self::Idle => "not connected",
            Self::Failed => "failed",
            Self::NeedsLogin => "needs login",
        }
    }
}

/// One server of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerRow {
    /// The server's name in `mcp.json`.
    pub name: String,
    /// `stdio` (a local command) or `http` (a URL). Only an HTTP server can sign in.
    pub transport: String,
    /// The state the row shows.
    pub state: McpState,
    /// The tools of the server, as the model names them (`mcp__<server>__<tool>`), in the cache's order.
    pub tools: Vec<String>,
    /// The last failure's message, without the server's name; `None` when the last connect or list worked.
    pub error: Option<String>,
    /// An action on the server is running (a turn-on, a reconnect or a sign-in): the row says `working…` until its answer.
    pub busy: bool,
}

/// What the host sends the open panel: every configured server, in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpData {
    /// The servers.
    pub servers: Vec<McpServerRow>,
    /// A line for the host's last action (`reconnected: 3 tools`, or the reason it did not work).
    pub notice: Option<String>,
}

/// The `/mcp` panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPanel {
    /// `None` until the host answers.
    data: Option<McpData>,
    cursor: usize,
    outcomes: VecDeque<PanelOutcome>,
    /// Why the last key did nothing, or the host's notice; cleared by the next key.
    notice: Option<String>,
    /// Rows paged away from the cursor's (see [`scrolled`]).
    scroll: isize,
}

impl Default for McpPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl McpPanel {
    /// The panel, already asking the host for the rows.
    pub fn new() -> Self {
        Self {
            data: None,
            cursor: 0,
            outcomes: VecDeque::from([PanelOutcome::Send(AppCommand::McpData)]),
            notice: None,
            scroll: 0,
        }
    }

    /// Takes the host's rows. The cursor stays on the same server when it is still listed.
    pub fn set_data(&mut self, data: McpData) {
        let held = self.highlighted().map(|row| row.name.clone());
        self.cursor = held
            .and_then(|name| data.servers.iter().position(|row| row.name == name))
            .unwrap_or(0)
            .min(data.servers.len().saturating_sub(1));
        self.notice.clone_from(&data.notice);
        self.data = Some(data);
    }

    /// The rows the host sent, for tests.
    pub fn rows(&self) -> &[McpServerRow] {
        self.data.as_ref().map_or(&[], |data| data.servers.as_slice())
    }

    /// The notice under the list, for tests.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    fn highlighted(&self) -> Option<&McpServerRow> {
        self.data.as_ref().and_then(|data| data.servers.get(self.cursor))
    }

    fn send(&mut self, command: AppCommand) {
        self.outcomes.push_back(PanelOutcome::Send(command));
    }

    /// `e` or Space: the highlighted server goes on when it is off, and off when it is on.
    fn toggle(&mut self) {
        let Some(row) = self.highlighted() else {
            return;
        };
        let (name, enabled) = (row.name.clone(), row.state == McpState::Disabled);
        self.send(AppCommand::McpSetEnabled { server: name, enabled });
        self.working();
    }

    /// `r`: a disabled server is not reconnected; turn it on first.
    fn reconnect(&mut self) {
        let Some(row) = self.highlighted() else {
            return;
        };
        if row.state == McpState::Disabled {
            self.notice = Some(format!("{} is disabled: press e to turn it on", row.name));
            return;
        }
        let name = row.name.clone();
        self.send(AppCommand::McpReconnect(name));
        self.working();
    }

    /// `l`: only an HTTP server has a sign-in.
    fn sign_in(&mut self) {
        let Some(row) = self.highlighted() else {
            return;
        };
        if row.transport != "http" {
            self.notice = Some(format!("{} is a local server: it has no sign-in", row.name));
            return;
        }
        let name = row.name.clone();
        self.send(AppCommand::McpSignIn(name));
        self.working();
    }

    /// The row of an action just sent says `working…`; the host's rows, with its answer, replace this.
    fn working(&mut self) {
        if let Some(row) = self.data.as_mut().and_then(|data| data.servers.get_mut(self.cursor)) {
            row.busy = true;
        }
    }

    fn move_cursor(&mut self, down: bool) {
        self.scroll = 0;
        let len = self.rows().len();
        if down {
            self.cursor = (self.cursor + 1).min(len.saturating_sub(1));
        } else {
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    fn lines(&self, theme: Option<&Theme>) -> Vec<(Line<'static>, bool)> {
        let style = |token: Token| theme.map_or_else(Style::new, |t| t.fg(token));
        let text = style(Token::Text);
        let muted = style(Token::Muted);
        let accent = style(Token::Accent);
        let plain = |s: String, st: Style| Line::from(Span::styled(s, st));
        let mut out: Vec<(Line<'static>, bool)> = Vec::new();
        let Some(data) = &self.data else {
            out.push((plain("  Reading the MCP servers...".into(), muted), false));
            return out;
        };
        if data.servers.is_empty() {
            out.push((plain("  No MCP servers in mcp.json.".into(), muted), false));
        }
        let width = data.servers.iter().map(|row| row.name.len()).max().unwrap_or(0);
        for (i, row) in data.servers.iter().enumerate() {
            let on = i == self.cursor;
            let pad = " ".repeat(width - row.name.len());
            let count = match row.tools.len() {
                0 => "no tools listed".to_owned(),
                1 => "1 tool".to_owned(),
                n => format!("{n} tools"),
            };
            let label = if row.busy { "working…" } else { row.state.label() };
            let line = format!(
                "{} {}{pad}  {:<13} {count}",
                if on { "›" } else { " " },
                row.name,
                label
            );
            let st = match (on, row.state) {
                (true, _) => accent,
                (false, McpState::Disabled) => muted,
                (false, _) => text,
            };
            out.push((plain(format!("  {line}"), st), on));
        }
        if let Some(row) = self.highlighted() {
            out.push((plain(String::new(), text), false));
            out.push((plain(format!("  transport: {}", row.transport), muted), false));
            if let Some(error) = &row.error {
                out.push((plain(format!("  last error: {error}"), style(Token::Error)), false));
            }
            if row.tools.is_empty() {
                out.push((plain("  tools: none listed yet".into(), muted), false));
            }
            if !row.tools.is_empty() {
                out.push((plain("  tools:".into(), muted), false));
                out.extend(row.tools.iter().map(|tool| (plain(format!("    {tool}"), text), false)));
            }
        }
        out
    }
}

impl Panel for McpPanel {
    fn title(&self) -> String {
        "MCP servers".into()
    }

    fn hint(&self) -> String {
        "↑↓ move · e enable/disable · r reconnect · l sign in · esc close".into()
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcomes.pop_front()
    }

    fn title_right(&self) -> String {
        match &self.data {
            Some(data) => format!("{} configured", data.servers.len()),
            None => String::new(),
        }
    }
}

impl Component for McpPanel {
    fn height(&mut self, _width: u16) -> u16 {
        u16::try_from(self.lines(None).len()).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let lines = self.lines(Some(theme));
        let notice = self
            .notice
            .as_ref()
            .map(|n| Line::styled(format!("  {n}"), theme.fg(Token::Muted)));
        scrolled::draw(area, buf, &lines, notice.as_ref(), &mut self.scroll);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        self.notice = None;
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return Handled::Consumed;
        }
        match key.code {
            KeyCode::PageUp => self.scroll -= scrolled::PAGE,
            KeyCode::PageDown => self.scroll += scrolled::PAGE,
            KeyCode::Esc => self.outcomes.push_back(PanelOutcome::Close),
            KeyCode::Up => self.move_cursor(false),
            KeyCode::Down => self.move_cursor(true),
            KeyCode::Char('e' | ' ') => self.toggle(),
            KeyCode::Char('r') => self.reconnect(),
            KeyCode::Char('l') => self.sign_in(),
            _ => {}
        }
        Handled::Consumed
    }
}
