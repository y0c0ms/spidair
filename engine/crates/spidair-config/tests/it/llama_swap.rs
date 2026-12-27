//! The saved llama-swap provider: registered from the spidair config file, and its model list refreshed from the
//! server's own `GET /v1/models` (a saved list when the server does not answer). `spidair_models` owns the parsing and
//! the setup flow; this file checks what the config's model list ends up with.

#![expect(clippy::unwrap_used, reason = "test helpers fail the test on setup errors")]

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use spidair_config::{AgentDir, Config, Env};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A temp directory holding a spidair config file.
struct Dir(std::path::PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("spidair-config-llama-swap-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// The spidair config file with a `llama-swap` entry for `base_url` and the saved `models`.
    fn write_saved(&self, base_url: &str, models: &[&str]) -> std::path::PathBuf {
        let path = self.0.join("config.json");
        let config = json!({ "llama-swap": { "baseUrl": base_url, "models": models } });
        std::fs::write(&path, config.to_string()).unwrap();
        path
    }

    fn config(&self) -> Config {
        Config::load(AgentDir::new(&self.0), Env::fixed(std::iter::empty::<(&str, &str)>())).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The llama-swap model ids of `config`'s model list.
fn ids(config: &Config) -> Vec<String> {
    config
        .models()
        .iter()
        .filter(|m| m.provider == "llama-swap")
        .map(|m| m.id.clone())
        .collect()
}

/// A server answering `/v1/models` with `models`.
async fn models_server(models: &[&str]) -> MockServer {
    let server = MockServer::start().await;
    let data: Vec<serde_json::Value> = models.iter().map(|id| json!({ "id": id })).collect();
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": data })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn the_refresh_registers_the_models_the_server_lists_now() {
    let server = models_server(&["qwen3-8b", "inkling-2-mini"]).await;
    let dir = Dir::new();
    let file = dir.write_saved(&server.uri(), &["gone-model"]);
    let mut config = dir.config();
    assert_eq!(
        ids(&config),
        Vec::<String>::new(),
        "nothing is registered before the refresh"
    );

    let models = config.refresh_llama_swap(&file).await.unwrap();

    assert_eq!(
        models,
        ["qwen3-8b", "inkling-2-mini"],
        "the server's list replaces the saved one"
    );
    assert_eq!(
        ids(&config),
        models,
        "the models appear in /model without a catalog edit"
    );
    let resolved = config.resolve(Some("llama-swap/qwen3-8b")).unwrap();
    assert_eq!(resolved.model.base_url, format!("{}/v1", server.uri()));
    assert_eq!(resolved.model.api, "openai-completions");
    assert!(config.has_auth("llama-swap"), "llama-swap is local and keyless");
    assert!(
        resolved.auth.is_some(),
        "the literal key `none` is sent, as the launcher does"
    );
}

#[tokio::test]
async fn a_server_that_does_not_answer_keeps_the_saved_models() {
    let dir = Dir::new();
    // Nothing listens on port 1: the probe fails at once, without waiting for the timeout.
    let file = dir.write_saved("http://127.0.0.1:1", &["qwen3-8b"]);
    let mut config = dir.config();

    let models = config.refresh_llama_swap(&file).await.unwrap();

    assert_eq!(models, ["qwen3-8b"], "the list the setup saved");
    assert_eq!(ids(&config), ["qwen3-8b"]);
}

#[tokio::test]
async fn no_saved_entry_registers_nothing() {
    let dir = Dir::new();
    let file = dir.0.join("config.json");
    let mut config = dir.config();

    assert_eq!(config.refresh_llama_swap(&file).await.unwrap(), Vec::<String>::new());
    assert_eq!(ids(&config), Vec::<String>::new());

    std::fs::write(&file, "not json").unwrap();
    assert!(
        config.refresh_llama_swap(&file).await.is_err(),
        "a broken file is reported"
    );
    assert_eq!(ids(&config), Vec::<String>::new());
}

/// The start lists the saved models at once and asks the server later.
#[test]
fn the_saved_entry_is_registered_without_asking_the_server() {
    let dir = Dir::new();
    let file = dir.write_saved("http://127.0.0.1:1", &["qwen3-8b", "inkling-2-mini"]);
    let mut config = dir.config();
    config.register_llama_swap(&file).unwrap();
    assert_eq!(ids(&config), ["qwen3-8b", "inkling-2-mini"]);
    let model = config.resolve(Some("llama-swap/qwen3-8b")).unwrap().model;
    assert_eq!(model.base_url, "http://127.0.0.1:1/v1");

    std::fs::write(&file, "not json").unwrap();
    let mut config = dir.config();
    assert!(config.register_llama_swap(&file).is_err(), "a broken file is reported");
    assert_eq!(ids(&config), Vec::<String>::new());
}
