//! `mcp.json` reader: the server list and its transports.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use spidair_types::settings_file::{self, FileKind};

use crate::McpError;
use crate::auth::shown;

/// The servers of one `mcp.json` file, by name.
#[derive(Clone, PartialEq, Default)]
pub struct McpConfig {
    /// Servers keyed by the name used in tool names (`mcp__<name>__<tool>`).
    pub servers: BTreeMap<String, ServerSpec>,
    /// The servers whose entry says `"disabled": true`: they are listed, but no server starts and no tool is offered.
    pub disabled: BTreeSet<String>,
    /// Entries that could not be read or understood, one message each (server name and reason; never a value). The
    /// other servers are kept.
    pub problems: Vec<String>,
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
        f.debug_struct("McpConfig")
            .field("servers", &self.servers)
            .field("disabled", &self.disabled)
            .field("problems", &self.problems)
            .finish()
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
                .field("url", &shown(url))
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
    #[serde(default)]
    disabled: bool,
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

/// Adds one entry to `config`, or keeps the reason it could not be read in `problems` (the other entries stay).
fn add_entry(config: &mut McpConfig, name: String, value: Value) {
    let raw: RawEntry = match serde_json::from_value(value) {
        Ok(raw) => raw,
        Err(e) => {
            config.problems.push(entry_error(&name, &e).to_string());
            return;
        }
    };
    let disabled = raw.disabled;
    match ServerSpec::try_from(raw) {
        Ok(spec) => {
            if disabled {
                config.disabled.insert(name.clone());
            }
            config.servers.insert(name, spec);
        }
        Err(m) => config.problems.push(format!("server {name}: {m}")),
    }
}

impl McpConfig {
    /// Parses the text of an `mcp.json` file.
    pub fn parse(text: &str) -> Result<Self, McpError> {
        let text = text.trim_start_matches('\u{feff}');
        let file: RawFile = serde_json::from_str(text).map_err(|e| McpError::Config(format!("invalid JSON: {e}")))?;
        let Some(servers) = file.servers else {
            return Ok(Self::default());
        };
        let Value::Object(entries) = servers else {
            return Err(McpError::Config("mcpServers must be an object".into()));
        };
        let mut config = Self::default();
        for (name, value) in entries {
            add_entry(&mut config, name, value);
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

/// Sets or clears the `"disabled": true` flag of server `name` in the server file at `path` as it is now. Everything else is
/// kept; clearing removes the flag.
pub fn set_disabled(path: &Path, name: &str, disabled: bool) -> Result<(), McpError> {
    settings_file::change_object(path, FileKind::Settings, |root| {
        let entry = root
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .and_then(|servers| servers.get_mut(name))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| McpError::Config(format!("no server named {name} in {}", path.display())))?;
        if disabled {
            entry.insert("disabled".into(), Value::Bool(true));
        } else {
            entry.remove("disabled");
        }
        Ok(())
    })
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
    fn both_or_neither_is_reported_with_server_name() {
        let both = McpConfig::parse(r#"{"mcpServers": {"bad": {"command": "a", "url": "b"}}}"#).expect("parses");
        assert!(both.servers.is_empty());
        assert!(
            both.problems
                .iter()
                .any(|p| p.contains("bad") && p.contains("not both")),
            "{:?}",
            both.problems
        );
        let neither = McpConfig::parse(r#"{"mcpServers": {"empty": {}}}"#).expect("parses");
        assert!(neither.servers.is_empty());
        assert!(
            neither.problems.iter().any(|p| p.contains("empty")),
            "{:?}",
            neither.problems
        );
    }

    #[test]
    fn type_mismatch_is_reported_without_value() {
        let cfg =
            McpConfig::parse(r#"{"mcpServers": {"s": {"command": "a", "env": {"TOKEN": 12345}}}}"#).expect("parses");
        assert!(cfg.servers.is_empty());
        let err = cfg.problems.join("; ");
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
    fn set_disabled_round_trips_and_keeps_other_servers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers": {"fs": {"command": "x", "env": {"T": "v"}}, "web": {"url": "https://h/mcp"}}}"#,
        )
        .expect("write");
        super::set_disabled(&path, "fs", true).expect("disable");
        let cfg = McpConfig::load(&path).expect("loads");
        assert!(cfg.disabled.contains("fs") && !cfg.disabled.contains("web"));
        assert_eq!(cfg.servers.len(), 2, "no server is lost");
        super::set_disabled(&path, "fs", false).expect("enable");
        let cfg = McpConfig::load(&path).expect("loads");
        assert!(cfg.disabled.is_empty());
        assert!(!std::fs::read_to_string(&path).expect("read").contains("disabled"));
    }

    #[test]
    fn set_disabled_keeps_a_byte_order_mark_and_crlf_line_ends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            "\u{feff}{\r\n  \"mcpServers\": {\"fs\": {\"command\": \"x\"}}\r\n}\r\n",
        )
        .expect("write");
        super::set_disabled(&path, "fs", true).expect("disable");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with('\u{feff}'), "the BOM stays");
        assert!(
            !text.replace("\r\n", "").contains('\n'),
            "every line end stays CRLF: {text:?}"
        );
        assert_eq!(McpConfig::load(&path).expect("loads").disabled.len(), 1);
    }

    #[test]
    fn set_disabled_leaves_no_temp_file_beside_mcp_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers": {"fs": {"command": "x"}}}"#).expect("write");
        super::set_disabled(&path, "fs", true).expect("disable");
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        // No temp file and no copy; the lock file of a settings file stays (`FileKind::Settings`).
        assert_eq!(names, ["mcp.json", "mcp.json.wlock"]);
    }

    #[cfg(unix)]
    #[test]
    fn set_disabled_keeps_the_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers": {"fs": {"command": "x", "env": {"TOKEN": "v"}}}}"#,
        )
        .expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        super::set_disabled(&path, "fs", true).expect("disable");
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "the old mode, not the one the temp file is created with");
    }

    #[test]
    fn set_disabled_refuses_a_server_the_file_does_not_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers": {"fs": {"command": "x"}}}"#).expect("write");
        let err = super::set_disabled(&path, "nope", true).unwrap_err().to_string();
        assert!(err.contains("no server named nope"), "{err}");
    }

    #[test]
    fn load_reads_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, r#"{"mcpServers": {"fs": {"command": "x"}}}"#).expect("write");
        let cfg = McpConfig::load(&path).expect("loads");
        assert_eq!(cfg.servers.len(), 1);
    }

    /// The type and the entry contradict each other: guessing would start a command the user meant as a URL, or the reverse.
    #[test]
    fn a_type_that_contradicts_the_entry_is_refused() {
        let problems = |entry: &str| {
            let text = format!(r#"{{"mcpServers": {{"s": {entry}}}}}"#);
            let cfg = McpConfig::parse(&text).expect("parses");
            assert!(cfg.servers.is_empty(), "{entry} is not a server");
            cfg.problems.join("; ")
        };
        let http = problems(r#"{"type": "http", "command": "npx"}"#);
        assert!(
            http.ends_with("server s: type is http but the entry has command, not url"),
            "{http}"
        );
        let stdio = problems(r#"{"type": "stdio", "url": "https://h/mcp"}"#);
        assert!(
            stdio.ends_with("server s: type is stdio but the entry has url, not command"),
            "{stdio}"
        );
    }

    #[test]
    fn a_config_that_cannot_be_read_is_an_error_and_not_an_empty_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mcp.json");
        std::fs::create_dir(&path).expect("mkdir");
        let err = McpConfig::load(&path).unwrap_err().to_string();
        assert!(err.contains("mcp.json"), "{err}");
    }

    #[test]
    fn one_bad_entry_is_reported_and_the_good_servers_are_kept() {
        let cfg = McpConfig::parse(
            r#"{"mcpServers": {
                "good": {"command": "npx"},
                "number-env": {"command": "x", "env": {"PORT": 8080}},
                "bad-type": {"type": "carrier-pigeon", "command": "x"},
                "off-and-bad": {"command": "x", "env": {"PORT": 8080}, "disabled": true}
            }}"#,
        )
        .expect("the file is valid JSON");
        assert_eq!(cfg.servers.keys().map(String::as_str).collect::<Vec<_>>(), ["good"]);
        assert_eq!(cfg.problems.len(), 3, "{:?}", cfg.problems);
        for name in ["number-env", "bad-type", "off-and-bad"] {
            assert!(
                cfg.problems.iter().any(|problem| problem.contains(name)),
                "{name}: {:?}",
                cfg.problems
            );
        }
        for problem in &cfg.problems {
            assert!(!problem.contains("8080"), "a value is never echoed: {problem}");
        }
        assert!(cfg.disabled.is_empty(), "a bad entry is not kept anywhere");
    }
}
