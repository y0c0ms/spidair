//! `mcp.json` reader: the server list and its transports.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::McpError;

/// The servers of one `mcp.json` file, by name.
#[derive(Clone, PartialEq, Default)]
pub struct McpConfig {
    /// Servers keyed by the name used in tool names (`mcp__<name>__<tool>`).
    pub servers: BTreeMap<String, ServerSpec>,
}

/// How to reach one server.
#[derive(Clone, PartialEq)]
pub enum ServerSpec {
    /// A child process speaking MCP on its stdin and stdout.
    Stdio {
        /// Executable to start.
        command: String,
        /// Arguments, in order.
        args: Vec<String>,
        /// Variables added to the inherited environment.
        env: BTreeMap<String, String>,
    },
    /// A streamable HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Static headers sent with every request (may hold credentials).
        headers: BTreeMap<String, String>,
    },
}

// Debug never prints env or header values (they may hold credentials); a URL shows without its query string.
impl fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpConfig").field("servers", &self.servers).finish()
    }
}

impl fmt::Debug for ServerSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio { command, .. } => f
                .debug_struct("Stdio")
                .field("command", command)
                .field("env", &"<redacted>")
                .finish(),
            Self::Http { url, .. } => f
                .debug_struct("Http")
                .field("url", &url.split(['?', '#']).next().unwrap_or(url))
                .field("headers", &"<redacted>")
                .finish(),
        }
    }
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(rename = "mcpServers", default)]
    servers: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEntry {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

impl TryFrom<RawEntry> for ServerSpec {
    type Error = String;

    fn try_from(raw: RawEntry) -> Result<Self, String> {
        // `kind`: None = untyped (the command or url decides), Some(true) = http-like, Some(false) = stdio.
        let kind = match raw.kind.as_deref() {
            None => None,
            Some("stdio") => Some(false),
            Some("http" | "streamable-http" | "sse") => Some(true),
            Some(other) => return Err(format!("unknown type \"{other}\"")),
        };
        match (raw.command, raw.url) {
            (Some(_), Some(_)) => Err("set either command or url, not both".into()),
            (None, None) => Err("needs command (stdio) or url (http)".into()),
            (Some(command), None) if kind != Some(true) => Ok(Self::Stdio {
                command,
                args: raw.args,
                env: raw.env,
            }),
            (None, Some(url)) if kind != Some(false) => Ok(Self::Http {
                url,
                headers: raw.headers,
            }),
            (Some(_), None) => Err("type is http but the entry has command, not url".into()),
            (None, Some(_)) => Err("type is stdio but the entry has url, not command".into()),
        }
    }
}

/// Describes a bad entry without echoing field values (they may be secrets).
fn entry_error(name: &str, err: &serde_json::Error) -> McpError {
    let text = err.to_string();
    let detail = if text.starts_with("invalid type") || text.starts_with("invalid value") {
        "a field has the wrong type".to_owned()
    } else {
        text
    };
    McpError::Config(format!("server {name}: {detail}"))
}

impl McpConfig {
    /// Parses the text of an `mcp.json` file.
    pub fn parse(text: &str) -> Result<Self, McpError> {
        let file: RawFile = serde_json::from_str(text).map_err(|e| McpError::Config(format!("invalid JSON: {e}")))?;
        let Some(servers) = file.servers else {
            return Ok(Self::default());
        };
        let Value::Object(entries) = servers else {
            return Err(McpError::Config("mcpServers must be an object".into()));
        };
        let mut config = Self::default();
        for (name, value) in entries {
            let raw: RawEntry = serde_json::from_value(value).map_err(|e| entry_error(&name, &e))?;
            let spec = ServerSpec::try_from(raw).map_err(|m| McpError::Config(format!("server {name}: {m}")))?;
            config.servers.insert(name, spec);
        }
        Ok(config)
    }

    /// Reads an `mcp.json` file. A missing file is an empty config.
    pub fn load(path: &Path) -> Result<Self, McpError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(McpError::Config(format!("read {}: {e}", path.display()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{McpConfig, ServerSpec};
    use std::collections::BTreeMap;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn stdio_with_args_and_env() {
        let cfg = McpConfig::parse(
            r#"{"mcpServers": {"fs": {"command": "npx", "args": ["-y", "srv"], "env": {"TOKEN": "x"}, "extra": 1}}}"#,
        )
        .expect("parses");
        assert_eq!(
            cfg.servers["fs"],
            ServerSpec::Stdio {
                command: "npx".into(),
                args: vec!["-y".into(), "srv".into()],
                env: map(&[("TOKEN", "x")]),
            }
        );
    }

    #[test]
    fn http_with_headers_and_sse_type() {
        let cfg = McpConfig::parse(
            r#"{"mcpServers": {
                "web": {"url": "https://h/mcp", "headers": {"X-Key": "k1"}},
                "old": {"type": "sse", "url": "https://h/sse"},
                "new": {"type": "streamable-http", "url": "https://h/s"}
            }}"#,
        )
        .expect("parses");
        assert_eq!(
            cfg.servers["web"],
            ServerSpec::Http {
                url: "https://h/mcp".into(),
                headers: map(&[("X-Key", "k1")]),
            }
        );
        assert!(matches!(cfg.servers["old"], ServerSpec::Http { ref headers, .. } if headers.is_empty()));
        assert!(matches!(cfg.servers["new"], ServerSpec::Http { .. }));
    }

    #[test]
    fn both_or_neither_is_rejected_with_server_name() {
        let both = McpConfig::parse(r#"{"mcpServers": {"bad": {"command": "a", "url": "b"}}}"#).unwrap_err();
        assert!(
            both.to_string().contains("bad") && both.to_string().contains("not both"),
            "{both}"
        );
        let neither = McpConfig::parse(r#"{"mcpServers": {"empty": {}}}"#).unwrap_err();
        assert!(neither.to_string().contains("empty"), "{neither}");
    }

    #[test]
    fn type_mismatch_is_rejected_without_value() {
        let err = McpConfig::parse(r#"{"mcpServers": {"s": {"command": "a", "env": {"TOKEN": 12345}}}}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("server s"), "{err}");
        assert!(!err.contains("12345"), "{err}");
    }

    #[test]
    fn debug_hides_header_and_env_values() {
        let cfg = McpConfig::parse(
            r#"{"mcpServers": {
                "web": {"url": "https://h/mcp?key=QZX-URL-3", "headers": {"X-Key": "QZX-HDR-1"}},
                "fs": {"command": "npx", "env": {"MARKER": "QZX-ENV-2"}}
            }}"#,
        )
        .expect("parses");
        let text = format!("{cfg:?}");
        for secret in ["QZX-HDR-1", "QZX-ENV-2", "QZX-URL-3"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(text.contains("\"web\"") && text.contains("https://h/mcp"), "{text}");
        assert!(text.contains("npx") && text.contains("<redacted>"), "{text}");
    }

    #[test]
    fn bad_json_is_rejected() {
        assert!(McpConfig::parse("{not json").is_err());
    }

    #[test]
    fn missing_file_is_empty_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = McpConfig::load(&dir.path().join("mcp.json")).expect("no error");
        assert_eq!(cfg, McpConfig::default());
    }

    #[test]
    fn load_reads_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers": {"fs": {"command": "x"}}}"#).expect("write");
        let cfg = McpConfig::load(&path).expect("loads");
        assert_eq!(cfg.servers.len(), 1);
    }
}
