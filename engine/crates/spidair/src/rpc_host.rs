//! The host of `spidair --mode rpc`: the models with credentials and their providers, from the loaded config, and the
//! skill text and workspace brief of each prompt (the same rules as the print and line modes).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use spidair::config::{Config, Env};
use spidair::ext_host::Output;
use spidair_brief::{add_brief, brief_enabled};
use spidair_budget::Limits;
use spidair_provider::CacheOptions;
use spidair_rpc::{Prepared, Refresh, ServeInfo};
use spidair_session::SaverHandle;
use spidair_types::{BoxFuture, Message, Model, Provider, Result, ThinkingLevel};
use spidair_usage::UsageService;

use crate::compact_host::{SharedSession, lock};
use crate::prompt;
use crate::setup::build_provider_with;
use crate::skills::{self, Skills};
use crate::wiring::BudgetLink;

/// Where the rpc host's extension effects go: the session for custom entries, stderr for the lines print mode also
/// writes. Stdout is the protocol, so nothing is written there.
pub(crate) struct RpcOutput {
    session: Option<SharedSession>,
}

impl RpcOutput {
    /// An output that appends entries to `session` (none without a session).
    pub(crate) fn new(session: Option<SharedSession>) -> Self {
        Self { session }
    }
}

impl Output for RpcOutput {
    fn note(&mut self, line: &str) {
        eprintln!("{line}");
    }

    fn append_entry(&mut self, entry_type: &str, data: Value) -> Result<()> {
        match &self.session {
            Some(session) => lock(session).append_custom(entry_type, Some(data)).map(|_| ()),
            None => Ok(()),
        }
    }
}

/// Told the id of the session that took the place of the old one.
pub(crate) type SessionSwitched = Arc<dyn Fn(&str) + Send + Sync>;

/// Serves the model catalogue and builds the provider of a model with its credentials (see `spidair_rpc::Host`).
pub(crate) struct RpcHost {
    config: Arc<Config>,
    usage: Arc<UsageService>,
    /// The run's skills; None when skill injection is off.
    skills: Option<Skills>,
    /// The workspace the first prompt is briefed on. Taken by that prompt; None when the brief is off.
    brief_root: Mutex<Option<PathBuf>>,
    /// The workspace to brief again after a new session (`new_session`); None when the brief is off.
    brief_cwd: Option<PathBuf>,
    /// The system prompt of the run: a rules file in it is not briefed again.
    base_prompt: String,
    /// Where the session's changes (a new session, a model switch, a name) are written; None keeps nothing.
    saver: Option<SaverHandle>,
    /// The catalogue the newest read produced ([`Config::refresh_models`], Ctrl+D's re-read), with the generation of
    /// that read: a read that answers after a newer one is dropped, so the newest read's list is the one served.
    /// `None` until one runs: the models of the config as it was loaded.
    refreshed: Mutex<Option<(u64, Vec<Model>)>>,
    /// The generation of the next read: every refresh and re-read takes one, so an answer names the read it came from.
    reads: AtomicU64,
    /// The prompt-cache options of the providers this host builds: a model switch gets the run's shared stats and
    /// bust warning (see `setup::cache_options`). The default for a host with no notice channel. The lifetime in it
    /// changes with the session's choice (see `RpcHost::set_long_retention`).
    cache: Mutex<CacheOptions>,
    /// The run's budget, which the `budget` command sets (see `wiring::BudgetLink::set_parent_left`); `None` refuses it.
    budget: Option<BudgetLink>,
    /// Told that a new session took the place of the old one (see `rpc_mode`), with its id.
    switched: Option<SessionSwitched>,
}

impl RpcHost {
    /// A host over the config the agent was built from, serving `usage` from `usage`, for a run in `cwd` with the
    /// process environment `env`.
    pub(crate) fn new(config: Arc<Config>, usage: Arc<UsageService>, env: &Env, cwd: &Path) -> Self {
        // rpc is a host with a caller waiting on the prompts, not a print run: it keeps the brief on by default in every
        // profile, as before (only `-p` changed: a print run matches Node, which sends none).
        let brief = brief_enabled(None, config.settings().workspace_brief.enabled);
        Self {
            skills: Skills::for_profile(
                env,
                cwd,
                skills::current_root(env).as_deref(),
                prompt::is_headless(config.profile().as_deref()),
                &Arc::new(spidair_skills::Control::open(config.dir().path())),
            ),
            brief_root: Mutex::new(brief.then(|| cwd.to_path_buf())),
            brief_cwd: brief.then(|| cwd.to_path_buf()),
            base_prompt: String::new(),
            usage,
            config,
            saver: None,
            refreshed: Mutex::new(None),
            reads: AtomicU64::new(0),
            cache: Mutex::new(CacheOptions::default()),
            budget: None,
            switched: None,
        }
    }

    /// The same host, for a run whose system prompt is `base_prompt`.
    #[must_use]
    pub(crate) fn with_base_prompt(mut self, base_prompt: String) -> Self {
        self.base_prompt = base_prompt;
        self
    }

    /// The same host, setting `budget` for the `budget` command.
    #[must_use]
    pub(crate) fn with_budget(mut self, budget: BudgetLink) -> Self {
        self.budget = Some(budget);
        self
    }

    /// The generation of a read starting now: a read that starts later has a higher one, whatever order the answers
    /// land in.
    fn next_generation(&self) -> u64 {
        self.reads.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Records the catalogue the read `generation` produced: what the panel is served next. An answer older than the one
    /// already recorded is dropped: two refreshes may answer in either order, and the newer read's list must not be
    /// replaced by the older one's.
    fn remember(&self, generation: u64, models: &[Model]) {
        let mut slot = self.refreshed.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|(recorded, _)| *recorded > generation) {
            return;
        }
        *slot = Some((generation, models.to_vec()));
    }

    /// The same host, building its providers with `cache` (the run's shared stats and bust warning).
    #[must_use]
    pub(crate) fn with_cache(mut self, cache: CacheOptions) -> Self {
        self.cache = Mutex::new(cache);
        self
    }

    /// The same host, calling `switched` once a new session is in place, with its id.
    pub(crate) fn with_session_switched(mut self, switched: SessionSwitched) -> Self {
        self.switched = Some(switched);
        self
    }

    /// The same host, writing the session's changes through `saver` (the session saver of `spidair --mode rpc`).
    pub(crate) fn with_saver(mut self, saver: SaverHandle) -> Self {
        self.saver = Some(saver);
        self
    }
}

impl spidair_rpc::Host for RpcHost {
    fn set_run_limits(&self, limits: Limits) -> Result<(), String> {
        let budget = self.budget.as_ref().ok_or("budget is not supported by this host")?;
        budget.set_parent_left(limits)
    }

    fn available_models(&self) -> Vec<Model> {
        match self.refreshed.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some((_, models)) => models.clone(),
            None => self.config.available().into_iter().cloned().collect(),
        }
    }

    fn reread_models(&self) -> Result<Vec<Model>, String> {
        // A re-read is a read like a refresh: it takes the newest generation, so a refresh that answers later with
        // the models it fetched before this write does not put them back.
        let generation = self.next_generation();
        // The files again, the way startup read them: a write (the `/model` panel's Ctrl+D) is only visible in the list
        // once it is rebuilt, since the config's registry was loaded before it.
        let models = self.config.reread_models().map_err(|e| e.to_string())?;
        self.remember(generation, &models);
        Ok(models)
    }

    fn model_sources(&self) -> Vec<String> {
        let models = spidair_rpc::Host::available_models(self);
        self.config.model_sources(&models)
    }

    fn refresh_models(&self) -> BoxFuture<'_, Refresh> {
        Box::pin(async move {
            // Taken before the first await: the read that starts later has the higher generation.
            let generation = self.next_generation();
            // What the panel shows now: a source that fails keeps its models from here.
            let previous = spidair_rpc::Host::available_models(self);
            let (models, errors) = self.config.refresh_models(&previous).await;
            self.remember(generation, &models);
            Refresh {
                generation,
                models,
                errors,
            }
        })
    }

    fn session_saved(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // A saver that has stopped has nothing more to write: the run's lines go on.
            if let Some(saver) = &self.saver {
                let _ = saver.saved().await;
            }
        })
    }

    fn session_history(&self) -> BoxFuture<'_, Option<Vec<Message>>> {
        Box::pin(async move {
            // A history that cannot be read leaves the conversation to count.
            self.saver.as_ref()?.history().await.ok().flatten()
        })
    }

    fn new_session(&self) -> BoxFuture<'_, std::result::Result<ServeInfo, String>> {
        Box::pin(async move {
            let Some(saver) = &self.saver else {
                return Err("this host keeps no sessions".to_owned());
            };
            let identity = saver.new_session().await.map_err(|e| e.to_string())?;
            // The conversation starts over: its first prompt gets the workspace block again.
            self.brief_root
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone_from(&self.brief_cwd);
            if let Some(switched) = &self.switched {
                switched(&identity.id);
            }
            Ok(ServeInfo {
                session_id: identity.id,
                session_file: identity.file,
                session_name: None,
            })
        })
    }

    fn record_model(
        &self,
        provider: &str,
        model_id: &str,
        thinking: Option<ThinkingLevel>,
    ) -> BoxFuture<'_, std::result::Result<(), String>> {
        let (provider, model_id) = (provider.to_owned(), model_id.to_owned());
        Box::pin(async move {
            match &self.saver {
                Some(saver) => saver
                    .model_change(&provider, &model_id, thinking)
                    .await
                    .map_err(|e| e.to_string()),
                None => Ok(()),
            }
        })
    }

    fn record_thinking(&self, level: ThinkingLevel) -> BoxFuture<'_, std::result::Result<(), String>> {
        Box::pin(async move {
            match &self.saver {
                Some(saver) => saver.thinking_level(level).await.map_err(|e| e.to_string()),
                None => Ok(()),
            }
        })
    }

    fn record_session_name(&self, name: &str) -> BoxFuture<'_, std::result::Result<String, String>> {
        let name = name.to_owned();
        Box::pin(async move {
            match &self.saver {
                Some(saver) => saver.session_name(&name).await.map_err(|e| e.to_string()),
                None => Ok(name.trim().to_owned()),
            }
        })
    }

    fn reload_credentials(&self) -> std::result::Result<(), String> {
        self.config.reload_auth().map_err(|e| e.to_string())?;
        // The list of the last refresh has only the models the credentials of that time could use.
        self.reread_models().map(|_| ())
    }

    fn set_long_retention(&self, long: bool) -> bool {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = cache.long_retention != Some(long);
        cache.long_retention = Some(long);
        changed
    }

    fn expect_rewrite(&self) {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.stats.forget_previous();
    }

    fn rewind_cache(&self, kept: &[Message]) {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.stats.rewind_to(kept);
    }

    fn provider_for(&self, model: &Model) -> Result<Arc<dyn Provider>, String> {
        let auth = self.config.auth_for(&model.provider).map_err(|e| e.to_string())?;
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner).clone();
        build_provider_with(model, auth.as_ref(), cache).map_err(|e| e.to_string())
    }

    fn usage(&self) -> Option<Arc<UsageService>> {
        Some(self.usage.clone())
    }

    fn prepare_prompt(&self, text: &str, history: &[Message]) -> Prepared {
        // The skill is matched on the prompt as sent, then the brief is added (as in the print and line modes).
        let steer = self.skills.as_ref().and_then(|s| s.message_for(text, history));
        let mut brief_root = self.brief_root.lock().unwrap_or_else(PoisonError::into_inner);
        if history.is_empty() {
            // The prompt before was refused and is gone from the history, its block with it: this one is the first again.
            brief_root.clone_from(&self.brief_cwd);
        }
        // Once per conversation: a history that already holds the block (a resumed session) gets no second one.
        let root = brief_root
            .take()
            .filter(|_| !history.iter().any(crate::interactive::has_brief));
        Prepared {
            text: root.map_or_else(|| text.to_owned(), |root| add_brief(text, &root, &self.base_prompt)),
            steer,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use spidair::config::{AgentDir, Config, Env};
    use spidair_rpc::Host;
    use spidair_types::{CancelToken, Model, StreamRequest};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::RpcHost;
    use crate::usage_host;

    /// An anthropic-messages model with a literal key, and an openai-completions model whose key is `$SPIDAIR_OAI_KEY`.
    const MODELS_JSON: &str = r#"{"providers": {
        "anth": {"baseUrl": "BASE", "api": "anthropic-messages", "apiKey": "sk-test-anthropic",
                 "models": [{"id": "claude-test", "name": "Claude test"}]},
        "oai": {"baseUrl": "BASE", "api": "openai-completions", "apiKey": "$SPIDAIR_OAI_KEY",
                "models": [{"id": "gpt-test", "name": "GPT test"}]}}}"#;

    /// A mock HTTP server on 127.0.0.1 that answers every request with a 400 and reports each request line.
    async fn request_line_server() -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind 127.0.0.1:0");
        let base = format!("http://{}", listener.local_addr().expect("local address"));
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut line = String::new();
                let _ = BufReader::new(&mut socket).read_line(&mut line).await;
                let _ = tx.send(line.trim_end().to_owned());
                let body = r#"{"error":"mock"}"#;
                let reply = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (base, rx)
    }

    /// A temp agent dir whose `models.json` points both providers at `base`.
    fn agent_dir(base: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("models.json"), MODELS_JSON.replace("BASE", base)).expect("models.json");
        dir
    }

    fn config(dir: &tempfile::TempDir, env: &[(&str, &str)]) -> Arc<Config> {
        let config = Config::load(AgentDir::new(dir.path()), Env::fixed(env.iter().copied())).expect("config");
        Arc::new(config)
    }

    /// A host over the agent dir `dir` for a run in `dir`, with no skill injection (the environment names none).
    fn host(config: &Arc<Config>, dir: &std::path::Path) -> RpcHost {
        RpcHost::new(
            config.clone(),
            usage_host::service(dir).unwrap(),
            &Env::fixed(std::iter::empty::<(&str, &str)>()),
            dir,
        )
    }

    fn model(config: &Config, provider: &str) -> Model {
        config
            .models()
            .iter()
            .find(|m| m.provider == provider)
            .cloned()
            .expect("model of the test provider")
    }

    #[tokio::test]
    async fn each_model_gets_the_provider_of_its_own_api() {
        let (base, mut requests) = request_line_server().await;
        let dir = agent_dir(&base);
        let config = config(&dir, &[("SPIDAIR_OAI_KEY", "sk-test-openai")]);
        let host = host(&config, dir.path());

        for provider in ["anth", "oai"] {
            let model = model(&config, provider);
            let built = host.provider_for(&model).expect("provider with credentials");
            let mut events = built.stream(
                StreamRequest {
                    model,
                    ..StreamRequest::default()
                },
                CancelToken::new(),
            );
            // The 400 is the stream's only event: receiving it means the request has been sent.
            let _ = events.recv().await;
        }
        // Anthropic's Messages API and OpenAI's chat completions are different paths on the same server.
        assert_eq!(
            requests.recv().await.expect("first request"),
            "POST /v1/messages HTTP/1.1"
        );
        assert_eq!(
            requests.recv().await.expect("second request"),
            "POST /chat/completions HTTP/1.1"
        );
    }

    /// After any refresh of the catalogue, the models of a provider the user had just logged in to stayed out of the list.
    #[tokio::test]
    async fn a_login_brings_the_providers_models_also_after_a_refresh() {
        let dir = agent_dir("http://127.0.0.1:1");
        let config = config(&dir, &[]);
        let host = host(&config, dir.path());
        let listed = |provider: &str| host.available_models().iter().any(|m| m.provider == provider);
        host.reread_models().expect("a refresh");
        assert!(listed("anth") && !listed("oai"));
        let auth = r#"{"oai": {"type": "api_key", "key": "sk-test"}}"#;
        std::fs::write(dir.path().join("auth.json"), auth).expect("auth.json");
        host.reload_credentials().expect("the credentials");
        assert!(listed("anth") && listed("oai"));
    }

    #[tokio::test]
    async fn a_model_without_its_credentials_fails_with_a_reason_and_no_secret() {
        let (base, _requests) = request_line_server().await;
        let dir = agent_dir(&base);
        // `$SPIDAIR_OAI_KEY` is unset here, so the openai-completions provider has no key.
        let config = config(&dir, &[]);
        let host = host(&config, dir.path());
        let reason = host
            .provider_for(&model(&config, "oai"))
            .err()
            .expect("provider without credentials");
        assert!(
            reason.contains("SPIDAIR_OAI_KEY"),
            "the reason names the missing variable: {reason}"
        );
        assert!(
            host.provider_for(&model(&config, "anth")).is_ok(),
            "the literal key still works"
        );
        assert!(
            host.usage().is_some(),
            "the usage command is served by the agent dir's service"
        );
    }

    fn user(text: &str) -> spidair_types::Message {
        spidair_types::Message::User(spidair_types::UserMessage::new(text))
    }

    /// A host that briefs a workspace holding one file.
    fn briefing_host() -> (RpcHost, tempfile::TempDir) {
        let dir = agent_dir("http://127.0.0.1:1");
        std::fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();
        let config = config(&dir, &[]);
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        (
            RpcHost::new(config, usage_host::service(dir.path()).unwrap(), &env, dir.path()),
            dir,
        )
    }

    #[test]
    fn the_first_prompt_gets_the_brief_and_the_second_does_not() {
        let (host, _dir) = briefing_host();
        let first = host.prepare_prompt("one", &[]).text;
        assert!(first.starts_with("one\n\n<workspace>"), "{first}");
        assert_eq!(host.prepare_prompt("two", &[user(&first)]).text, "two");
    }

    #[test]
    fn the_prompt_after_a_refused_first_one_is_briefed() {
        let (host, _dir) = briefing_host();
        assert!(host.prepare_prompt("refused", &[]).text.contains("<workspace>"));
        // The refused prompt was taken out of the history.
        assert!(host.prepare_prompt("again", &[]).text.contains("<workspace>"));
        // After a compaction the history has no block, but it is not a new conversation.
        assert_eq!(host.prepare_prompt("later", &[user("the summary")]).text, "later");
    }

    #[test]
    fn the_rules_file_of_the_system_prompt_is_not_briefed() {
        let (host, dir) = briefing_host();
        std::fs::write(dir.path().join("AGENTS.md"), "Be brief.").unwrap();
        let host = host.with_base_prompt("You help.\nBe brief.\n".to_owned());
        let text = host.prepare_prompt("one", &[]).text;
        assert!(text.contains("--- main.rs") && !text.contains("Be brief."), "{text}");
    }

    #[test]
    fn a_resumed_history_with_a_brief_gets_no_second_one() {
        let (host, _dir) = briefing_host();
        let history = [user("earlier\n\n<workspace>\nmain.rs\n</workspace>")];
        assert_eq!(host.prepare_prompt("after resume", &history).text, "after resume");
    }

    /// A mock models.dev endpoint answering `body` to every `GET`.
    async fn serving_models_dev(body: serde_json::Value) -> wiremock::MockServer {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body.to_string()))
            .mount(&server)
            .await;
        server
    }

    /// The `subagent` tool's check reads the model files at each spawn (see `subagents::model_reader`): a refresh's
    /// models.dev listing is what the next spawn's check sees, as it is what the panel shows.
    #[tokio::test]
    async fn a_refresh_is_what_the_next_spawns_check_reads() {
        let server = serving_models_dev(serde_json::json!({
            "opencode-go": {"models": {"glm-5.2": {"id": "glm-5.2", "name": "GLM-5.2"}}}
        }))
        .await;
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            dir.path().join("auth.json"),
            serde_json::json!({"opencode-go": {"type": "api_key", "key": "k"}}).to_string(),
        )
        .expect("auth.json");
        let url = server.uri();
        let env = Env::fixed([(spidair_config::MODELS_DEV_URL, url.as_str())]);
        let config = Arc::new(Config::load(AgentDir::new(dir.path()), env.clone()).expect("config"));

        let read = crate::subagents::model_reader(&config);
        assert!(
            !read().expect("the files read").iter().any(|m| m.id == "glm-5.2"),
            "the built-in catalog has no glm-5.2"
        );
        let host = RpcHost::new(config, usage_host::service(dir.path()).unwrap(), &env, dir.path());

        let answer = Host::refresh_models(&host).await;
        assert!(answer.errors.is_empty(), "{:?}", answer.errors);
        assert!(answer.generation > 0, "a read names its generation");
        assert!(
            answer.models.iter().any(|m| m.id == "glm-5.2"),
            "the refresh read models.dev"
        );
        let checked = read().expect("the files read");
        assert!(
            checked.iter().any(|m| m.provider == "opencode-go" && m.id == "glm-5.2"),
            "the next spawn's check sees the model models.dev listed"
        );
    }

    /// Two reads answer in reverse order (a refresh runs on a task of its own, Ctrl+D's re-read on another): the older
    /// answer does not put its list back in what the panel is served next.
    #[test]
    fn an_older_read_does_not_overwrite_a_newer_one() {
        let dir = agent_dir("http://127.0.0.1:1");
        let cfg = config(&dir, &[]);
        let host = host(&cfg, dir.path());
        let listed = |id: &str| Model {
            id: id.to_owned(),
            provider: "oai".to_owned(),
            ..Model::default()
        };
        let newer = vec![listed("gpt-new")];
        let older = vec![listed("gpt-old")];
        // The newer read answers first; the older one lands after it.
        host.remember(2, &newer);
        host.remember(1, &older);
        assert_eq!(
            Host::available_models(&host),
            newer,
            "the panel is served the newer read's list"
        );
    }
    #[test]
    fn rewind_cache_tells_the_cache_stats_about_the_kept_conversation() {
        let base = "http://127.0.0.1:9";
        let dir = agent_dir(base);
        let config = config(&dir, &[("SPIDAIR_OAI_KEY", "sk-test-openai")]);
        let stats = spidair_provider::CacheStats::default();
        let host = host(&config, dir.path()).with_cache(spidair_provider::CacheOptions {
            stats: stats.clone(),
            ..spidair_provider::CacheOptions::default()
        });
        let now = spidair_types::ids::now_ms();
        let kept = vec![
            spidair_types::UserMessage::new("kept").into(),
            spidair_types::AssistantMessage {
                content: vec![spidair_types::ContentBlock::text("ok")],
                api: "anthropic-messages".into(),
                provider: "p".into(),
                model: "m".into(),
                stop_reason: spidair_types::StopReason::Stop,
                usage: spidair_types::Usage {
                    input: 100,
                    ..spidair_types::Usage::default()
                },
                timestamp: now,
                ..spidair_types::AssistantMessage::default()
            }
            .into(),
        ];
        assert!(!format!("{stats:?}").contains("rewind: Some("));
        Host::rewind_cache(&host, &kept);
        assert!(
            format!("{stats:?}").contains("rewind: Some("),
            "RpcHost::rewind_cache must record the kept messages in the shared cache stats"
        );
    }
}
