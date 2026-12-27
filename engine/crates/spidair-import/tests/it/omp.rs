//! The omp reader on fixture directories (agent.db built with rusqlite, models.yml).

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use spidair_import::{Found, Harness, HarnessId, Paths, Secret, oauth_grant, read};

const OLD_KEY: &str = "FAKE-KEY-OMP-OLD-0001";
const NEW_KEY: &str = "FAKE-KEY-OMP-NEW-0002";
const DISABLED_KEY: &str = "FAKE-KEY-OMP-DISABLED-0003";
const MCP_KEY: &str = "FAKE-KEY-OMP-MCP-0004";
const LIVE_KEY: &str = "FAKE-KEY-OMP-LIVE-0005";
const REFRESH: &str = "FAKE-REFRESH-0001";
const ACCESS: &str = "FAKE-ACCESS-0001";
const SECRETS: [&str; 7] = [OLD_KEY, NEW_KEY, DISABLED_KEY, MCP_KEY, LIVE_KEY, REFRESH, ACCESS];

fn paths(home: &Path) -> Paths {
    let home = home.display().to_string();
    Paths::from_env(&|k| (k == "HOME").then(|| home.clone()), false)
}

fn agent(home: &Path) -> PathBuf {
    let d = home.join(".omp").join("agent");
    fs::create_dir_all(&d).unwrap();
    d
}

fn omp(paths: &Paths) -> Harness {
    match read(HarnessId::Omp, paths).unwrap() {
        Found::Installed(h) => h,
        Found::NotInstalled => panic!("omp not found"),
    }
}

fn make_db(file: &Path) -> Connection {
    let db = Connection::open(file).unwrap();
    db.execute_batch(
        "CREATE TABLE auth_credentials (
           id INTEGER PRIMARY KEY AUTOINCREMENT, provider TEXT NOT NULL, credential_type TEXT NOT NULL,
           data TEXT NOT NULL, salt TEXT, disabled_cause TEXT, identity_key TEXT,
           created_at INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL DEFAULT 0);",
    )
    .unwrap();
    let ins = |provider: &str, kind: &str, data: String, disabled: Option<&str>, at: i64| {
        db.execute(
            "INSERT INTO auth_credentials (provider, credential_type, data, disabled_cause, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![provider, kind, data, disabled, at],
        )
        .unwrap();
    };
    // The newest row is inserted first: order is by updated_at, not by id.
    ins("openai", "api_key", format!(r#"{{"key":"{NEW_KEY}"}}"#), None, 200);
    ins("openai", "api_key", format!(r#"{{"key":"{OLD_KEY}"}}"#), None, 100);
    ins(
        "groq",
        "api_key",
        format!(r#"{{"key":"{DISABLED_KEY}"}}"#),
        Some("revoked"),
        300,
    );
    ins("mcp_oauth:x", "api_key", format!(r#"{{"key":"{MCP_KEY}"}}"#), None, 400);
    ins(
        "google-antigravity",
        "oauth",
        format!(
            r#"{{"refresh":"{REFRESH}","access":"{ACCESS}","expires":1900000000000,"projectId":"fake-project-1","email":"a@example.test"}}"#
        ),
        None,
        500,
    );
    db
}

const MODELS: &str = "providers:
  local:
    baseUrl: http://localhost:1/v1
    api: openai-completions
    apiKey: $LOCAL_KEY
    weird: 1
    models:
      - id: m1
  openai:
    headers:
      a: b
";

fn fixture(home: &Path) -> PathBuf {
    let d = agent(home);
    drop(make_db(&d.join("agent.db")));
    fs::write(d.join("models.yml"), MODELS).unwrap();
    d
}

#[test]
fn missing_dir_is_not_installed() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(read(HarnessId::Omp, &paths(t.path())).unwrap(), Found::NotInstalled);
    agent(t.path());
    assert_eq!(read(HarnessId::Omp, &paths(t.path())).unwrap(), Found::NotInstalled);
    assert_eq!(oauth_grant(&paths(t.path()), "google-antigravity").unwrap(), None);
}

/// A running omp holds `agent.db` open in WAL mode: its newest rows sit in the `-wal` file until a checkpoint. The reader
/// sees them while the writer is open. The profile folder has a space and a non-ASCII letter, as a Windows one may; on
/// the Windows CI job the paths are real drive paths (`native`), so this is the SQLite URI check on Windows too.
#[test]
fn reads_the_rows_of_a_live_wal_database_in_a_profile_with_a_non_ascii_name() {
    let t = tempfile::tempdir().unwrap();
    let home = t.path().join("Jo\u{e3}o Silva");
    let db_file = agent(&home).join("agent.db");
    let writer = make_db(&db_file);
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .execute(
            "INSERT INTO auth_credentials (provider, credential_type, data, updated_at) VALUES (?1, 'api_key', ?2, 500)",
            rusqlite::params!["anthropic", format!(r#"{{"key":"{LIVE_KEY}"}}"#)],
        )
        .unwrap();
    assert!(
        db_file.with_file_name("agent.db-wal").is_file(),
        "the new row is in the WAL"
    );
    let native = Paths::from_env(&|k| (k == "HOME").then(|| home.display().to_string()), cfg!(windows));
    let h = omp(&native);
    let row = h.rows.iter().find(|r| r.id == "anthropic").expect("the anthropic row");
    assert_eq!(row.key, Some(Secret(LIVE_KEY.into())));
    drop(writer);
}

#[test]
fn reads_keys_oauth_endpoints_and_dropped() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let h = omp(&paths(t.path()));
    let ids: Vec<&str> = h.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        ["google-antigravity", "local", "openai"],
        "disabled and mcp_oauth rows are ignored"
    );
    let row = |id: &str| h.rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(row("openai").key, Some(Secret(NEW_KEY.into())), "newest api_key wins");
    assert!(row("openai").endpoint.is_none(), "built-in override without baseUrl");
    assert!(row("google-antigravity").oauth && row("google-antigravity").key.is_none());
    let local = row("local");
    let e = local.endpoint.as_ref().unwrap();
    assert_eq!(e.base_url, "http://localhost:1/v1");
    assert_eq!(e.definition["apiKey"], "$LOCAL_KEY");
    assert!(local.key.is_none());
    assert!(local.dropped.contains(&"weird".to_string()), "{:?}", local.dropped);
    assert_eq!(h.source.len(), 2);
}

#[test]
fn models_yml_alone_is_installed() {
    let t = tempfile::tempdir().unwrap();
    fs::write(agent(t.path()).join("models.yml"), MODELS).unwrap();
    let h = omp(&paths(t.path()));
    assert_eq!(h.rows.len(), 2);
    assert_eq!(h.source.len(), 1);
}

#[test]
fn oauth_grant_fields() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let g = oauth_grant(&paths(t.path()), "google-antigravity").unwrap().unwrap();
    assert_eq!(g.provider, "google-antigravity");
    assert_eq!(g.refresh, Secret(REFRESH.into()));
    assert_eq!(g.access, Secret(ACCESS.into()));
    assert_eq!(g.expires_ms, 1_900_000_000_000);
    assert_eq!(g.extra["projectId"], "fake-project-1");
    assert_eq!(g.extra["email"], "a@example.test");
    assert!(!g.extra.contains_key("refresh") && !g.extra.contains_key("access"));
    assert_eq!(
        oauth_grant(&paths(t.path()), "openai").unwrap(),
        None,
        "api_key row is not a grant"
    );
    assert_eq!(oauth_grant(&paths(t.path()), "nope").unwrap(), None);
}

#[test]
fn garbage_db_is_an_error_without_values() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    fs::write(
        d.join("agent.db"),
        format!("this is not sqlite {OLD_KEY} {}", "x".repeat(4096)),
    )
    .unwrap();
    for err in [
        read(HarnessId::Omp, &paths(t.path())).unwrap_err(),
        oauth_grant(&paths(t.path()), "openai").unwrap_err(),
    ] {
        assert_eq!(err.file, "omp agent.db");
        assert!(!err.to_string().contains(OLD_KEY), "{err}");
    }
}

#[test]
fn db_without_the_table_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let db = Connection::open(agent(t.path()).join("agent.db")).unwrap();
    db.execute_batch("CREATE TABLE other (x TEXT)").unwrap();
    drop(db);
    let err = read(HarnessId::Omp, &paths(t.path())).unwrap_err();
    assert_eq!(err.file, "omp agent.db");
    assert!(err.problem.contains("auth_credentials"), "{err}");
}

#[test]
fn read_leaves_a_wal_database_untouched() {
    let t = tempfile::tempdir().unwrap();
    let source_home = t.path().join("source");
    let db_file = agent(&source_home).join("agent.db");
    let writer = make_db(&db_file);
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .execute(
            "INSERT INTO auth_credentials (provider, credential_type, data, updated_at) VALUES (?1, 'api_key', ?2, 600)",
            rusqlite::params!["anthropic", format!(r#"{{"key":"{LIVE_KEY}"}}"#)],
        )
        .unwrap();
    // Copy the database and its WAL to a second home while the writer is still open: a read-only open must not
    // checkpoint the WAL into the main file or delete it.
    let home = t.path().join("copy");
    let d = agent(&home);
    fs::copy(&db_file, d.join("agent.db")).unwrap();
    fs::copy(db_file.with_file_name("agent.db-wal"), d.join("agent.db-wal")).unwrap();
    let file = d.join("agent.db");
    let wal = d.join("agent.db-wal");
    let (bytes, mtime) = (
        fs::read(&file).unwrap(),
        fs::metadata(&file).unwrap().modified().unwrap(),
    );
    let found = omp(&paths(&home));
    assert!(
        found
            .rows
            .iter()
            .any(|r| r.id == "anthropic" && r.key == Some(Secret(LIVE_KEY.into()))),
        "the row in the WAL is read"
    );
    oauth_grant(&paths(&home), "google-antigravity")
        .unwrap()
        .expect("the grant is read");
    assert_eq!(fs::read(&file).unwrap(), bytes, "the main file is not rewritten");
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), mtime);
    assert!(wal.is_file(), "the WAL is left beside the database");
    drop(writer);
}

#[test]
fn debug_never_shows_a_secret() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let found = read(HarnessId::Omp, &paths(t.path())).unwrap();
    let grant = oauth_grant(&paths(t.path()), "google-antigravity").unwrap().unwrap();
    let text = format!("{found:?} {grant:?}");
    for s in SECRETS {
        assert!(!text.contains(s), "{s} leaked");
    }
}

#[cfg(unix)]
#[test]
fn reads_while_another_connection_holds_the_db_in_wal_mode() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    let db = make_db(&d.join("agent.db"));
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    // A commit that lives only in the -wal file, while the writer connection stays open.
    db.execute(
        "INSERT INTO auth_credentials (provider, credential_type, data, updated_at) VALUES ('anthropic', 'api_key', ?1, 600)",
        [format!(r#"{{"key":"{NEW_KEY}"}}"#)],
    )
    .unwrap();
    let h = omp(&paths(t.path()));
    let row = h.rows.iter().find(|r| r.id == "anthropic").unwrap();
    assert_eq!(row.key, Some(Secret(NEW_KEY.into())));
    drop(db);
}
