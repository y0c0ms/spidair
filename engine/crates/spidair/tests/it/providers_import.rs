//! `spidair providers import` as the built binary, with HOME, the agent dir and PATH in a temp dir: detection lines,
//! the plan, apply (idempotent, keep or replace), OAuth hand-off, the Google routes, and that no fixture secret
//! reaches stdout, stderr or the log, and no source file of another harness changes.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const PI_OPENAI: &str = "sk-FAKE-PI-OPENAI-0001";
const PI_ACME: &str = "sk-FAKE-PI-ACME-0002";
const OMP_GROQ: &str = "gsk-FAKE-OMP-GROQ-0003";
const OMP_REFRESH: &str = "FAKE-OMP-REFRESH-0004";
const OMP_ACCESS: &str = "FAKE-OMP-ACCESS-0005";
const OC_KEY: &str = "FAKE-OC-KEY-0006";
const OLD_KEY: &str = "sk-FAKE-OLD-0007";
const SECRETS: [&str; 7] = [PI_OPENAI, PI_ACME, OMP_GROQ, OMP_REFRESH, OMP_ACCESS, OC_KEY, OLD_KEY];

struct Sandbox {
    _root: tempfile::TempDir,
    home: PathBuf,
    agent: PathBuf,
    bin: PathBuf,
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn script(path: &Path, body: &str) {
    write(path, &format!("#!/bin/sh\n{body}\n"));
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Sandbox {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_path_buf();
        let s = Self {
            home: base.join("home"),
            agent: base.join("agent"),
            bin: base.join("bin"),
            _root: root,
        };
        for d in [&s.home, &s.agent, &s.bin] {
            fs::create_dir_all(d).unwrap();
        }
        s
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[])
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        c.args(["providers", "import"])
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env("USERPROFILE", &self.home)
            .env("SPIDAIR_AGENT_DIR", &self.agent)
            .env("PATH", &self.bin)
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CONFIG_HOME", self.home.join(".config"));
        for (k, v) in env {
            c.env(k, v);
        }
        c.output().unwrap()
    }

    fn pi(&self) {
        let dir = self.home.join(".pi/agent");
        write(
            &dir.join("auth.json"),
            &json!({
                "openai": {"type": "api_key", "key": PI_OPENAI},
                "anthropic": {"type": "oauth", "refresh": "FAKE-PI-R", "access": "FAKE-PI-A", "expires": 1},
            })
            .to_string(),
        );
        write(
            &dir.join("models.json"),
            &json!({"providers": {"acme": {
                "baseUrl": "https://llm.acme.test/v1", "api": "openai-completions",
                "apiKey": PI_ACME, "models": [{"id": "m1"}]
            }}})
            .to_string(),
        );
    }

    fn omp(&self, grant: bool) {
        let dir = self.home.join(".omp/agent");
        fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("agent.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE auth_credentials (id INTEGER PRIMARY KEY, provider TEXT, credential_type TEXT, \
             data TEXT, disabled_cause TEXT, updated_at INTEGER);",
        )
        .unwrap();
        let ins = "INSERT INTO auth_credentials (provider, credential_type, data, updated_at) VALUES (?1, ?2, ?3, 1)";
        db.execute(ins, ("groq", "api_key", json!({"key": OMP_GROQ}).to_string()))
            .unwrap();
        if grant {
            let data = json!({"refresh": OMP_REFRESH, "access": OMP_ACCESS, "expires": 4_000_000_000_000_i64});
            db.execute(ins, ("google-antigravity", "oauth", data.to_string()))
                .unwrap();
        }
    }

    fn opencode(&self) {
        write(
            &self.home.join(".local/share/opencode/auth.json"),
            &json!({"deepseek": {"type": "api", "key": OC_KEY}}).to_string(),
        );
    }

    fn gcloud(&self) {
        let out = json!([
            {"name": "work", "is_active": true, "properties": {"core": {"project": "proj-a", "account": "a@x.test"}, "compute": {"region": "europe-west4"}}},
            {"name": "side", "is_active": false, "properties": {"core": {"project": "proj-b"}}},
        ]);
        script(&self.bin.join("gcloud"), &format!("printf '%s\\n' '{out}'"));
    }

    fn auth(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.agent.join("auth.json")).unwrap()).unwrap()
    }

    fn models(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.agent.join("models.json")).unwrap()).unwrap()
    }

    /// No fixture secret in stdout, stderr or the log of the agent dir.
    fn assert_no_secret(&self, outs: &[&Output]) {
        let log = fs::read_to_string(self.agent.join("spidair.log")).unwrap_or_default();
        let mut all = log;
        for o in outs {
            all.push_str(&String::from_utf8_lossy(&o.stdout));
            all.push_str(&String::from_utf8_lossy(&o.stderr));
        }
        for s in SECRETS {
            assert!(!all.contains(s), "secret {s} leaked");
        }
    }
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for p in fs::read_dir(&d).into_iter().flatten().flatten().map(|e| e.path()) {
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn detection_lists_one_line_per_harness() {
    let s = Sandbox::new();
    s.pi();
    s.omp(true);
    s.opencode();
    let o = s.run(&[]);
    assert!(o.status.success(), "{o:?}");
    let t = out(&o);
    assert!(t.contains("oh-my-pi (omp): 1 key, 1 sign-in"), "{t}");
    assert!(
        t.contains("Pi: 1 key, 1 endpoint, 1 sign-in") || t.contains("Pi: 2 keys"),
        "{t}"
    );
    assert!(t.contains("Claude Code: not installed"), "{t}");
    assert!(t.contains("OpenCode: 1 key"), "{t}");
    assert_eq!(t.lines().count(), 5, "{t}");
    s.assert_no_secret(&[&o]);
}

#[test]
fn plan_without_yes_writes_nothing() {
    let s = Sandbox::new();
    s.pi();
    let o = s.run(&["--harness", "pi"]);
    let t = out(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("openai  key copied"), "{t}");
    assert!(t.contains("anthropic  sign in again"), "{t}");
    assert!(!s.agent.join("auth.json").exists() && !s.agent.join("models.json").exists());
    s.assert_no_secret(&[&o]);
}

#[test]
fn pi_yes_writes_then_is_idempotent_and_leaves_the_source_alone() {
    let s = Sandbox::new();
    s.pi();
    let source = snapshot(&s.home);
    write(
        &s.agent.join("models.json"),
        &json!({"defaultModel": "x", "providers": {}}).to_string(),
    );
    let first = s.run(&["--harness", "pi", "--yes"]);
    let t = out(&first);
    assert!(first.status.success(), "{t} {}", String::from_utf8_lossy(&first.stderr));
    assert!(t.contains("openai  added"), "{t}");
    assert!(t.contains("acme  added"), "{t}");
    assert!(t.contains("anthropic  sign in: /login anthropic"), "{t}");
    assert_eq!(s.auth()["openai"], json!({"type": "api_key", "key": PI_OPENAI}));
    let models = s.models();
    assert_eq!(models["defaultModel"], "x", "other content kept");
    assert_eq!(models["providers"]["acme"]["baseUrl"], "https://llm.acme.test/v1");
    assert_private(&s.agent.join("auth.json"));
    assert_private(&s.agent.join("models.json"));
    assert_unchanged_on_rerun(&s, &source, &first);
}

fn assert_private(path: &Path) {
    assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
}

fn assert_unchanged_on_rerun(s: &Sandbox, source: &[(PathBuf, Vec<u8>)], first: &Output) {
    let (auth_bytes, models_bytes) = (
        fs::read(s.agent.join("auth.json")).unwrap(),
        fs::read(s.agent.join("models.json")).unwrap(),
    );
    let second = s.run(&["--harness", "pi", "--yes"]);
    let t2 = out(&second);
    assert!(second.status.success(), "{t2}");
    assert!(t2.contains("openai  already imported"), "{t2}");
    assert!(t2.contains("acme  already imported"), "{t2}");
    assert_eq!(fs::read(s.agent.join("auth.json")).unwrap(), auth_bytes);
    assert_eq!(fs::read(s.agent.join("models.json")).unwrap(), models_bytes);
    assert_eq!(snapshot(&s.home), source, "the Pi files are unchanged");
    s.assert_no_secret(&[first, &second]);
}

#[test]
fn conflict_keeps_unless_replace() {
    let s = Sandbox::new();
    s.pi();
    write(
        &s.agent.join("auth.json"),
        &json!({"openai": {"type": "api_key", "key": OLD_KEY}}).to_string(),
    );
    let kept = s.run(&["--harness", "pi", "--yes", "--only", "openai"]);
    assert!(out(&kept).contains("openai  kept"), "{}", out(&kept));
    assert_eq!(s.auth()["openai"]["key"], OLD_KEY);
    assert!(!s.agent.join("models.json").exists(), "--only limited the rows");
    let replaced = s.run(&["--harness", "pi", "--yes", "--only", "openai", "--replace"]);
    assert!(out(&replaced).contains("openai  replaced"), "{}", out(&replaced));
    assert_eq!(s.auth()["openai"]["key"], PI_OPENAI);
    s.assert_no_secret(&[&kept, &replaced]);
}

#[test]
fn broken_models_json_is_an_error_and_untouched() {
    let s = Sandbox::new();
    s.pi();
    write(&s.agent.join("models.json"), "{ not json");
    write(&s.agent.join("auth.json"), "{}");
    let o = s.run(&["--harness", "pi", "--yes"]);
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    assert_eq!(fs::read_to_string(s.agent.join("models.json")).unwrap(), "{ not json");
    assert_eq!(fs::read_to_string(s.agent.join("auth.json")).unwrap(), "{}");
}

#[test]
fn unknown_harness_exits_2_and_missing_one_is_not_installed() {
    let s = Sandbox::new();
    assert_eq!(s.run(&["--harness", "nope"]).status.code(), Some(2));
    let o = s.run(&["--harness", "claude"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(out(&o).contains("not installed"));
}

#[test]
fn omp_and_opencode_keys_are_copied() {
    let s = Sandbox::new();
    s.omp(false);
    s.opencode();
    let a = s.run(&["--harness", "omp", "--yes"]);
    let b = s.run(&["--harness", "opencode", "--yes"]);
    assert!(a.status.success() && b.status.success());
    assert_eq!(s.auth()["groq"]["key"], OMP_GROQ);
    assert_eq!(s.auth()["deepseek"]["key"], OC_KEY);
    s.assert_no_secret(&[&a, &b]);
}

#[test]
fn google_lists_routes_and_projects() {
    let s = Sandbox::new();
    s.omp(true);
    s.gcloud();
    write(&s.home.join(".gemini-direct/core/x"), "");
    let o = s.run(&["--harness", "google"]);
    let t = out(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("subscription  import the omp sign-in (new)"), "{t}");
    assert!(t.contains("vertex  proj-a  europe-west4"), "{t}");
    assert!(t.contains("vertex  proj-b  global"), "{t}");
    assert!(t.contains("core  local core provider"), "{t}");
    s.assert_no_secret(&[&o]);
}

#[test]
fn google_yes_imports_the_grant_and_the_vertex_projects() {
    let s = Sandbox::new();
    s.omp(true);
    s.gcloud();
    let source = snapshot(&s.home);
    let o = s.run(&["--harness", "google", "--yes"]);
    let t = out(&o);
    assert!(o.status.success(), "{t} {}", String::from_utf8_lossy(&o.stderr));
    assert!(t.contains("google-antigravity  added"), "{t}");
    assert!(t.contains("google-vertex:proj-a  added"), "{t}");
    let auth = s.auth();
    assert_eq!(auth["google-antigravity"]["type"], "oauth");
    assert_eq!(auth["google-antigravity"]["refresh"], OMP_REFRESH);
    let models = s.models();
    let a = &models["providers"]["google-vertex:proj-a"];
    assert_eq!(a["api"], "google-vertex");
    assert_eq!(
        a["baseUrl"],
        "https://europe-west4-aiplatform.googleapis.com/v1/projects/proj-a/locations/europe-west4/publishers/google"
    );
    assert!(a.get("apiKey").is_none());
    assert!(
        models["providers"]["google-vertex:proj-b"]["baseUrl"]
            .as_str()
            .unwrap()
            .starts_with("https://aiplatform.googleapis.com/")
    );
    let again = s.run(&["--harness", "google", "--yes"]);
    let t2 = out(&again);
    assert!(t2.contains("google-antigravity  already imported"), "{t2}");
    assert!(t2.contains("google-vertex:proj-a  already imported"), "{t2}");
    assert_eq!(snapshot(&s.home), source, "the omp db is unchanged");
    s.assert_no_secret(&[&o, &again]);
}

#[test]
fn google_only_limits_to_one_project_and_without_a_grant_hints_sign_in() {
    let s = Sandbox::new();
    s.gcloud();
    write(&s.home.join(".gemini/antigravity/x"), "");
    let o = s.run(&["--harness", "google", "--yes", "--only", "proj-b"]);
    let t = out(&o);
    assert!(
        t.contains("google-vertex:proj-b  added") && !t.contains("proj-a"),
        "{t}"
    );
    assert!(!s.agent.join("auth.json").exists());
    let o = s.run(&["--harness", "google", "--yes", "--only", "subscription"]);
    assert!(
        out(&o).contains("google-antigravity  sign in: /login google-antigravity"),
        "{}",
        out(&o)
    );
}

#[test]
fn local_core_runs_the_adapter_install() {
    let s = Sandbox::new();
    write(&s.home.join(".gemini-direct/core/x"), "");
    let adapter = s.bin.join("adapter.mjs");
    write(&adapter, "// fake\n");
    let node = s.bin.join("fake-node");
    script(&node, "echo \"Fake Core provider ($1 $2)\"; exit ${FAKE_CODE:-0}");
    let env = |code: &'static str| {
        s.run_env(
            &["--harness", "google", "--yes"],
            &[
                ("SPIDAIR_GEMINI_DIRECT_ADAPTER", adapter.to_str().unwrap()),
                ("SPIDAIR_NODE", node.to_str().unwrap()),
                ("FAKE_CODE", code),
            ],
        )
    };
    let ok = env("0");
    assert!(out(&ok).contains("core  Fake Core provider ("), "{}", out(&ok));
    assert!(out(&ok).contains("--install"), "{}", out(&ok));
    assert!(out(&ok).contains("enabled"));
    let different = env("2");
    assert!(
        out(&different).contains("a different declaration already exists"),
        "{}",
        out(&different)
    );
    assert!(different.status.success());
    let missing = s.run(&["--harness", "google", "--yes"]);
    assert!(
        out(&missing).contains("core  local core provider: not enabled"),
        "{}",
        out(&missing)
    );
}
