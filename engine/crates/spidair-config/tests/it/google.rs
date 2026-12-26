//! The Google providers: catalog models, Antigravity OAuth credentials, Vertex projects without a key.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on setup errors")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use spidair_config::{AgentDir, AuthSource, Config, Env};

const FAKE: &str = "fake-google-value";
const VERTEX_URL: &str =
    "https://europe-west4-aiplatform.googleapis.com/v1/projects/my-proj/locations/europe-west4/publishers/google";

/// A temp agent dir, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("spidair-google-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, value: &Value) {
        std::fs::write(self.0.join(name), value.to_string()).unwrap();
    }

    fn config(&self, env: &[(&str, &str)]) -> Config {
        Config::load(AgentDir::new(&self.0), Env::fixed(env.iter().copied())).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn catalog_has_google_and_antigravity_models() {
    let dir = Dir::new();
    let cfg = dir.config(&[]);
    let of = |provider: &str| {
        cfg.models()
            .iter()
            .filter(|m| m.provider == provider)
            .collect::<Vec<_>>()
    };
    let google = of("google");
    assert!(google.iter().any(|m| m.id == "gemini-2.5-pro"));
    assert!(google.iter().all(|m| m.api == "google-generative-ai"));
    assert!(
        google
            .iter()
            .all(|m| m.base_url == "https://generativelanguage.googleapis.com/v1beta")
    );
    let agy = of("google-antigravity");
    assert!(agy.iter().any(|m| m.id == "gemini-3-pro-high"));
    assert!(agy.iter().any(|m| m.id == "claude-sonnet-4-6"));
    assert!(agy.iter().all(|m| m.api == "google-gemini-cli"));
    assert!(agy.iter().all(|m| m.cost.input == 0.0 && m.cost.output == 0.0));
}

#[test]
fn antigravity_oauth_entry_resolves_to_oauth_access() {
    let dir = Dir::new();
    let store = json!({"google-antigravity": {"type": "oauth", "access": FAKE, "refresh": "r", "expires": 4_102_444_800_000_i64}});
    dir.write("auth.json", &store);
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("google-antigravity"));
    assert_eq!(
        cfg.auth_for("google-antigravity").unwrap(),
        Some(AuthSource::OAuthAccess {
            token: spidair_types::Secret(FAKE.to_owned()),
            expires_ms: 4_102_444_800_000,
            store: dir.0.join("auth.json"),
        })
    );
}

#[test]
fn vertex_project_provider_needs_no_key_and_has_models() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"google-vertex:my-proj": {
            "api": "google-vertex",
            "baseUrl": VERTEX_URL,
            "models": [{"id": "gemini-2.5-pro", "name": "Gemini 2.5 Pro", "reasoning": true}]
        }}}),
    );
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("google-vertex:my-proj"));
    assert_eq!(cfg.auth_for("google-vertex:my-proj").unwrap(), None);
    let model = cfg
        .models()
        .iter()
        .find(|m| m.provider == "google-vertex:my-proj")
        .unwrap();
    assert_eq!(model.api, "google-vertex");
    assert_eq!(model.base_url, VERTEX_URL);
    assert!(cfg.available().iter().any(|m| m.provider == "google-vertex:my-proj"));
}

#[test]
fn other_providers_without_a_key_stay_unconfigured() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"local": {
            "api": "openai-completions", "baseUrl": "http://127.0.0.1:1/v1", "models": [{"id": "tiny"}]
        }}}),
    );
    assert!(!dir.config(&[]).has_auth("local"));
}

#[test]
fn gemini_api_key_still_works() {
    let dir = Dir::new();
    let cfg = dir.config(&[("GEMINI_API_KEY", FAKE)]);
    assert!(cfg.has_auth("google"));
    assert_eq!(
        cfg.auth_for("google").unwrap(),
        Some(AuthSource::ApiKey(spidair_types::Secret(FAKE.to_owned())))
    );
    assert!(!dir.config(&[]).has_auth("google"));
}
