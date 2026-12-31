//! `mcp__spidair__login`: the model signs the user in to an MCP server that needs OAuth, as omp does. The user confirms;
//! then the sign-in page opens in the browser (its URL is also shown), the token is stored as `spidair mcp auth` stores
//! it, and the server's tools are listed and added to the running session as a bundle named after the server, loaded
//! at once. Only the interactive TUI offers the tool: a run without a user to confirm or a browser to open has the CLI.
//!
//! Results and notices name the server and its tools; tokens, codes and the redirect never appear.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::mcp_auth::Interrupt;
use serde::Deserialize;
use serde_json::{Value, json};
use spidair_lazy::{Bundle, Registry};
use spidair_mcp::bundle::McpBundle;
use spidair_mcp::config::ServerSpec;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The tool name the model calls (the name the login-required error of an MCP server points at). It has the
/// `mcp__<server>__<tool>` shape of every MCP tool: on the Anthropic subscription a tool named `mcp_login` made every
/// request of the session fail with "Third-party apps now draw from your extra usage" once the `mcp` bundle loaded.
pub(crate) const TOOL_NAME: &str = "mcp__spidair__login";

const DESCRIPTION: &str = "Sign the user in to an MCP server that needs an OAuth login (an MCP tool failed with \
    `login required`, or the user asks to connect a server such as Atlassian). The user confirms, the sign-in page opens \
    in their browser, and once they finish (up to 2 minutes) the server's tools are added to this session. Esc or a \
    message from the user ends the wait.";

/// The running call's label while the operator finishes the sign-in in the browser (it replaces the generic "piped
/// output" text of a call with no output).
const WAITING_TEXT: &str = "waiting for the browser sign-in · esc esc to cancel";

#[derive(Deserialize)]
struct Args {
    server: String,
}

/// The `mcp_login` tool of one interactive session.
pub(crate) struct McpLoginTool {
    agent_dir: PathBuf,
    bundles: Vec<McpBundle>,
    ui: UnboundedSender<UiRequest>,
    /// The session's lazy registry, set once the agent is built (the tool is made before it).
    registry: Arc<OnceLock<Registry>>,
}

impl McpLoginTool {
    /// The tool over the session's own MCP servers (`bundles`), asking the user and showing notices through `ui`.
    pub(crate) fn new(
        agent_dir: PathBuf,
        bundles: Vec<McpBundle>,
        ui: UnboundedSender<UiRequest>,
        registry: Arc<OnceLock<Registry>>,
    ) -> Self {
        Self {
            agent_dir,
            bundles,
            ui,
            registry,
        }
    }

    /// The servers this tool can sign in to: the HTTP ones (a stdio server has no OAuth).
    fn http_servers(&self) -> Vec<&str> {
        self.bundles
            .iter()
            .filter(|b| matches!(b.server().spec(), ServerSpec::Http { .. }))
            .map(McpBundle::name)
            .collect()
    }

    /// Signs in to `server`: what the model reads, and the names of the server's tools, which are loaded now.
    async fn run(&self, server: &str, ctx: &ToolContext) -> std::result::Result<(String, Vec<String>), String> {
        let Some(bundle) = self.bundles.iter().find(|b| b.name() == server) else {
            return Err(format!(
                "no MCP server named {server} in mcp.json; the ones that can sign in: {}",
                list_or_none(&self.http_servers())
            ));
        };
        if !matches!(bundle.server().spec(), ServerSpec::Http { .. }) {
            return Err(format!("{server} is a local (stdio) MCP server: it has no sign-in"));
        }
        if !bundle.server().enabled() {
            return Err(format!("{server} is disabled: the user turns it on in /mcp"));
        }
        if !self.confirm(server).await {
            return Err(format!("The user did not sign in to {server} (declined)."));
        }
        // The running call's label while the operator finishes in the browser.
        ctx.updates.send(ToolOutput::text(WAITING_TEXT));
        let interrupt = Interrupt {
            cancel: ctx.cancel.clone(),
            input: ctx.updates.input_pending(),
        };
        let (signed, tools) = sign_in_and_load(&self.agent_dir, bundle, &self.ui, interrupt).await?;
        let (loaded, left_out) = match self.registry.get() {
            Some(registry) => load_tools(registry, server, tools),
            None => (Vec::new(), names_of(&tools)),
        };
        let rest = if left_out.is_empty() {
            String::new()
        } else {
            format!(
                " Not loaded, another tool has the name or it cannot run here: {}.",
                left_out.join(", ")
            )
        };
        let text = format!(
            "{signed}. Its tools are loaded in this session: {}.{rest}",
            list_or_none(&loaded)
        );
        Ok((text, loaded))
    }

    /// Asks the user; no answer (the UI is gone) is a no.
    async fn confirm(&self, server: &str) -> bool {
        let (reply, answer) = oneshot::channel();
        let asked = self.ui.send(UiRequest::Confirm {
            title: format!("Sign in to MCP server {server}?"),
            message: "Your browser will open the sign-in page.".into(),
            reply,
        });
        asked.is_ok() && answer.await.unwrap_or(false)
    }
}

fn names_of(tools: &[Arc<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|tool| tool.definition().name).collect()
}

/// Loads the `tools` of `server` into the session; the names that are loaded then, and the ones that are not (the registry
/// takes no second tool of a name). By name: some can be known already (the `mcp` bundle has the ones of an expired
/// sign-in), and the server can have the name of another bundle, so its own is named as its tools are.
fn load_tools(registry: &Registry, server: &str, tools: Vec<Arc<dyn Tool>>) -> (Vec<String>, Vec<String>) {
    let names = names_of(&tools);
    // The registry drops a bundle whose id is taken, so a later sign-in of the session gets another one: the server can
    // have tools by then that the first did not list.
    let taken = registry.loaded_bundles();
    let mut id = format!("mcp__{server}");
    while taken.contains(&id) {
        id.push_str("__again");
    }
    registry.add_bundle(Bundle::new(id.as_str(), &[], tools));
    registry.restore(&[id.as_str()]);
    registry.restore(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let loaded = registry.loaded_tools();
    names.into_iter().partition(|name| loaded.contains(name))
}

fn list_or_none(names: &[impl AsRef<str>]) -> String {
    if names.is_empty() {
        return "none".into();
    }
    names.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(", ")
}

/// Signs the user in to the OAuth server `bundle` in the browser (the URL is also shown), stores the token, then lists
/// the server's tools. Returns the sign-in's line and the tools; the caller decides whether they join the session (the
/// model's `mcp__spidair__login` tool adds them, `/mcp` does not). The model's tool and `/mcp`'s sign-in both run this.
pub(crate) async fn sign_in_and_load(
    agent_dir: &Path,
    bundle: &McpBundle,
    ui: &UnboundedSender<UiRequest>,
    interrupt: Interrupt,
) -> std::result::Result<(String, Vec<Arc<dyn Tool>>), String> {
    let server = bundle.name();
    let show_ui = ui.clone();
    let name = server.to_owned();
    let signed = crate::mcp_auth::sign_in(
        agent_dir,
        server,
        move |url| {
            crate::oauth::open_browser(url);
            let text = format!("Sign in to {name} in your browser. If it did not open: {url}");
            show_ui
                .send(UiRequest::Notify {
                    text,
                    level: Level::Info,
                })
                .ok();
        },
        interrupt,
    )
    .await?;
    ui.send(UiRequest::Notify {
        text: format!("Signed in to {server}."),
        level: Level::Info,
    })
    .ok();
    let tools = bundle
        .load(true)
        .await
        .map_err(|e| format!("{signed}, but its tools could not be listed: {e}"))?;
    Ok((signed, tools))
}

impl Tool for McpLoginTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string", "description": "The server's name in mcp.json (e.g. atlassian)"}
                },
                "required": ["server"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let out = match serde_json::from_value::<Args>(args) {
                Err(e) => ToolOutput::error(format!("bad arguments: {e}")),
                Ok(a) => match Box::pin(self.run(&a.server, &ctx)).await {
                    Ok((text, tools)) => {
                        ToolOutput::text(text).with_details(json!({"server": a.server, "tools": tools}))
                    }
                    Err(text) => ToolOutput::error(text),
                },
            };
            Ok(ToolOutcome::Done(out))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_mcp::config::McpConfig;
    use tokio::sync::mpsc::unbounded_channel;

    /// A tool over `mcp.json` `servers` in a temp agent dir, and the UI end it asks on.
    fn tool(
        servers: &Value,
    ) -> (
        McpLoginTool,
        tokio::sync::mpsc::UnboundedReceiver<UiRequest>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().expect("agent dir");
        let text = json!({"mcpServers": servers}).to_string();
        std::fs::write(dir.path().join("mcp.json"), &text).expect("mcp.json");
        let config = McpConfig::parse(&text).expect("config");
        let bundles = spidair_mcp::bundle::bundles(&config, &dir.path().join("cache"), &dir.path().join("auth"));
        let (ui, rx) = unbounded_channel();
        let tool = McpLoginTool::new(dir.path().to_path_buf(), bundles, ui, Arc::new(OnceLock::new()));
        (tool, rx, dir)
    }

    /// A tool of a server, by name.
    struct Remote(&'static str);

    impl Tool for Remote {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: self.0.into(),
                ..ToolDef::default()
            }
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text(""))) })
        }
    }

    /// The usual sign-in is for a server whose tools are known and answered "login required": it said that they are loaded, and
    /// loaded none. A server named as a built-in bundle loaded that bundle.
    #[test]
    fn a_sign_in_loads_the_servers_tools_whether_they_are_known_or_not() {
        let remote = |name| Arc::new(Remote(name)) as Arc<dyn Tool>;
        let known = Bundle::new("mcp", &[], vec![remote("mcp__web__one"), remote("mcp__web__two")]);
        let web = Bundle::new("web", &[], vec![remote("web_search")]);
        let registry = Registry::new(Vec::new(), vec![known, web], None);
        registry.restore(&["mcp__web__one"]);
        let names = ["mcp__web__one", "mcp__web__two", "mcp__web__new"];
        let (loaded, left_out) = load_tools(&registry, "web", names.map(remote).to_vec());
        assert_eq!((loaded.as_slice(), left_out.len()), (&names.map(str::to_owned)[..], 0));
        assert_eq!(registry.loaded_tools(), names);

        // The second and third sign-in of the session: the server lists one tool more each time.
        for more in ["mcp__web__second", "mcp__web__third"] {
            let (loaded, left_out) = load_tools(&registry, "web", vec![remote("mcp__web__one"), remote(more)]);
            assert_eq!(
                (loaded, left_out.len()),
                (vec!["mcp__web__one".to_owned(), more.to_owned()], 0)
            );
            assert!(
                registry.loaded_tools().contains(&more.to_owned()),
                "{more} can be called"
            );
        }
    }

    /// The answer named every tool of the server as loaded, also one that the registry had dropped.
    #[test]
    fn a_tool_whose_name_is_taken_is_not_called_loaded() {
        let remote = |name| Arc::new(Remote(name)) as Arc<dyn Tool>;
        let registry = Registry::new(vec![remote("read")], Vec::new(), None);
        let (loaded, left_out) = load_tools(&registry, "web", vec![remote("read"), remote("mcp__web__one")]);
        assert_eq!(
            (loaded, left_out),
            (vec!["mcp__web__one".to_owned()], vec!["read".to_owned()])
        );
    }

    /// The context of a call in the tests: no cancel, no queued message, updates nobody reads.
    fn ctx() -> ToolContext {
        ToolContext {
            cwd: PathBuf::from("."),
            cancel: spidair_types::CancelToken::new(),
            updates: spidair_types::ToolUpdates::default(),
        }
    }

    fn servers() -> Value {
        json!({
            "atlassian": {"url": "http://127.0.0.1:9/mcp"},
            "fs": {"command": "fs-server"}
        })
    }

    #[tokio::test]
    async fn an_unknown_server_names_the_ones_that_can_sign_in() {
        let (tool, _ui, _dir) = tool(&servers());
        let err = tool.run("jira", &ctx()).await.expect_err("unknown");
        assert_eq!(
            err,
            "no MCP server named jira in mcp.json; the ones that can sign in: atlassian"
        );
    }

    #[tokio::test]
    async fn a_stdio_server_has_no_sign_in() {
        let (tool, _ui, _dir) = tool(&servers());
        let err = tool.run("fs", &ctx()).await.expect_err("stdio");
        assert!(err.contains("local (stdio)"), "{err}");
    }

    /// Answers the first UI request, which must be the confirm, with `yes`; gives its title.
    async fn answer_confirm(mut ui: tokio::sync::mpsc::UnboundedReceiver<UiRequest>, yes: bool) -> String {
        let Some(UiRequest::Confirm { title, reply, .. }) = ui.recv().await else {
            panic!("a confirm first");
        };
        reply.send(yes).ok();
        title
    }

    #[tokio::test]
    async fn the_user_is_asked_first_and_a_no_signs_in_to_nothing() {
        // A sign-in would ask this server for its OAuth metadata first.
        let server = wiremock::MockServer::start().await;
        let (tool, ui, _dir) = tool(&json!({"atlassian": {"url": format!("{}/mcp", server.uri())}}));
        let answer = tokio::spawn(answer_confirm(ui, false));
        let err = tool.run("atlassian", &ctx()).await.expect_err("declined");
        let title = answer.await.expect("ui task");
        assert_eq!(title, "Sign in to MCP server atlassian?");
        assert!(err.contains("declined"), "{err}");
        let requests = server.received_requests().await.expect("recorded");
        assert!(requests.is_empty(), "nothing is signed in to: {requests:?}");
    }

    #[tokio::test]
    async fn a_closed_ui_counts_as_no() {
        let (tool, ui, _dir) = tool(&servers());
        drop(ui);
        let err = tool.run("atlassian", &ctx()).await.expect_err("no UI");
        assert!(err.contains("declined"), "{err}");
    }
}
