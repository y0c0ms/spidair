//! The tool-list cache of one server: `<cache dir>/<server>.json` holds the tools as last listed, plus the fingerprint
//! of the spec they were listed from. A file whose fingerprint differs from the current spec is stale.
//!
//! The file never holds secret values. The fingerprint is a SHA-256 over the whole spec (env and header values
//! included), so a changed secret makes the cache stale without being written anywhere.

use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::McpError;
use crate::client::RemoteTool;
use crate::config::ServerSpec;

/// Bumped when the fingerprint or the file layout changes, so old files read as stale.
const FORMAT: &[u8] = b"spidair-mcp tool cache v1\n";

/// The contents of one cache file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CacheFile {
    /// [`fingerprint`] of the spec the tools were listed from.
    pub fingerprint: String,
    /// The tools as `tools/list` returned them.
    pub tools: Vec<CachedTool>,
}

/// One tool in a cache file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CachedTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl From<&RemoteTool> for CachedTool {
    fn from(tool: &RemoteTool) -> Self {
        Self {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
        }
    }
}

impl From<CachedTool> for RemoteTool {
    fn from(tool: CachedTool) -> Self {
        Self {
            name: tool.name,
            description: tool.description,
            input_schema: tool.input_schema,
        }
    }
}

/// SHA-256 (hex) of the canonical JSON of `spec`. Keys are sorted (maps are `BTreeMap`s) and the transport kind is part
/// of the input, so an edited command, argument, env value, URL or header changes the result. SHA-256 is fixed by
/// its standard, so the value is the same in every build and on every platform.
pub(crate) fn fingerprint(spec: &ServerSpec) -> String {
    let canonical = match spec {
        ServerSpec::Stdio { command, args, env } => json!({"stdio": {"command": command, "args": args, "env": env}}),
        ServerSpec::Http { url, headers } => json!({"http": {"url": url, "headers": headers}}),
    };
    let mut hasher = Sha256::new();
    hasher.update(FORMAT);
    hasher.update(canonical.to_string().as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The tools in the cache at `path`, when the file exists, parses and matches `fingerprint`. Anything else (missing,
/// unreadable, corrupt, stale) gives `None`, which the caller treats as no cache.
pub(crate) fn read_fresh(path: &Path, fingerprint: &str) -> Option<Vec<CachedTool>> {
    let text = std::fs::read_to_string(path).ok()?;
    let file: CacheFile = serde_json::from_str(&text).ok()?;
    (file.fingerprint == fingerprint).then_some(file.tools)
}

/// Writes the cache atomically: a temp file in the same directory, renamed over `path`. A reader sees the old file or
/// the new one, never a partial one.
pub(crate) fn write(path: &Path, file: &CacheFile) -> Result<(), McpError> {
    let fail = |message: String| McpError::Cache {
        path: path.display().to_string(),
        message,
    };
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| fail(e.to_string()))?;
    let bytes = serde_json::to_vec_pretty(file).map_err(|e| fail(e.to_string()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| fail(e.to_string()))?;
    tmp.write_all(&bytes).map_err(|e| fail(e.to_string()))?;
    tmp.as_file().sync_all().map_err(|e| fail(e.to_string()))?;
    tmp.persist(path).map_err(|e| fail(e.error.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{CacheFile, CachedTool, fingerprint, read_fresh, write};
    use crate::config::ServerSpec;

    fn stdio(env: &[(&str, &str)]) -> ServerSpec {
        ServerSpec::Stdio {
            command: "srv".into(),
            args: vec!["--x".into()],
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    fn one_tool() -> Vec<CachedTool> {
        vec![CachedTool {
            name: "echo".into(),
            description: "Echo".into(),
            input_schema: json!({"type": "object"}),
        }]
    }

    #[test]
    fn fingerprint_is_stable_hex_sha256() {
        let a = fingerprint(&stdio(&[("K", "v")]));
        assert_eq!(a, fingerprint(&stdio(&[("K", "v")])));
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    #[test]
    fn fingerprint_changes_with_any_part_of_the_spec() {
        let base = fingerprint(&stdio(&[("K", "v")]));
        assert_ne!(base, fingerprint(&stdio(&[("K", "w")])));
        assert_ne!(base, fingerprint(&stdio(&[])));
        let other_args = ServerSpec::Stdio {
            command: "srv".into(),
            args: vec![],
            env: BTreeMap::from([("K".to_owned(), "v".to_owned())]),
        };
        assert_ne!(base, fingerprint(&other_args));
        let http = ServerSpec::Http {
            url: "srv".into(),
            headers: BTreeMap::new(),
        };
        assert_ne!(base, fingerprint(&http));
    }

    #[test]
    fn fingerprint_of_a_header_changes_with_the_value_but_is_not_the_value() {
        let spec = |v: &str| ServerSpec::Http {
            url: "https://h/mcp".into(),
            headers: BTreeMap::from([("X-Key".to_owned(), v.to_owned())]),
        };
        let fp = fingerprint(&spec("QZX-SECRET-HDR"));
        assert_ne!(fp, fingerprint(&spec("other")));
        assert!(!fp.contains("QZX"));
    }

    #[test]
    fn write_then_read_round_trips_and_stale_or_corrupt_reads_as_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cache").join("fs.json");
        let file = CacheFile {
            fingerprint: "abc".into(),
            tools: one_tool(),
        };
        write(&path, &file).expect("written");
        assert_eq!(read_fresh(&path, "abc"), Some(one_tool()));
        assert_eq!(read_fresh(&path, "other"), None, "stale");
        std::fs::write(&path, "{not json").expect("corrupt");
        assert_eq!(read_fresh(&path, "abc"), None, "corrupt");
        assert_eq!(read_fresh(&dir.path().join("none.json"), "abc"), None, "missing");
    }

    #[test]
    fn cache_file_has_only_fingerprint_and_tools() {
        let file = CacheFile {
            fingerprint: "abc".into(),
            tools: one_tool(),
        };
        let value = serde_json::to_value(&file).expect("serializes");
        let keys: Vec<&str> = value.as_object().expect("object").keys().map(String::as_str).collect();
        assert_eq!(keys, ["fingerprint", "tools"]);
    }
}
