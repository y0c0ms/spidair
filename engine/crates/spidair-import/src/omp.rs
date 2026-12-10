//! omp (oh-my-pi): credentials in `agent.db` (SQLite, opened strictly read-only) plus the `models.yml` providers.
//!
//! omp stores one row per credential in `auth_credentials(provider, credential_type, data, disabled_cause,
//! updated_at, ...)`. `data` is JSON: `{"key": ..}` for an `api_key`; for an `oauth` row `{"refresh", "access",
//! "expires" (ms since epoch), ...}` plus non-secret account fields (`email`, `projectId`, `accountId`, ...).
//! A row that is not JSON (for example sealed with omp's vault key) is skipped, never reported.
//!
//! # Read-only open and WAL
//!
//! The file is opened with `SQLITE_OPEN_READ_ONLY` through a `file:` URI with `mode=ro`, and `immutable=1` is not
//! used: omp may be running and hold recent commits only in the `-wal` file, and `immutable` would skip the WAL
//! and read a stale or torn view. On a read-only open of a WAL-mode database SQLite reads the `-wal` and `-shm`
//! files beside it: it merges the committed WAL frames into what it reads, and it may create the `-shm`/`-wal`
//! files if they are missing and the directory is writable (the database file itself is never written). A
//! read-only connection never checkpoints, so the main file's bytes and mtime stay as they were. If another
//! process holds a write lock the read waits up to the busy timeout and then fails with a "busy" error.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde_json::{Map, Value};
use spidair_types::Secret;
use yaml_rust2::YamlLoader;

use crate::assemble::{assemble, provider_map, read_text, yaml_to_json};
use crate::{Found, Harness, HarnessId, ImportError, Paths};

const DB_LABEL: &str = "omp agent.db";
const MODELS_LABEL: &str = "omp models.yml";
const QUERY: &str = "SELECT provider, credential_type, data FROM auth_credentials \
    WHERE disabled_cause IS NULL AND provider NOT LIKE 'mcp_oauth:%' ORDER BY updated_at ASC";

/// An OAuth sign-in omp holds, for importing it here. The tokens are [`Secret`]s (redacted in `Debug`).
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthGrant {
    /// Provider id, such as "google-antigravity".
    pub provider: String,
    /// The refresh token.
    pub refresh: Secret,
    /// The access token.
    pub access: Secret,
    /// When the access token expires, in milliseconds since the epoch (0 when omp's row has none).
    pub expires_ms: i64,
    /// The row's other fields (`projectId`, `email`, `accountId`, ...), none of them a token.
    pub extra: Map<String, Value>,
}

struct Row {
    provider: String,
    kind: String,
    data: Value,
}

/// `file:` URI with `mode=ro` for `path` (percent-encoded; Windows drive paths become `file:///C:/...`).
fn read_only_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = if text.starts_with('/') {
        text
    } else {
        format!("/{text}")
    };
    let mut uri = String::from("file:");
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri.push_str("?mode=ro");
    uri
}

fn db_error(e: &rusqlite::Error) -> ImportError {
    let problem = match e {
        rusqlite::Error::SqliteFailure(f, _) => match f.code {
            ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt => "not a database",
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => "database is busy",
            ErrorCode::CannotOpen => "cannot be opened",
            ErrorCode::PermissionDenied => "permission denied",
            _ => "cannot be read",
        },
        _ => "cannot be read",
    };
    ImportError::new(DB_LABEL, problem)
}

/// The active credential rows, oldest first. Never writes.
fn read_rows(db_file: &Path) -> Result<Vec<Row>, ImportError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(read_only_uri(db_file), flags).map_err(|e| db_error(&e))?;
    conn.busy_timeout(Duration::from_secs(2)).map_err(|e| db_error(&e))?;
    let has_table = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'auth_credentials'",
            [],
            |_| Ok(()),
        )
        .map(|()| true)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(false),
            e => Err(db_error(&e)),
        })?;
    if !has_table {
        return Err(ImportError::new(DB_LABEL, "has no auth_credentials table"));
    }
    let mut stmt = conn
        .prepare(QUERY)
        .map_err(|_| ImportError::new(DB_LABEL, "auth_credentials has an unexpected shape"))?;
    let mapped = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2).unwrap_or_default(),
            ))
        })
        .map_err(|e| db_error(&e))?;
    let mut rows = Vec::new();
    for item in mapped {
        let (provider, kind, data) = item.map_err(|e| db_error(&e))?;
        if let Ok(data) = serde_json::from_str::<Value>(&data) {
            rows.push(Row { provider, kind, data });
        }
    }
    Ok(rows)
}

/// The newest `api_key` per provider (rows arrive oldest first) and the providers with an oauth row.
fn split(rows: &[Row]) -> (BTreeMap<String, Secret>, BTreeSet<String>) {
    let (mut keys, mut oauth) = (BTreeMap::new(), BTreeSet::new());
    for row in rows {
        match row.kind.as_str() {
            "api_key" => {
                if let Some(key) = row
                    .data
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|k| !k.trim().is_empty())
                {
                    keys.insert(row.provider.clone(), Secret(key.to_string()));
                }
            }
            "oauth" => {
                oauth.insert(row.provider.clone());
            }
            _ => {}
        }
    }
    (keys, oauth)
}

fn db_path(dir: &Path, paths: &Paths) -> PathBuf {
    paths.join(dir, &["agent.db"])
}

pub(crate) fn read(paths: &Paths) -> Result<Found, ImportError> {
    for dir in paths.omp_dirs() {
        let db_file = db_path(&dir, paths);
        let models_file = paths.join(&dir, &["models.yml"]);
        let has_db = db_file.is_file();
        let models = read_text(&models_file, MODELS_LABEL)?;
        if !has_db && models.is_none() {
            continue;
        }
        let mut source = Vec::new();
        let (mut keys, mut oauth) = (BTreeMap::new(), BTreeSet::new());
        if has_db {
            source.push(db_file.clone());
            (keys, oauth) = split(&read_rows(&db_file)?);
        }
        let mut defs = Map::new();
        if let Some(text) = models {
            source.push(models_file);
            let docs =
                YamlLoader::load_from_str(&text).map_err(|_| ImportError::new(MODELS_LABEL, "not valid YAML"))?;
            if let Some(doc) = docs.first() {
                defs = provider_map(&yaml_to_json(doc));
            }
        }
        let rows = assemble(&keys, &oauth, &defs);
        return Ok(Found::Installed(Harness {
            id: HarnessId::Omp,
            rows,
            offers: Vec::new(),
            source,
        }));
    }
    Ok(Found::NotInstalled)
}

/// The newest active oauth sign-in of `provider` in omp's `agent.db`; `None` when there is none (or no omp).
pub fn oauth_grant(paths: &Paths, provider: &str) -> Result<Option<OAuthGrant>, ImportError> {
    for dir in paths.omp_dirs() {
        let db_file = db_path(&dir, paths);
        if !db_file.is_file() {
            continue;
        }
        let rows = read_rows(&db_file)?;
        let newest = rows
            .iter()
            .rev()
            .filter(|r| r.kind == "oauth" && r.provider == provider)
            .find_map(|r| grant_of(provider, &r.data));
        if newest.is_some() {
            return Ok(newest);
        }
    }
    Ok(None)
}

fn grant_of(provider: &str, data: &Value) -> Option<OAuthGrant> {
    let obj = data.as_object()?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    let (refresh, access) = (text("refresh")?, text("access")?);
    let expires_ms = obj.get("expires").and_then(Value::as_i64).unwrap_or(0);
    let extra = obj
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "refresh" | "access" | "expires" | "type"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Some(OAuthGrant {
        provider: provider.to_string(),
        refresh: Secret(refresh.to_string()),
        access: Secret(access.to_string()),
        expires_ms,
        extra,
    })
}
