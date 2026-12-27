//! Config behaviour that cargo-mutants found untested: I/O errors, env keys, templates, `!command`s, model
//! defaults of `models.json`, globs and provider-prefix matching.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on setup errors"
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use spidair::config::{AgentDir, Config, Env};

/// A temp agent dir, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("spidair-verify-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, value: &Value) -> &Self {
        std::fs::write(self.0.join(name), value.to_string()).unwrap();
        self
    }

    fn load(&self, env: &[(&str, &str)]) -> spidair_types::Result<Config> {
        Config::load(AgentDir::new(&self.0), Env::fixed(env.iter().copied()))
    }

    fn config(&self, env: &[(&str, &str)]) -> Config {
        self.load(env).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A keyed custom provider `local` with one model.
fn local(api_key: &str) -> Value {
    json!({"providers": {"local": {"baseUrl": "http://127.0.0.1:1/v1", "api": "openai-completions",
                                   "apiKey": api_key, "models": [{"id": "tiny"}]}}})
}

fn key(cfg: &Config, pattern: &str) -> spidair_types::Result<String> {
    let r = cfg.resolve(Some(pattern))?;
    Ok(r.auth.expect("auth").token().0.clone())
}

fn picked(cfg: &Config, pattern: Option<&str>) -> String {
    let r = cfg.resolve(pattern).unwrap();
    format!("{}/{}", r.model.provider, r.model.id)
}

#[test]
fn unreadable_files_fail_the_load_unlike_missing_ones() {
    for name in ["settings.json", "auth.json", "models.json", "models-store.json"] {
        let dir = Dir::new();
        assert!(dir.load(&[]).is_ok());
        std::fs::create_dir(dir.0.join(name)).unwrap();
        assert!(dir.load(&[]).is_err(), "{name} as a directory must be an error");
    }
}

#[test]
fn env_keys_of_every_known_provider() {
    let dir = Dir::new();
    for (provider, var) in [
        ("openai", "OPENAI_API_KEY"),
        ("google", "GEMINI_API_KEY"),
        ("openrouter", "OPENROUTER_API_KEY"),
        ("groq", "GROQ_API_KEY"),
        ("xai", "XAI_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("mistral", "MISTRAL_API_KEY"),
        ("cerebras", "CEREBRAS_API_KEY"),
    ] {
        assert!(dir.config(&[(var, "k")]).has_auth(provider), "{provider} via {var}");
        assert!(!dir.config(&[]).has_auth(provider), "{provider} without {var}");
    }
}

#[test]
fn templates_keep_order_underscore_names_and_invalid_braces() {
    let dir = Dir::new();
    dir.write("models.json", &local("pre-${_U}-mid-$X"));
    let cfg = dir.config(&[("_U", "u"), ("X", "x")]);
    assert_eq!(key(&cfg, "tiny").unwrap(), "pre-u-mid-x");
    // Pi keeps `${...}` with an invalid name literally, `$` inside included
    dir.write("models.json", &local("${a$X}"));
    let cfg = dir.config(&[("X", "x")]);
    assert_eq!(key(&cfg, "tiny").unwrap(), "${a$X}");
}

#[cfg(unix)]
#[test]
fn command_key_needs_success() {
    let dir = Dir::new();
    dir.write("models.json", &local("!echo out; exit 3"));
    let err = key(&dir.config(&[]), "tiny").unwrap_err().to_string();
    assert!(err.contains("!command"), "{err}");
}

#[cfg(unix)]
#[test]
fn command_key_times_out_after_ten_seconds() {
    let dir = Dir::new();
    dir.write("models.json", &local("!sleep 15; echo late"));
    let started = std::time::Instant::now();
    let err = key(&dir.config(&[]), "tiny").unwrap_err().to_string();
    assert!(err.contains("!command"), "{err}");
    let elapsed = started.elapsed();
    assert!(elapsed >= std::time::Duration::from_secs(10), "{elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(14), "{elapsed:?}");
}

#[test]
fn custom_model_defaults_come_from_the_matching_model() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"mix": {"models": [
            {"id": "m1", "api": "anthropic-messages", "baseUrl": "http://one"},
            {"id": "m2", "api": "openai-completions", "baseUrl": "http://two"},
            {"id": "m3"},
            {"id": "m4", "api": "anthropic-messages"},
            {"id": "m1", "name": "Again"},
        ]}}}),
    );
    let cfg = dir.config(&[]);
    let model = |id: &str| cfg.resolve(Some(&format!("mix/{id}"))).unwrap().model;
    // no api: the provider's first openai-completions model
    let m3 = model("m3");
    assert_eq!(
        (m3.api.as_str(), m3.base_url.as_str()),
        ("openai-completions", "http://two")
    );
    // own api: a model with that api gives the base URL
    assert_eq!(model("m4").base_url, "http://one");
    // a redefined id takes the defaults of the model it replaces
    let m1 = model("m1");
    assert_eq!(
        (m1.name.as_str(), m1.api.as_str(), m1.base_url.as_str()),
        ("Again", "anthropic-messages", "http://one")
    );
}

#[test]
fn enabled_model_globs() {
    let dir = Dir::new();
    let env = [("ANTHROPIC_API_KEY", "k")];
    dir.write("settings.json", &json!({"enabledModels": ["*haiku-5*"]}));
    assert_eq!(picked(&dir.config(&env), None), "anthropic/claude-haiku-5-5");
    dir.write(
        "settings.json",
        &json!({"enabledModels": ["anthropic/claude-haiku-5-5*"]}),
    );
    assert_eq!(picked(&dir.config(&env), None), "anthropic/claude-haiku-5-5");
}

#[test]
fn longest_provider_prefix_wins() {
    let dir = Dir::new();
    let p = |model: &str| json!({"baseUrl": "http://p", "api": "openai-completions", "models": [{"id": model}]});
    dir.write(
        "models.json",
        &json!({"providers": {"A/b": p("m"), "a": p("z"), "anthropic/eu": p("m")}}),
    );
    let cfg = dir.config(&[]);
    assert_eq!(picked(&cfg, Some("a/b/m")), "A/b/m");
    assert_eq!(picked(&cfg, Some("anthropic/eu/m")), "anthropic/eu/m");
}

#[test]
fn provider_literal_id_with_a_slash_beats_its_fuzzy_matches() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"or": {"baseUrl": "http://p", "api": "openai-completions",
                                     "models": [{"id": "or/m"}, {"id": "zm"}]}}}),
    );
    assert_eq!(picked(&dir.config(&[]), Some("or/m")), "or/or/m");
}

#[test]
fn same_raw_id_on_named_and_other_provider() {
    let dir = Dir::new();
    let p = |key: Option<&str>| {
        let mut v = json!({"baseUrl": "http://p", "api": "openai-completions", "models": [{"id": "pa/x"}]});
        if let Some(k) = key {
            v["apiKey"] = json!(k);
        }
        v
    };
    dir.write(
        "models.json",
        &json!({"providers": {"pa": p(None), "pb": p(Some("$PB_KEY"))}}),
    );
    // the named provider cannot serve it, the other one can: the other wins
    assert_eq!(picked(&dir.config(&[("PB_KEY", "k")]), Some("pa/x")), "pb/pa/x");
    // nobody can: the named one wins
    assert_eq!(picked(&dir.config(&[]), Some("pa/x")), "pa/pa/x");
}
