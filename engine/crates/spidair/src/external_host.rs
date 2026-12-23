//! External provider programs at startup: reads the user's declarations, asks for approval of a program that was not
//! approved before, and registers the approved ones (their models in the config, the provider in the process-wide
//! registry of `spidair_provider::external`). See `docs/engine/EXTERNAL-PROVIDERS.md`.

use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use spidair_config::{Config, Env, ExternalProviderConfig, external_model, load_external_providers};
use spidair_provider::external::{self, ExternalProvider, ExternalSpec};
use spidair_types::Model;

use crate::external_trust::{Store, key};
use crate::subagents::append_log;

/// How long the program gets to list its models at startup.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// The idle timeout when the declaration has none.
const DEFAULT_IDLE_SECS: u64 = 300;

/// Registers the user's approved external providers in `config` and in the provider registry. Problems are logged to
/// `spidair.log` and printed on stderr (this runs before the TUI takes the screen); the rest keeps going.
pub(crate) async fn register_external(config: &mut Config, env: &Env) {
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    register_with(config, env, may_ask(terminal, env)).await;
}

/// Whether this start may ask the user about an external provider that is not approved yet: a terminal is there, this
/// is not a subagent child, and this process is not a restart. A start that took a session over from a rebuilt binary
/// never asks: the preflight (with no terminal) proved this session starts without an answer, and the operator may be
/// away, so a question there would wait for nobody. Such a provider is reported and skipped, as in the preflight.
fn may_ask(terminal: bool, env: &Env) -> bool {
    terminal
        && env.get("SPIDAIR_SUBAGENT_DEPTH").is_none_or(|d| d.trim() == "0")
        && crate::restart::report_from(|key| env.get(key).or_else(|| crate::restart::start_value(key))).is_none()
}

/// The registered external providers `/login` may offer: all but those known to have no sign-in.
pub(crate) fn login_names() -> Vec<String> {
    external::names()
        .into_iter()
        .filter(|n| {
            external::get(n)
                .and_then(|p| p.known_capabilities())
                .is_none_or(|c| c.login)
        })
        .collect()
}

async fn register_with(config: &mut Config, env: &Env, can_ask: bool) {
    let agent_dir = config.dir().path().to_path_buf();
    let (configs, problems) = load_external_providers(env);
    for problem in problems {
        report(&agent_dir, &problem);
    }
    for cfg in configs {
        if !approved(&agent_dir, &cfg, can_ask).await {
            continue;
        }
        let provider = ExternalProvider::new(spec_of(&cfg, &agent_dir));
        let models = match models_of(&cfg, &provider).await {
            Ok(models) => models,
            Err(e) => {
                report(&agent_dir, &format!("{}: {e}", cfg.name));
                continue;
            }
        };
        config.register_external(&cfg.name, models);
        external::register(provider);
    }
}

#[expect(
    clippy::print_stderr,
    reason = "startup, before the TUI takes the screen: the line is printed once, on the terminal"
)]
fn report(agent_dir: &Path, text: &str) {
    append_log(agent_dir, &[format!("external provider: {text}")]);
    eprintln!("spidair: external provider: {text}");
}

fn spec_of(cfg: &ExternalProviderConfig, agent_dir: &Path) -> ExternalSpec {
    let mut spec = ExternalSpec::new(&cfg.name, &cfg.command);
    spec.args.clone_from(&cfg.args);
    spec.env.clone_from(&cfg.env);
    spec.cwd = cfg.cwd.as_ref().map(std::path::PathBuf::from);
    spec.idle_timeout = Duration::from_secs(cfg.idle_timeout_secs.unwrap_or(DEFAULT_IDLE_SECS));
    spec.log_file = Some(agent_dir.join("spidair.log"));
    spec
}

/// The saved or asked decision for `cfg`.
async fn approved(agent_dir: &Path, cfg: &ExternalProviderConfig, can_ask: bool) -> bool {
    approved_asking(agent_dir, cfg, can_ask, asking_screen()).await
}

/// The loading frame of this start while one is up: the question is asked on the normal screen, not over the frame.
static ASKING_SCREEN: std::sync::Mutex<Option<std::sync::Arc<std::sync::Mutex<spidair_tui::app::LoadScreen>>>> =
    std::sync::Mutex::new(None);

/// Sets the loading frame the next approval question gives the terminal back from (see `LoadScreen::pause`).
pub(crate) fn set_asking_screen(screen: Option<std::sync::Arc<std::sync::Mutex<spidair_tui::app::LoadScreen>>>) {
    *ASKING_SCREEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = screen;
}

fn asking_screen() -> Option<std::sync::Arc<std::sync::Mutex<spidair_tui::app::LoadScreen>>> {
    ASKING_SCREEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[expect(
    clippy::print_stderr,
    reason = "startup, before the TUI takes the screen: it asks on the terminal whether to run the provider"
)]
async fn approved_asking(
    agent_dir: &Path,
    cfg: &ExternalProviderConfig,
    can_ask: bool,
    screen: Option<std::sync::Arc<std::sync::Mutex<spidair_tui::app::LoadScreen>>>,
) -> bool {
    let store = Store::new(agent_dir);
    let key = key(&cfg.name, &cfg.command, &cfg.args);
    match store.get(&key) {
        Ok(Some(true)) => return true,
        Ok(Some(false)) => {
            report(
                agent_dir,
                &format!(
                    "{} is not approved (denied before); to be asked again, remove the entry \"{key}\" from {}",
                    cfg.name,
                    agent_dir.join("trust.json").display()
                ),
            );
            return false;
        }
        Ok(None) => {}
        Err(e) => {
            report(agent_dir, &format!("{}: not started, {e}", cfg.name));
            return false;
        }
    }
    if !can_ask {
        report(
            agent_dir,
            &format!(
                "external provider {} is not approved yet: start spidair in a terminal once to approve it",
                cfg.name
            ),
        );
        return false;
    }
    let shown = std::iter::once(cfg.command.as_str())
        .chain(cfg.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(screen) = &screen {
        screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pause();
    }
    eprint!(
        "spidair: external provider \"{}\" (from {}) wants to run:\n  {shown}\nAllow it? [y/N] ",
        cfg.name,
        cfg.source.display()
    );
    let answer = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|_| line)
    })
    .await;
    if let Some(screen) = &screen {
        screen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unpause();
    }
    let yes = matches!(answer, Ok(Ok(line)) if matches!(line.trim().to_lowercase().as_str(), "y" | "yes"));
    if let Err(e) = store.set(&key, yes) {
        report(agent_dir, &format!("{}: the answer is not saved: {e}", cfg.name));
    }
    yes
}

/// The declared models, else the program's own list.
async fn models_of(cfg: &ExternalProviderConfig, provider: &ExternalProvider) -> Result<Vec<Model>, String> {
    let entries: Vec<Value> = match &cfg.models {
        Some(declared) => declared.clone(),
        None => tokio::time::timeout(LIST_TIMEOUT, provider.list_models())
            .await
            .map_err(|_| format!("no model list within {} s", LIST_TIMEOUT.as_secs()))?
            .map_err(|e| format!("cannot list models: {e}"))?,
    };
    entries
        .iter()
        .map(|entry| external_model(&cfg.name, entry).map_err(|e| e.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_config::AgentDir;

    use super::*;

    struct Setup {
        home: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
            }
        }

        fn env(&self) -> Env {
            let home = self.home.path().to_str().unwrap();
            Env::fixed([("HOME", home), ("USERPROFILE", home)])
        }

        fn agent(&self) -> std::path::PathBuf {
            self.home.path().join("agent")
        }

        fn declare(&self, name: &str, extra: &Value) -> ExternalProviderConfig {
            let script = format!("{}/../../tools/fake-external-provider.mjs", env!("CARGO_MANIFEST_DIR"));
            let mut body = json!({"command": "node", "args": [script]});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let dir = self.home.path().join(".config/spidair/providers.d");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{name}.json")), body.to_string()).unwrap();
            let (cfgs, problems) = load_external_providers(&self.env());
            assert!(problems.is_empty(), "{problems:?}");
            cfgs.into_iter().find(|c| c.name == name).unwrap()
        }

        fn decide(&self, cfg: &ExternalProviderConfig, yes: bool) {
            std::fs::create_dir_all(self.agent()).unwrap();
            Store::new(&self.agent())
                .set(&key(&cfg.name, &cfg.command, &cfg.args), yes)
                .unwrap();
        }

        fn config(&self) -> Config {
            std::fs::create_dir_all(self.agent()).unwrap();
            Config::load(AgentDir::new(self.agent()), self.env()).unwrap()
        }
    }

    fn node_available() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[tokio::test]
    async fn an_approved_provider_registers_its_listed_models() {
        if !node_available() {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let s = Setup::new();
        let cfg = s.declare("fakelisted", &json!({}));
        s.decide(&cfg, true);
        let mut config = s.config();
        register_with(&mut config, &s.env(), false).await;
        let ids: Vec<String> = config
            .available()
            .iter()
            .filter(|m| m.provider == "fakelisted")
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(ids, ["echo", "echo-vision"]);
        assert!(config.is_external("fakelisted"));
        assert!(external::names().contains(&"fakelisted".to_owned()));
        assert!(
            external::get("fakelisted")
                .unwrap()
                .known_capabilities()
                .is_some_and(|c| c.login)
        );
        external::shutdown_all().await;
    }

    #[tokio::test]
    async fn declared_models_need_no_program() {
        let s = Setup::new();
        let cfg = s.declare(
            "fakedeclared",
            &json!({"command": "no-such-program-here", "args": [], "models": [{"id": "big", "name": "Big"}]}),
        );
        s.decide(&cfg, true);
        let mut config = s.config();
        register_with(&mut config, &s.env(), false).await;
        assert!(
            config
                .available()
                .iter()
                .any(|m| m.provider == "fakedeclared" && m.id == "big")
        );
        assert!(external::get("fakedeclared").is_some_and(|p| !p.is_running()));
    }

    #[tokio::test]
    async fn a_denied_provider_is_not_registered() {
        let s = Setup::new();
        let cfg = s.declare("fakedenied", &json!({"models": [{"id": "big"}]}));
        s.decide(&cfg, false);
        let mut config = s.config();
        register_with(&mut config, &s.env(), true).await;
        assert!(!config.is_external("fakedenied"));
        assert!(external::get("fakedenied").is_none());
        let log = std::fs::read_to_string(s.agent().join("spidair.log")).unwrap();
        assert!(log.contains("remove the entry"), "{log}");
    }

    #[test]
    fn a_restart_start_never_asks_about_an_external_provider() {
        let none = Env::fixed(Vec::<(&str, &str)>::new());
        assert!(may_ask(true, &none));
        assert!(!may_ask(false, &none), "no terminal, no question");
        let child = Env::fixed([("SPIDAIR_SUBAGENT_DEPTH", "1")]);
        assert!(!may_ask(true, &child), "a subagent child asks its parent");
        let restarted = Env::fixed([("SPIDAIR_RESTARTED", "a7fd557c")]);
        assert!(
            !may_ask(true, &restarted),
            "the operator may be away: a restart start skips what the preflight skipped"
        );
    }

    #[tokio::test]
    async fn without_a_terminal_and_a_decision_it_is_skipped_and_not_stored() {
        let s = Setup::new();
        s.declare("fakeundecided", &json!({"models": [{"id": "big"}]}));
        let mut config = s.config();
        register_with(&mut config, &s.env(), false).await;
        assert!(!config.is_external("fakeundecided"));
        assert!(external::get("fakeundecided").is_none());
        assert!(!s.agent().join("trust.json").exists());
        let log = std::fs::read_to_string(s.agent().join("spidair.log")).unwrap();
        assert!(
            log.contains("is not approved yet: start spidair in a terminal once to approve it"),
            "{log}"
        );
    }
}
