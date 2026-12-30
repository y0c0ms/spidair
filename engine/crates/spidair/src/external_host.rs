//! External provider programs at startup: reads the user's declarations, asks for approval of a program that was not
//! approved before, and registers the approved ones (their models in the config, the provider in the process-wide
//! registry of `spidair_provider::external`). See `docs/engine/EXTERNAL-PROVIDERS.md`.
//!
//! A provider without declared models is a program that is asked for them. The last list is kept (`cache/external-models`), so
//! the interactive start shows its screen with that one and asks behind it; a list nobody has yet is waited for only when
//! this start needs it ([`register_external_behind`]).

use std::fmt::Write as _;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_config::{Config, Env, ExternalProviderConfig, external_model, load_external_providers};
use spidair_provider::external::{self, ExternalProvider, ExternalSpec};
use spidair_types::Model;
use spidair_types::startup_steps::waiting;

use crate::external_trust::{Store, from_the_start_folder, key_of};
use crate::subagents::append_log;

/// How long the program gets to list its models at startup.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// The idle timeout when the declaration has none.
const DEFAULT_IDLE_SECS: u64 = 300;

/// Registers the user's approved external providers in `config` and in the provider registry. Problems are logged to
/// `spidair.log` and printed on stderr (this runs before the TUI takes the screen); the rest keeps going.
pub(crate) async fn register_external(config: &mut Config, env: &Env) {
    register_with(config, env, may_ask(at_a_terminal(), env), None).await;
}

/// [`register_external`] for a start that shows its screen first: returns the providers still to be asked for their models. The
/// models of their last start are in `config` meanwhile. One is asked now when `needs` says this start cannot go without it.
pub(crate) async fn register_external_behind(config: &mut Config, env: &Env, needs: Needs<'_>) -> Vec<LateProvider> {
    register_with(config, env, may_ask(at_a_terminal(), env), Some(needs)).await
}

fn at_a_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Whether a start cannot go on without asking the provider it is given by name; `true` as the last argument when the models of
/// its last start are in the config already.
type Needs<'a> = &'a (dyn Fn(&Config, &str, bool) -> bool + Sync);

/// A provider that is asked for its models behind the screen.
pub(crate) struct LateProvider {
    cfg: ExternalProviderConfig,
    provider: ExternalProvider,
    /// What its last start listed.
    kept: Option<Vec<Value>>,
}

impl LateProvider {
    /// Its name.
    pub(crate) fn name(&self) -> &str {
        &self.cfg.name
    }

    /// Asks it. `Ok(None)`: the list is the one the session has. An error says what is wrong, in the words of the screen.
    pub(crate) async fn ask(self, agent_dir: &Path) -> Result<Option<Vec<Model>>, String> {
        let name = &self.cfg.name;
        let listed = match listed(&self.provider).await {
            Ok(entries) => entries,
            Err(e) if self.kept.is_some() => {
                return Err(format!("{name}: {e}; the models of its last start are listed"));
            }
            Err(e) => return Err(format!("{name}: {e}")),
        };
        if self.kept.as_ref() == Some(&listed) {
            return Ok(None);
        }
        let models = models_from(name, &listed).map_err(|e| format!("{name}: {e}"))?;
        keep(agent_dir, &self.cfg, &listed);
        if self.kept.is_none() {
            external::register(self.provider);
        }
        Ok(Some(models))
    }
}

/// The file that keeps what provider `name` listed last.
fn kept_file(agent_dir: &Path, name: &str) -> PathBuf {
    agent_dir
        .join("cache")
        .join("external-models")
        .join(format!("{name}.json"))
}

/// What the program of `cfg` listed last; `None` when it never did, or the command is another one now.
fn kept(agent_dir: &Path, cfg: &ExternalProviderConfig) -> Option<Vec<Value>> {
    let text = std::fs::read_to_string(kept_file(agent_dir, &cfg.name)).ok()?;
    let mut file: Value = serde_json::from_str(&text).ok()?;
    if file["key"].as_str() != Some(key_of(cfg).as_str()) {
        return None;
    }
    match file["models"].take() {
        Value::Array(entries) => Some(entries),
        _ => None,
    }
}

/// Keeps `entries` for the next start. One that cannot be written is asked for again then.
fn keep(agent_dir: &Path, cfg: &ExternalProviderConfig, entries: &[Value]) {
    let file = kept_file(agent_dir, &cfg.name);
    let text = json!({"key": key_of(cfg), "models": entries}).to_string();
    let tmp = spidair_types::temp_beside(&file);
    let written = file.parent().map_or(Ok(()), std::fs::create_dir_all);
    let written = written.and_then(|()| std::fs::write(&tmp, text));
    if let Err(e) = written.and_then(|()| spidair_types::replace_file(&tmp, &file)) {
        crate::ext_host::log_line(&format!("{}: {e}", file.display()));
    }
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

async fn register_with(config: &mut Config, env: &Env, can_ask: bool, behind: Option<Needs<'_>>) -> Vec<LateProvider> {
    let mut late = Vec::new();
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
        if let Some(needs) = behind.filter(|_| cfg.models.is_none()) {
            let kept = kept(&agent_dir, &cfg);
            let models = kept.as_deref().and_then(|entries| models_from(&cfg.name, entries).ok());
            let known = models.is_some();
            if let Some(models) = models {
                config.register_external(&cfg.name, models);
                external::register(provider.clone());
            }
            if !needs(config, &cfg.name, known) {
                let kept = kept.filter(|_| known);
                late.push(LateProvider { cfg, provider, kept });
                continue;
            }
        }
        let models = match models_of(&cfg, &provider, &agent_dir).await {
            Ok(models) => models,
            Err(e) => {
                report(&agent_dir, &format!("{}: {e}", cfg.name));
                continue;
            }
        };
        config.register_external(&cfg.name, models);
        external::register(provider);
    }
    late
}

fn report(agent_dir: &Path, text: &str) {
    let text = format!("external provider: {text}");
    append_log(agent_dir, std::slice::from_ref(&text));
    say_early(&text);
}

/// Says `text` at a start whose app is not up yet: on the terminal, or in the app once it is when the loading screen has the
/// terminal now.
#[expect(
    clippy::print_stderr,
    reason = "startup, before the TUI takes the screen: the line is printed once, on the terminal"
)]
pub(crate) fn say_early(text: &str) {
    if spidair_tui::app::terminal_taken() {
        spidair_types::startup_notice(text);
    } else {
        eprintln!("spidair: {text}");
    }
}

/// A line of a provider program for the log, redacted as every other output. The credential files are read at the first line.
fn redacted(line: &str) -> String {
    static REDACTOR: std::sync::LazyLock<spidair_guard::Redactor> =
        std::sync::LazyLock::new(spidair_guard::Redactor::from_env);
    REDACTOR.redact(line).into_owned()
}

fn spec_of(cfg: &ExternalProviderConfig, agent_dir: &Path) -> ExternalSpec {
    let mut spec = ExternalSpec::new(&cfg.name, &cfg.command);
    spec.args.clone_from(&cfg.args);
    spec.env.clone_from(&cfg.env);
    spec.cwd = cfg.cwd.as_ref().map(PathBuf::from);
    spec.idle_timeout = Duration::from_secs(cfg.idle_timeout_secs.unwrap_or(DEFAULT_IDLE_SECS));
    spec.log_file = Some(agent_dir.join("spidair.log"));
    spec.redact = redacted;
    spec
}

/// The saved or asked decision for `cfg`.
async fn approved(agent_dir: &Path, cfg: &ExternalProviderConfig, can_ask: bool) -> bool {
    approved_asking(agent_dir, cfg, can_ask, asking_screen()).await
}

/// The loading frame of this start while one is up: the question is asked on the normal screen, not over the frame.
static ASKING_SCREEN: std::sync::Mutex<Option<std::sync::Arc<spidair_tui::app::Opening>>> = std::sync::Mutex::new(None);

/// Sets the loading frame the next approval question gives the terminal back from (see `Opening::pause`).
pub(crate) fn set_asking_screen(screen: Option<std::sync::Arc<spidair_tui::app::Opening>>) {
    *ASKING_SCREEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = screen;
}

fn asking_screen() -> Option<std::sync::Arc<spidair_tui::app::Opening>> {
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
    screen: Option<std::sync::Arc<spidair_tui::app::Opening>>,
) -> bool {
    if let Some(part) = from_the_start_folder(cfg) {
        let why = "is a path from the folder spidair starts in: give an absolute path, or a \"cwd\"";
        report(agent_dir, &format!("{}: not started, \"{part}\" {why}", cfg.name));
        // The app takes the screen right after: a notice there, short enough for a narrow one, says it too.
        if can_ask {
            let short = format!("{} not started: set \"cwd\" for \"{part}\"", cfg.name);
            spidair_types::startup_notice(&short);
        }
        return false;
    }
    let store = Store::new(agent_dir);
    let key = key_of(cfg);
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
    let shown = asked_about(cfg);
    if let Some(screen) = &screen {
        screen.pause();
    }
    let asking = spidair_types::startup_steps::asking();
    eprint!(
        "spidair: external provider \"{}\" (from {}) wants to run:\n{shown}Allow it? [y/N] ",
        cfg.name,
        cfg.source.display()
    );
    let answer = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map(|_| line)
    })
    .await;
    drop(asking);
    if let Some(screen) = &screen {
        screen.unpause();
    }
    let yes = matches!(answer, Ok(Ok(line)) if matches!(line.trim().to_lowercase().as_str(), "y" | "yes"));
    if let Err(e) = store.set(&key, yes) {
        report(agent_dir, &format!("{}: the answer is not saved: {e}", cfg.name));
    }
    yes
}

/// What the question says will run, a line each: the command and its arguments as a JSON array (`["a b"]` and
/// `["a","b"]` read apart, and a control character is written out), the folder, and the names of the variables.
fn asked_about(cfg: &ExternalProviderConfig) -> String {
    let line: Vec<&String> = std::iter::once(&cfg.command).chain(&cfg.args).collect();
    let mut shown = format!("  {}\n", json!(line));
    if let Some(cwd) = &cfg.cwd {
        let _ = writeln!(shown, "  in {}", json!(cwd));
    }
    if !cfg.env.is_empty() {
        let names: Vec<String> = cfg.env.keys().map(|k| k.escape_debug().to_string()).collect();
        let _ = writeln!(shown, "  with the variables {}", names.join(", "));
    }
    shown
}

/// The declared models, else the program's own list.
async fn models_of(
    cfg: &ExternalProviderConfig,
    provider: &ExternalProvider,
    agent_dir: &Path,
) -> Result<Vec<Model>, String> {
    if let Some(declared) = &cfg.models {
        return models_from(&cfg.name, declared);
    }
    let step = waiting(asked_for(&cfg.name));
    let entries = listed(provider).await?;
    drop(step);
    let models = models_from(&cfg.name, &entries)?;
    keep(agent_dir, cfg, &entries);
    Ok(models)
}

/// What a start waits for when it asks provider `name`.
pub(crate) fn asked_for(name: &str) -> String {
    format!("the external provider {name} (its list of models)")
}

/// The program's own list.
async fn listed(provider: &ExternalProvider) -> Result<Vec<Value>, String> {
    tokio::time::timeout(LIST_TIMEOUT, provider.list_models())
        .await
        .map_err(|_| format!("no model list within {} s", LIST_TIMEOUT.as_secs()))?
        .map_err(|e| format!("cannot list models: {e}"))
}

fn models_from(name: &str, entries: &[Value]) -> Result<Vec<Model>, String> {
    let model = |entry| external_model(name, entry).map_err(|e| e.to_string());
    entries.iter().map(model).collect()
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

        fn agent(&self) -> PathBuf {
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
            Store::new(&self.agent()).set(&key_of(cfg), yes).unwrap();
        }

        fn config(&self) -> Config {
            std::fs::create_dir_all(self.agent()).unwrap();
            Config::load(AgentDir::new(self.agent()), self.env()).unwrap()
        }
    }

    /// The operator approves what he reads: every part that decides what runs is in it, and no value of a variable.
    #[test]
    fn the_question_shows_the_command_the_folder_and_the_names_of_the_variables() {
        let mut cfg = ExternalProviderConfig {
            name: "fake".into(),
            command: "node".into(),
            args: vec!["/opt/my provider.mjs".into(), "a\u{1b}[2Jb".into()],
            ..ExternalProviderConfig::default()
        };
        let command = "  [\"node\",\"/opt/my provider.mjs\",\"a\\u001b[2Jb\"]\n";
        assert_eq!(
            asked_about(&cfg),
            command,
            "no line for a folder or variables it does not have"
        );
        cfg.cwd = Some("/srv/tools".into());
        cfg.env.insert("API_KEY".into(), "SECRET".into());
        cfg.env.insert("NODE_OPTIONS".into(), "--require /tmp/x.js".into());
        assert_eq!(
            asked_about(&cfg),
            format!("{command}  in \"/srv/tools\"\n  with the variables API_KEY, NODE_OPTIONS\n")
        );
    }

    /// Whether node runs the fake provider here. It runs once to its end (its input is empty) with no limit: the first start of
    /// node with a script takes over 10 s on a fresh Windows runner (the virus scan of what it loads), and that is the
    /// provider's whole time for its `hello` (merge gates of 22 and 23 December, 3 of 4 red on this alone).
    fn node_runs_the_provider() -> bool {
        std::process::Command::new("node")
            .arg(format!(
                "{}/../../tools/fake-external-provider.mjs",
                env!("CARGO_MANIFEST_DIR")
            ))
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[tokio::test]
    async fn an_approved_provider_registers_its_listed_models() {
        if !node_runs_the_provider() {
            eprintln!("skipped: node does not run the fake provider");
            return;
        }
        let s = Setup::new();
        let cfg = s.declare("fakelisted", &json!({}));
        s.decide(&cfg, true);
        let mut config = s.config();
        register_with(&mut config, &s.env(), false, None).await;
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

    /// The list of the last start is used without asking, unless this start needs what it does not have.
    #[tokio::test]
    async fn a_provider_with_a_kept_list_is_asked_when_the_start_needs_more() {
        if !node_runs_the_provider() {
            eprintln!("skipped: node does not run the fake provider");
            return;
        }
        let s = Setup::new();
        let cfg = s.declare("fakekept", &json!({}));
        s.decide(&cfg, true);
        for (needs, wanted) in [(false, 1), (true, 2)] {
            keep(&s.agent(), &cfg, &[json!({"id": "echo", "name": "Echo"})]);
            let mut config = s.config();
            let late = register_with(&mut config, &s.env(), false, Some(&|_, _, known| known && needs)).await;
            assert_eq!(late.is_empty(), needs, "else it is asked behind the screen");
            let listed = config.models().iter().filter(|m| m.provider == "fakekept").count();
            assert_eq!(listed, wanted);
        }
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
        register_with(&mut config, &s.env(), false, None).await;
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
        register_with(&mut config, &s.env(), true, None).await;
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
        register_with(&mut config, &s.env(), false, None).await;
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
