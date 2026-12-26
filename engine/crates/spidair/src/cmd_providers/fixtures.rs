//! A fake machine for the import tests: the `Paths` of the harness lookups and spidair's agent dir in one temp dir,
//! plus the files the other harnesses keep. Test-only: nothing here is compiled into the binary.
#![expect(clippy::expect_used, reason = "test fixtures: a failure must fail the test loudly")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use spidair_import::Paths;

use super::{ImportOptions, import};

/// A key of the Pi fixture. `import` never prints it.
pub(crate) const PI_KEY: &str = "sk-FAKE-PI-KEY-0001";
/// The key of the `acme` endpoint in the Pi fixture.
pub(crate) const PI_ACME: &str = "sk-FAKE-PI-ACME-0002";
/// The key of the `groq` row of the omp fixture.
pub(crate) const OMP_KEY: &str = "gsk-FAKE-OMP-KEY-0003";
/// The refresh token of the omp Google grant.
pub(crate) const OMP_REFRESH: &str = "FAKE-OMP-REFRESH-0004";
/// The access token of the omp Google grant.
pub(crate) const OMP_ACCESS: &str = "FAKE-OMP-ACCESS-0005";

/// Every fixture secret: none of them may appear in what `import` prints, nor in an error.
pub(crate) const SECRETS: [&str; 5] = [PI_KEY, PI_ACME, OMP_KEY, OMP_REFRESH, OMP_ACCESS];

/// The options of one `providers import` run.
pub(crate) fn opts(harness: Option<&str>, yes: bool, only: &[&str], replace: bool) -> ImportOptions {
    ImportOptions {
        harness: harness.map(str::to_owned),
        yes,
        only: only.iter().map(|o| (*o).to_owned()).collect(),
        replace,
    }
}

/// One fake machine: `home/`, `bin/` (its PATH) and `agent/` (spidair's agent dir), all in a temp dir.
pub(crate) struct Machine {
    root: tempfile::TempDir,
    /// The environment the readers see: the temp home and PATH, no real `$HOME`.
    pub(crate) paths: Paths,
    /// spidair's agent dir: where `auth.json` and `models.json` are written.
    pub(crate) agent: PathBuf,
    /// The temp home of the other harnesses.
    pub(crate) home: PathBuf,
    /// The temp PATH: the `gcloud` and `node` stand-ins of a test.
    pub(crate) bin: PathBuf,
}

impl Machine {
    /// The temp dirs, created.
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let base = root.path();
        let home = base.join("home");
        let bin = base.join("bin");
        let agent = base.join("agent");
        for dir in [&home, &bin, &agent] {
            fs::create_dir_all(dir).expect("temp dirs");
        }
        let paths = Paths {
            home: Some(home.clone()),
            appdata: None,
            localappdata: None,
            xdg_data: Some(home.join(".local").join("share")),
            xdg_config: Some(home.join(".config")),
            path_dirs: vec![bin.clone()],
            windows: false,
            pi_agent_dir: None,
            cloudsdk_config: None,
            gemini_direct: None,
        };
        Self {
            root,
            paths,
            agent,
            home,
            bin,
        }
    }

    /// Writes `text` to `rel` under the temp root, creating the folder.
    pub(crate) fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root.path().join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        fs::write(&path, text).expect("write");
        path
    }

    /// An executable shell script at `bin/<name>`.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("mode");
        path
    }

    /// Pi's agent dir: an `api_key`, an OAuth sign-in and an `acme` endpoint with its own key.
    pub(crate) fn pi(&self) {
        self.write(
            "home/.pi/agent/auth.json",
            &json!({
                "openai": {"type": "api_key", "key": PI_KEY},
                "anthropic": {"type": "oauth", "refresh": "FAKE-PI-R", "access": "FAKE-PI-A"},
            })
            .to_string(),
        );
        self.write(
            "home/.pi/agent/models.json",
            &json!({"providers": {"acme": {
                "baseUrl": "https://llm.acme.test/v1",
                "api": "openai-completions",
                "apiKey": PI_ACME,
                "models": [{"id": "m1"}],
            }}})
            .to_string(),
        );
    }

    /// omp's `agent.db`, with a `groq` key and (with `grant`) a Google AI sign-in.
    pub(crate) fn omp(&self, grant: bool) {
        let dir = self.home.join(".omp").join("agent");
        fs::create_dir_all(&dir).expect("omp dir");
        let db = rusqlite::Connection::open(dir.join("agent.db")).expect("omp db");
        db.execute_batch(
            "CREATE TABLE auth_credentials (id INTEGER PRIMARY KEY, provider TEXT, credential_type TEXT, \
             data TEXT, disabled_cause TEXT, updated_at INTEGER);",
        )
        .expect("table");
        let insert = "INSERT INTO auth_credentials (provider, credential_type, data, updated_at) \
                      VALUES (?1, ?2, ?3, 1)";
        db.execute(insert, ("groq", "api_key", json!({"key": OMP_KEY}).to_string()))
            .expect("groq row");
        if grant {
            let data = json!({"refresh": OMP_REFRESH, "access": OMP_ACCESS, "expires": 4_000_000_000_000_i64});
            db.execute(insert, ("google-antigravity", "oauth", data.to_string()))
                .expect("grant row");
        }
    }

    /// omp's agent dir holding no database at all: what the file is, not what it should be.
    pub(crate) fn broken_omp(&self) {
        self.write("home/.omp/agent/agent.db", "this is not a database");
    }

    /// A `gcloud` on PATH with two configurations: `proj-a` (active, europe-west4) and `proj-b`.
    pub(crate) fn gcloud(&self) {
        let out = json!([
            {"name": "work", "is_active": true, "properties": {
                "core": {"project": "proj-a", "account": "a@x.test"},
                "compute": {"region": "europe-west4"},
            }},
            {"name": "side", "is_active": false, "properties": {"core": {"project": "proj-b"}}},
        ]);
        self.script("gcloud", &format!("printf '%s\\n' '{out}'"));
    }

    /// A `gcloud` on PATH that fails: its message must be a note, never a value.
    pub(crate) fn failing_gcloud(&self) {
        self.script("gcloud", "echo 'gcloud: no config' >&2; exit 3");
    }

    /// Antigravity installed: `~/.gemini/antigravity/`.
    pub(crate) fn antigravity(&self) {
        self.write("home/.gemini/antigravity/settings.json", "{}");
    }

    /// The local core provider: `~/.gemini-direct/core/`.
    pub(crate) fn local_core(&self) {
        self.write("home/.gemini-direct/core/core.mjs", "// fake core\n");
    }

    /// The agent dir, made first: a test can write its files before `import` runs.
    pub(crate) fn agent_file(&self, name: &str, text: &str) -> PathBuf {
        fs::write(self.agent.join(name), text).expect("agent file");
        self.agent.join(name)
    }

    /// spidair's `auth.json`, parsed.
    pub(crate) fn auth(&self) -> Value {
        serde_json::from_str(&self.auth_text()).expect("auth.json is JSON")
    }

    /// spidair's `auth.json`, as text on disk.
    pub(crate) fn auth_text(&self) -> String {
        fs::read_to_string(self.agent.join("auth.json")).expect("auth.json")
    }

    /// spidair's `models.json`, parsed.
    pub(crate) fn models(&self) -> Value {
        serde_json::from_str(&self.models_text()).expect("models.json is JSON")
    }

    /// spidair's `models.json`, as text on disk.
    pub(crate) fn models_text(&self) -> String {
        fs::read_to_string(self.agent.join("models.json")).expect("models.json")
    }

    /// Every file under the temp root, for "nothing else was written" checks.
    pub(crate) fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        walk(self.root.path(), &mut out);
        out.sort();
        out
    }

    /// Runs `providers import` in this fake machine: the exit code and what it printed.
    pub(crate) fn run(&self, options: &ImportOptions) -> (u8, String) {
        let mut out: Vec<u8> = Vec::new();
        let code = import(options, &self.paths, &self.agent, &mut out);
        (code, String::from_utf8_lossy(&out).into_owned())
    }
}

/// Adds every file under `dir` (recursively) to `out`.
fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push((path.clone(), fs::read(&path).expect("read")));
        }
    }
}

/// Asserts that no fixture secret appears in `text`.
pub(crate) fn assert_no_secret(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "a secret was printed: {text}");
    }
}
