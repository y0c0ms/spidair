//! The app's side of the Browser tab ([`LiveBrowser`]): what the host and the agent's browser connection tell it, its mouse,
//! and what it asks for.

use std::time::Instant;

use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
use spidair_browser_view::ViewEvent;

use super::{App, AppCommand};
use crate::keys::{self, Action, PanelAction, PanelContext};
use crate::panel::browser_feed::{BrowserRequest, Wake};
use crate::panel::cell;
use crate::panel::side::live_browser::{Agent, LiveBrowser};

impl App {
    fn live_browser(&mut self) -> Option<&mut LiveBrowser> {
        self.side.view_mut::<LiveBrowser>()
    }

    /// Applies what the host says about the browser, and returns the status line for the model. Without the Browser tab
    /// (`panel.browserTab` off) there is nothing to show.
    pub fn browser_request(&mut self, request: BrowserRequest) -> String {
        let now = Instant::now();
        let auto_open = self.panel.auto_open_browser;
        let Some(view) = self.side.view_mut::<LiveBrowser>() else {
            return "The Browser tab is off (panel.browserTab): the browser runs without being shown.".to_owned();
        };
        match request {
            BrowserRequest::Desk(desk) => {
                view.started(desk);
                if auto_open {
                    self.open_tab("browser");
                }
            }
            BrowserRequest::DeskNews => {
                view.news(now);
                self.drain_view_request(now);
            }
            BrowserRequest::OpenFailed(why) => view.failed(why),
            BrowserRequest::Open(feed) => {
                feed.watch_window();
                if let Some(wake) = &self.browser_wake {
                    feed.wake_with(wake);
                }
                self.browser_feed = Some(feed);
            }
            BrowserRequest::Close => {
                view.stopped();
                view.set_agent(Agent::default());
                self.browser_feed = None;
            }
            BrowserRequest::Status => {}
        }
        self.dirty = true;
        self.live_browser_status()
    }

    fn live_browser_status(&self) -> String {
        let Some(view) = self.side.view::<LiveBrowser>() else {
            return String::new();
        };
        let agent = view.agent();
        let who = match (agent.driving, agent.paused.is_some()) {
            (true, _) => "The agent is driving the browser.",
            (false, true) => "The operator has control; the agent is paused until he lets it go on.",
            (false, false) => "The agent is not driving the browser.",
        };
        let tab = if view.is_running() {
            "The browser is open in the Browser tab."
        } else {
            "The browser is not open in the Browser tab."
        };
        format!("{tab} {who}")
    }

    /// The UI thread runs: news of the agent's browser connection, this one's and every later one's, calls `wake`.
    pub(super) fn wake_for_browser(&mut self, wake: Wake) {
        if let Some(feed) = &self.browser_feed {
            feed.wake_with(&wake);
        }
        self.browser_wake = Some(wake);
    }

    /// Takes what the agent's browser connection told since the last tick. True when the screen may change.
    pub(super) fn poll_browser(&mut self) -> bool {
        let Some(feed) = self.browser_feed.as_mut() else {
            return false;
        };
        let news = feed.drain();
        self.live_browser_events(&news.events);
        if news.ended {
            // The agent's side is gone; the browser itself goes on.
            self.browser_feed = None;
            if let Some(view) = self.live_browser() {
                view.set_agent(Agent::default());
            }
        }
        news.ended || !news.events.is_empty()
    }

    /// The browser's keys while the prompt has the keys: Ctrl+X makes the agent wait, or go on, while the tab is shown; F6
    /// goes to the browser's address bar from anywhere.
    pub(super) fn browser_key(&mut self, key: KeyEvent) -> bool {
        let drawn = self.live_browser_drawn();
        let Some(view) = self.side.view_mut::<LiveBrowser>().filter(|_| self.dialogs.is_empty()) else {
            return false;
        };
        match keys::panel_action(key, PanelContext::Browser) {
            Some(PanelAction::StopBrowser) if drawn => view.stop_or_go_on(),
            Some(PanelAction::CloseBrowser) => view.close_browser(),
            Some(PanelAction::FocusUrl) => {
                view.go_to_address();
                // He asked for the browser: a column that is shut opens, as for `/settings`.
                self.side.set_collapsed(false);
                self.select_view("browser");
                self.side.set_focused(true);
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// What the agent's browser connection told: who drives, its steps, the page's address.
    pub(super) fn live_browser_events(&mut self, events: &[ViewEvent]) {
        let auto_open = self.panel.auto_open_browser;
        let Some(view) = self.side.view_mut::<LiveBrowser>() else {
            return;
        };
        let was_driving = view.agent().driving;
        for event in events {
            let mut agent = view.agent().clone();
            match event {
                ViewEvent::Hello { driving, reason, .. } | ViewEvent::Status { driving, reason, .. } => {
                    agent.driving = *driving;
                    agent.paused = *reason;
                }
                // The last step stays until the next: most are over before they can be read.
                ViewEvent::Caption { text, .. } => agent.step = Some(text.clone()),
                ViewEvent::Nav { url, .. } => view.set_url(url.clone()),
                ViewEvent::Frame(frame) => view.set_url(frame.url.clone()),
                ViewEvent::Ack { .. } | ViewEvent::Picked { .. } => {}
            }
            view.set_agent(agent);
        }
        let starts = view.agent().driving && !was_driving;
        if starts && auto_open {
            self.open_tab("browser");
        }
    }

    /// Whether the Browser tab is on the screen.
    fn live_browser_drawn(&self) -> bool {
        self.side_area.width > 0 && !self.side.shows_rail() && self.side.current_id() == Some("browser")
    }

    /// A key while the browser has the keys, with nothing of the app's in front. True when it went there.
    pub(super) fn live_browser_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let front = self.overlay.is_none() && self.dialogs.is_empty() && self.side.focused();
        if !front || !self.live_browser_drawn() || !self.live_browser().is_some_and(|view| view.has_keys()) {
            return false;
        }
        // Two keys the page never gets: the ones the foot's buttons name, which have to work from inside it too.
        if self.keymap.action(key) == Some(Action::ToggleSidePanel) {
            self.toggle_side(now);
            return true;
        }
        if keys::panel_action(key, PanelContext::Browser) == Some(PanelAction::CloseBrowser) {
            return self.browser_key(key);
        }
        self.side_key_now(key, now)
    }

    /// A mouse event over the browser's page. True when it is the page's: nothing else in the app sees it.
    pub(super) fn live_browser_mouse(&mut self, m: MouseEvent, now: Instant) -> bool {
        let shown = self.live_browser_drawn() && self.dialogs.is_empty();
        let Some(view) = self.side.view_mut::<LiveBrowser>() else {
            return false;
        };
        view.release_lost_press(m.kind);
        if !shown {
            return false;
        }
        // Every report tells more about where the cells are.
        let near = view.place_in_cell(m.column, m.row);
        let moved = m.kind == MouseEventKind::Moved;
        if !view.wants_mouse(m.column, m.row) {
            view.mouse_left();
            // Only this tab asks for the moves of the mouse: nobody else wants them.
            return moved;
        }
        let at = cell::take_mouse_cells(m.column, m.row).unwrap_or(near);
        view.mouse(m, at, now);
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.side.set_focused(true);
            self.dirty = true;
        }
        let hide = self.live_browser().is_some_and(LiveBrowser::take_hide);
        self.drain_view_request(now);
        if hide {
            self.toggle_side(now);
        }
        true
    }

    /// What the tab wants of the host and of the agent after a key or a click.
    pub(super) fn live_browser_wants(&mut self) -> Option<AppCommand> {
        let view = self.live_browser()?;
        let (open, stop, resume) = (view.take_open(), view.take_stop(), view.take_resume());
        let close = view.take_close();
        if let Some(feed) = &self.browser_feed {
            if stop {
                feed.take_over();
            }
            if resume {
                feed.resume();
            }
        }
        self.dirty |= open || stop || resume || close;
        if close {
            self.give_prompt_keys();
            return Some(AppCommand::CloseBrowser);
        }
        open.then(|| AppCommand::OpenBrowser(String::new()))
    }
}

#[cfg(test)]
#[path = "live_browser_tests.rs"]
mod tests;
