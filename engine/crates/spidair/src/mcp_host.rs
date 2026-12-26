//! `/mcp`'s host side: the rows the panel shows ([`McpHost::data`]) and what its keys do. `e` turns a server on or off for
//! this session and writes the flag to `mcp.json`; `r` ends the connection and lists the tools again; `l` signs in to an
//! HTTP server (the same flow as `mcp__spidair__login`, see [`crate::mcp_login::sign_in_and_load`]).
//!
//! `/mcp` never adds a tool to the running session: a server's tools that are new to the session load in the next one
//! (the lazy registry keeps the declared list fixed, so the prompt cache holds). Each action runs on a task of its own,
//! so the panel stays responsive while a server starts (up to the connect timeout); a server with an action running
//! refuses another until it ends. The answer is a [`UiRequest::SetMcp`] with the new rows and a notice. Messages name
//! servers and tools only; they never hold a header, an environment value or a token.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use spidair_mcp::bundle::McpBundle;
use spidair_mcp::config::{McpConfig, ServerSpec};
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::overlay::mcp::{McpData, McpServerRow, McpState};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::mcp_auth::Interrupt;
use crate::mcp_tools::MCP_FILE;

/// The servers of this session, and what `/mcp` needs to act on them.
pub(crate) struct McpHost {
    agent_dir: PathBuf,
    /// Every configured server, enabled or not, in name order.
    bundles: Vec<McpBundle>,
    ui: UnboundedSender<UiRequest>,
    /// Serialises the writes of `mcp.json`: one key's read and write finish before another key's start.
    config_lock: Mutex<()>,
    /// The servers with an action running (see [`Busy`]).
    busy: Mutex<BTreeSet<String>>,
}

/// A server's busy mark, held while its action runs. It is released when the action ends, before the answer goes out,
/// so the answer shows the server as idle.
pub(crate) struct Busy {
    host: Arc<McpHost>,
    name: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.host
            .busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

impl McpHost {
    /// The host over `bundles` (the servers of `mcp.json` in `agent_dir`).
    pub(crate) fn new(agent_dir: &Path, bundles: Vec<McpBundle>, ui: UnboundedSender<UiRequest>) -> Self {
        Self {
            agent_dir: agent_dir.to_path_buf(),
            bundles,
            ui,
            config_lock: Mutex::new(()),
            busy: Mutex::new(BTreeSet::new()),
        }
    }

    fn bundle(&self, name: &str) -> Option<&McpBundle> {
        self.bundles.iter().find(|b| b.name() == name)
    }

    /// The rows of every server: its state, its tools from the cache, and its last failure. A notice from the last
    /// action wins over the problem of `mcp.json` (which the panel shows otherwise, so a broken file has a reason).
    pub(crate) fn data(&self, notice: Option<String>) -> McpData {
        let busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner).clone();
        McpData {
            servers: self
                .bundles
                .iter()
                .map(|bundle| row(bundle, busy.contains(bundle.name())))
                .collect(),
            notice: notice.or_else(|| self.config_problem()),
        }
    }

    /// Why `mcp.json` cannot be read, as the panel shows it; `None` when it reads (or is missing).
    fn config_problem(&self) -> Option<String> {
        McpConfig::load(&self.agent_dir.join(MCP_FILE))
            .err()
            .map(|e| e.to_string())
    }

    fn answer(&self, notice: Option<String>) {
        self.ui.send(UiRequest::SetMcp(Box::new(self.data(notice)))).ok();
    }

    /// Marks `name` busy for one action. `None` when it already has an action running.
    pub(crate) fn mark(self: &Arc<Self>, name: &str) -> Option<Busy> {
        let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
        busy.insert(name.to_owned()).then(|| Busy {
            host: Arc::clone(self),
            name: name.to_owned(),
        })
    }
}

/// One server's row: its state (disabled, needs a login, failed, connected or not connected yet), its tools, its last
/// error, and whether an action on it is running.
fn row(bundle: &McpBundle, busy: bool) -> McpServerRow {
    let server = bundle.server();
    let fault = server.fault();
    let state = if !server.enabled() {
        McpState::Disabled
    } else if fault.as_ref().is_some_and(|f| f.login_required) {
        McpState::NeedsLogin
    } else if fault.is_some() {
        McpState::Failed
    } else if server.connected() {
        McpState::Connected
    } else {
        McpState::Idle
    };
    let transport = match server.spec() {
        ServerSpec::Stdio { .. } => "stdio",
        ServerSpec::Http { .. } => "http",
    };
    McpServerRow {
        name: bundle.name().to_owned(),
        transport: transport.to_owned(),
        state,
        tools: bundle.definitions().into_iter().map(|def| def.name).collect(),
        error: fault.map(|f| f.message),
        busy,
    }
}

/// Runs one `/mcp` command. Without a host (no MCP servers were set up) the panel gets an empty list.
pub(crate) fn command(host: Option<&Arc<McpHost>>, ui: &UnboundedSender<UiRequest>, command: AppCommand) {
    let Some(host) = host.cloned() else {
        ui.send(UiRequest::SetMcp(Box::default())).ok();
        return;
    };
    match command {
        AppCommand::McpData => host.answer(None),
        AppCommand::McpSetEnabled { server, enabled } => start(&host, server, Action::SetEnabled(enabled)),
        AppCommand::McpReconnect(server) => start(&host, server, Action::Reconnect),
        AppCommand::McpSignIn(server) => start(&host, server, Action::SignIn),
        _ => {}
    }
}

/// The actions of the `/mcp` keys on one server.
#[derive(Clone, Copy)]
enum Action {
    SetEnabled(bool),
    Reconnect,
    SignIn,
}

/// Runs `action` for server `name` on a task of its own, then answers with its notice. A server with an action already
/// running is not started again: the answer says it is still working.
fn start(host: &Arc<McpHost>, name: String, action: Action) {
    let Some(mark) = host.mark(&name) else {
        return host.answer(Some(format!("still working on {name}")));
    };
    let host = Arc::clone(host);
    tokio::spawn(async move {
        let notice = match action {
            Action::SetEnabled(enabled) => set_enabled(&host, &name, enabled).await,
            Action::Reconnect => reconnect(&host, &name).await,
            Action::SignIn => sign_in(&host, &name).await,
        };
        drop(mark);
        host.answer(Some(notice));
    });
}

/// Turns the server on or off: the flag goes to `mcp.json` first (a write that fails changes nothing), then the
/// session follows. The server's tools that are new to the session load in the next one; nothing is added to the
/// running session. Returns the notice.
async fn set_enabled(host: &McpHost, name: &str, enabled: bool) -> String {
    let Some(bundle) = host.bundle(name) else {
        return format!("no server named {name}");
    };
    let file = host.agent_dir.join(MCP_FILE);
    let written = {
        let _writes = host.config_lock.lock().unwrap_or_else(PoisonError::into_inner);
        spidair_mcp::config::set_disabled(&file, name, !enabled)
    };
    if let Err(e) = written {
        return e.to_string();
    }
    bundle.server().set_enabled(enabled).await;
    if !enabled {
        return format!("{name} is off until you turn it on");
    }
    match bundle.load(true).await {
        Ok(tools) => format!(
            "{name} is on ({} tools). New tools load in the next session.",
            tools.len()
        ),
        Err(e) => format!("{name} is on, but its tools could not be listed: {e}. New tools load in the next session."),
    }
}

/// Ends the connection and lists the tools again, which starts the server. A disabled server is not started. The tools
/// that are new to the session load in the next one.
async fn reconnect(host: &McpHost, name: &str) -> String {
    let Some(bundle) = host.bundle(name) else {
        return format!("no server named {name}");
    };
    if !bundle.server().enabled() {
        return format!("{name} is disabled: turn it on first");
    }
    bundle.server().disconnect().await;
    match bundle.load(true).await {
        Ok(tools) => format!(
            "{name} reconnected: {} tools. New tools load in the next session.",
            tools.len()
        ),
        Err(e) => e.to_string(),
    }
}

/// Confirms, then signs in to the HTTP server in the browser and lists its tools. The tools load in the next session.
async fn sign_in(host: &McpHost, name: &str) -> String {
    let Some(bundle) = host.bundle(name) else {
        return format!("no server named {name}");
    };
    if !bundle.server().enabled() {
        return format!("{name} is disabled: turn it on first");
    }
    let (reply, answer) = oneshot::channel();
    host.ui
        .send(UiRequest::Confirm {
            title: format!("Sign in to MCP server {name}?"),
            message: "Your browser will open the sign-in page.".into(),
            reply,
        })
        .ok();
    if !answer.await.unwrap_or(false) {
        return format!("sign-in to {name} cancelled");
    }
    match crate::mcp_login::sign_in_and_load(&host.agent_dir, bundle, &host.ui, Interrupt::none()).await {
        Ok((signed, _)) => format!("{signed}. Its tools load in the next session."),
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use spidair_mcp::bundle::bundles;
    use spidair_mcp::config::McpConfig;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    /// The `mcp.json` of the tests: a stdio server that cannot start and an HTTP one with a header value to keep out.
    const FIXTURE: &str = r#"{"mcpServers": {
        "broken": {"command": "/nonexistent/never-run"},
        "web": {"url": "https://h/mcp", "headers": {"X-Key": "SECRET-HDR"}}
    }}"#;

    type Rx = UnboundedReceiver<UiRequest>;

    /// The host over `text` as `mcp.json` in `dir`, and the UI end the host answers on.
    fn host_with(dir: &Path, text: &str) -> (Arc<McpHost>, Rx) {
        std::fs::write(dir.join(MCP_FILE), text).expect("mcp.json");
        let config = McpConfig::parse(text).expect("config");
        let list = bundles(&config, &dir.join("mcp-cache"), &dir.join("mcp-auth"));
        let (ui, rx) = unbounded_channel();
        (Arc::new(McpHost::new(dir, list, ui)), rx)
    }

    fn host(dir: &Path) -> (Arc<McpHost>, Rx) {
        host_with(dir, FIXTURE)
    }

    /// The next UI request, within a bound that fails the test instead of hanging it.
    async fn next_request(rx: &mut Rx) -> UiRequest {
        tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("a UI request in time")
            .expect("the UI end is open")
    }

    /// The first request `pick` takes (the others are skipped), within the bound of `next_request`.
    async fn request_where<T>(rx: &mut Rx, mut pick: impl FnMut(UiRequest) -> Option<T>) -> T {
        loop {
            if let Some(found) = pick(next_request(rx).await) {
                return found;
            }
        }
    }

    /// Runs `command` and waits for the rows it answers with.
    async fn act(host: &Arc<McpHost>, rx: &mut Rx, command: AppCommand) -> McpData {
        super::command(Some(host), &host.ui, command);
        request_where(rx, |request| match request {
            UiRequest::SetMcp(data) => Some(*data),
            _ => None,
        })
        .await
    }

    fn state_of(data: &McpData, name: &str) -> McpState {
        data.servers.iter().find(|r| r.name == name).expect("listed").state
    }

    #[test]
    fn the_panel_lists_every_configured_server_in_name_order() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, _rx) = host(dir.path());
        let data = host.data(None);
        let names: Vec<&str> = data.servers.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["broken", "web"]);
        assert_eq!(
            state_of(&data, "web"),
            McpState::Idle,
            "never started: not connected yet"
        );
        assert_eq!(data.servers[1].transport, "http");
        assert!(
            !format!("{data:?}").contains("SECRET-HDR"),
            "headers never reach the panel"
        );
    }

    #[tokio::test]
    async fn a_failed_server_shows_its_error_and_its_state() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, mut rx) = host(dir.path());
        let data = act(&host, &mut rx, AppCommand::McpReconnect("broken".into())).await;
        assert_eq!(state_of(&data, "broken"), McpState::Failed);
        let error = data
            .servers
            .iter()
            .find(|r| r.name == "broken")
            .and_then(|r| r.error.clone())
            .expect("the last error is shown");
        assert!(error.contains("cannot start"), "{error}");
        assert_eq!(state_of(&data, "web"), McpState::Idle, "the other server is untouched");
    }

    #[tokio::test]
    async fn turning_a_server_off_writes_mcp_json_and_disables_it() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, mut rx) = host(dir.path());
        let data = act(
            &host,
            &mut rx,
            AppCommand::McpSetEnabled {
                server: "web".into(),
                enabled: false,
            },
        )
        .await;
        assert_eq!(state_of(&data, "web"), McpState::Disabled);
        let config = McpConfig::load(&dir.path().join(MCP_FILE)).expect("reads back");
        assert!(config.disabled.contains("web"), "the flag is in mcp.json");
        assert!(config.servers.contains_key("broken"), "the other server is kept");
        assert!(!host.bundle("web").expect("bundle").server().enabled());
        // A reconnect of a disabled server does not start it.
        let data = act(&host, &mut rx, AppCommand::McpReconnect("web".into())).await;
        assert!(data.notice.expect("notice").contains("turn it on first"));
    }

    #[tokio::test]
    async fn turning_a_server_back_on_clears_the_flag_and_says_new_tools_load_next_session() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, mut rx) = host(dir.path());
        act(
            &host,
            &mut rx,
            AppCommand::McpSetEnabled {
                server: "broken".into(),
                enabled: false,
            },
        )
        .await;
        let data = act(
            &host,
            &mut rx,
            AppCommand::McpSetEnabled {
                server: "broken".into(),
                enabled: true,
            },
        )
        .await;
        assert_eq!(
            state_of(&data, "broken"),
            McpState::Failed,
            "it is on, and it cannot start"
        );
        let notice = data.notice.expect("notice");
        assert!(
            notice.contains("New tools load in the next session."),
            "a server turned on mid-session never changes the session's tools: {notice}"
        );
        let config = McpConfig::load(&dir.path().join(MCP_FILE)).expect("reads back");
        assert!(config.disabled.is_empty());
    }

    /// Turns both servers off at once, each on its own task.
    async fn toggle_both(host: &Arc<McpHost>) {
        let (first_host, second_host) = (Arc::clone(host), Arc::clone(host));
        let first = tokio::spawn(async move { set_enabled(&first_host, "broken", false).await });
        let second = tokio::spawn(async move { set_enabled(&second_host, "web", false).await });
        first.await.expect("first toggle");
        second.await.expect("second toggle");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_quick_toggles_keep_both_flags() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, _rx) = host(dir.path());
        for _ in 0..30 {
            std::fs::write(dir.path().join(MCP_FILE), FIXTURE).expect("reset mcp.json");
            toggle_both(&host).await;
            let config = McpConfig::load(&dir.path().join(MCP_FILE)).expect("reads back");
            assert!(
                config.disabled.contains("broken") && config.disabled.contains("web"),
                "both flags survive concurrent writes: {:?}",
                config.disabled
            );
        }
    }

    #[tokio::test]
    async fn a_broken_mcp_json_is_the_reason_the_panel_shows() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, _rx) = host(dir.path());
        std::fs::write(dir.path().join(MCP_FILE), "{not json").expect("break mcp.json");
        let notice = host.data(None).notice.expect("the panel says why");
        assert!(notice.starts_with("mcp config: invalid JSON"), "{notice}");
    }

    #[tokio::test]
    async fn a_second_action_on_a_busy_server_is_refused_until_the_first_ends() {
        let dir = tempfile::tempdir().expect("dir");
        let (host, mut rx) = host(dir.path());
        // A sign-in waits for the user's answer to its confirm.
        command(Some(&host), &host.ui, AppCommand::McpSignIn("web".into()));
        command(Some(&host), &host.ui, AppCommand::McpReconnect("web".into()));
        let UiRequest::SetMcp(refused) = next_request(&mut rx).await else {
            panic!("the second action answers at once");
        };
        assert_eq!(refused.notice.as_deref(), Some("still working on web"));
        assert!(
            refused.servers.iter().any(|r| r.name == "web" && r.busy),
            "the panel shows it busy"
        );
        let reply = request_where(&mut rx, |request| match request {
            UiRequest::Confirm { reply, .. } => Some(reply),
            _ => None,
        })
        .await;
        reply.send(false).ok();
        let data = request_where(&mut rx, |request| match request {
            UiRequest::SetMcp(data) if data.notice.as_deref() == Some("sign-in to web cancelled") => Some(*data),
            _ => None,
        })
        .await;
        assert!(
            data.servers.iter().all(|r| !r.busy),
            "the mark is released before the answer, so the answer shows idle"
        );
    }

    #[tokio::test]
    async fn the_panel_shows_no_query_string_of_a_failed_server() {
        let dir = tempfile::tempdir().expect("dir");
        let text = r#"{"mcpServers": {"web": {"url": "http://127.0.0.1:1/mcp?key=SECRET-URL-9"}}}"#;
        let (host, mut rx) = host_with(dir.path(), text);
        let data = act(&host, &mut rx, AppCommand::McpReconnect("web".into())).await;
        let error = data.servers[0].error.clone().expect("the failure is shown");
        assert!(!error.contains("SECRET-URL-9"), "{error}");
        assert!(error.contains("127.0.0.1:1/mcp"), "{error}");
        // The reconnect's notice is on the panel too.
        assert!(!format!("{data:?}").contains("SECRET-URL-9"), "{data:?}");
    }
}
