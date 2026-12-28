//! The prompt-cache warning of the host: Node's cache-control `ctx.ui.notify` (warning) when a request busts the cache
//! (`extensions/cache-control/index.ts`). The provider reports each bust before its request is sent
//! (`spidair_provider::CacheOptions::notify`), and the TUI shows it as a warning notice. Print mode has no notice: Node's
//! print mode has no UI either. RPC has no notice channel yet (see the report of the port).
//!
//! The setting is `cache-control.warn` (default true): the user settings win per key over the config file, as Node's
//! `loadConfig` does. A value that is not a boolean is the default, as Node's `parseConfig` does.
//!
//! A compaction rewrites the conversation on purpose, so the request after it is not compared with the one before it:
//! [`after_compaction`] forgets the previous request (Node's `session_compact`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use spidair_agent::{CompactOutcome, Compaction};
use spidair_provider::{BustCause, BustNotifier, CacheStats};
use spidair_tui::app::UiRequest;
use spidair_types::{BoxFuture, CancelToken, Message, Model, Result};
use tokio::sync::mpsc::UnboundedSender;

use crate::config::Env;
use crate::skills::config_path;

/// The config namespace of this extension (`cache-control` in the config file and the user settings).
const NAMESPACE: &str = "cache-control";
const WARN: &str = "warn";
const ASK_AFTER_IDLE: &str = "askAfterIdle";
const UNATTENDED_MINUTES: &str = "unattendedMinutes";
/// `cache-control.unattendedMinutes` when it is not set.
const UNATTENDED_DEFAULT: Duration = Duration::from_mins(5);

/// The notifier that shows each bust as a warning notice on the TUI, or `None` when `cache-control.warn` is false.
pub(crate) fn warning(env: &Env, ui: &UnboundedSender<UiRequest>) -> Option<BustNotifier> {
    if !warn_enabled(env) {
        return None;
    }
    let ui = ui.clone();
    Some(Arc::new(move |text: &str, _: BustCause| {
        ui.send(UiRequest::CacheBust { text: text.to_owned() }).ok();
    }))
}

/// Where the agent of this session is, once it is built: the bust notifier is made before the agent exists.
pub(crate) type AgentSlot = Arc<std::sync::OnceLock<spidair_agent::Agent>>;

/// The custom message type of a bust told to the agent.
pub(crate) const AGENT_NOTICE_TYPE: &str = "cache_bust";

/// `notify` that also tells the agent of `slot` (operator, 2026-12-09: a bust is critical, and the agent must know so it
/// can find the cause and propose a fix). The notice is a hidden custom message that rides on the agent's next request
/// ([`spidair_agent::Agent::notice`]): it never causes a request of its own, and it sits after the busted prefix. The queueing runs on a task: the provider calls
/// the notifier while it builds a request, inside the agent's run, and steering from there could wait on the agent's
/// own lock.
///
/// A model switch is not told to the agent (operator, 2026-12-17: a new model always starts a new cache, which the
/// operator expects): its warning stays on the screen only. Only a bust of the prefix under the same model is.
pub(crate) fn with_agent_notice(notify: Option<BustNotifier>, slot: AgentSlot) -> Option<BustNotifier> {
    let notify = notify?;
    Some(Arc::new(move |text: &str, cause: BustCause| {
        notify(text, cause);
        if cause == BustCause::ModelSwitch {
            return;
        }
        let (Some(agent), Ok(runtime)) = (slot.get().cloned(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let message = agent_notice(text);
        runtime.spawn(async move { agent.notice(message) });
    }))
}

/// The hidden message the agent gets for a bust `text`.
pub(crate) fn agent_notice(text: &str) -> Message {
    Message::Custom(spidair_types::CustomMessage {
        custom_type: AGENT_NOTICE_TYPE.to_owned(),
        content: spidair_types::UserContent::Text(format!(
            "[engine notice] The prompt cache was busted on the request just sent: {text} The operator treats a \
             prompt-cache bust as critical. Tell the operator what caused it (what changed in the request prefix, and \
             which action of yours or the engine's did it), whether it was avoidable, and propose a fix in the engine \
             if it was not intended. Do not repeat the action that caused it."
        )),
        display: false,
        details: None,
        timestamp: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0)),
        extra: spidair_types::Extra::new(),
    })
}

/// `cache-control.warn`: the user settings' value when they set the key, else the config file's, else true. A value
/// that is not a boolean gives true.
pub(crate) fn warn_enabled(env: &Env) -> bool {
    setting_enabled(env, NAMESPACE, WARN)
}

/// `cache-control.askAfterIdle` (default true): ask before a large prompt that follows an idle period longer than the
/// provider cache (see `interactive::cache_idle`). Read as `warn_enabled` reads its key.
pub(crate) fn ask_after_idle_enabled(env: &Env) -> bool {
    setting_enabled(env, NAMESPACE, ASK_AFTER_IDLE)
}

/// `cache-control.unattendedMinutes` (default 5; a part of a minute is allowed): with no key pressed for so long nobody is
/// there, and a question whose answer only saves money is answered with its cheap choice (see
/// `interactive::money_question`). A value that is no positive number is the default.
pub(crate) fn unattended_after(env: &Env) -> Duration {
    setting(env, NAMESPACE, UNATTENDED_MINUTES)
        .and_then(|value| value.as_f64())
        .filter(|minutes| *minutes > 0.0)
        .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
        .unwrap_or(UNATTENDED_DEFAULT)
}

/// A boolean of `namespace_name` in the user settings, else in the config file, else true; as [`warn_enabled`] reads it.
pub(crate) fn setting_enabled(env: &Env, namespace_name: &str, key: &str) -> bool {
    setting(env, namespace_name, key)
        .as_ref()
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// The value of `namespace_name`'s `key` in the user settings, else in the config file.
fn setting(env: &Env, namespace_name: &str, key: &str) -> Option<Value> {
    let user = namespace(&user_settings_path(env), namespace_name).and_then(|mut m| m.remove(key));
    user.or_else(|| namespace(&config_path(env), namespace_name)?.remove(key))
}

/// `compaction` as the agent calls it, with the previous request forgotten in `stats` after each compaction that
/// succeeds.
pub(crate) fn after_compaction(inner: Arc<dyn Compaction>, stats: CacheStats) -> Arc<dyn Compaction> {
    Arc::new(ForgetAfterCompaction { inner, stats })
}

struct ForgetAfterCompaction {
    inner: Arc<dyn Compaction>,
    stats: CacheStats,
}

impl Compaction for ForgetAfterCompaction {
    fn threshold(&self, model: &Model) -> Option<u64> {
        self.inner.threshold(model)
    }

    fn overflow_retry(&self, model: &Model) -> bool {
        self.inner.overflow_retry(model)
    }

    fn recovers_overflow(&self) -> bool {
        self.inner.recovers_overflow()
    }

    // Both must be forwarded: the trait defaults would drop the headless guard's per-response check and its count.
    fn checks_each_response(&self) -> bool {
        self.inner.checks_each_response()
    }

    fn tokens(&self, messages: &[Message]) -> u64 {
        self.inner.tokens(messages)
    }

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            let outcome = self.inner.compact(messages, cancel).await?;
            self.stats.forget_previous();
            Ok(outcome)
        })
    }
}

/// `SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json`.
fn user_settings_path(env: &Env) -> PathBuf {
    env.get("SPIDAIR_USER_SETTINGS").map_or_else(
        || {
            let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or_default();
            PathBuf::from(home)
                .join(".config")
                .join("spidair")
                .join("user-settings.json")
        },
        PathBuf::from,
    )
}

/// The `cache-control` object of a JSON file. A missing, unreadable, invalid or non-object file gives None.
fn namespace(path: &PathBuf, namespace_name: &str) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    value.get(namespace_name)?.as_object().cloned()
}

#[cfg(test)]
mod tests {

    use super::*;
    use spidair_types::CancelToken;

    fn env_with(dir: &std::path::Path, config: Option<&str>, user: Option<&str>) -> Env {
        let mut vars = vec![("HOME".to_owned(), dir.display().to_string())];
        if let Some(text) = config {
            let path = dir.join("config.json");
            std::fs::write(&path, text).unwrap();
            vars.push(("SPIDAIR_CONFIG".to_owned(), path.display().to_string()));
        }
        if let Some(text) = user {
            let path = dir.join("user-settings.json");
            std::fs::write(&path, text).unwrap();
            vars.push(("SPIDAIR_USER_SETTINGS".to_owned(), path.display().to_string()));
        }
        Env::fixed(vars)
    }

    /// Keeps each request's messages as JSON and answers "ok" at once.
    #[derive(Default)]
    struct Recording(std::sync::Mutex<Vec<String>>);

    impl spidair_types::Provider for Recording {
        fn stream(
            &self,
            req: spidair_types::StreamRequest,
            _cancel: CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            self.0
                .lock()
                .unwrap()
                .push(serde_json::to_string(&req.messages).unwrap());
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let message = spidair_types::AssistantMessage {
                content: vec![spidair_types::ContentBlock::text("ok")],
                ..spidair_types::AssistantMessage::default()
            };
            tx.try_send(spidair_types::AssistantEvent::Done {
                reason: spidair_types::StopReason::Stop,
                message: Box::new(message),
            })
            .unwrap();
            rx
        }
    }

    #[tokio::test]
    async fn a_bust_tells_the_agent_what_busted_and_asks_for_the_cause() {
        let text = "Prompt cache will be busted: tool list changed (added a). About 9 tokens will be reprocessed.";
        let Message::Custom(m) = agent_notice(text) else {
            panic!("a custom message");
        };
        assert_eq!(m.custom_type, AGENT_NOTICE_TYPE);
        assert!(
            !m.display,
            "hidden from the transcript: the operator already has the warning"
        );
        let spidair_types::UserContent::Text(body) = m.content else {
            panic!("text");
        };
        assert!(body.contains(text), "{body}");
        assert!(body.contains("critical") && body.contains("propose a fix"), "{body}");

        // The notifier hands the same notice to the agent, which sends it with its next request.
        let provider = Arc::new(Recording::default());
        let slot = AgentSlot::default();
        let agent = spidair_agent::Agent::new(spidair_agent::AgentConfig::new(provider.clone(), Model::default()));
        assert!(slot.set(agent.clone()).is_ok());
        let warn: BustNotifier = Arc::new(|_: &str, _: BustCause| {});
        let notify = with_agent_notice(Some(warn), slot).expect("a notifier");
        notify(text, BustCause::PrefixChange);
        // The notice is queued by a task the notifier spawned.
        tokio::task::yield_now().await;
        agent.prompt(Message::User(spidair_types::UserMessage::new("go"))).await;
        let requests = provider.0.lock().unwrap();
        assert!(
            requests[0].contains("[engine notice]") && requests[0].contains(text),
            "{requests:?}"
        );
    }

    #[test]
    fn without_a_warning_there_is_no_agent_notice_either() {
        // `cache-control.warn` false: no notifier at all, so the agent is not told either.
        assert!(with_agent_notice(None, Arc::default()).is_none());
    }

    #[test]
    fn the_notifier_still_warns_before_the_agent_exists() {
        let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&told);
        let warn: BustNotifier = Arc::new(move |t: &str, _: BustCause| sink.lock().unwrap().push(t.to_owned()));
        let notify = with_agent_notice(Some(warn), Arc::default()).expect("a notifier");
        notify("busted", BustCause::PrefixChange);
        notify("switched", BustCause::ModelSwitch);
        assert_eq!(*told.lock().unwrap(), vec!["busted".to_owned(), "switched".to_owned()]);
    }

    #[test]
    fn the_warning_is_on_unless_a_file_says_false() {
        let dir = tempfile::tempdir().unwrap();
        assert!(warn_enabled(&env_with(dir.path(), None, None)), "no files: the default");
        assert!(!warn_enabled(&env_with(
            dir.path(),
            Some(r#"{"cache-control":{"warn":false}}"#),
            None
        )));
        assert!(warn_enabled(&env_with(
            dir.path(),
            Some(r#"{"cache-control":{"warn":true}}"#),
            None
        )));
    }

    #[test]
    fn nobody_is_there_after_five_minutes_unless_a_file_says_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let after = |config: Option<&str>, user: Option<&str>| {
            let text = |minutes: &str| format!(r#"{{"cache-control":{{"unattendedMinutes":{minutes}}}}}"#);
            unattended_after(&env_with(
                dir.path(),
                config.map(text).as_deref(),
                user.map(text).as_deref(),
            ))
        };
        assert_eq!(after(None, None), Duration::from_mins(5));
        assert_eq!(after(Some("10"), None), Duration::from_mins(10));
        assert_eq!(
            after(Some("10"), Some("0.5")),
            Duration::from_secs(30),
            "the user's file wins"
        );
        for bad in ["0", "-1", "\"soon\"", "1e300"] {
            assert_eq!(after(None, Some(bad)), Duration::from_mins(5), "{bad}");
        }
    }

    #[test]
    fn ask_after_idle_is_on_unless_a_file_says_false() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ask_after_idle_enabled(&env_with(dir.path(), None, None)));
        let off = Some(r#"{"cache-control":{"askAfterIdle":false}}"#);
        assert!(!ask_after_idle_enabled(&env_with(dir.path(), off, None)));
        assert!(
            warn_enabled(&env_with(dir.path(), off, None)),
            "the warn key is separate"
        );
    }

    #[test]
    fn user_settings_win_per_key_and_a_non_boolean_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let config = Some(r#"{"cache-control":{"warn":false}}"#);
        assert!(warn_enabled(&env_with(
            dir.path(),
            config,
            Some(r#"{"cache-control":{"warn":true}}"#)
        )));
        assert!(!warn_enabled(&env_with(dir.path(), config, Some(r#"{"other":{}}"#))));
        assert!(warn_enabled(&env_with(
            dir.path(),
            config,
            Some(r#"{"cache-control":{"warn":"no"}}"#)
        )));
        assert!(warn_enabled(&env_with(dir.path(), Some("not json"), None)));
    }

    #[test]
    fn the_notifier_is_none_when_the_warning_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(
            warning(
                &env_with(dir.path(), Some(r#"{"cache-control":{"warn":false}}"#), None),
                &tx
            )
            .is_none()
        );
        assert!(warning(&env_with(dir.path(), None, None), &tx).is_some());
    }

    /// A compaction that succeeds or fails as `ok` says.
    struct Fixed {
        ok: bool,
    }

    impl Compaction for Fixed {
        fn threshold(&self, _model: &Model) -> Option<u64> {
            None
        }

        fn compact<'a>(
            &'a self,
            _messages: &'a [Message],
            _cancel: CancelToken,
        ) -> BoxFuture<'a, Result<CompactOutcome>> {
            let result = if self.ok {
                Ok(CompactOutcome {
                    messages: Vec::new(),
                    summary: "summary".into(),
                    tokens_before: 10,
                    first_kept_entry_id: None,
                })
            } else {
                Err(spidair_types::Error::Aborted)
            };
            Box::pin(async move { result })
        }
    }

    /// A compaction that reports its own per-response check and token count (the headless guard does).
    struct Headless;

    impl Compaction for Headless {
        fn threshold(&self, _model: &Model) -> Option<u64> {
            Some(1)
        }

        fn compact<'a>(
            &'a self,
            _messages: &'a [Message],
            _cancel: CancelToken,
        ) -> BoxFuture<'a, Result<CompactOutcome>> {
            Box::pin(async { Err(spidair_types::Error::Aborted) })
        }

        fn checks_each_response(&self) -> bool {
            true
        }

        fn tokens(&self, _messages: &[Message]) -> u64 {
            7
        }
    }

    #[test]
    fn the_wrapper_forwards_tokens_and_checks_each_response() {
        let wrapped = after_compaction(Arc::new(Headless), CacheStats::default());
        assert!(wrapped.checks_each_response());
        assert_eq!(wrapped.tokens(&[]), 7);
        assert_eq!(wrapped.threshold(&Model::default()), Some(1));
        let plain = after_compaction(Arc::new(Fixed { ok: true }), CacheStats::default());
        assert!(!plain.checks_each_response());
        assert_eq!(plain.tokens(&[]), 0);
    }

    #[tokio::test]
    async fn only_a_compaction_that_happened_forgets_the_previous_request() {
        let stats = CacheStats::default();
        let done = after_compaction(Arc::new(Fixed { ok: true }), stats.clone());
        assert!(done.compact(&[], CancelToken::new()).await.is_ok());
        assert_eq!(stats.forgets(), 1);
        let failed = after_compaction(Arc::new(Fixed { ok: false }), stats.clone());
        assert!(failed.compact(&[], CancelToken::new()).await.is_err());
        assert_eq!(stats.forgets(), 1, "a failed compaction rewrote nothing");
    }

    #[test]
    fn a_bust_warning_reaches_the_ui_as_a_cache_bust() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let notify = warning(&env_with(dir.path(), None, None), &tx).unwrap();
        notify(
            "Prompt cache will be busted: x. About 5 tokens will be reprocessed.",
            BustCause::PrefixChange,
        );
        match rx.try_recv() {
            Ok(UiRequest::CacheBust { text }) => {
                assert_eq!(
                    text,
                    "Prompt cache will be busted: x. About 5 tokens will be reprocessed."
                );
            }
            other => panic!("{other:?}"),
        }
    }
}
