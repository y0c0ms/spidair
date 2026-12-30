//! External provider processes: a model provider that lives in its own program and talks to the engine over
//! stdio, one JSON object per line (protocol v1, `docs/engine/EXTERNAL-PROVIDERS.md`).
//!
//! [`ExternalProvider`] starts the program on the first request, does the `hello` handshake, streams model
//! responses, bridges the sign-in dialogs to a [`LoginUi`], restarts the program after a crash (at most 3 times in
//! 60 s) and stops it after an idle period. Providers are registered process-wide with [`register`] and found by
//! name with [`get`]; `provider_with_cache` serves models whose `api` is [`EXTERNAL_API`] from that registry.

mod conn;
mod log;
mod platform;
mod provider;
mod wire;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use serde::Deserialize;

pub use provider::ExternalProvider;

/// The protocol version this engine speaks.
pub const PROTOCOL: u32 = 1;

/// The `api` of models served by external providers.
pub const EXTERNAL_API: &str = "external";

/// How an external provider program is started (from the user's own config, never from a project).
#[derive(Debug, Clone)]
pub struct ExternalSpec {
    /// Provider name (the `provider` of its models).
    pub name: String,
    /// Program to run. No shell is used; a leading `~` is the home directory.
    pub command: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Environment variables added to the engine's.
    pub env: BTreeMap<String, String>,
    /// Working directory (default: the engine's).
    pub cwd: Option<PathBuf>,
    /// The program is stopped after this long with nothing in flight.
    pub idle_timeout: Duration,
    /// The longest a stream may be silent before it ends as a stall; not the idle timeout: a model that thinks for a while
    /// sends nothing.
    pub stream_silence: Duration,
    /// File the program's stderr lines are appended to, as `external <name>: <line>` (redacted, at most 500 characters a
    /// line and 200 lines a minute).
    pub log_file: Option<PathBuf>,
    /// Hides the secrets of a line before it is logged. The default changes nothing: the host sets its redactor.
    pub redact: fn(&str) -> String,
}

impl ExternalSpec {
    /// A spec for `command` with no arguments, a 300 s idle timeout and no log file.
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
            idle_timeout: Duration::from_mins(5),
            stream_silence: Duration::from_mins(5),
            log_file: None,
            redact: str::to_owned,
        }
    }
}

/// What the program supports (from `hello`; absent keys are false).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
#[expect(clippy::struct_excessive_bools, reason = "the four flags of the wire format")]
pub struct Capabilities {
    /// It has a sign-in (`login`).
    pub login: bool,
    /// It lists its models (`list_models`).
    pub list_models: bool,
    /// Its models take images.
    pub images: bool,
    /// Its models reason.
    pub reasoning: bool,
}

/// The program's answer to `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Hello {
    /// Protocol version it speaks.
    pub protocol: u32,
    /// Its own name for itself.
    pub name: String,
    /// What it supports.
    #[serde(default)]
    pub capabilities: Capabilities,
}

/// How a sign-in ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginOutcome {
    /// True when signed in.
    pub ok: bool,
    /// Text for the user.
    pub message: String,
}

/// Importance of a [`LoginUi::notify`] message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyLevel {
    /// Information.
    Info,
    /// Warning.
    Warning,
    /// Error.
    Error,
}

/// A boxed future, so [`LoginUi`] stays object safe.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The dialogs a sign-in may ask for; `None` answers mean the user cancelled.
pub trait LoginUi: Send + Sync {
    /// Asks the user to pick one of `options`.
    fn select(&self, title: String, options: Vec<String>) -> BoxFuture<Option<String>>;
    /// Asks the user for text (`masked`: show no echo, for secrets).
    fn input(&self, title: String, placeholder: Option<String>, masked: bool) -> BoxFuture<Option<String>>;
    /// Shows `url` (to open in a browser); no answer.
    fn open_url(&self, url: String, title: Option<String>);
    /// Shows a message; no answer.
    fn notify(&self, message: String, level: NotifyLevel);
}

fn registry() -> &'static Mutex<BTreeMap<String, ExternalProvider>> {
    static REGISTRY: OnceLock<Mutex<BTreeMap<String, ExternalProvider>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Registers `provider` under its name, replacing (and stopping) one registered before.
pub fn register(provider: ExternalProvider) {
    let old = registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(provider.name().to_owned(), provider);
    if let (Some(old), Ok(rt)) = (old, tokio::runtime::Handle::try_current()) {
        rt.spawn(async move { old.shutdown().await });
    }
}

/// The registered provider called `name`.
pub fn get(name: &str) -> Option<ExternalProvider> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
        .cloned()
}

/// Names of the registered providers.
pub fn names() -> Vec<String> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys()
        .cloned()
        .collect()
}

/// Stops every registered provider's program (the engine is exiting). They start again on the next request.
pub async fn shutdown_all() {
    let all: Vec<ExternalProvider> = registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    let mut set = tokio::task::JoinSet::new();
    for p in all {
        set.spawn(async move { p.shutdown().await });
    }
    while set.join_next().await.is_some() {}
}
