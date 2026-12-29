//! The `browser_view` tool: the model opens, closes or checks the browser view in the side panel. The view is the live
//! frame stream of the `BrowserMCP` daemon (see `docs/engine/BROWSER-AGENT.md` and `docs/engine/PANEL-VIEWS.md`).
//!
//! `open` makes sure the browser runs (headless, no window; see `browser_host.rs`), reads the daemon file, makes a
//! [`BrowserFeed`] and gives it to the app, which mounts it. `close` stops what spidair started and unmounts the view.
//! `status` asks the app what it shows. The app answers with a status line, so the model reads the real state. The
//! column opens only while the agent drives the browser (the stream's `driving` flag): `open` does not force it.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use spidair_tui::app::UiRequest;
use spidair_tui::panel::browser_feed::{BrowserFeed, BrowserRequest};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, blocks_text};
use tokio::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::browser_desk::DeskHost;
use crate::browser_host::{BrowserHost, HostConfig, Opened};

/// The tool name the model calls.
pub(crate) const TOOL_NAME: &str = "browser_view";

/// The browser MCP tool: the `browser` tool of the `browser-agent` server in `mcp.json` (the fork's `BrowserMCP`).
pub(crate) const BROWSER_MCP_TOOL: &str = "mcp__browser-agent__browser";

/// The browser the top level shares: `browser_view` and the browser MCP tool start and stop the same Chromium and daemon.
pub(crate) type SharedHost = Arc<Mutex<BrowserHost>>;

/// The shared browser under the home directory `home` (none when the home directory is unknown).
/// With `tab`, the Browser tab's display, the browser runs there; else headless.
pub(crate) fn shared_host(home: Option<PathBuf>, tab: Option<DeskHost>) -> Option<SharedHost> {
    home.map(|home| {
        let host = BrowserHost::new(HostConfig::from_env(&home));
        Arc::new(Mutex::new(match tab {
            Some(desk) => host.on_desk(desk),
            None => host,
        }))
    })
}

/// The tool description the model reads.
pub(crate) const DESCRIPTION: &str = "Open, close or check the live browser view in the side panel. The view shows the pages \
    the browser agent drives. `open` starts the browser (headless, no window) and its daemon if they are not running, then \
    connects the view; `close` disconnects the view and stops the browser and daemon that spidair started (the agent stops \
    too), `status` reports the state.";

/// The one-line description and guideline of the tool in the system prompt (see `prompt.rs`).
pub(crate) const PROMPT_SNIPPET: &str = "Open, close or check the live browser view in the side panel";
/// The guideline line the system prompt adds for the tool.
pub(crate) const PROMPT_GUIDELINE: &str = "Use browser_view to show the browser view in the side panel; it opens by itself while the \
    agent drives the browser.";

/// The actions the tool takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Open,
    Close,
    Status,
}

impl Action {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "open" => Some(Self::Open),
            "close" => Some(Self::Close),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

/// The tool: its requests go to the app over `ui`. `open` and `close` run the browser through `host`, which exists when
/// there is a home directory.
pub(crate) struct BrowserViewTool {
    ui: UnboundedSender<UiRequest>,
    host: Option<SharedHost>,
}

impl BrowserViewTool {
    /// The tool, sending its requests to the app over `ui`, and running the browser through `host` (none when the home
    /// directory is unknown: `open` then refuses).
    pub(crate) fn new(ui: UnboundedSender<UiRequest>, host: Option<SharedHost>) -> Self {
        Self { ui, host }
    }

    /// The tool with the given host (tests inject a host that starts nothing).
    #[cfg(test)]
    pub(crate) fn with_host(ui: UnboundedSender<UiRequest>, host: BrowserHost) -> Self {
        Self {
            ui,
            host: Some(Arc::new(Mutex::new(host))),
        }
    }

    /// Runs one action: the answer the model reads.
    async fn run(&self, action: Action) -> ToolOutput {
        let (request, note) = match action {
            Action::Open => match self.open_request().await {
                Ok(opened) => opened,
                Err(message) => return ToolOutput::error(message),
            },
            Action::Close => {
                self.stop().await;
                (BrowserRequest::Close, None)
            }
            Action::Status => (BrowserRequest::Status, None),
        };
        let (reply, answer) = oneshot::channel();
        if self.ui.send(UiRequest::Browser { request, reply }).is_err() {
            return ToolOutput::error("The browser view is not available: this session has no screen.");
        }
        match answer.await {
            Ok(text) => ToolOutput::text(match note {
                Some(note) => format!("{text} {note}"),
                None => text,
            }),
            Err(_) => ToolOutput::error("The browser view did not answer: the screen has closed."),
        }
    }

    /// The `open` request: the browser and daemon are made to run, then the feed on the daemon's port, with what this call
    /// started. Or the readable reason it cannot be made.
    async fn open_request(&self) -> std::result::Result<(BrowserRequest, Option<String>), String> {
        let opened = open_with(self.host.as_ref()).await?;
        let note = open_note(&opened);
        Ok((BrowserRequest::Open(BrowserFeed::connect(opened.info)), Some(note)))
    }

    /// Stops the browser and the daemon this tool started (not the ones it found running).
    async fn stop(&self) {
        if let Some(host) = &self.host {
            host.lock().await.stop().await;
        }
    }
}

/// Opens the browser for the operator (the URL bar with no browser running): in a task, so the command loop goes on. The
/// feed goes to the view; a failure goes to the view as the text it shows in the Browser tab. The view navigates itself.
pub(crate) fn open_for_user(host: Option<SharedHost>, ui: UnboundedSender<UiRequest>) {
    tokio::spawn(async move {
        let request = match open_with(host.as_ref()).await {
            Ok(opened) => BrowserRequest::Open(BrowserFeed::connect(opened.info)),
            Err(message) => BrowserRequest::OpenFailed(message),
        };
        let (reply, _answer) = oneshot::channel();
        ui.send(UiRequest::Browser { request, reply }).ok();
    });
}

/// Closes the browser for the operator (the Browser tab's button or its key), in a task as [`open_for_user`]. The tab says
/// "closed" already; when the browser is not this spidair's to close, it is shown again, with the reason as a notice.
pub(crate) fn close_for_user(host: Option<SharedHost>, ui: UnboundedSender<UiRequest>) {
    let Some(host) = host else { return };
    tokio::spawn(async move {
        if let Err(text) = host.lock().await.close().await {
            ui.send(UiRequest::Notice { text }).ok();
        }
    });
}

/// Makes the browser and daemon run through `host`; or the readable reason it cannot.
async fn open_with(host: Option<&SharedHost>) -> std::result::Result<Opened, String> {
    let Some(host) = host else {
        return Err("The browser view needs a home directory (HOME is not set).".to_owned());
    };
    host.lock().await.open().await
}

/// What `open` did with the browser, for the model.
fn open_note(opened: &Opened) -> String {
    let chromium = if opened.chromium_started {
        "The browser was started by this call (headless, no window)."
    } else {
        "The browser was already running (started by spidair earlier), so this call did not start it."
    };
    let daemon = if opened.daemon_started {
        "The BrowserMCP daemon was started by this call."
    } else {
        "The BrowserMCP daemon was already running."
    };
    format!("{chromium} {daemon}")
}

/// The `browser_view` tool for the top level, running the browser through `host` (see [`BrowserViewTool::new`]).
pub(crate) fn tool(ui: UnboundedSender<UiRequest>, host: Option<SharedHost>) -> Arc<dyn Tool> {
    Arc::new(BrowserViewTool::new(ui, host))
}

/// Wraps the browser MCP tool in `tools` (when there is a host) so that a call starts the browser first when it is not
/// running. The browser MCP tool itself reaches the daemon; without a browser that call answers "No browser is
/// connected", so spidair starts Chromium on the first call (see the commit that added this gate for the choice).
pub(crate) fn guard_browser_mcp(tools: &mut [Arc<dyn Tool>], host: Option<SharedHost>) {
    let Some(host) = host else {
        return;
    };
    for tool in tools.iter_mut() {
        if tool.definition().name == BROWSER_MCP_TOOL {
            *tool = Arc::new(BrowserMcpGate {
                inner: Arc::clone(tool),
                host: host.clone(),
            });
        }
    }
}

/// The browser MCP tool behind its start. The start is a no-op while the browser runs, so a second call starts nothing.
/// A start that fails does not stop the call: the browser may be connected anyway (a browser the operator started with
/// the same profile), so the call runs, and only a failed call carries the reason the start failed.
struct BrowserMcpGate {
    inner: Arc<dyn Tool>,
    host: SharedHost,
}

impl Tool for BrowserMcpGate {
    fn definition(&self) -> ToolDef {
        self.inner.definition()
    }

    fn execute(&self, call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let started = self.host.lock().await.open().await;
            let outcome = self.inner.execute(call_id, args, ctx).await?;
            match (started, outcome) {
                (Err(reason), ToolOutcome::Done(out)) if out.is_error => {
                    Ok(ToolOutcome::Done(ToolOutput::error(format!(
                        "{}\nThe browser could not be started by spidair: {reason}",
                        blocks_text(&out.content)
                    ))))
                }
                (_, outcome) => Ok(outcome),
            }
        })
    }
}

impl Tool for BrowserViewTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["open", "close", "status"],
                        "description": "open: start the browser if needed and connect the view; close: disconnect it and stop the browser spidair started; status: report its state"
                    }
                },
                "required": ["action"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let name = args.get("action").and_then(Value::as_str).unwrap_or_default();
            let out = match Action::parse(name) {
                Some(action) => self.run(action).await,
                None => ToolOutput::error(format!(
                    "bad arguments: action must be one of open, close, status (got {name:?})"
                )),
            };
            Ok(ToolOutcome::Done(out))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_host::fakes::{FakeProbe, FakeSpawner, write_daemon_file};
    use crate::browser_host::test_config;
    use spidair_types::blocks_text;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    /// Runs the tool with `action` (the model's argument) and returns the finished result.
    async fn call(tool: &BrowserViewTool, args: Value) -> ToolOutput {
        let outcome = tool
            .execute("c".into(), args, ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        let ToolOutcome::Done(out) = outcome else {
            panic!("a finished result")
        };
        out
    }

    fn text(out: &ToolOutput) -> String {
        blocks_text(&out.content)
    }

    /// A shared host under the temp directory `dir`: its daemon starts on the fake spawner (the daemon file and port
    /// appear), so a start succeeds without a real process.
    fn host_under(dir: &tempfile::TempDir) -> (SharedHost, FakeSpawner) {
        let config = test_config(dir.path());
        let probe = FakeProbe::new(false);
        let open = probe.open.clone();
        let file = config.daemon_file.clone();
        let spawner = FakeSpawner::new(Arc::new(move |program, _args| {
            if program.ends_with("node") {
                write_daemon_file(&file, 9010);
                open.store(true, Ordering::SeqCst);
            }
        }));
        let host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe));
        (Arc::new(Mutex::new(host)), spawner)
    }

    /// A stand-in for the browser MCP tool: counts its calls and answers "ok".
    struct CountingTool {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Tool for CountingTool {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: BROWSER_MCP_TOOL.into(),
                description: "stand-in".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            }
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(ToolOutcome::Done(ToolOutput::text("ok")))
            })
        }
    }

    /// The browser MCP tool behind the gate, over a host that starts under `dir`, and the spawner and call counter.
    fn gated_browser(dir: &tempfile::TempDir) -> (Arc<dyn Tool>, FakeSpawner, Arc<std::sync::atomic::AtomicUsize>) {
        let (host, spawner) = host_under(dir);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(CountingTool { calls: calls.clone() })];
        guard_browser_mcp(&mut tools, Some(host));
        (tools.remove(0), spawner, calls)
    }

    #[tokio::test]
    async fn the_first_browser_mcp_call_starts_the_browser_once() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tool, spawner, calls) = gated_browser(&dir);
        let first = tool
            .execute("c1".into(), json!({}), ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        assert!(matches!(first, ToolOutcome::Done(ref out) if !out.is_error));
        assert_eq!(
            spawner.spawned_programs().len(),
            2,
            "the daemon and Chromium start on the first call"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the call itself ran");

        tool.execute("c2".into(), json!({}), ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        assert_eq!(
            spawner.spawned_programs().len(),
            2,
            "a second call starts no second Chromium or daemon"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_start_still_runs_the_call_and_names_the_reason_when_it_fails() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        std::fs::remove_file(&config.chromium).unwrap_or_else(|e| panic!("{e}"));
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(FakeProbe::new(false)));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(CountingTool { calls: calls.clone() })];
        guard_browser_mcp(&mut tools, Some(Arc::new(Mutex::new(host))));
        let out = tools[0]
            .execute("c".into(), json!({}), ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        // The fake call answers "ok": the start failed, the call is not an error, so its answer is unchanged.
        assert!(matches!(out, ToolOutcome::Done(ref o) if !o.is_error && text(o) == "ok"));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the call still runs");
        assert_eq!(spawner.spawned_programs(), Vec::<PathBuf>::new());
    }

    /// The browser MCP tool when nothing is connected: it answers the fork's error.
    struct NoBrowserTool;

    impl Tool for NoBrowserTool {
        fn definition(&self) -> ToolDef {
            CountingTool { calls: Arc::default() }.definition()
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::error("No browser is connected"))) })
        }
    }

    #[tokio::test]
    async fn a_failed_browser_mcp_call_says_why_the_start_failed() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let config = test_config(dir.path());
        std::fs::remove_file(&config.chromium).unwrap_or_else(|e| panic!("{e}"));
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let host = BrowserHost::with_deps(config, Box::new(spawner), Box::new(FakeProbe::new(false)));
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(NoBrowserTool)];
        guard_browser_mcp(&mut tools, Some(Arc::new(Mutex::new(host))));
        let out = tools[0]
            .execute("c".into(), json!({}), ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        let ToolOutcome::Done(out) = out else {
            panic!("a finished result")
        };
        assert!(out.is_error);
        let message = text(&out);
        assert!(
            message.starts_with("No browser is connected\nThe browser could not"),
            "{message}"
        );
        assert!(message.contains("Chromium is not at"), "{message}");
    }

    #[tokio::test]
    async fn without_a_home_the_browser_tool_is_not_wrapped() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(CountingTool { calls: calls.clone() })];
        guard_browser_mcp(&mut tools, None);
        let out = tools[0]
            .execute("c".into(), json!({}), ToolContext::default())
            .await
            .unwrap_or_else(|e| panic!("engine error: {e}"));
        assert!(matches!(out, ToolOutcome::Done(ref o) if text(o) == "ok"));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the call runs without any start");
    }

    /// A tool whose browser runs under the temp directory `dir`, with a fake spawner and port check (nothing starts).
    /// A daemon file naming `pre_existing` is written first (its port answers). A daemon the tool starts writes the file
    /// and opens the port when `daemon_answers`. The returned spawner shows what would have started.
    fn tool_under(
        ui: UnboundedSender<UiRequest>,
        dir: &tempfile::TempDir,
        pre_existing: Option<u16>,
        daemon_answers: bool,
    ) -> (BrowserViewTool, FakeSpawner) {
        let config = test_config(dir.path());
        if let Some(port) = pre_existing {
            write_daemon_file(&config.daemon_file, port);
        }
        let probe = FakeProbe::new(pre_existing.is_some());
        let open = probe.open.clone();
        let file = config.daemon_file.clone();
        let spawner = FakeSpawner::new(Arc::new(move |program, _args| {
            if daemon_answers && program.ends_with("node") {
                write_daemon_file(&file, 9010);
                open.store(true, Ordering::SeqCst);
            }
        }));
        let host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(probe));
        (BrowserViewTool::with_host(ui, host), spawner)
    }

    /// A fake app: answers the first `count` requests (the open, then the close) and returns what it got.
    async fn answer_requests(mut rx: UnboundedReceiver<UiRequest>, count: usize) -> Vec<BrowserRequest> {
        let mut seen = Vec::new();
        while seen.len() < count {
            let Some(UiRequest::Browser { request, reply }) = rx.recv().await else {
                break;
            };
            let answer = if matches!(request, BrowserRequest::Open(_)) {
                "The browser view is connected."
            } else {
                "The browser view is closed."
            };
            reply.send(answer.to_owned()).ok();
            seen.push(request);
        }
        seen
    }

    /// A fake app: answers each request with `answer` and returns what it got.
    fn fake_app(
        mut rx: UnboundedReceiver<UiRequest>,
        answer: &'static str,
    ) -> tokio::task::JoinHandle<Option<BrowserRequest>> {
        tokio::spawn(async move {
            match rx.recv().await {
                Some(UiRequest::Browser { request, reply }) => {
                    reply.send(answer.to_owned()).ok();
                    Some(request)
                }
                _ => None,
            }
        })
    }

    #[test]
    fn the_tool_is_named_and_takes_one_of_three_actions() {
        let (tx, _rx) = unbounded_channel();
        let def = BrowserViewTool::new(tx, None).definition();
        assert_eq!(def.name, "browser_view");
        assert_eq!(def.parameters["required"], json!(["action"]));
        assert_eq!(
            def.parameters["properties"]["action"]["enum"],
            json!(["open", "close", "status"])
        );
    }

    #[tokio::test]
    async fn status_and_close_ask_the_app_and_give_its_answer() {
        let (tx, rx) = unbounded_channel();
        let app = fake_app(rx, "The browser view is not connected.");
        let tool = BrowserViewTool::new(tx, None);
        let out = call(&tool, json!({"action": "status"})).await;
        assert!(!out.is_error);
        assert_eq!(text(&out), "The browser view is not connected.");
        assert!(matches!(app.await.unwrap(), Some(BrowserRequest::Status)));

        let (tx, rx) = unbounded_channel();
        let app = fake_app(rx, "The browser view is closed.");
        let out = call(&BrowserViewTool::new(tx, None), json!({"action": "close"})).await;
        assert_eq!(text(&out), "The browser view is closed.");
        assert!(matches!(app.await.unwrap(), Some(BrowserRequest::Close)));
    }

    #[tokio::test]
    async fn open_starts_the_browser_and_hands_a_feed_to_the_app() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = unbounded_channel();
        let app = fake_app(rx, "The browser view is connected.");
        let (tool, spawner) = tool_under(tx, &dir, None, true);
        let out = call(&tool, json!({"action": "open"})).await;
        assert!(!out.is_error, "{}", text(&out));
        let message = text(&out);
        assert!(message.starts_with("The browser view is connected."), "{message}");
        assert!(
            message.contains("started by this call (headless, no window)"),
            "{message}"
        );
        assert!(matches!(app.await.unwrap(), Some(BrowserRequest::Open(_))));
        assert_eq!(spawner.spawned_programs().len(), 2, "the daemon and Chromium start");
    }

    #[tokio::test]
    async fn a_second_open_says_the_browser_was_already_running() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = unbounded_channel();
        let app = tokio::spawn(answer_requests(rx, 2));
        let (tool, spawner) = tool_under(tx, &dir, Some(9010), true);
        call(&tool, json!({"action": "open"})).await;
        let out = call(&tool, json!({"action": "open"})).await;
        assert!(
            text(&out).contains("The browser was already running (started by spidair earlier)"),
            "{}",
            text(&out)
        );
        app.await.unwrap();
        // The daemon file is there and its port answers: only Chromium starts.
        assert_eq!(spawner.spawned_programs().len(), 1);
    }

    #[tokio::test]
    async fn open_without_a_daemon_that_answers_is_a_readable_error_and_asks_nothing() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, mut rx) = unbounded_channel();
        let (tool, spawner) = tool_under(tx, &dir, None, false);
        let out = call(&tool, json!({"action": "open"})).await;
        assert!(out.is_error);
        let message = text(&out);
        assert!(message.contains("did not answer within"), "{message}");
        assert!(message.contains("daemon.log"), "{message}");
        assert!(rx.try_recv().is_err(), "the app must not be asked");
        assert_eq!(
            spawner.killed().len(),
            1,
            "the daemon this call started is stopped again"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_with_a_world_readable_daemon_file_names_the_fix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, _rx) = unbounded_channel();
        let (tool, _spawner) = tool_under(tx, &dir, Some(1), false);
        let daemon = dir.path().join(".browsermcp").join("daemon.json");
        std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o644)).unwrap_or_else(|e| panic!("{e}"));
        let out = call(&tool, json!({"action": "open"})).await;
        assert!(out.is_error);
        assert!(text(&out).contains("mode 600"), "{}", text(&out));
        assert!(!text(&out).contains("tok-123"), "the token must not be shown");
    }

    #[tokio::test]
    async fn open_refuses_when_chromium_is_missing_and_asks_nothing() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, mut rx) = unbounded_channel();
        let config = test_config(dir.path());
        std::fs::remove_file(&config.chromium).unwrap_or_else(|e| panic!("{e}"));
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let host = BrowserHost::with_deps(config, Box::new(spawner.clone()), Box::new(FakeProbe::new(false)));
        let tool = BrowserViewTool::with_host(tx, host);
        let out = call(&tool, json!({"action": "open"})).await;
        assert!(out.is_error);
        assert!(text(&out).contains("Chromium is not at"), "{}", text(&out));
        assert!(rx.try_recv().is_err());
        assert_eq!(spawner.spawned_programs(), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn user_open_sends_the_feed_to_the_view() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = unbounded_channel();
        let (host, _spawner) = host_under(&dir);
        open_for_user(Some(host), tx);
        let seen = answer_requests(rx, 1).await;
        assert!(matches!(seen.as_slice(), [BrowserRequest::Open(_)]));
    }

    #[tokio::test]
    async fn user_open_with_chromium_missing_sends_open_failed() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = unbounded_channel();
        let config = test_config(dir.path());
        std::fs::remove_file(&config.chromium).unwrap_or_else(|e| panic!("{e}"));
        let spawner = FakeSpawner::new(Arc::new(|_, _| {}));
        let host = BrowserHost::with_deps(config, Box::new(spawner), Box::new(FakeProbe::new(false)));
        open_for_user(Some(Arc::new(Mutex::new(host))), tx);
        let seen = answer_requests(rx, 1).await;
        let [BrowserRequest::OpenFailed(message)] = seen.as_slice() else {
            panic!("OpenFailed expected");
        };
        assert!(message.contains("Chromium is not at"), "{message}");
    }

    #[tokio::test]
    async fn user_open_without_a_host_sends_the_home_text() {
        let (tx, rx) = unbounded_channel();
        open_for_user(None, tx);
        let seen = answer_requests(rx, 1).await;
        let [BrowserRequest::OpenFailed(message)] = seen.as_slice() else {
            panic!("OpenFailed expected");
        };
        assert_eq!(message, "The browser view needs a home directory (HOME is not set).");
    }

    #[tokio::test]
    async fn close_stops_what_spidair_started() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = unbounded_channel();
        // One app answers both requests: the open, then the close.
        let app = tokio::spawn(answer_requests(rx, 2));
        let (tool, spawner) = tool_under(tx, &dir, None, true);
        call(&tool, json!({"action": "open"})).await;
        assert!(spawner.killed().is_empty(), "open kills nothing");
        let out = call(&tool, json!({"action": "close"})).await;
        assert_eq!(text(&out), "The browser view is closed.");
        let seen = app.await.unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            seen.as_slice(),
            [BrowserRequest::Open(_), BrowserRequest::Close]
        ));
        assert_eq!(
            spawner.killed().len(),
            2,
            "Chromium and the daemon spidair started are stopped"
        );
    }

    #[tokio::test]
    async fn open_without_a_home_directory_is_an_error() {
        let (tx, _rx) = unbounded_channel();
        let out = call(&BrowserViewTool::new(tx, None), json!({"action": "open"})).await;
        assert!(out.is_error);
        assert!(text(&out).contains("home directory"), "{}", text(&out));
    }

    #[tokio::test]
    async fn an_unknown_or_missing_action_is_a_bad_arguments_error() {
        let (tx, mut rx) = unbounded_channel();
        let tool = BrowserViewTool::new(tx, None);
        for args in [json!({"action": "show"}), json!({})] {
            let out = call(&tool, args).await;
            assert!(out.is_error);
            assert!(text(&out).starts_with("bad arguments: action must be one of open, close, status"));
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_closed_screen_is_a_readable_error() {
        let (tx, rx) = unbounded_channel();
        drop(rx);
        let out = call(&BrowserViewTool::new(tx, None), json!({"action": "status"})).await;
        assert!(out.is_error);
        assert!(text(&out).contains("no screen"), "{}", text(&out));
    }
}
