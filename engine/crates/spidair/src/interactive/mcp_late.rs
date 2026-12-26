//! The MCP servers that have to be asked for their tools at the start (new ones, and ones whose entry in `mcp.json` changed).
//! A server is a program or a host of its own: it can take its time, or never answer. So the screen comes first and the servers
//! are asked behind it, and the footer says which are still asked.
//!
//! Their tools belong to the menu of `enable_tools`, which is part of the prompt every request sends again: it must not change
//! once a request has it (docs/engine/CACHE-INVARIANT.md). So the first request waits for the servers, [`PATIENCE`] from the
//! start at most. What answers by then is in place as if it had been there from the start; what answers later is kept in the
//! server's cache and loads in the next session, as `/mcp` does with a server's new tools.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use spidair_lazy::Registry;
use spidair_mcp::McpError;
use spidair_mcp::bundle::McpBundle;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::widgets::Level;
use spidair_types::Tool;
use spidair_types::startup_steps::behind;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout_at};

use super::waiting::Waiting;
use crate::mcp_host::McpHost;

/// How long after the start the first request still waits for the servers.
const PATIENCE: Duration = Duration::from_secs(10);
/// A server that answers sooner is not named in the footer: the line would only flash.
const SHOW_AFTER: Duration = Duration::from_millis(150);
/// The footer key of the line that names the servers still asked.
const STATUS: &str = "mcp-start";

type Tools = Vec<Arc<dyn Tool>>;

/// What the session does with the tools once they are there.
pub(super) struct Place {
    pub(super) registry: Registry,
    /// The `mcp` bundle's tools from the tools of every server, in the order a start with all of them has.
    pub(super) all: Box<dyn Fn(Tools) -> Tools + Send + Sync>,
    /// Brings back what the resumed conversation had loaded, now that the tools are there.
    pub(super) restore: Box<dyn Fn() + Send + Sync>,
}

/// The servers that are still asked, and the ones that answered.
pub(super) struct LateServers {
    place: Place,
    servers: Mutex<Servers>,
    /// The names of the servers still asked.
    asked: watch::Sender<Vec<String>>,
    deadline: Instant,
    ui: UnboundedSender<UiRequest>,
}

struct Servers {
    /// The tools of each server that answered, by its name: the order of `mcp.json`'s servers everywhere.
    tools: BTreeMap<String, Tools>,
    /// The first request has not gone out.
    open: bool,
}

/// Whether `command` can send a request to the model.
fn asks_the_model(command: &AppCommand) -> bool {
    matches!(
        command,
        AppCommand::Prompt(_)
            | AppCommand::FromProgram(_)
            | AppCommand::Continuation(_)
            | AppCommand::StartQueued
            | AppCommand::Compact
            | AppCommand::Loop(_)
            | AppCommand::AnswerQuestion { .. }
    )
}

impl LateServers {
    /// Asks the servers of `late` for their tools, each on its own; `known` are the tools of the servers with a cache. `/mcp`
    /// (`host`) shows them as being worked on meanwhile.
    pub(super) fn ask(
        late: Vec<McpBundle>,
        known: BTreeMap<String, Tools>,
        place: Place,
        ui: UnboundedSender<UiRequest>,
        host: &Arc<McpHost>,
    ) -> Arc<Self> {
        let names = late.iter().map(|bundle| bundle.name().to_owned()).collect();
        let this = Arc::new(Self {
            place,
            servers: Mutex::new(Servers {
                tools: known,
                open: true,
            }),
            asked: watch::Sender::new(names),
            deadline: Instant::now() + PATIENCE,
            ui,
        });
        for bundle in late {
            let (this, busy) = (Arc::clone(&this), host.mark(bundle.name()));
            tokio::spawn(async move {
                let step = behind(format!("the MCP server {} (its list of tools)", bundle.name()));
                let loaded = bundle.load(false).await;
                drop((step, busy));
                this.answered(bundle.name(), loaded);
            });
        }
        tokio::spawn(show(this.asked.subscribe(), this.ui.clone()));
        this
    }

    fn answered(&self, server: &str, loaded: Result<Tools, McpError>) {
        match loaded {
            Ok(tools) => {
                let count = tools.len();
                if !self.placed(server, tools) {
                    let text = format!(
                        "MCP server {server} answered after the first request: its {count} tools load in the next session."
                    );
                    self.say(text, Level::Info);
                }
            }
            Err(e) => self.say(e.to_string(), Level::Warning),
        }
        self.asked.send_modify(|names| names.retain(|name| name != server));
    }

    /// Puts the tools of `server` in the session; `false` when a request has gone out already.
    fn placed(&self, server: &str, tools: Tools) -> bool {
        // Held until the conversation's loads are back: the first request waits for this.
        let mut servers = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        if !servers.open {
            return false;
        }
        servers.tools.insert(server.to_owned(), tools);
        let all = (self.place.all)(servers.tools.values().flatten().cloned().collect());
        servers.open = self.place.registry.set_tools("mcp", all);
        if servers.open {
            (self.place.restore)();
        }
        servers.open
    }

    /// Before `command` is carried out: the first one that asks the model waits for the servers, until [`PATIENCE`] is over.
    pub(super) async fn before(&self, command: &AppCommand) {
        if !asks_the_model(command) || !self.servers.lock().unwrap_or_else(PoisonError::into_inner).open {
            return;
        }
        let mut asked = self.asked.subscribe();
        let names = list(&asked.borrow());
        if let Some(names) = names {
            // One line at a time: this one says it all.
            self.status(None);
            let line = Waiting::start(self.ui.clone(), format!("{} waits for {names}", said(command)));
            let all = timeout_at(self.deadline, asked.wait_for(Vec::is_empty)).await.is_ok();
            drop(line);
            self.status(still_asked(&self.asked.borrow()));
            if !all && let Some(names) = list(&self.asked.borrow()) {
                self.say(
                    format!(
                        "Sent without the tools of {names}: no answer for {} s.",
                        PATIENCE.as_secs()
                    ),
                    Level::Warning,
                );
            }
        }
        self.servers.lock().unwrap_or_else(PoisonError::into_inner).open = false;
    }

    fn status(&self, text: Option<String>) {
        let key = STATUS.to_owned();
        self.ui.send(UiRequest::SetStatus { key, text }).ok();
    }

    fn say(&self, text: String, level: Level) {
        crate::ext_host::log_line(&text);
        self.ui.send(UiRequest::Notify { text, level }).ok();
    }
}

/// `the MCP server jira`, or `2 MCP servers`; `None` for none. Short: a line that does not fit the footer is not drawn there.
fn list(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!("the MCP server {one}")),
        many => Some(format!("{} MCP servers", many.len())),
    }
}

/// The footer's line of the servers still asked.
fn still_asked(names: &[String]) -> Option<String> {
    list(names).map(|names| format!("connecting to {names}\u{2026}"))
}

/// What waits, as the footer says it: the start of a typed message, which is on the screen nowhere else until it is sent.
fn said(command: &AppCommand) -> String {
    const SHOWN: usize = 12;
    let AppCommand::Prompt(text) = command else {
        return "The conversation".to_owned();
    };
    let line = text.trim().lines().next().unwrap_or_default();
    if line.chars().count() > SHOWN || text.trim().lines().nth(1).is_some() {
        format!(
            "\"{}\u{2026}\"",
            line.chars().take(SHOWN).collect::<String>().trim_end()
        )
    } else {
        format!("\"{line}\"")
    }
}

/// Keeps the footer's line of the servers still asked, until all have answered.
async fn show(mut asked: watch::Receiver<Vec<String>>, ui: UnboundedSender<UiRequest>) {
    sleep(SHOW_AFTER).await;
    let mut shown = false;
    loop {
        let text = still_asked(&asked.borrow_and_update());
        let over = text.is_none();
        if shown || !over {
            let key = STATUS.to_owned();
            ui.send(UiRequest::SetStatus { key, text }).ok();
            shown = true;
        }
        if over || asked.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command that starts a run of an idle agent waits: the menu of `enable_tools` is fixed with the first request.
    #[test]
    fn a_loop_and_an_answer_wait_for_the_servers_as_a_prompt_does() {
        let answer = AppCommand::AnswerQuestion {
            id: "q1".into(),
            answer: "yes".into(),
        };
        for command in [AppCommand::Prompt("x".into()), AppCommand::Loop("1 x".into()), answer] {
            assert!(asks_the_model(&command), "{command:?}");
        }
        assert!(!asks_the_model(&AppCommand::NewSession));
    }

    #[test]
    fn the_message_that_waits_is_named_by_its_start() {
        let said = |text: &str| said(&AppCommand::Prompt(text.to_owned()));
        assert_eq!(said(" hello "), "\"hello\"");
        assert_eq!(said("first line\nsecond"), "\"first line\u{2026}\"");
        assert_eq!(
            said("open the ticket about the network drive"),
            "\"open the tic\u{2026}\""
        );
        assert_eq!(super::said(&AppCommand::StartQueued), "The conversation");
    }

    #[test]
    fn what_starts_a_run_waits_for_the_servers_and_nothing_else_does() {
        let text = || "text".to_owned();
        for command in [
            AppCommand::Prompt(text()),
            AppCommand::FromProgram(text()),
            AppCommand::Continuation(text()),
            AppCommand::StartQueued,
            AppCommand::Compact,
        ] {
            assert!(asks_the_model(&command), "{command:?}");
        }
        for command in [AppCommand::Steer(text()), AppCommand::Abort, AppCommand::Quit] {
            assert!(!asks_the_model(&command), "{command:?}");
        }
    }
}
