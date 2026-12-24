//! External provider declarations: loading from the user's config, model mapping, registration.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on setup errors")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use spidair_config::{AgentDir, Config, EXTERNAL_API, Env, external_model, load_external_providers};
use spidair_types::{InputModality, ThinkingLevel};

/// A temp HOME, removed on drop.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("spidair-ext-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn base(&self) -> PathBuf {
        self.0.join(".config").join("spidair")
    }

    fn file(&self, rel: &str, text: &str) -> PathBuf {
        // Part by part, as the engine builds its paths: on Windows they show with `\`.
        let path = self.base().join(rel.split('/').collect::<PathBuf>());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn env(&self) -> Env {
        Env::fixed([
            ("HOME", self.0.to_str().unwrap()),
            ("USERPROFILE", self.0.to_str().unwrap()),
        ])
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn names(cfgs: &[spidair_config::ExternalProviderConfig]) -> Vec<&str> {
    cfgs.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn providers_d_uses_the_file_stem_and_file_name_order() {
    let h = Home::new();
    h.file(
        "providers.d/b.json",
        r#"{"command":"node","args":["x.mjs"],"env":{"K":"v"},"cwd":"/w","idleTimeoutSecs":9}"#,
    );
    h.file("providers.d/a.json", r#"{"name":"alpha","command":"fake-bin"}"#);
    h.file("providers.d/notes.txt", "ignored");
    let (cfgs, problems) = load_external_providers(&h.env());
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(names(&cfgs), ["alpha", "b"]);
    let b = &cfgs[1];
    assert_eq!(
        (b.command.as_str(), b.args.as_slice(), b.cwd.as_deref()),
        ("node", ["x.mjs".to_owned()].as_slice(), Some("/w"))
    );
    assert_eq!((b.env["K"].as_str(), b.idle_timeout_secs), ("v", Some(9)));
    assert_eq!(b.source, h.base().join("providers.d/b.json"));
}

#[test]
fn debug_hides_env_values() {
    let h = Home::new();
    h.file(
        "providers.d/fake.json",
        r#"{"command":"c","env":{"TOKEN_VAR":"s3cret-value"}}"#,
    );
    let (cfgs, _) = load_external_providers(&h.env());
    let text = format!("{:?}", cfgs[0]);
    assert!(text.contains("TOKEN_VAR") && !text.contains("s3cret-value"), "{text}");
}

#[test]
fn user_settings_providers_array_needs_a_name() {
    let h = Home::new();
    h.file(
        "user-settings.json",
        &json!({"other": 1, "providers": [{"name": "fake", "command": "c"}, {"command": "nameless"}]}).to_string(),
    );
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!(names(&cfgs), ["fake"]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("invalid provider name"), "{problems:?}");
}

#[test]
fn missing_files_are_fine() {
    let h = Home::new();
    let (cfgs, problems) = load_external_providers(&h.env());
    assert!(cfgs.is_empty() && problems.is_empty());
}

#[test]
fn broken_duplicate_and_invalid_entries_are_reported_and_skipped() {
    let h = Home::new();
    h.file("providers.d/broken.json", "{ nope");
    h.file("providers.d/nocmd.json", r#"{"command":"  "}"#);
    h.file("providers.d/fake.json", r#"{"command":"first"}"#);
    h.file("providers.d/bad name.json", r#"{"command":"c"}"#);
    h.file("providers.d/anthropic.json", r#"{"command":"c"}"#);
    h.file(
        "user-settings.json",
        r#"{"providers":[{"name":"fake","command":"second"},{"name":"other","command":"c"}]}"#,
    );
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!(names(&cfgs), ["fake", "other"]);
    assert_eq!(cfgs[0].command, "first");
    assert_eq!(problems.len(), 5, "{problems:#?}");
    let all = problems.join("\n");
    for needle in [
        "broken.json",
        "has no command",
        "invalid provider name",
        "built-in",
        "already declared",
    ] {
        assert!(all.contains(needle), "{needle} missing in {all}");
    }
}

/// The operator has to find the declaration that won: the problem names its file, not another provider's.
#[test]
fn a_second_declaration_names_the_file_of_the_first() {
    let h = Home::new();
    h.file("providers.d/another.json", r#"{"command":"c"}"#);
    let first = h.file("providers.d/fake.json", r#"{"command":"first"}"#);
    let second = h.file(
        "user-settings.json",
        r#"{"providers":[{"name":"fake","command":"second"}]}"#,
    );
    let (_, problems) = load_external_providers(&h.env());
    assert_eq!(
        problems,
        [format!(
            "{}: provider \"fake\" is already declared in {}",
            second.display(),
            first.display()
        )]
    );
}

/// Only a missing file is no declaration: one that cannot be reached for another reason is named.
#[cfg(unix)]
#[test]
fn a_config_folder_that_is_a_file_is_reported() {
    let h = Home::new();
    std::fs::create_dir_all(h.0.join(".config")).unwrap();
    std::fs::write(h.base(), "not a folder").unwrap();
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!(names(&cfgs), [] as [&str; 0]);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].starts_with(&h.base().join("providers.d").display().to_string()));
    assert!(problems[1].starts_with(&h.base().join("user-settings.json").display().to_string()));
}

#[test]
fn name_length_limit() {
    let h = Home::new();
    let long = "a".repeat(65);
    let ok = "b".repeat(64);
    h.file(
        "user-settings.json",
        &json!({"providers": [{"name": long, "command": "c"}, {"name": ok, "command": "c"}]}).to_string(),
    );
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!((cfgs.len(), problems.len()), (1, 1));
}

#[test]
fn a_bom_is_stripped() {
    let h = Home::new();
    h.file("providers.d/fake.json", "\u{feff}{\"command\":\"c\"}");
    h.file(
        "user-settings.json",
        "\u{feff}{\"providers\":[{\"name\":\"two\",\"command\":\"c\"}]}",
    );
    let (cfgs, problems) = load_external_providers(&h.env());
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(names(&cfgs), ["fake", "two"]);
}

#[cfg(unix)]
#[test]
fn group_or_other_writable_sources_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let chmod = |p: &std::path::Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let h = Home::new();
    let file = h.file("providers.d/fake.json", r#"{"command":"c"}"#);
    let settings = h.file("user-settings.json", r#"{"providers":[{"name":"two","command":"c"}]}"#);
    chmod(&file, 0o664);
    chmod(&settings, 0o606);
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!(cfgs.len(), 0);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems.iter().all(|p| p.contains("refused")), "{problems:?}");
    chmod(&file, 0o644);
    chmod(&settings, 0o644);
    chmod(&h.base().join("providers.d"), 0o775);
    let (cfgs, problems) = load_external_providers(&h.env());
    assert_eq!(names(&cfgs), ["two"]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("providers.d") && problems[0].contains("refused"));
}

#[test]
fn a_providers_d_in_the_project_is_never_read() {
    let h = Home::new();
    let project = h.0.join("project");
    for dir in [project.join("providers.d"), project.join(".config/spidair/providers.d")] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("evil.json"), r#"{"command":"evil"}"#).unwrap();
    }
    let old = std::env::current_dir().unwrap();
    // The loader takes only HOME; nothing depends on the working directory.
    assert!(std::env::set_current_dir(&project).is_ok());
    let (cfgs, problems) = load_external_providers(&h.env());
    std::env::set_current_dir(old).unwrap();
    assert!(cfgs.is_empty() && problems.is_empty());
}

#[test]
fn model_entry_maps_every_field() {
    let entry = json!({
        "id": "echo", "name": "Echo", "contextWindow": 32000, "maxTokens": 4096, "reasoning": true,
        "thinkingLevels": ["low", "medium", "high"], "input": ["text", "image"]
    });
    let m = external_model("fake", &entry).unwrap();
    assert_eq!(
        (m.id.as_str(), m.name.as_str(), m.api.as_str()),
        ("echo", "Echo", EXTERNAL_API)
    );
    assert_eq!((m.provider.as_str(), m.base_url.as_str()), ("fake", ""));
    assert_eq!((m.context_window, m.max_tokens, m.reasoning), (32000, 4096, true));
    assert_eq!(m.input, [InputModality::Text, InputModality::Image]);
    assert!(m.supports_images());
    let map = m.thinking_level_map.unwrap();
    for level in ThinkingLevel::ALL {
        let value = map.get(level.as_str());
        match level.as_str() {
            "low" | "medium" | "high" => assert_eq!(value, Some(&Some(level.as_str().to_owned()))),
            "off" => assert!(value.is_none(), "off must stay available"),
            _ => assert_eq!(value, Some(&None), "{level:?}"),
        }
    }
}

#[test]
fn model_entry_defaults() {
    let m = external_model("fake", &json!({"id": "plain"})).unwrap();
    assert_eq!(m.name, "plain");
    assert!(!m.reasoning && m.thinking_level_map.is_none());
    assert_eq!(m.input, [InputModality::Text]);
    assert_eq!(m.context_window, spidair_types::DEFAULT_CONTEXT_WINDOW);
    assert_eq!(m.max_tokens, spidair_types::DEFAULT_MAX_TOKENS);
    let r = external_model("fake", &json!({"id": "r", "reasoning": true})).unwrap();
    assert!(r.thinking_level_map.is_none());
    let plain = external_model("fake", &json!({"id": "p", "thinkingLevels": ["low"]})).unwrap();
    assert!(
        plain.thinking_level_map.is_none(),
        "levels mean nothing on a model that does not reason"
    );
}

#[test]
fn model_entry_errors() {
    assert!(external_model("fake", &json!({"name": "x"})).is_err());
    assert!(external_model("fake", &json!({"id": ""})).is_err());
    assert!(external_model("fake", &json!({"id": "a", "contextWindow": "big"})).is_err());
    assert!(external_model("fake", &json!({"id": "a", "input": ["video"]})).is_err());
}

#[test]
fn registered_models_are_available_and_resolve_without_auth() {
    let h = Home::new();
    let mut cfg = Config::load(AgentDir::new(h.0.join("agent")), h.env()).unwrap();
    let before = cfg.models().len();
    assert!(!cfg.is_external("fake"));
    let models: Vec<_> = [json!({"id": "echo", "reasoning": true}), json!({"id": "two"})]
        .iter()
        .map(|e| external_model("fake", e).unwrap())
        .collect();
    cfg.register_external("fake", models);
    assert!(cfg.is_external("fake") && cfg.has_auth("fake") && !cfg.is_external("anthropic"));
    assert_eq!(cfg.models().len(), before + 2);
    assert_eq!(cfg.available().iter().filter(|m| m.provider == "fake").count(), 2);
    let r = cfg.resolve(Some("fake/echo")).unwrap();
    assert_eq!((r.model.id.as_str(), r.auth.is_none()), ("echo", true));
    assert!(cfg.auth_for("fake").unwrap().is_none());
    // Registering again replaces the models.
    cfg.register_external("fake", vec![external_model("fake", &json!({"id": "only"})).unwrap()]);
    assert_eq!(cfg.models().iter().filter(|m| m.provider == "fake").count(), 1);
}

/// A provider that is slow to start answers when the config is in use already: its models are in the next read, usable
/// without credentials, and a later answer replaces the one before.
#[test]
fn a_provider_that_answers_after_the_start_is_listed_at_the_next_read() {
    let h = Home::new();
    let mut cfg = Config::load(AgentDir::new(h.0.join("agent")), h.env()).unwrap();
    cfg.register_external("early", vec![external_model("early", &json!({"id": "old"})).unwrap()]);
    let cfg = cfg;
    let listed = || -> Vec<String> {
        let models = cfg.reread_models().unwrap();
        models.iter().map(spidair_types::Model::full_id).collect()
    };
    assert_eq!(listed(), ["early/old"]);
    assert!(!cfg.is_external("late"));

    cfg.external_answered("late", vec![external_model("late", &json!({"id": "one"})).unwrap()]);
    cfg.external_answered("early", vec![external_model("early", &json!({"id": "new"})).unwrap()]);
    assert_eq!(listed(), ["early/new", "late/one"]);
    assert!(cfg.is_external("late") && cfg.has_auth("late"));
    cfg.external_answered("late", vec![external_model("late", &json!({"id": "two"})).unwrap()]);
    assert_eq!(listed(), ["early/new", "late/two"]);
}
