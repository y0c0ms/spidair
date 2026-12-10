//! `spidair mcp refresh [<server>]`: lists the tools of one server (or of every server in `mcp.json`) through its
//! bundle with `refresh = true`, which starts the server and rewrites its tool-list cache. Only the server name and its
//! tool count are printed; a server that fails is one line on stderr and the others still refresh.

use std::process::ExitCode;

use spidair::config::AgentDir;
use spidair::mcp_tools::{MCP_CACHE_DIR, MCP_FILE, own_bundles};
use spidair_mcp::auth::AUTH_DIR;
use spidair_mcp::bundle::McpBundle;

/// Refreshes the named server, or all of them, and returns the process exit code.
pub(crate) fn run(server: Option<&str>) -> ExitCode {
    let outcome = tokio::runtime::Runtime::new()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(refresh(server)));
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("spidair: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Refreshes the selected bundles one after the other (so each server starts at most once). Returns whether all of
/// them refreshed.
async fn refresh(server: Option<&str>) -> Result<bool, String> {
    let agent = AgentDir::locate().map_err(|e| e.to_string())?;
    let owned = own_bundles(
        &agent.path().join(MCP_FILE),
        &agent.path().join(MCP_CACHE_DIR),
        &agent.path().join(AUTH_DIR),
    );
    let selected = select(owned, server)?;
    let mut all_ok = true;
    for bundle in &selected {
        match bundle.load(true).await {
            Ok(tools) => println!("{}: {} tools", bundle.name(), tools.len()),
            Err(e) => {
                eprintln!("spidair: {e}");
                all_ok = false;
            }
        }
    }
    Ok(all_ok)
}

/// The bundles to refresh: the one named, or all of them.
fn select(owned: Vec<McpBundle>, server: Option<&str>) -> Result<Vec<McpBundle>, String> {
    let Some(name) = server else {
        return Ok(owned);
    };
    let found: Vec<McpBundle> = owned.into_iter().filter(|b| b.name() == name).collect();
    if found.is_empty() {
        return Err(format!("no server named {name} in {MCP_FILE}"));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use spidair_mcp::bundle::{McpBundle, bundles};
    use spidair_mcp::config::McpConfig;

    use super::select;

    fn owned() -> Vec<McpBundle> {
        let config = McpConfig::parse(r#"{"mcpServers": {"b": {"command": "/x"}, "a": {"url": "https://h/mcp"}}}"#)
            .expect("parses");
        bundles(&config, std::path::Path::new("/c"), std::path::Path::new("/a"))
    }

    #[test]
    fn selects_one_named_server_or_all() {
        let names = |list: Vec<McpBundle>| -> Vec<String> { list.iter().map(|b| b.name().to_owned()).collect() };
        assert_eq!(names(select(owned(), Some("b")).unwrap()), ["b"]);
        assert_eq!(names(select(owned(), None).unwrap()), ["a", "b"]);
        let err = select(owned(), Some("nope")).err().unwrap();
        assert_eq!(err, "no server named nope in mcp.json");
    }
}
