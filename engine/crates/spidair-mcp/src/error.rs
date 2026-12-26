//! Errors of the MCP client.

/// Errors of the MCP client.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// The `mcp.json` file is unreadable or invalid.
    #[error("mcp config: {0}")]
    Config(String),
    /// A server could not be started or reached.
    #[error("mcp server {server}: {message}")]
    Connect {
        /// Name of the server in `mcp.json`.
        server: String,
        /// What went wrong.
        message: String,
    },
    /// A server answered with something the protocol does not allow.
    #[error("mcp server {server}: {message}")]
    Protocol {
        /// Name of the server in `mcp.json`.
        server: String,
        /// What went wrong.
        message: String,
    },
    /// A remote tool call failed.
    #[error("mcp tool {tool}: {message}")]
    Call {
        /// Tool name as shown to the model (`mcp__<server>__<tool>`).
        tool: String,
        /// What went wrong.
        message: String,
    },
    /// The tool-list cache cannot be written.
    #[error("mcp cache {path}: {message}")]
    Cache {
        /// The cache file.
        path: String,
        /// What went wrong.
        message: String,
    },
    /// The call was cancelled before it finished.
    #[error("mcp call cancelled")]
    Cancelled,
    /// The server is disabled (its `mcp.json` entry says so, or `/mcp` turned it off for this session).
    #[error("mcp server {server} is disabled: ask the user to turn it on in /mcp")]
    Disabled {
        /// Name of the server in `mcp.json`.
        server: String,
    },
    /// Login or the token file failed. Text names files and states, never token or code values.
    #[error("mcp auth: {0}")]
    Auth(String),
}

impl From<spidair_types::settings_file::ChangeError> for McpError {
    fn from(e: spidair_types::settings_file::ChangeError) -> Self {
        Self::Config(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::McpError;

    #[test]
    fn display_strings() {
        assert_eq!(McpError::Config("bad json".into()).to_string(), "mcp config: bad json");
        let connect = McpError::Connect {
            server: "fs".into(),
            message: "spawn failed".into(),
        };
        assert_eq!(connect.to_string(), "mcp server fs: spawn failed");
        let protocol = McpError::Protocol {
            server: "fs".into(),
            message: "no id".into(),
        };
        assert_eq!(protocol.to_string(), "mcp server fs: no id");
        let call = McpError::Call {
            tool: "mcp__fs__read".into(),
            message: "denied".into(),
        };
        assert_eq!(call.to_string(), "mcp tool mcp__fs__read: denied");
        assert_eq!(McpError::Cancelled.to_string(), "mcp call cancelled");
        let disabled = McpError::Disabled { server: "fs".into() };
        assert_eq!(
            disabled.to_string(),
            "mcp server fs is disabled: ask the user to turn it on in /mcp"
        );
    }
}
