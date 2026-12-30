//! The MCP tools of this process, chosen by its environment (client in `spidair-mcp`).
//!
//! A main session owns the servers listed in the agent dir's `mcp.json`. Each is a dormant bundle with a tool-list
//! cache in `mcp-cache/`: no server starts for a bundle whose cache is fresh, its tools are registered from the cache,
//! and a server starts when its cache is missing or stale and when one of its tools is called. HTTP servers with a
//! stored OAuth token read it from `mcp-auth/`. A subagent child never starts a server: its parent binds a broker for
//! it (see `subagents.rs`) and passes the socket in `SPIDAIR_MCP_BROKER`, and the child's MCP tools are that broker's.
//! A subagent child without a broker has no MCP tools. Each server or tool that fails is a startup notice (see
//! `spidair_types::startup_notice`) and the run goes on without it. Messages name servers and tools only; they never hold values.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use spidair_mcp::auth::AUTH_DIR;
use spidair_mcp::broker_client::broker_tools;
use spidair_mcp::bundle::{McpBundle, bundles};
use spidair_mcp::config::McpConfig;
use spidair_subagents::settings::{DEPTH_ENV, MCP_BROKER_ENV};
use spidair_types::Tool;
use spidair_types::startup_steps::waiting;

use crate::config::Env;

/// The file in the agent dir that lists the MCP servers.
pub const MCP_FILE: &str = "mcp.json";

/// The directory in the agent dir that holds one tool-list cache file per server.
pub const MCP_CACHE_DIR: &str = "mcp-cache";

/// Where a process gets its MCP servers.
#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// The servers the parent's broker allows this child, at this socket.
    Broker(PathBuf),
    /// No servers: a subagent child that its parent gave no broker.
    NoServers,
    /// The servers of this process's own `mcp.json`.
    OwnServers,
}

/// The route of a process with `broker` (the `SPIDAIR_MCP_BROKER` value, empty counts as unset) and `subagent` (the
/// process was started as a subagent child, which the depth variable marks). A broker wins; a subagent child without
/// one has none; anything else owns its servers.
pub fn route(broker: Option<&str>, subagent: bool) -> Route {
    match (broker.filter(|s| !s.is_empty()), subagent) {
        (Some(socket), _) => Route::Broker(PathBuf::from(socket)),
        (None, true) => Route::NoServers,
        (None, false) => Route::OwnServers,
    }
}

/// The MCP tools of this process, and the bundles it owns (only an own-servers process owns bundles: they are what
/// its subagents' brokers serve).
pub struct Mcp {
    /// The tools to offer.
    pub tools: Vec<Arc<dyn Tool>>,
    /// The bundles this process owns, shared with the brokers of its children.
    pub bundles: Vec<McpBundle>,
}

impl Mcp {
    /// No tools and no bundles: what a run gets when its profile forces MCP off (headless), without starting a server.
    pub fn none() -> Self {
        Self {
            tools: Vec::new(),
            bundles: Vec::new(),
        }
    }
}

/// The MCP tools and bundles of this process, by its environment. `agent_dir` holds `mcp.json`, its caches and tokens.
pub async fn setup(env: &Env, agent_dir: &Path) -> Mcp {
    match route(env.get(MCP_BROKER_ENV).as_deref(), env.get(DEPTH_ENV).is_some()) {
        Route::Broker(socket) => Mcp {
            tools: from_broker(&socket).await,
            bundles: Vec::new(),
        },
        Route::NoServers => Mcp {
            tools: Vec::new(),
            bundles: Vec::new(),
        },
        Route::OwnServers => {
            let owned = own_bundles(
                &agent_dir.join(MCP_FILE),
                &agent_dir.join(MCP_CACHE_DIR),
                &agent_dir.join(AUTH_DIR),
            );
            Mcp {
                tools: load_all(&owned).await,
                bundles: owned,
            }
        }
    }
}

/// The servers of a main session that shows its screen before they answer: the tools of every server with a fresh cache, by its
/// name, and the servers that have to be asked (see `interactive::mcp_late`).
pub struct Asked {
    /// Every server of `mcp.json`, as [`Mcp::bundles`].
    pub bundles: Vec<McpBundle>,
    /// The tools of the servers with a cache.
    pub known: BTreeMap<String, Vec<Arc<dyn Tool>>>,
    /// The servers without one. A disabled server is not here: it is not started.
    pub late: Vec<McpBundle>,
}

/// The [`Asked`] of this process, without starting a server. `None` for a subagent child, whose tools are its parent's.
pub fn setup_late(env: &Env, agent_dir: &Path) -> Option<Asked> {
    if route(env.get(MCP_BROKER_ENV).as_deref(), env.get(DEPTH_ENV).is_some()) != Route::OwnServers {
        return None;
    }
    let bundles = own_bundles(
        &agent_dir.join(MCP_FILE),
        &agent_dir.join(MCP_CACHE_DIR),
        &agent_dir.join(AUTH_DIR),
    );
    let (mut known, mut late) = (BTreeMap::new(), Vec::new());
    for bundle in bundles.iter().filter(|bundle| bundle.server().enabled()) {
        match bundle.cached() {
            Some(tools) => {
                known.insert(bundle.name().to_owned(), tools);
            }
            None => late.push(bundle.clone()),
        }
    }
    Some(Asked { bundles, known, late })
}

/// The tools the broker at `socket` allows this child. A broker that cannot be reached gives none, with a startup notice.
async fn from_broker(socket: &Path) -> Vec<Arc<dyn Tool>> {
    let _step = waiting("the MCP tools of the session that started this one");
    match broker_tools(socket).await {
        Ok(tools) => tools,
        Err(e) => {
            spidair_types::startup_notice(&e.to_string());
            Vec::new()
        }
    }
}

/// One bundle per server of the `mcp.json` at `path`. A file that cannot be read gives none, with a startup notice.
pub fn own_bundles(path: &Path, cache_dir: &Path, auth_dir: &Path) -> Vec<McpBundle> {
    match McpConfig::load(path) {
        Ok(config) => {
            for problem in &config.problems {
                spidair_types::startup_notice(problem);
            }
            bundles(&config, cache_dir, auth_dir)
        }
        Err(e) => {
            spidair_types::startup_notice(&e.to_string());
            Vec::new()
        }
    }
}

/// The tools of the bundles, loaded with `refresh = false`, so a server starts only when its cache is missing or
/// stale. The bundles load concurrently; a bundle that fails is a startup notice. A disabled server is skipped: it
/// starts nothing and offers no tool.
pub async fn load_all(list: &[McpBundle]) -> Vec<Arc<dyn Tool>> {
    // A stale cache costs one server start per bundle, so they start together.
    let tasks: Vec<_> = list
        .iter()
        .filter(|bundle| bundle.server().enabled())
        .cloned()
        .map(|bundle| {
            tokio::spawn(async move {
                let step = waiting(format!("the MCP server {} (its list of tools)", bundle.name()));
                let loaded = bundle.load(false).await;
                drop(step);
                (bundle.name().to_owned(), loaded)
            })
        })
        .collect();
    let mut tools = Vec::new();
    for task in tasks {
        match task.await {
            Ok((_, Ok(mut more))) => tools.append(&mut more),
            Ok((_, Err(e))) => spidair_types::startup_notice(&e.to_string()),
            Err(_) => spidair_types::startup_notice("mcp server load task failed"),
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use spidair_mcp::auth::AUTH_DIR;
    use spidair_mcp::bundle::McpBundle;
    use spidair_subagents::settings::{DEPTH_ENV, MCP_BROKER_ENV};

    use super::{MCP_CACHE_DIR, MCP_FILE, Route, route, setup};
    use crate::config::Env;

    /// The fake stdio server of `spidair-mcp`, in the target dir above this test binary. Built by
    /// `cargo build -p spidair-mcp --bin spidair-mcp-fake-server`; `None` when it is not built.
    fn fake_server() -> Option<PathBuf> {
        let name = format!("spidair-mcp-fake-server{}", std::env::consts::EXE_SUFFIX);
        let exe = std::env::current_exe().ok()?;
        exe.ancestors().map(|dir| dir.join(&name)).find(|path| path.is_file())
    }

    /// A `mcp.json` in `dir` with one server that does not exist: it is never started by the routing tests.
    fn write_mcp_json(dir: &std::path::Path, command: &str) {
        let text = serde_json::json!({"mcpServers": {"fake": {"command": command}}});
        std::fs::write(dir.join(MCP_FILE), text.to_string()).expect("write");
    }

    #[test]
    fn a_broker_wins_over_everything() {
        assert_eq!(route(Some("/s/x.sock"), false), Route::Broker("/s/x.sock".into()));
        assert_eq!(route(Some("/s/x.sock"), true), Route::Broker("/s/x.sock".into()));
    }

    #[test]
    fn an_empty_broker_variable_is_no_broker() {
        assert_eq!(route(Some(""), false), Route::OwnServers);
        assert_eq!(route(Some(""), true), Route::NoServers);
        assert_eq!(route(None, false), Route::OwnServers, "main session: its own mcp.json");
        assert_eq!(
            route(None, true),
            Route::NoServers,
            "subagent child without a broker: none"
        );
    }

    #[tokio::test]
    async fn subagent_child_without_broker_gets_no_mcp_tools_and_starts_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mcp_json(dir.path(), "/nonexistent/never-run");
        let env = Env::fixed([(DEPTH_ENV, "1")]);
        let mcp = setup(&env, dir.path()).await;
        assert!(mcp.tools.is_empty() && mcp.bundles.is_empty());
        assert!(!dir.path().join(MCP_CACHE_DIR).exists(), "no bundle was loaded");
    }

    #[tokio::test]
    async fn main_session_owns_the_mcp_json_bundles() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mcp_json(dir.path(), "/nonexistent/never-run");
        let mcp = setup(&Env::fixed::<&str, &str>([]), dir.path()).await;
        let names: Vec<&str> = mcp.bundles.iter().map(McpBundle::name).collect();
        assert_eq!(names, ["fake"], "its bundles are the ones its children's brokers share");
    }

    #[tokio::test]
    async fn broker_variable_gives_the_broker_tools_and_no_own_servers() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mcp_json(dir.path(), "/nonexistent/never-run");
        let socket = dir.path().join("none.sock");
        let env = Env::fixed([
            (MCP_BROKER_ENV, socket.display().to_string()),
            (DEPTH_ENV, "1".to_owned()),
        ]);
        let mcp = setup(&env, dir.path()).await;
        assert!(mcp.tools.is_empty(), "no broker is listening there: no tools");
        assert!(mcp.bundles.is_empty(), "a child owns no servers");

        #[cfg(unix)]
        {
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let broker = tokio::spawn(list_one_tool(listener));
            let mcp = setup(&env, dir.path()).await;
            let names: Vec<String> = mcp.tools.iter().map(|t| t.definition().name).collect();
            assert_eq!(names, ["mcp__srv__echo"], "the tools the broker lists");
            assert!(mcp.bundles.is_empty(), "a child owns no servers");
            broker.await.expect("broker task");
        }
    }

    /// A broker that answers one `list` request with the tool `echo` of the server `srv`.
    #[cfg(unix)]
    async fn list_one_tool(listener: tokio::net::UnixListener) {
        use spidair_mcp::broker_proto::{Reply, Request, WireTool, reply_line};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (stream, _) = listener.accept().await.expect("accept");
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.expect("read");
        let request: Request = serde_json::from_str(&line).expect("a request");
        assert_eq!(request.op, "list");
        let tool = WireTool {
            server: "srv".into(),
            name: "echo".into(),
            description: String::new(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        let reply = reply_line(&Reply::tools(request.id.expect("an id"), vec![tool]));
        stream.get_mut().write_all(reply.as_bytes()).await.expect("write");
    }

    #[tokio::test]
    async fn mcp_json_with_fake_server_yields_echo() {
        let Some(server) = fake_server() else {
            eprintln!(
                "skipped: build spidair-mcp-fake-server first (cargo build -p spidair-mcp --bin spidair-mcp-fake-server)"
            );
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        write_mcp_json(dir.path(), &server.display().to_string());
        let names: Vec<String> = setup(&Env::fixed::<&str, &str>([]), dir.path())
            .await
            .tools
            .iter()
            .map(|t| t.definition().name)
            .collect();
        assert!(names.contains(&"mcp__fake__echo".to_owned()), "{names:?}");
    }

    /// The cache an earlier process left for the server of [`write_mcp_json`]: its fingerprint is the SHA-256 the file format
    /// fixes for that entry. The server does not exist, so its tool can only come from the cache.
    #[tokio::test]
    async fn a_server_with_a_fresh_cache_offers_its_tools_without_being_started() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_mcp_json(dir.path(), "/nonexistent/never-run");
        let cache = dir.path().join(MCP_CACHE_DIR);
        std::fs::create_dir(&cache).expect("cache dir");
        let listed = serde_json::json!({
            "fingerprint": "3aac20b77773acda97af416d4abdc9af45e49e218166b472ea4f6c7f0c2ea6a1",
            "tools": [{"name": "echo", "description": "Echo.", "input_schema": {"type": "object"}}],
        });
        std::fs::write(cache.join("fake.json"), listed.to_string()).expect("cache");
        let mcp = setup(&Env::fixed::<&str, &str>([]), dir.path()).await;
        let names: Vec<String> = mcp.tools.iter().map(|t| t.definition().name).collect();
        assert_eq!(names, ["mcp__fake__echo"]);
    }

    #[tokio::test]
    async fn missing_mcp_json_yields_no_tools() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mcp = setup(&Env::fixed::<&str, &str>([]), dir.path()).await;
        assert!(mcp.tools.is_empty() && mcp.bundles.is_empty());
        assert!(
            !dir.path().join(MCP_CACHE_DIR).exists(),
            "no cache is written without servers"
        );
        assert!(!dir.path().join(AUTH_DIR).exists());
    }

    #[test]
    fn one_bad_entry_keeps_the_other_servers_and_is_a_notice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let text = serde_json::json!({"mcpServers": {
            "good": {"command": "/nonexistent/never-run"},
            "bad": {"command": "x", "env": {"PORT": 8080}}
        }});
        std::fs::write(dir.path().join(MCP_FILE), text.to_string()).expect("write");
        let bundles = super::own_bundles(
            &dir.path().join(MCP_FILE),
            &dir.path().join(MCP_CACHE_DIR),
            &dir.path().join(AUTH_DIR),
        );
        let names: Vec<&str> = bundles.iter().map(McpBundle::name).collect();
        assert_eq!(names, ["good"], "the good server is kept");
        let notices = spidair_types::take_startup_notices();
        assert!(
            notices.iter().any(|n| n.contains("server bad:")),
            "the bad entry is a notice: {notices:?}"
        );
    }
}
