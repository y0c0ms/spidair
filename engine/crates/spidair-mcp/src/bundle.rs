//! Dormant bundles: one per configured server, built without I/O. A bundle's tool definitions come from its cache file
//! (no server is started to read them); its tools start the server on their first call; [`McpBundle::load`] lists the
//! tools through the server only when there is no fresh cache or a refresh is asked.
//!
//! Who calls what is the caller's business: the agent-core registry shows [`McpBundle::definitions`] to the model and
//! calls [`McpBundle::load`] when the bundle is enabled. Nothing in this module starts a process on its own.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use spidair_types::{Tool, ToolDef};

use crate::McpError;
use crate::cache::{CacheFile, CachedTool, fingerprint, read_fresh, write};
use crate::client::{McpServer, RemoteTool};
use crate::config::McpConfig;
use crate::tool::{McpTool, tool_name, valid_tool_name};

/// The tools of one configured server, as a dormant unit. Clones share the server connection.
#[derive(Clone)]
pub struct McpBundle {
    name: String,
    server: Arc<McpServer>,
    fingerprint: String,
    /// The cache file; `None` when the server name breaks the tool name rule (such a server is never started).
    cache: Option<PathBuf>,
}

/// One bundle per server of `config`, in name order, with caches under `cache_dir` and OAuth token files under
/// `auth_dir` (see [`crate::auth`]). No I/O: the directories are not created and no server is started.
pub fn bundles(config: &McpConfig, cache_dir: &Path, auth_dir: &Path) -> Vec<McpBundle> {
    config
        .servers
        .iter()
        .map(|(name, spec)| McpBundle {
            name: name.clone(),
            server: Arc::new(
                McpServer::new(name.clone(), spec.clone())
                    .with_auth_dir(auth_dir.to_owned())
                    .with_enabled(!config.disabled.contains(name)),
            ),
            fingerprint: fingerprint(spec),
            cache: valid_tool_name(name).then(|| cache_dir.join(format!("{name}.json"))),
        })
        .collect()
}

impl McpBundle {
    /// The server name in `mcp.json`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The server behind this bundle. Its connection is shared by every clone of the bundle.
    pub fn server(&self) -> &Arc<McpServer> {
        &self.server
    }

    /// The definitions of the tools in the cache, as the model sees them. Reads the cache file only; the server is
    /// not contacted and not started. Empty when there is no fresh cache, and empty while the server is disabled: a
    /// disabled server offers no tool to the model, a broker, or a child.
    pub fn definitions(&self) -> Vec<ToolDef> {
        if !self.server.enabled() {
            return Vec::new();
        }
        let Some(path) = &self.cache else {
            return Vec::new();
        };
        let Some(tools) = read_fresh(path, &self.fingerprint) else {
            return Vec::new();
        };
        tools
            .into_iter()
            .map(|t| ToolDef {
                name: tool_name(&self.name, &t.name),
                description: t.description,
                parameters: t.input_schema,
                ..Default::default()
            })
            .filter(|def| valid_tool_name(&def.name))
            .collect()
    }

    /// The tools of this server from its cache, when that is fresh: no process starts and nothing is waited for.
    pub fn cached(&self) -> Option<Vec<Arc<dyn Tool>>> {
        let tools = read_fresh(self.cache.as_deref()?, &self.fingerprint)?;
        Some(self.tools_of(tools.into_iter().map(RemoteTool::from).collect()))
    }

    /// The tools of this server. With a fresh cache and `refresh` false, they come from the cache and no process
    /// starts. Otherwise the server lists its tools (this starts it), the cache is rewritten, and the tools are
    /// returned. Each tool starts the server on its first call, and all tools of the bundle share one connection.
    /// A tool whose full name breaks the rule is left out.
    pub async fn load(&self, refresh: bool) -> Result<Vec<Arc<dyn Tool>>, McpError> {
        let path = self.cache_path()?;
        match (!refresh).then(|| self.cached()).flatten() {
            Some(tools) => Ok(tools),
            None => Ok(self.tools_of(self.list_and_cache(path).await?)),
        }
    }

    fn tools_of(&self, remote: Vec<RemoteTool>) -> Vec<Arc<dyn Tool>> {
        remote
            .into_iter()
            .filter(|t| valid_tool_name(&tool_name(&self.name, &t.name)))
            .map(|t| Arc::new(McpTool::new(self.server.clone(), t)) as Arc<dyn Tool>)
            .collect()
    }

    /// Lists the tools through the server (this starts it) and rewrites the cache with them.
    async fn list_and_cache(&self, path: &Path) -> Result<Vec<RemoteTool>, McpError> {
        let listed = self.server.list_tools().await?;
        let file = CacheFile {
            fingerprint: self.fingerprint.clone(),
            tools: listed.iter().map(CachedTool::from).collect(),
        };
        if let Err(e) = write(path, &file) {
            // The tools are in hand: a cache that cannot be written only costs the next start another listing.
            spidair_types::log_line(&format!("mcp server {}: the tool cache is not written: {e}", self.name));
        }
        Ok(listed)
    }

    fn cache_path(&self) -> Result<&Path, McpError> {
        self.cache.as_deref().ok_or_else(|| {
            McpError::Config(format!(
                "server {}: name must be 1-64 letters, digits, '_' or '-'; not started",
                self.name
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::bundles;
    use crate::cache::{CacheFile, CachedTool, fingerprint};
    use crate::config::{McpConfig, ServerSpec};

    #[test]
    fn one_bundle_per_server_without_io() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = dir.path().join("mcp-cache");
        let config = McpConfig::parse(
            r#"{"mcpServers": {"b": {"command": "/nonexistent/never-run"}, "a": {"url": "https://h/mcp"}}}"#,
        )
        .expect("parses");
        let list = bundles(&config, &cache, &dir.path().join("mcp-auth"));
        let names: Vec<&str> = list.iter().map(super::McpBundle::name).collect();
        assert_eq!(names, ["a", "b"]);
        assert!(list.iter().all(|b| b.definitions().is_empty()));
        assert!(!cache.exists(), "no cache directory is created");
    }

    #[test]
    fn a_disabled_server_declares_no_definitions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ServerSpec::Stdio {
            command: "/nonexistent/never-run".into(),
            args: vec![],
            env: BTreeMap::new(),
        };
        let cache = dir.path().join("mcp-cache");
        let cached = CacheFile {
            fingerprint: fingerprint(&spec),
            tools: vec![CachedTool {
                name: "echo".into(),
                description: "Echo.".into(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
        };
        crate::cache::write(&cache.join("fake.json"), &cached).expect("cache");
        let on =
            McpConfig::parse(r#"{"mcpServers": {"fake": {"command": "/nonexistent/never-run"}}}"#).expect("parses");
        let off =
            McpConfig::parse(r#"{"mcpServers": {"fake": {"command": "/nonexistent/never-run", "disabled": true}}}"#)
                .expect("parses");
        let auth = dir.path().join("mcp-auth");
        let on_names: Vec<String> = bundles(&on, &cache, &auth)[0]
            .definitions()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(on_names, ["mcp__fake__echo"], "the cache is read when the server is on");
        assert!(
            bundles(&off, &cache, &auth)[0].definitions().is_empty(),
            "a disabled server offers no definition, so no broker or child sees it"
        );
    }

    #[test]
    fn bad_name_has_no_cache_and_no_definitions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = McpConfig {
            disabled: std::collections::BTreeSet::new(),
            problems: Vec::new(),
            servers: BTreeMap::from([(
                "../escape".to_owned(),
                ServerSpec::Stdio {
                    command: "x".into(),
                    args: vec![],
                    env: BTreeMap::new(),
                },
            )]),
        };
        let list = bundles(&config, dir.path(), &dir.path().join("mcp-auth"));
        assert_eq!(list[0].definitions().len(), 0);
        assert!(list[0].cache.is_none());
    }
}
