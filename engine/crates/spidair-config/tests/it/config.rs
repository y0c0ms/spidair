//! Model and credential resolution against fake agent dirs.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on setup errors"
)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use spidair_config::{AgentDir, AuthSource, Config, Env, Settings};
use spidair_types::{Secret, ThinkingLevel};

pub(crate) const KEY: &str = "sk-test-never-shown";

/// A temp agent dir, removed on drop. Shared with the `models_dev` tests.
pub(crate) struct Dir(pub(crate) PathBuf);

impl Dir {
    pub(crate) fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("spidair-config-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn write(&self, name: &str, value: &Value) -> &Self {
        std::fs::write(self.0.join(name), value.to_string()).unwrap();
        self
    }

    /// A config over this dir. The models.dev source is off unless the test names it: no test may reach the network,
    /// and a test that wants the source points `SPIDAIR_MODELS_DEV_URL` at its own server.
    pub(crate) fn config(&self, env: &[(&str, &str)]) -> Config {
        let models_dev = spidair_config::MODELS_DEV_URL;
        let env: Vec<(&str, &str)> = if env.iter().any(|(k, _)| *k == models_dev) {
            env.to_vec()
        } else {
            env.iter()
                .copied()
                .chain(std::iter::once((models_dev, "off")))
                .collect()
        };
        Config::load(AgentDir::new(&self.0), Env::fixed(env)).unwrap()
    }

    /// A config whose discovery catalog (`SPIDAIR_MODEL_PROFILES`) is one provider at `base`, with a stored key so its
    /// models count as available.
    fn with_discovery(&self, base: &str, provider: &str) -> Config {
        self.write("auth.json", &json!({ provider: { "type": "api_key", "key": KEY } }));
        let catalog = self.0.join("model-profiles.json");
        let entry = json!({ "baseUrl": format!("{base}/v1"), "discovery": true });
        std::fs::write(&catalog, json!({ "providers": { provider: entry } }).to_string()).unwrap();
        let catalog = catalog.to_str().unwrap().to_owned();
        self.config(&[("SPIDAIR_MODEL_PROFILES", catalog.as_str())])
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now_ms() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(d.as_millis()).unwrap()
}

fn local(api_key: Option<&str>) -> Value {
    let mut p = json!({
        "baseUrl": "http://127.0.0.1:1/v1", "api": "openai-completions",
        "models": [{"id": "qwen-big", "reasoning": true}, {"id": "tiny", "name": "Tiny Local"}]
    });
    if let Some(k) = api_key {
        p["apiKey"] = json!(k);
    }
    json!({"providers": {"local": p}})
}

fn key(auth: Option<&AuthSource>) -> &str {
    &auth.expect("auth").token().0
}

#[test]
fn agent_dir_env_overrides_and_default() {
    // The code makes env paths absolute (`std::path::absolute`), so the expectations are too: `/h` is `D:\h` on
    // Windows, and a bare `/child` is `D:\child`. On Unix these are the same paths as before.
    let abs = |p: &str| std::path::absolute(p).unwrap();
    let h = abs("/h");
    let home_str = h.to_str().unwrap();
    let child = abs("/child");
    let child_str = child.to_str().unwrap();
    let home = Env::fixed([("HOME", home_str)]);
    assert_eq!(
        AgentDir::locate_in(&home).unwrap().path(),
        h.join(".config").join("spidair").join("agent")
    );
    let env = Env::fixed([("HOME", home_str), ("SPIDAIR_CODING_AGENT_DIR", child_str)]);
    assert_eq!(AgentDir::locate_in(&env).unwrap().path(), child);
    let env = Env::fixed([
        ("HOME", home_str),
        ("SPIDAIR_AGENT_DIR", "~/agent"),
        ("SPIDAIR_CODING_AGENT_DIR", child_str),
    ]);
    assert_eq!(AgentDir::locate_in(&env).unwrap().path(), h.join("agent"));
    let env = Env::fixed([("HOME", home_str), ("SPIDAIR_AGENT_DIR", "~/.pi/agent")]);
    assert!(AgentDir::locate_in(&env).unwrap_err().to_string().contains(".pi/agent"));
    assert!(AgentDir::locate_in(&Env::fixed([("SPIDAIR_AGENT_DIR", "/x")])).is_err());
    let env = Env::fixed([("HOME", home_str), ("SPIDAIR_AGENT_DIR", "")]);
    assert_eq!(
        AgentDir::locate_in(&env).unwrap().path(),
        h.join(".config").join("spidair").join("agent")
    );
    assert!(AgentDir::locate().is_ok() || std::env::var_os("HOME").is_none());
    assert!(Env::process().get("SPIDAIR_SURELY_UNSET_VARIABLE").is_none());
}

#[test]
fn paste_file_block_is_exposed_raw() {
    let dir = Dir::new();
    assert_eq!(dir.config(&[]).settings().paste_file, Value::Null);
    dir.write("settings.json", &json!({"defaultProvider": "anthropic"}));
    assert_eq!(dir.config(&[]).settings().paste_file, Value::Null);
    dir.write("settings.json", &json!({"paste-file": {"minLines": 12, "ask": false}}));
    assert_eq!(
        dir.config(&[]).settings().paste_file,
        json!({"minLines": 12, "ask": false})
    );
}

#[test]
fn loop_block_is_exposed_raw() {
    let dir = Dir::new();
    assert_eq!(dir.config(&[]).settings().loop_settings, Value::Null);
    dir.write("settings.json", &json!({"defaultProvider": "anthropic"}));
    assert_eq!(dir.config(&[]).settings().loop_settings, Value::Null);
    dir.write(
        "settings.json",
        &json!({"loop": {"mode": "compact", "conditionTimeoutMs": 5000}}),
    );
    assert_eq!(
        dir.config(&[]).settings().loop_settings,
        json!({"mode": "compact", "conditionTimeoutMs": 5000})
    );
}

#[test]
fn settings_and_sessions_dir() {
    let dir = Dir::new();
    let cfg = dir.config(&[("HOME", "/h")]);
    assert_eq!(cfg.settings(), &Settings::default());
    assert_eq!(cfg.dir().path(), dir.0.as_path());
    // Pi's layout: the cwd made absolute, then `/`, `\` and `:` become `-` (on Windows the drive is kept: D--work).
    #[cfg(windows)]
    let encoded = {
        let drive = std::env::current_dir().unwrap().to_string_lossy()[..1].to_owned();
        format!("--{drive}--work-my-proj--")
    };
    #[cfg(not(windows))]
    let encoded = "--work-my-proj--".to_owned();
    assert_eq!(
        cfg.sessions_dir(Path::new("/work/my:proj")).unwrap(),
        dir.0.join("sessions").join(encoded)
    );
    dir.write(
        "settings.json",
        &json!({"defaultProvider": "anthropic", "defaultModel": "claude-haiku-5-5",
                "defaultThinkingLevel": "high", "sessionDir": "~/s", "theme": "x"}),
    );
    let cfg = dir.config(&[("HOME", "/h")]);
    let s = cfg.settings();
    assert_eq!(s.default_provider.as_deref(), Some("anthropic"));
    assert_eq!(s.thinking_level(), Some(ThinkingLevel::High));
    assert_eq!(cfg.sessions_dir(Path::new("/w")).unwrap(), Path::new("/h/s"));
    let cfg = dir.config(&[("HOME", "/h"), ("SPIDAIR_CODING_AGENT_SESSION_DIR", "/env/s")]);
    assert_eq!(cfg.sessions_dir(Path::new("/w")).unwrap(), Path::new("/env/s"));
    dir.write("settings.json", &json!({"defaultThinkingLevel": "ultra"}));
    assert_eq!(dir.config(&[]).settings().thinking_level(), None);
}

/// A `settings.json` cut by a power cut is not valid JSON: the engine still starts on the defaults, the file is left
/// as it is, and the reason is a startup notice.
#[test]
fn config_broken_settings_fall_back_to_defaults() {
    let dir = Dir::new();
    std::fs::write(dir.0.join("settings.json"), "{\"defaultProvider\": \"anth").unwrap();
    let cfg = Config::load(AgentDir::new(&dir.0), Env::fixed::<&str, &str>([])).expect("a broken settings.json starts");
    assert_eq!(cfg.settings().default_provider, None, "the defaults are used");
    assert_eq!(
        std::fs::read_to_string(dir.0.join("settings.json")).unwrap(),
        "{\"defaultProvider\": \"anth",
        "the file is left as it is"
    );
    let notices = spidair_types::take_startup_notices();
    assert!(
        notices
            .iter()
            .any(|n| n.starts_with("ignoring settings.json, using defaults")),
        "{notices:?}"
    );
}

/// One value of the wrong type turned the hooks, the budget and plan mode off with everything else.
#[test]
fn a_bad_setting_costs_that_setting_only() {
    let dir = Dir::new();
    let hook = |command: &str| json!({"type": "command", "command": command});
    dir.write(
        "settings.json",
        &json!({
            "defaultProvider": "anthropic",
            "enabledModels": null,
            "planMode": "yes",
            "hooks": {
                "PreToolUse": [
                    {"matcher": "bash", "hooks": [hook("first"), {"command": "slow", "timeout": 1.5}, hook("last")]},
                    {"matcher": 7, "hooks": [hook("lost")]},
                ],
                "Stop": null,
            },
            "budget": {"run": {"maxTurn": 3, "maxCost": 2.5}, "session": {"maxTurns": 9}},
        }),
    );
    let cfg = dir.config(&[]);
    let settings = cfg.settings();
    assert_eq!(settings.default_provider.as_deref(), Some("anthropic"));
    assert!(settings.plan_mode, "what cannot be read does not turn plan mode off");
    let commands: Vec<_> = settings
        .hooks
        .pre_tool_use
        .iter()
        .flat_map(|g| &g.hooks)
        .map(|h| h.command.as_str())
        .collect();
    assert_eq!(commands, ["first", "last"]);
    assert_eq!(settings.budget.run.max_cost_usd, Some(2.5));
    assert_eq!(settings.budget.session.max_turns, Some(9));
    assert!(cfg.unreadable_limit().is_some());
    let notices = spidair_types::take_startup_notices();
    for effect in [
        "`enabledModels` is left out",
        "plan mode is on",
        "a part of `hooks` is left out",
        "a part of `budget` is left out",
    ] {
        let named = notices
            .iter()
            .filter(|n| n.starts_with(&format!("settings.json: {effect}")));
        assert_eq!(named.count(), 1, "{effect}: {notices:?}");
    }
}

/// A hook of another type has no `command`: it is skipped when it would run, and is no fault of the file.
#[test]
fn a_hook_of_another_type_keeps_the_settings() {
    let dir = Dir::new();
    dir.write(
        "settings.json",
        &json!({"planMode": true, "hooks": {"PreToolUse": [{"hooks": [{"type": "prompt", "prompt": "x"}]}]}}),
    );
    let cfg = dir.config(&[]);
    assert!(cfg.settings().plan_mode && cfg.unreadable_limit().is_none());
    assert_eq!(cfg.settings().hooks.pre_tool_use[0].hooks[0].kind, "prompt");
}

#[test]
fn credential_order_auth_json_then_models_json_then_env() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("$LOCAL_KEY")));
    let env = [("LOCAL_KEY", "from-models-json"), ("ANTHROPIC_API_KEY", "from-env")];
    // models.json apiKey template
    let r = dir.config(&env).resolve(Some("local/tiny")).unwrap();
    assert_eq!(key(r.auth.as_ref()), "from-models-json");
    assert!(!r.auth_header);
    // a stored key owns the provider
    dir.write(
        "auth.json",
        &json!({"local": {"type": "api_key", "key": "${STORED}-x", "env": {"STORED": "stored"}},
                "anthropic": {"type": "api_key"}}),
    );
    let cfg = dir.config(&env);
    assert_eq!(key(cfg.resolve(Some("local/tiny")).unwrap().auth.as_ref()), "stored-x");
    // a stored entry without key falls back to the provider's env vars
    let r = cfg.resolve(Some("anthropic/claude-haiku-5-5")).unwrap();
    assert_eq!(r.auth, Some(AuthSource::ApiKey(Secret("from-env".into()))));
    // env only, ANTHROPIC_OAUTH_TOKEN first as in Pi
    std::fs::remove_file(dir.0.join("auth.json")).unwrap();
    let cfg = dir.config(&[("ANTHROPIC_API_KEY", "b"), ("ANTHROPIC_OAUTH_TOKEN", "a")]);
    assert_eq!(key(cfg.resolve(Some("claude-haiku-5-5")).unwrap().auth.as_ref()), "a");
    // nothing configured: no credentials, the provider is not available
    let cfg = dir.config(&[]);
    assert!(!cfg.has_auth("anthropic") && !cfg.has_auth("local"));
    assert_eq!(cfg.available().len(), 0);
    let err = cfg.resolve(Some("local/tiny")).unwrap_err().to_string();
    assert!(err.contains("LOCAL_KEY"), "{err}");
    assert_eq!(cfg.resolve(Some("anthropic/claude-haiku-5-5")).unwrap().auth, None);
}

// `!command` keys run in the shell the product uses (`/bin/sh -c`, or `cmd /C` on Windows, see config_platform.rs).
// Both print `cmd-key`; FAIL_KEY writes a secret to stderr and exits 3.
#[cfg(windows)]
const PRINT_KEY: &str = "!echo cmd-key";
#[cfg(windows)]
const FAIL_KEY: &str = "!echo sk-leak 1>&2 & exit 3";
#[cfg(not(windows))]
const PRINT_KEY: &str = "!printf ' %s \\n' cmd-key";
#[cfg(not(windows))]
const FAIL_KEY: &str = "!echo sk-leak >&2; exit 3";

#[test]
fn literal_command_and_escapes() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some(KEY)));
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("local"));
    assert_eq!(key(cfg.resolve(Some("local/tiny")).unwrap().auth.as_ref()), KEY);
    dir.write("models.json", &local(Some("a$$b$!c${not valid}$")));
    let r = dir.config(&[]).resolve(Some("tiny")).unwrap();
    assert_eq!(key(r.auth.as_ref()), "a$b!c${not valid}$");
    dir.write("models.json", &local(Some(PRINT_KEY)));
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("local"));
    assert_eq!(key(cfg.resolve(Some("tiny")).unwrap().auth.as_ref()), "cmd-key");
    dir.write("models.json", &local(Some(FAIL_KEY)));
    let err = dir.config(&[]).resolve(Some("tiny")).unwrap_err().to_string();
    assert!(err.contains("!command") && !err.contains("sk-leak"), "{err}");
    let mut m = local(Some("x"));
    m["providers"]["local"]["authHeader"] = json!(true);
    dir.write("models.json", &m);
    assert!(dir.config(&[]).resolve(Some("tiny")).unwrap().auth_header);
}

/// Text around the variables stays in its place, a name may start with `_`, and `${...}` that is not a name is kept whole.
#[test]
fn a_key_template_keeps_the_text_around_its_variables() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("pre-${A_KEY}-mid-$_B-${not $A_KEY}$9")));
    let r = dir
        .config(&[("A_KEY", "aa"), ("_B", "bb")])
        .resolve(Some("local/tiny"))
        .unwrap();
    assert_eq!(key(r.auth.as_ref()), "pre-aa-mid-bb-${not $A_KEY}$9");
}

#[test]
fn oauth_valid_and_expired() {
    let dir = Dir::new();
    let login =
        |expires: i64| json!({"anthropic": {"type": "oauth", "access": KEY, "refresh": "r", "expires": expires}});
    let later = now_ms() + 3_600_000;
    dir.write("auth.json", &login(later));
    let r = dir
        .config(&[("ANTHROPIC_API_KEY", "env")])
        .resolve(Some("haiku"))
        .unwrap();
    assert_eq!(
        r.auth,
        Some(AuthSource::OAuthAccess {
            token: Secret(KEY.into()),
            expires_ms: later,
            store: dir.0.join("auth.json"),
        })
    );
    let shown = format!("{r:?}");
    assert!(!shown.contains(KEY), "{shown}");
    dir.write("auth.json", &login(now_ms() - 1000));
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("anthropic"));
    // An expired login still resolves: the provider setup refreshes it (oauth::fresh_login).
    assert!(matches!(
        cfg.resolve(Some("haiku")).unwrap().auth,
        Some(AuthSource::OAuthAccess { expires_ms, .. }) if expires_ms < now_ms()
    ));
    // an OAuth login for a provider without OAuth support gives no credentials
    dir.write("models.json", &local(None));
    dir.write(
        "auth.json",
        &json!({"local": {"type": "oauth", "access": KEY, "refresh": "r", "expires": later}}),
    );
    let cfg = dir.config(&[]);
    assert!(!cfg.has_auth("local"));
    assert_eq!(cfg.resolve(Some("tiny")).unwrap().auth, None);
}

#[test]
fn invalid_auth_json_never_shows_values() {
    let dir = Dir::new();
    for bad in [
        json!({"anthropic": {"type": "oauth", "access": KEY, "refresh": "r"}}),
        json!({"anthropic": {"type": "api_key", "key": 5, "note": KEY}}),
        json!({"anthropic": {"type": "api_key", "env": {"A": 1}}}),
        json!({"anthropic": {"type": "magic", "key": KEY}}),
        json!([KEY]),
    ] {
        dir.write("auth.json", &bad);
        let err = Config::load(AgentDir::new(&dir.0), Env::fixed::<&str, &str>([]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("auth.json") && !err.contains(KEY), "{err}");
    }
    std::fs::write(dir.0.join("auth.json"), format!("{{\"a\": \"{KEY}")).unwrap();
    let err = Config::load(AgentDir::new(&dir.0), Env::fixed::<&str, &str>([]))
        .unwrap_err()
        .to_string();
    assert!(!err.contains(KEY), "{err}");
}

#[test]
fn every_builtin_provider_reads_its_env_key() {
    let dir = Dir::new();
    for (provider, var) in [
        ("opencode", "OPENCODE_API_KEY"),
        ("opencode-go", "OPENCODE_API_KEY"),
        ("openai", "OPENAI_API_KEY"),
        ("google", "GEMINI_API_KEY"),
        ("openrouter", "OPENROUTER_API_KEY"),
        ("groq", "GROQ_API_KEY"),
        ("xai", "XAI_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("mistral", "MISTRAL_API_KEY"),
        ("cerebras", "CEREBRAS_API_KEY"),
    ] {
        let cfg = dir.config(&[(var, KEY)]);
        assert_eq!(
            key(cfg.auth_for(provider).unwrap().as_ref()),
            KEY,
            "{provider} from {var}"
        );
    }
}

#[test]
fn unreadable_credential_and_settings_files_are_errors() {
    for name in ["auth.json", "models.json", "models-store.json"] {
        let dir = Dir::new();
        std::fs::create_dir(dir.0.join(name)).unwrap();
        assert!(
            Config::load(AgentDir::new(&dir.0), Env::fixed::<&str, &str>([])).is_err(),
            "{name} that cannot be read"
        );
    }
    let dir = Dir::new();
    assert!(Settings::load(&dir.0).is_err(), "a directory is not settings.json");
    assert!(
        Settings::load(&dir.0.join("missing.json")).is_ok(),
        "a missing file gives the defaults"
    );
}

#[test]
fn opencode_zen_and_go_share_one_stored_key() {
    let dir = Dir::new();
    // A Go login only: Zen (`opencode`) uses it, and is available.
    dir.write(
        "auth.json",
        &json!({"opencode-go": {"type": "api_key", "key": "console-key"}}),
    );
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("opencode") && cfg.has_auth("opencode-go"));
    assert_eq!(key(cfg.auth_for("opencode").unwrap().as_ref()), "console-key");
    assert_eq!(key(cfg.auth_for("opencode-go").unwrap().as_ref()), "console-key");
    // And the reverse: a Zen login reaches Go.
    dir.write(
        "auth.json",
        &json!({"opencode": {"type": "api_key", "key": "zen-console-key"}}),
    );
    let cfg = dir.config(&[]);
    assert!(cfg.has_auth("opencode-go"));
    assert_eq!(key(cfg.auth_for("opencode-go").unwrap().as_ref()), "zen-console-key");
    // A provider's own key wins over its sibling's.
    dir.write(
        "auth.json",
        &json!({"opencode-go": {"type": "api_key", "key": "go-key"}, "opencode": {"type": "api_key", "key": "zen-key"}}),
    );
    let cfg = dir.config(&[]);
    assert_eq!(key(cfg.auth_for("opencode").unwrap().as_ref()), "zen-key");
    assert_eq!(key(cfg.auth_for("opencode-go").unwrap().as_ref()), "go-key");
    // No other provider borrows a key.
    dir.write(
        "auth.json",
        &json!({"opencode-go": {"type": "api_key", "key": "console-key"}}),
    );
    let cfg = dir.config(&[]);
    assert!(!cfg.has_auth("openai"));
    assert_eq!(cfg.auth_for("openai").unwrap(), None);
}

#[test]
fn opencode_go_key_is_not_sent_to_a_provider_with_its_own_host() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"opencode": {"baseUrl": "http://10.0.0.5/v1"}}}),
    );
    dir.write(
        "auth.json",
        &json!({"opencode-go": {"type": "api_key", "key": "go-key"}}),
    );
    let cfg = dir.config(&[]);
    assert!(
        cfg.auth_for("opencode").unwrap().is_none(),
        "a custom baseUrl borrows no key"
    );
    assert!(!cfg.has_auth("opencode"));
    assert_eq!(key(cfg.auth_for("opencode-go").unwrap().as_ref()), "go-key");
    dir.write(
        "models.json",
        &json!({"providers": {"opencode": {"apiKey": "zen-literal"}}}),
    );
    let cfg = dir.config(&[]);
    assert_eq!(key(cfg.auth_for("opencode").unwrap().as_ref()), "zen-literal");
}

#[test]
fn reload_auth_picks_up_a_changed_key() {
    let dir = Dir::new();
    dir.write(
        "auth.json",
        &json!({"openai": {"type": "api_key", "key": "first-key-value"}}),
    );
    let cfg = dir.config(&[]);
    assert_eq!(key(cfg.auth_for("openai").unwrap().as_ref()), "first-key-value");
    dir.write(
        "auth.json",
        &json!({"openai": {"type": "api_key", "key": "second-key-value"}}),
    );
    cfg.reload_auth().unwrap();
    assert_eq!(key(cfg.auth_for("openai").unwrap().as_ref()), "second-key-value");
}

#[test]
fn vertex_provider_never_takes_a_gemini_key() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"google": {"baseUrl": "http://127.0.0.1:1/v1", "api": "google-vertex", "models": [{"id": "gemini-x"}]}}}),
    );
    assert!(
        dir.config(&[("GEMINI_API_KEY", KEY)])
            .auth_for("google")
            .unwrap()
            .is_none()
    );
}

#[test]
#[cfg(not(windows))]
fn failing_or_hanging_command_key_gives_no_key() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("!printf s; exit 1")));
    let err = dir.config(&[]).resolve(Some("tiny")).unwrap_err().to_string();
    assert!(err.contains("!command"), "{err}");
    // The command gives up after COMMAND_TIMEOUT (10 s) and is killed; it must not wait for the 20 s sleep.
    dir.write("models.json", &local(Some("!sleep 20")));
    let started = std::time::Instant::now();
    let err = dir.config(&[]).resolve(Some("tiny")).unwrap_err().to_string();
    assert!(err.contains("!command"), "{err}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn matching_exact_fuzzy_prefix_and_thinking() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("k")));
    let cfg = dir.config(&[("ANTHROPIC_API_KEY", "k")]);
    let id = |p: &str| {
        let r = cfg.resolve(Some(p)).unwrap();
        (format!("{}/{}", r.model.provider, r.model.id), r.thinking)
    };
    assert_eq!(id("claude-sonnet-4-5").0, "anthropic/claude-sonnet-4-5");
    assert_eq!(
        id("ANTHROPIC/Claude-Sonnet-4-5-20250929").0,
        "anthropic/claude-sonnet-4-5-20250929"
    );
    // fuzzy: aliases before dated ids, then the highest id
    assert_eq!(id("sonnet-4-5").0, "anthropic/claude-sonnet-4-5");
    assert_eq!(id("opus").0, "anthropic/claude-opus-5-6");
    assert_eq!(id("anthropic/haiku").0, "anthropic/claude-haiku-5-5");
    assert_eq!(id("Tiny Local").0, "local/tiny");
    // thinking suffix; settings default; non-reasoning models are off
    assert_eq!(
        id("haiku:high"),
        ("anthropic/claude-haiku-5-5".into(), ThinkingLevel::High)
    );
    assert_eq!(id("local/qwen-big").1, ThinkingLevel::Medium);
    assert_eq!(id("tiny:high").1, ThinkingLevel::Off);
    assert!(cfg.resolve(Some("haiku:turbo")).is_err());
    assert!(cfg.resolve(Some("nope")).unwrap_err().to_string().contains("not found"));
}

#[test]
fn same_id_on_two_providers() {
    let dir = Dir::new();
    let mut m = local(Some("$LOCAL_KEY"));
    m["providers"]["other"] = json!({"baseUrl": "http://o/v1", "api": "openai-completions", "apiKey": "$OTHER_KEY",
                                      "models": [{"id": "tiny"}]});
    dir.write("models.json", &m);
    // both usable: ambiguous unless named
    let cfg = dir.config(&[("LOCAL_KEY", "l"), ("OTHER_KEY", "o")]);
    let err = cfg.resolve(Some("tiny")).unwrap_err().to_string();
    assert!(err.contains("local/tiny, other/tiny"), "{err}");
    assert_eq!(cfg.resolve(Some("other/tiny")).unwrap().model.provider, "other");
    assert!(cfg.resolve(Some("tin")).is_err());
    // credentials break the tie
    let cfg = dir.config(&[("OTHER_KEY", "o")]);
    assert_eq!(cfg.resolve(Some("tiny")).unwrap().model.provider, "other");
    assert_eq!(cfg.resolve(Some("tin")).unwrap().model.provider, "other");
    // a named but unusable provider still wins over none usable
    let cfg = dir.config(&[]);
    assert!(
        cfg.resolve(Some("local/tiny"))
            .unwrap_err()
            .to_string()
            .contains("LOCAL_KEY")
    );
}

/// The gateway `router` lists a model under the name `team/chat`, which is also how the model `chat` of provider `team` is
/// written.
#[test]
fn a_provider_and_model_name_goes_to_the_gateway_with_that_id_only_when_the_provider_has_no_key() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {
            "team": {"baseUrl": "http://t/v1", "api": "openai-completions", "apiKey": "$TEAM_KEY",
                     "models": [{"id": "chat"}]},
            "router": {"baseUrl": "http://r/v1", "api": "openai-completions", "apiKey": "$ROUTER_KEY",
                       "models": [{"id": "team/chat"}]}}}),
    );
    let id = |env: &[(&str, &str)]| {
        let r = dir.config(env).resolve(Some("team/chat")).unwrap();
        (r.model.provider, r.model.id)
    };
    assert_eq!(
        id(&[("TEAM_KEY", "t"), ("ROUTER_KEY", "r")]),
        ("team".into(), "chat".into())
    );
    assert_eq!(id(&[("ROUTER_KEY", "r")]), ("router".into(), "team/chat".into()));
    // With no key at all the provider that was named is the one the error is about.
    let err = dir.config(&[]).resolve(Some("team/chat")).unwrap_err().to_string();
    assert!(err.contains("TEAM_KEY"), "{err}");
}

/// Openrouter's own `openrouter/auto`: its id starts with the provider's name, and another id also contains `auto`.
#[test]
fn an_id_that_starts_with_its_providers_name_is_matched_whole_before_a_part_of_another() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"openrouter": {"baseUrl": "http://o/v1", "api": "openai-completions", "apiKey": "k",
            "models": [{"id": "openrouter/auto"}, {"id": "switchpoint/auto-router"}]}}}),
    );
    let r = dir.config(&[]).resolve(Some("openrouter/auto")).unwrap();
    assert_eq!(r.model.id, "openrouter/auto");
}

/// Of the providers `acme` and `acme/eu`, `acme/eu/m1` names the second, whichever was registered first.
#[test]
fn the_longest_provider_name_that_fits_is_the_one_meant() {
    let provider =
        json!({"baseUrl": "http://a/v1", "api": "openai-completions", "apiKey": "k", "models": [{"id": "m1"}]});
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"acme": provider, "acme/eu": provider}}),
    );
    let r = dir.config(&[]).resolve(Some("acme/eu/m1")).unwrap();
    assert_eq!(r.model.provider, "acme/eu");

    let dir = Dir::new();
    dir.write("models.json", &json!({"providers": {"acme/eu": provider}}));
    let mut cfg = dir.config(&[]);
    let short = spidair_config::external_model("acme", &json!({"id": "m1"})).unwrap();
    cfg.register_external("acme", vec![short]);
    assert_eq!(cfg.resolve(Some("acme/eu/m1")).unwrap().model.provider, "acme/eu");
    assert_eq!(cfg.resolve(Some("acme/m1")).unwrap().model.provider, "acme");
}

#[test]
fn default_model_like_a_new_node_session() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("k")));
    let pick = |dir: &Dir, env: &[(&str, &str)]| {
        let r = dir.config(env).resolve(None).unwrap();
        (format!("{}/{}", r.model.provider, r.model.id), r.thinking)
    };
    // no settings: provider default, else first available
    assert_eq!(pick(&dir, &[("ANTHROPIC_API_KEY", "k")]).0, "anthropic/claude-opus-5-5");
    assert_eq!(pick(&dir, &[]).0, "local/qwen-big");
    // saved default with credentials
    dir.write(
        "settings.json",
        &json!({"defaultProvider": "anthropic", "defaultModel": "claude-sonnet-5-5", "defaultThinkingLevel": "low"}),
    );
    let env = [("ANTHROPIC_API_KEY", "k")];
    assert_eq!(
        pick(&dir, &env),
        ("anthropic/claude-sonnet-5-5".into(), ThinkingLevel::Low)
    );
    assert_eq!(pick(&dir, &[]).0, "local/qwen-big");
    // enabled models: first usable one, unless the saved default is among them
    dir.write(
        "settings.json",
        &json!({"enabledModels": ["nothing-matches", "anthropic/claude-haiku-5-5:high", "local/tiny"]}),
    );
    assert_eq!(
        pick(&dir, &env),
        ("anthropic/claude-haiku-5-5".into(), ThinkingLevel::High)
    );
    assert_eq!(pick(&dir, &[]).0, "local/tiny");
    dir.write(
        "settings.json",
        &json!({"enabledModels": ["*haiku-5*", "local/*"], "defaultProvider": "local", "defaultModel": "tiny"}),
    );
    assert_eq!(pick(&dir, &env).0, "local/tiny");
    dir.write(
        "settings.json",
        &json!({"enabledModels": ["anthropic/claude-?aiku-5-5"]}),
    );
    assert_eq!(pick(&dir, &env).0, "anthropic/claude-haiku-5-5");
    std::fs::remove_file(dir.0.join("models.json")).unwrap();
    let err = dir.config(&[]).resolve(None).unwrap_err().to_string();
    assert!(err.contains("no model has credentials"), "{err}");
    // The interactive screen stands on the model a start with every key would pick, without a key.
    let first = dir.config(&[]).unconnected().unwrap();
    assert_eq!(first.model.provider, "anthropic");
    assert!(first.auth.is_none());
    assert!(
        dir.config(&[("ANTHROPIC_API_KEY", "k")]).unconnected().is_none(),
        "a key is there: an ordinary start"
    );
}

#[test]
fn models_store_overlay_and_overrides() {
    let dir = Dir::new();
    let new = json!({"id": "claude-haiku-9", "name": "Haiku 9", "api": "anthropic-messages", "provider": "x",
                     "baseUrl": "https://api.anthropic.com", "contextWindow": 1, "maxTokens": 1, "type": "chat"});
    let mut changed = new.clone();
    changed["id"] = json!("claude-opus-5-5");
    changed["name"] = json!("Changed");
    let image = json!({"id": "img", "type": "image"});
    let store = |t: i64| json!({"anthropic": {"lastModified": t, "models": [new, changed, image, {"id": 1}]}});
    dir.write("models-store.json", &store(1));
    let cfg = dir.config(&[]);
    assert!(!cfg.models().iter().any(|m| m.id == "claude-haiku-9"));
    let builtin = cfg.models().len();
    dir.write("models-store.json", &store(i64::MAX));
    let cfg = dir.config(&[]);
    assert_eq!(cfg.models().len(), builtin + 1);
    let opus = cfg.resolve(Some("anthropic/claude-opus-5-5")).unwrap().model;
    assert_eq!(opus.name, "Changed");
    assert_eq!(cfg.resolve(Some("claude-haiku-9")).unwrap().model.provider, "anthropic");

    dir.write(
        "models.json",
        &json!({"providers": {"anthropic": {
            "baseUrl": "https://proxy", "compat": {"extra": 1},
            "models": [{"id": "claude-custom", "subagent": false}, {"id": "claude-chat"}],
            "modelOverrides": {"claude-sonnet-5-5": {"contextWindow": 7, "cost": {"cacheRead": 0.25},
                                                    "thinkingLevelMap": {"off": "none"}, "ignored": 1,
                                                    "subagent": false}}}}}),
    );
    let cfg = dir.config(&[]);
    let sonnet = cfg.resolve(Some("anthropic/claude-sonnet-5-5")).unwrap().model;
    assert_eq!((sonnet.context_window, sonnet.base_url.as_str()), (7, "https://proxy"));
    assert!((sonnet.cost.cache_read - 0.25).abs() < 1e-9 && sonnet.cost.output > 0.0);
    assert_eq!(sonnet.compat.as_ref().unwrap()["extra"], json!(1));
    assert!(sonnet.extra.get("ignored").is_none());
    let custom = cfg.resolve(Some("anthropic/claude-custom")).unwrap().model;
    assert_eq!(
        (custom.api.as_str(), custom.base_url.as_str()),
        ("anthropic-messages", "https://proxy")
    );
    // The capability flag of `models.json`, on the model's own entry and as an override of a built-in model.
    assert!(subagent_flags(&cfg));

    dir.write("models.json", &json!({"providers": {"bad": {"models": [{"id": "m"}]}}}));
    assert!(Config::load(AgentDir::new(&dir.0), Env::fixed::<&str, &str>([])).is_err());
}

/// A model added to a built-in provider that speaks several APIs is called where its kind is served: the API of the
/// built-in model it replaces, else the address of the API it names, else chat completions.
#[test]
fn a_model_added_to_a_builtin_provider_takes_the_address_of_its_api() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"opencode-go": {"models": [
            {"id": "glm-5.3"}, {"id": "team-claude", "api": "anthropic-messages"}, {"id": "team-chat"}]}}}),
    );
    let cfg = dir.config(&[]);
    let wire = |id: &str| {
        let model = cfg.resolve(Some(&format!("opencode-go/{id}"))).unwrap().model;
        (model.api, model.base_url)
    };
    let chat = (
        "openai-completions".to_owned(),
        "https://opencode.ai/inference/go/openai/v1".to_owned(),
    );
    let claude = (
        "anthropic-messages".to_owned(),
        "https://opencode.ai/inference/go/anthropic".to_owned(),
    );
    assert_eq!(wire("glm-5.3"), chat);
    assert_eq!(wire("team-claude"), claude);
    assert_eq!(wire("team-chat"), chat);
}

/// `anthropic-api` is the Anthropic catalog a second time, for a key billed to the API balance.
#[test]
fn anthropic_api_offers_the_anthropic_models_and_no_others() {
    let cfg = Dir::new().config(&[]);
    let ids = |provider: &str| -> Vec<String> {
        let of = cfg.models().iter().filter(|m| m.provider == provider);
        of.map(|m| m.id.clone()).collect()
    };
    let api = ids("anthropic-api");
    assert!(api.iter().any(|id| id == "claude-haiku-5-5"), "{api:?}");
    assert_eq!(api, ids("anthropic"));
    let haiku = cfg.resolve(Some("anthropic-api/claude-haiku-5-5")).unwrap().model;
    assert_eq!(haiku.base_url, "https://api.anthropic.com");
}

/// The `subagent` capability of the models `models_store_overlay_and_overrides` wrote: `false` on the model whose own
/// entry says so, `false` on the built-in the override turns off, and absent (which counts as capable) on the third.
fn subagent_flags(cfg: &Config) -> bool {
    let custom = cfg.resolve(Some("anthropic/claude-custom")).unwrap().model;
    let overridden = cfg.resolve(Some("anthropic/claude-sonnet-5-5")).unwrap().model;
    let silent = cfg.resolve(Some("anthropic/claude-chat")).unwrap().model;
    custom.subagent == Some(false)
        && !custom.subagent_capable()
        && !overridden.subagent_capable()
        && silent.subagent.is_none()
        && !silent.subagent_capable()
}

#[tokio::test]
async fn discovered_models_register_from_the_catalog_with_the_stored_key() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{ "id": "opus-latest" }, { "id": "cc/claude-opus-5-5" }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = Dir::new();
    dir.write("auth.json", &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    let catalog = dir.0.join("model-profiles.json");
    let base_url = format!("{}/v1", server.uri());
    let entry = json!({ "baseUrl": base_url, "discovery": true, "discoveryScope": "combos" });
    std::fs::write(&catalog, json!({ "providers": { "omniroute": entry } }).to_string()).unwrap();
    let catalog = catalog.to_str().unwrap().to_owned();
    let mut config = dir.config(&[("SPIDAIR_MODEL_PROFILES", catalog.as_str())]);
    assert!(config.models().iter().all(|m| m.provider != "omniroute"));

    config.discover_models().await;

    let ids: Vec<&str> = config
        .models()
        .iter()
        .filter(|m| m.provider == "omniroute")
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(ids, ["opus-latest"], "combos scope drops the individual models");
    let resolved = config.resolve(Some("omniroute/opus-latest")).unwrap();
    assert!(
        resolved.auth_header,
        "discovered providers send the key as a bearer token"
    );
    assert_eq!(resolved.model.base_url, base_url);
    assert_eq!(resolved.model.api, "openai-completions");
}

/// The `/model` panel's Ctrl+D writes `providers.<provider>.modelOverrides.<id>.subagent` and the registry reads it
/// back: a built-in model (one `models.json` said nothing about) is not marked and so may not run a subagent, the mark
/// (`true`) makes it able to, the flag survives a re-read, and taking the mark off removes the override.
#[test]
fn the_subagent_capability_round_trips_through_models_file_and_registry() {
    let dir = Dir::new();
    let file = dir.0.join("models.json");
    let flag = |cfg: &Config| cfg.resolve(Some("opencode-go/glm-5.3")).unwrap().model.subagent;
    assert_eq!(flag(&dir.config(&[])), None, "the built-in catalog says nothing");
    assert!(
        !dir.config(&[])
            .resolve(Some("opencode-go/glm-5.3"))
            .unwrap()
            .model
            .subagent_capable(),
        "no mark, no subagent"
    );

    spidair_config::models_json::set_subagent(&file, "opencode-go", "glm-5.3", Some(true)).unwrap();
    assert_eq!(
        flag(&dir.config(&[])),
        Some(true),
        "the panel's press is in models.json"
    );
    let cfg = dir.config(&[]);
    let model = cfg.resolve(Some("opencode-go/glm-5.3")).unwrap().model;
    assert!(model.subagent_capable(), "the registry reads the mark");
    assert_eq!(
        spidair_config::models_json::subagent(&file, "opencode-go", "glm-5.3"),
        Some(true),
        "the stored value round-trips through the file"
    );
    assert_eq!(
        flag(&dir.config(&[])),
        Some(true),
        "and survives a re-read (a new session)"
    );

    spidair_config::models_json::set_subagent(&file, "opencode-go", "glm-5.3", None).unwrap();
    assert_eq!(flag(&dir.config(&[])), None, "the second press takes the mark off");
    assert_eq!(
        spidair_config::models_json::subagent(&file, "opencode-go", "glm-5.3"),
        None
    );
}

/// The rebuild the `/model` panel's Ctrl+D triggers: `reread_models` reads `models.json` again instead of answering the
/// list the config was loaded with, so the flip a write made is in the list the panel is reopened over. It reads the
/// file the write went to (`Config::models_json`, the same path the writer is given) and keeps this session's run-time
/// providers, which the file cannot rebuild.
#[test]
fn reread_models_reads_the_file_a_subagent_write_changed() {
    let dir = Dir::new();
    dir.write("auth.json", &json!({ "acme": { "type": "api_key", "key": KEY } }));
    dir.write(
        "models.json",
        &json!({"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://acme",
                                        "models": [{"id": "one"}]}}}),
    );
    let mut config = dir.config(&[]);
    config.register_external(
        "fake",
        vec![spidair_types::Model {
            provider: "fake".into(),
            id: "echo".into(),
            ..spidair_types::Model::default()
        }],
    );
    let flag = |models: &[spidair_types::Model]| {
        models
            .iter()
            .find(|m| m.provider == "acme" && m.id == "one")
            .expect("the fixture model")
            .subagent
    };

    let before = config.reread_models().unwrap();
    assert_eq!(flag(&before), None, "the file said nothing");
    assert!(
        before.iter().any(|m| m.provider == "fake" && m.id == "echo"),
        "the run-time provider is kept"
    );

    let file = config.models_json();
    assert_eq!(file, dir.0.join("models.json"), "the path the registry reads");
    spidair_config::models_json::set_subagent(&file, "acme", "one", Some(false)).unwrap();

    let after = config.reread_models().unwrap();
    assert_eq!(flag(&after), Some(false), "the rebuild sees the write");
    assert!(
        after.iter().any(|m| m.provider == "fake" && m.id == "echo"),
        "and still keeps the run-time provider"
    );
    assert_eq!(
        flag(&dir.config(&[]).reread_models().unwrap()),
        Some(false),
        "a new config reads the same file"
    );
}

/// A discovered provider that also has an entry in `models.json`: its list is the discovered one, once.
#[tokio::test]
async fn a_provider_registered_at_run_time_is_not_listed_again_from_the_file() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://acme", "apiKey": "k",
                                        "models": [{"id": "one"}, {"id": "gone"}]}}}),
    );
    let mut config = dir.config(&[]);
    let mut found = config.resolve(Some("acme/one")).unwrap().model;
    found.name = "One, as the server lists it".into();
    config.set_discovered("acme", vec![found.clone()]);

    let of_acme = |models: Vec<spidair_types::Model>| -> Vec<spidair_types::Model> {
        models.into_iter().filter(|m| m.provider == "acme").collect()
    };
    assert_eq!(of_acme(config.reread_models().unwrap()), [found.clone()]);
    let (models, errors) = config.refresh_models(&[]).await;
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(of_acme(models), [found]);
}

/// The `/model` panel's refresh re-reads `models.json`: a model the operator added while the session runs shows up,
/// one they removed goes, and a file that no longer parses is named in the errors while the list stays as it was.
#[tokio::test]
async fn refresh_models_rereads_models_json() {
    let dir = Dir::new();
    let acme = |extra: &str| {
        format!(
            r#"{{"providers": {{"acme": {{"api": "openai-completions", "baseUrl": "http://acme",
                                       "apiKey": "k", "models": [{extra}]}}}}}}"#
        )
    };
    dir.write("models.json", &serde_json::from_str(&acme(r#"{"id": "one"}"#)).unwrap());
    let config = dir.config(&[]);
    let before: Vec<spidair_types::Model> = config.available().into_iter().cloned().collect();
    assert!(acme_ids(&before, &["one"]));

    dir.write(
        "models.json",
        &serde_json::from_str(&acme(r#"{"id": "one"}, {"id": "two"}"#)).unwrap(),
    );
    let (models, errors) = config.refresh_models(&before).await;
    assert!(errors.is_empty(), "{errors:?}");
    assert!(acme_ids(&models, &["one", "two"]));

    // The operator breaks the file: the error names it, and the list the panel showed is what comes back.
    dir.write(
        "models.json",
        &json!({"providers": {"acme": {"models": [{"id": "x"}]}}}),
    );
    let (models, errors) = config.refresh_models(&models).await;
    assert!(
        errors.first().is_some_and(|e| e.starts_with("models.json: ")),
        "{errors:?}"
    );
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert!(
        acme_ids(&models, &["one", "two"]),
        "a file that does not parse keeps the list it had: {ids:?} / {errors:?}"
    );
}

/// The `provider/id`s of provider `acme` in `models`, compared with `want`.
fn acme_ids(models: &[spidair_types::Model], want: &[&str]) -> bool {
    let ids: Vec<&str> = models
        .iter()
        .filter(|m| m.provider == "acme")
        .map(|m| m.id.as_str())
        .collect();
    ids == want
}

/// A gateway whose model list changes after its first answer: the list a refresh must pick up.
struct Changing;

static CALLS: AtomicUsize = AtomicUsize::new(0);

impl wiremock::Respond for Changing {
    fn respond(&self, _request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let first = CALLS.fetch_add(1, Ordering::SeqCst) == 0;
        let data = if first {
            json!([{ "id": "opus-latest" }, { "id": "sonnet-latest" }])
        } else {
            json!([{ "id": "sonnet-latest" }, { "id": "newest" }])
        };
        wiremock::ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

/// `refresh_models` fetches every discovery provider again (`Discovery::refresh_now`: no cache, no 60 s reuse), so a
/// provider that changed its list shows the new one.
#[tokio::test]
async fn refresh_models_refetches_the_discovery_providers() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(Changing)
        .mount(&server)
        .await;
    let dir = Dir::new();
    let mut config = dir.with_discovery(&server.uri(), "omniroute");
    config.discover_models().await;
    let first: Vec<spidair_types::Model> = config.available().into_iter().cloned().collect();
    let ids: Vec<&str> = first.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["opus-latest", "sonnet-latest"]);

    let (models, errors) = config.refresh_models(&first).await;
    assert!(errors.is_empty(), "{errors:?}");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["sonnet-latest", "newest"]);
}

/// A provider that refuses is one line in the errors (`openai: 401`), not a single generic failure, and the models it
/// never had stay absent.
#[tokio::test]
async fn refresh_models_names_each_source_that_failed() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({ "error": "no" })))
        .mount(&server)
        .await;
    let dir = Dir::new();
    let mut config = dir.with_discovery(&server.uri(), "openai");
    config.discover_models().await;
    let before: Vec<spidair_types::Model> = config.available().into_iter().cloned().collect();
    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["openai: 401"]);
    assert!(models.iter().all(|m| m.provider != "openai"));
}

/// A refresh that fails keeps the models the provider had listed a moment before: one 401 does not empty it in
/// `/model` (before, no test had earlier models to keep).
#[tokio::test]
async fn a_failed_discovery_refresh_keeps_the_models_the_provider_had() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let models = || Mock::given(method("GET")).and(path("/v1/models"));
    models()
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "m1"}, {"id": "m2"}]})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    models().respond_with(ResponseTemplate::new(401)).mount(&server).await;
    let dir = Dir::new();
    let mut config = dir.with_discovery(&server.uri(), "openai");
    config.discover_models().await;
    let before: Vec<spidair_types::Model> = config.available().into_iter().cloned().collect();
    assert!(before.iter().any(|m| m.provider == "openai" && m.id == "m1"));
    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["openai: 401"]);
    let kept: Vec<&str> = models
        .iter()
        .filter(|m| m.provider == "openai")
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(kept, ["m1", "m2"], "the models the provider had are kept");
}

/// A cut model catalogue cache does not stop the start: it is a startup notice naming the file. A broken `models.json`
/// or a bad override names the file and the model.
#[test]
fn a_broken_cache_is_a_notice_and_a_bad_override_names_the_file_and_model() {
    use spidair_config::{AgentDir, Config, Env};
    let dir = Dir::new();
    std::fs::write(dir.0.join("models-store.json"), "{\"anthropic\": {").unwrap();
    let _cfg = Config::load(
        AgentDir::new(&dir.0),
        Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]),
    )
    .expect("a cut cache does not stop the start");
    let notices = spidair_types::take_startup_notices();
    assert!(notices.iter().any(|n| n.contains("models-store.json")), "{notices:?}");

    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"local": {"api": "openai-completions", "baseUrl": "http://x",
                 "models": [{"id": "m"}], "modelOverrides": {"m": {"contextWindow": "big"}}}}}),
    );
    let err = Config::load(
        AgentDir::new(&dir.0),
        Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("models.json") && err.contains("local") && err.contains('m'),
        "{err}"
    );
}

/// One bad answer does not empty a provider: the refresh names the failure and keeps the models the panel shows for it.
#[tokio::test]
async fn a_provider_that_fails_on_a_refresh_keeps_the_models_it_had() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let models = || Mock::given(method("GET")).and(path("/v1/models"));
    models()
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "opus-latest"}]})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    models().respond_with(ResponseTemplate::new(401)).mount(&server).await;
    let dir = Dir::new();
    dir.write("models.json", &local(Some("k")));
    let mut config = dir.with_discovery(&server.uri(), "omniroute");
    config.discover_models().await;
    let before: Vec<spidair_types::Model> = config.available().into_iter().cloned().collect();

    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["omniroute: 401"]);
    let mut ids: Vec<String> = models.iter().map(|m| format!("{}/{}", m.provider, m.id)).collect();
    ids.sort();
    assert_eq!(ids, ["local/qwen-big", "local/tiny", "omniroute/opus-latest"]);
}

#[tokio::test]
async fn discovery_is_off_without_the_catalog_variable() {
    let server = wiremock::MockServer::start().await;
    let dir = Dir::new();
    dir.write("auth.json", &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    // A catalog that lies in the agent dir is not read unless the variable names it.
    let entry = json!({ "baseUrl": format!("{}/v1", server.uri()), "discovery": true });
    dir.write("model-profiles.json", &json!({ "providers": { "omniroute": entry } }));
    let mut config = dir.config(&[]);
    config.discover_models().await;
    assert!(config.models().iter().all(|m| m.provider != "omniroute"));
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}

/// `enabled_ids` lists each model once, in pattern order, and keeps a pattern that matches nothing as written.
#[test]
fn enabled_ids_lists_each_match_once_and_keeps_unmatched_patterns_as_written() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("k")));
    let cfg = dir.config(&[]);
    let models: Vec<&spidair_types::Model> = cfg.models().iter().filter(|m| m.provider == "local").collect();
    let patterns: Vec<String> = ["local/*", "tiny", "nothing-matches", "local/tiny"]
        .map(String::from)
        .into();
    assert_eq!(
        spidair_config::enabled_ids(&patterns, &models),
        ["local/qwen-big", "local/tiny", "nothing-matches"]
    );
}

/// A glob matches `provider/id` or the id alone; `*` takes any run of characters (backtracking as needed), `?` one.
#[test]
fn enabled_ids_globs_match_provider_slash_id_or_the_id_alone() {
    let dir = Dir::new();
    dir.write("models.json", &local(Some("k")));
    let cfg = dir.config(&[]);
    let models: Vec<&spidair_types::Model> = cfg.models().iter().filter(|m| m.provider == "local").collect();
    let ids = |glob: &str| spidair_config::enabled_ids(&[glob.to_owned()], &models);
    assert_eq!(ids("?ocal/*iny"), ["local/tiny"]);
    assert_eq!(ids("*-big"), ["local/qwen-big"]);
    assert_eq!(ids("*b?g"), ["local/qwen-big"]);
    assert_eq!(ids("qwen*"), ["local/qwen-big"]);
    assert_eq!(ids("*x*"), ["*x*"], "no model matches: the pattern is kept as written");
}

/// A gateway may list a route such as `openai/*` as a model id: `*` in an id is a character like any other for `?`.
#[test]
fn a_glob_matches_an_id_that_ends_in_a_star() {
    let dir = Dir::new();
    dir.write(
        "models.json",
        &json!({"providers": {"gateway": {"baseUrl": "http://g/v1", "api": "openai-completions", "apiKey": "k",
                                           "models": [{"id": "openai/*"}, {"id": "qwen"}]}}}),
    );
    let cfg = dir.config(&[]);
    let models: Vec<&spidair_types::Model> = cfg.models().iter().filter(|m| m.provider == "gateway").collect();
    assert_eq!(
        spidair_config::enabled_ids(&["open*?".to_owned()], &models),
        ["gateway/openai/*"]
    );
}

/// The built-in catalog lists its providers (Anthropic among them) and no empty id.
#[test]
fn builtin_providers_lists_the_catalog_providers() {
    let providers = spidair_config::builtin_providers();
    assert!(providers.iter().any(|p| p == "anthropic"), "{providers:?}");
    assert!(providers.iter().all(|p| !p.is_empty()), "{providers:?}");
}

/// The launch profile is `None` until it is set, reads back what was set, and can be cleared.
#[test]
fn the_launch_profile_is_set_once_and_read_back() {
    let dir = Dir::new();
    let mut cfg = dir.config(&[]);
    assert_eq!(cfg.profile(), None);
    cfg.set_profile(Some("headless".into()));
    assert_eq!(cfg.profile().as_deref(), Some("headless"));
    cfg.set_profile(None);
    assert_eq!(cfg.profile(), None);
}

/// `reserveTokens` is a JavaScript safe integer: 2^53 - 1 is kept, 2^53 is not a whole number Node can write exactly.
#[test]
fn a_reserve_tokens_above_the_javascript_safe_integer_is_ignored() {
    let kept = spidair_config::parse_compaction(Some(&json!({"reserveTokens": 9_007_199_254_740_991u64})));
    assert_eq!(kept.reserve_tokens, Some(9_007_199_254_740_991));
    let refused = spidair_config::parse_compaction(Some(&json!({"reserveTokens": 9_007_199_254_740_992u64})));
    assert_eq!(refused.reserve_tokens, None);
}

#[test]
fn access_says_how_a_connected_provider_is_reached() {
    let dir = Dir::new();
    dir.write(
        "auth.json",
        &json!({
            "anthropic": {"type":"oauth","access":"a","refresh":"r","expires": 1},
            "google-antigravity": {"type":"oauth","access":"a","refresh":"","expires": 1},
            "opencode-go": {"type":"api_key","key": KEY}
        }),
    );
    let cfg = dir.config(&[]);
    assert_eq!(cfg.access("anthropic", 2), Some(spidair_config::Access::Login));
    assert_eq!(
        cfg.access("google-antigravity", 2),
        Some(spidair_config::Access::ExpiredLogin)
    );
    assert_eq!(cfg.access("opencode-go", 2), Some(spidair_config::Access::Key));
    assert_eq!(cfg.access("missing", 2), None, "nothing configured");
}
