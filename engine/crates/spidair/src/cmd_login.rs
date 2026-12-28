//! `/login`: the sign-in kinds of Pi and Node spidair. Anthropic is the Claude Pro/Max subscription (OAuth: browser
//! login with a local callback, or copy-code login for a browser elsewhere, as Pi offers them); the Anthropic API is
//! the separate provider `anthropic-api` (an API key billed to the API balance), so both are stored at once. The
//! other providers take an API key. Everything goes to `auth.json` under Pi's lock (see `oauth`), so Pi, Node spidair
//! and this engine share it; the running session picks the new credentials up at once (`on_stored`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use spidair::config::{AgentDir, Env};
use spidair_models::llama_swap::load_saved;
use spidair_provider::external::{self, BoxFuture, ExternalProvider, LoginUi, NotifyLevel};
use spidair_tui::app::UiRequest;
use spidair_tui::overlay::login_list::{self, BASE, SignedInFacts};
use spidair_tui::widgets::Level;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

mod google;
mod llama_swap;

use crate::oauth::{self, Callback, Login, Pkce};

/// Called with the provider whose credentials were stored (reload them, rebuild the current model's provider).
pub(crate) type OnStored = Arc<dyn Fn(&str) + Send + Sync>;

/// The providers `/login <provider>` takes. `anthropic` is the subscription; `llama-swap` is the local setup flow
/// (no key); the rest take an API key. The `/login` panel offers the same list as [`login_list::BASE`].
pub(crate) const PROVIDERS: &[&str] = &[
    "anthropic",
    "anthropic-api",
    "llama-swap",
    "opencode",
    "opencode-go",
    "openai",
    "google",
    "google-antigravity",
    "google-vertex",
    "openrouter",
    "groq",
    "xai",
    "deepseek",
    "mistral",
    "cerebras",
];

/// Pi's Anthropic login methods.
const METHODS: [&str; 2] = ["Browser login (default)", "Copy code login (headless)"];

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

fn pick(ui: &UnboundedSender<UiRequest>, title: &str, items: Vec<String>, then: impl FnOnce(usize) + Send + 'static) {
    let (reply, chosen) = oneshot::channel();
    let request = UiRequest::Select {
        title: title.to_owned(),
        items,
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    tokio::spawn(async move {
        if let Ok(Some(index)) = chosen.await {
            then(index);
        }
    });
}

/// `/login <provider>`. The bare `/login` opens the panel in the TUI, which then sends the provider it chose.
pub(crate) fn login(ui: &UnboundedSender<UiRequest>, provider: &str, on_stored: OnStored) {
    let path = match AgentDir::locate() {
        Ok(dir) => dir.path().join("auth.json"),
        Err(e) => return notify(ui, format!("Login failed: {e}"), Level::Error),
    };
    login_at(ui, &path, provider, on_stored);
}

/// [`login`] with the `auth.json` to write (tests).
pub(crate) fn login_at(ui: &UnboundedSender<UiRequest>, path: &Path, provider: &str, on_stored: OnStored) {
    login_with(
        ui,
        path,
        provider,
        on_stored,
        &crate::google_oauth::Endpoints::default(),
    );
}

/// [`login_at`] with the Google endpoints and OAuth client source (tests point them at fakes).
pub(crate) fn login_with(
    ui: &UnboundedSender<UiRequest>,
    path: &Path,
    provider: &str,
    on_stored: OnStored,
    google: &crate::google_oauth::Endpoints,
) {
    if provider.is_empty() {
        return notify(ui, "Usage: /login [provider]", Level::Info);
    }
    start(ui, path, provider, on_stored, google);
}

/// The labels of the `/login` panel's entries that are signed in (Node's `isSignedIn`): an env var is set, a credential
/// is stored in `auth.json` under the entry's login id, or the llama-swap URL is saved in `config_file`. Only presence
/// is read, never a value.
pub(crate) fn signed_in(agent_dir: &Path, config_file: &Path, env: &Env) -> Vec<String> {
    let store = oauth::read_store(&agent_dir.join("auth.json")).unwrap_or_default();
    let saved_llama_swap = matches!(load_saved(config_file), Ok(Some(_)));
    BASE.iter()
        .filter(|entry| {
            let facts = SignedInFacts {
                env_set: entry.env.is_some_and(|name| env.get(name).is_some()),
                stored: login_list::login_id(entry).is_some_and(|id| store.contains_key(id)),
                saved_llama_swap,
            };
            login_list::is_signed_in(entry, facts)
        })
        .map(|entry| entry.label.to_owned())
        .collect()
}

/// The sign-in dialogs of an external provider, shown through the TUI's request channel.
struct Bridge {
    ui: UnboundedSender<UiRequest>,
}

impl LoginUi for Bridge {
    fn select(&self, title: String, options: Vec<String>) -> BoxFuture<Option<String>> {
        let (reply, chosen) = oneshot::channel();
        let request = UiRequest::Select {
            title,
            items: options.clone(),
            reply,
        };
        let sent = self.ui.send(request).is_ok();
        Box::pin(async move {
            if !sent {
                return None;
            }
            let index = chosen.await.ok().flatten()?;
            options.get(index).cloned()
        })
    }

    fn input(&self, title: String, placeholder: Option<String>, masked: bool) -> BoxFuture<Option<String>> {
        let (reply, typed) = oneshot::channel();
        let request = UiRequest::Input {
            title,
            placeholder,
            masked,
            reply,
        };
        let sent = self.ui.send(request).is_ok();
        Box::pin(async move {
            if !sent {
                return None;
            }
            typed.await.ok().flatten()
        })
    }

    fn open_url(&self, url: String, title: Option<String>) {
        oauth::open_browser(&url);
        let what = title.unwrap_or_else(|| "Open this URL to sign in".to_owned());
        notify(&self.ui, format!("{what}: {url}"), Level::Info);
    }

    fn notify(&self, message: String, level: NotifyLevel) {
        let level = match level {
            NotifyLevel::Info => Level::Info,
            NotifyLevel::Warning => Level::Warning,
            NotifyLevel::Error => Level::Error,
        };
        notify(&self.ui, message, level);
    }
}

/// Runs an external provider's own sign-in in a task; the provider stores whatever it needs itself.
fn external_login(ui: &UnboundedSender<UiRequest>, provider: ExternalProvider, on_stored: OnStored) {
    let ui = ui.clone();
    tokio::spawn(async move {
        let name = provider.name().to_owned();
        let bridge = Arc::new(Bridge { ui: ui.clone() });
        match provider.login(bridge).await {
            Ok(outcome) if outcome.ok => {
                on_stored(&name);
                notify(&ui, format!("Logged in to {name}: {}", outcome.message), Level::Info);
            }
            Ok(outcome) => notify(
                &ui,
                format!("Login to {name} not completed: {}", outcome.message),
                Level::Info,
            ),
            Err(e) => notify(&ui, format!("Login to {name} failed: {e}"), Level::Error),
        }
    });
}

fn start(
    ui: &UnboundedSender<UiRequest>,
    path: &Path,
    provider: &str,
    on_stored: OnStored,
    google: &crate::google_oauth::Endpoints,
) {
    if let Some(external) = external::get(provider) {
        return external_login(ui, external, on_stored);
    }
    if !PROVIDERS.contains(&provider) {
        let known: Vec<String> = PROVIDERS
            .iter()
            .map(|p| (*p).to_owned())
            .chain(external::names())
            .collect();
        return notify(
            ui,
            format!("Unknown provider {provider}. Known: {}.", known.join(", ")),
            Level::Error,
        );
    }
    if provider == "llama-swap" {
        return llama_swap::start(ui, &Env::process(), on_stored);
    }
    if provider == "google-vertex" {
        return google::vertex_check(ui, crate::google_adc::AdcSource::from_env());
    }
    if provider == "google-antigravity" {
        return pick_google(ui, path, google.clone(), on_stored);
    }
    if provider != "anthropic" {
        return ask_key(ui, path, provider, on_stored);
    }
    let (answer, path) = (ui.clone(), path.to_owned());
    pick(
        ui,
        "Select Anthropic login method:",
        METHODS.iter().map(|m| (*m).to_owned()).collect(),
        move |index| {
            let flow = if index == 0 {
                anthropic_browser
            } else {
                anthropic_copy_code
            };
            flow(&answer, path, on_stored);
        },
    );
}

/// The Google AI subscription row: what was discovered, then the sign-in itself, through [`google::antigravity`].
fn pick_google(ui: &UnboundedSender<UiRequest>, path: &Path, ep: crate::google_oauth::Endpoints, on_stored: OnStored) {
    google::antigravity(ui, path.to_owned(), ep, on_stored);
}

/// Asks for `provider`'s API key in a masked input and stores it; an empty answer stores nothing.
fn ask_key(ui: &UnboundedSender<UiRequest>, path: &Path, provider: &str, on_stored: OnStored) {
    let (reply, typed) = oneshot::channel();
    let request = UiRequest::Input {
        title: format!("Paste your API key for {provider}"),
        placeholder: Some(format!("{provider} API key")),
        masked: true,
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    let (ui, path, provider) = (ui.clone(), path.to_owned(), provider.to_owned());
    tokio::spawn(async move {
        let key = typed
            .await
            .ok()
            .flatten()
            .map(|k| k.trim().to_owned())
            .unwrap_or_default();
        if key.is_empty() {
            return notify(
                &ui,
                format!("Login to {provider} cancelled: no key stored."),
                Level::Info,
            );
        }
        let name = provider.clone();
        let stored = oauth::update_store_async(path, move |map| {
            map.insert(name, serde_json::json!({"type": "api_key", "key": key}));
            Ok(())
        })
        .await;
        match stored {
            Ok(()) => {
                on_stored(&provider);
                notify(&ui, format!("Logged in to {provider}: API key stored."), Level::Info);
            }
            Err(e) => notify(&ui, format!("Login failed: {e}"), Level::Error),
        }
    });
}

/// Pi's browser login: a callback server on localhost, the sign-in page opened in the browser, and an input to paste
/// the redirect URL or code into when the browser runs elsewhere. Whichever comes first is used; the input closes by
/// itself when the browser finished the login.
fn anthropic_browser(ui: &UnboundedSender<UiRequest>, path: PathBuf, on_stored: OnStored) {
    let pkce = match Pkce::new() {
        Ok(p) => p,
        Err(e) => return notify(ui, format!("Login failed: {e}"), Level::Error),
    };
    let callback = Callback::bind();
    let redirect = callback.as_ref().map_or_else(
        || "http://localhost:53692/callback".to_owned(),
        |c| c.redirect_uri.clone(),
    );
    let url = oauth::authorize_url(&pkce, &redirect);
    oauth::open_browser(&url);
    let (reply, typed) = oneshot::channel();
    let request = UiRequest::InputDescribed {
        title: "Sign in to Anthropic (Claude Pro/Max)".into(),
        description: format!(
            "Complete the login in your browser (it was opened); this closes by itself when it is done. If the browser \
             is on another machine, open this URL there and paste the final redirect URL here:\n\n{url}"
        ),
        placeholder: Some(redirect.clone()),
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    let ui = ui.clone();
    tokio::spawn(async move {
        let done = Arc::new(AtomicBool::new(false));
        let from_browser = callback.map(|cb| {
            let (state, done) = (pkce.verifier.clone(), Arc::clone(&done));
            tokio::task::spawn_blocking(move || cb.wait(&state, &|| done.load(Ordering::Relaxed)))
        });
        // The pasted answer and the browser's redirect race; a cancelled input ends the login.
        let browser = async {
            match from_browser {
                Some(handle) => handle.await.ok().flatten(),
                None => std::future::pending().await,
            }
        };
        let code = tokio::select! {
            pasted = typed => match pasted.ok().flatten() {
                Some(text) => from_paste(&text, &pkce),
                None => Err("cancelled".to_owned()),
            },
            Some(code) = browser => Ok((code, pkce.verifier.clone())),
        };
        done.store(true, Ordering::Relaxed);
        finish(&ui, &path, code, &pkce, &redirect, &on_stored, oauth::TOKEN_URL).await;
    });
}

/// Pi's copy-code login: the browser shows the code (`code#state`) to paste back.
fn anthropic_copy_code(ui: &UnboundedSender<UiRequest>, path: PathBuf, on_stored: OnStored) {
    let pkce = match Pkce::new() {
        Ok(p) => p,
        Err(e) => return notify(ui, format!("Login failed: {e}"), Level::Error),
    };
    let redirect = oauth::copy_code_redirect().to_owned();
    let url = oauth::authorize_url(&pkce, &redirect);
    let (reply, typed) = oneshot::channel();
    let request = UiRequest::InputDescribed {
        title: "Sign in to Anthropic (Claude Pro/Max)".into(),
        description: format!("Open this URL in a browser, sign in, then paste the code Anthropic shows:\n\n{url}"),
        placeholder: Some("code#state".into()),
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    let ui = ui.clone();
    tokio::spawn(async move {
        let code = match typed.await.ok().flatten() {
            Some(text) => from_paste(&text, &pkce),
            None => Err("cancelled".to_owned()),
        };
        finish(&ui, &path, code, &pkce, &redirect, &on_stored, oauth::TOKEN_URL).await;
    });
}

/// The code and state of a pasted answer; a state that is not this login's is refused (Pi: "OAuth state mismatch").
fn from_paste(text: &str, pkce: &Pkce) -> Result<(String, String), String> {
    let (code, state) = oauth::parse_input(text);
    if state.as_deref().is_some_and(|s| s != pkce.verifier) {
        return Err("OAuth state mismatch".into());
    }
    let code = code.ok_or("missing authorization code")?;
    Ok((code, state.unwrap_or_else(|| pkce.verifier.clone())))
}

/// Exchanges the code at `token_url` (Anthropic's in the app) and stores the login, or says why not.
#[expect(
    clippy::too_many_arguments,
    reason = "the flow's parts: the window, the store, the paste, the endpoint"
)]
async fn finish(
    ui: &UnboundedSender<UiRequest>,
    path: &Path,
    code: Result<(String, String), String>,
    pkce: &Pkce,
    redirect: &str,
    on_stored: &OnStored,
    token_url: &str,
) {
    let (code, state) = match code {
        Ok(c) => c,
        Err(e) if e == "cancelled" => {
            return notify(ui, "Login to Anthropic cancelled: nothing stored.", Level::Info);
        }
        Err(e) => return notify(ui, format!("Login to Anthropic failed: {e}"), Level::Error),
    };
    notify(ui, "Exchanging the authorization code for tokens...", Level::Info);
    let client = match spidair_http::client() {
        Ok(client) => client,
        Err(e) => return notify(ui, format!("Login to Anthropic failed: {e}"), Level::Error),
    };
    let login: Result<Login, _> = oauth::exchange(&client, token_url, &code, &state, pkce, redirect).await;
    let stored = match login {
        Ok(login) => oauth::store_login_async(path, "anthropic", &login).await,
        Err(e) => Err(e),
    };
    match stored {
        Ok(()) => {
            on_stored("anthropic");
            notify(ui, "Logged in to Anthropic (Claude Pro/Max).", Level::Info);
        }
        Err(e) => notify(ui, format!("Login to Anthropic failed: {e}"), Level::Error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    fn noop() -> OnStored {
        Arc::new(|_| {})
    }

    #[test]
    fn a_pasted_answer_of_another_login_is_refused() {
        let p = Pkce::from_verifier("mine".into());
        assert_eq!(from_paste("c#mine", &p), Ok(("c".into(), "mine".into())));
        assert_eq!(from_paste("c", &p), Ok(("c".into(), "mine".into())));
        assert_eq!(from_paste("c#other", &p), Err("OAuth state mismatch".into()));
        assert_eq!(from_paste("  ", &p), Err("missing authorization code".into()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_bare_login_is_a_usage_notice_the_panel_replaces_it_in_the_tui() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        login_at(&ui, &dir.path().join("auth.json"), "", noop());
        let Some(UiRequest::Notify { text, .. }) = rx.recv().await else {
            panic!("a notice")
        };
        assert_eq!(text, "Usage: /login [provider]");
    }

    #[test]
    fn every_panel_entry_with_a_login_id_is_a_known_provider() {
        // OmniRoute is in the panel (config/login-providers.json) but main's `/login` does not take it yet: Enter on
        // its row gets main's "Unknown provider" notice. Adding it to PROVIDERS is main's call, not the panel's.
        const PANEL_ONLY: &[&str] = &["omniroute"];
        for entry in BASE {
            if let Some(id) = login_list::login_id(entry) {
                assert!(
                    PROVIDERS.contains(&id) || PANEL_ONLY.contains(&id),
                    "{id} is not in PROVIDERS"
                );
            }
        }
    }

    #[test]
    fn the_signed_in_marker_reads_the_store_and_the_env_by_presence_only() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        std::fs::write(
            &auth,
            r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1},"openai":{"type":"api_key","key":"sk-x"}}"#,
        )
        .unwrap();
        let env = Env::fixed([("OPENROUTER_API_KEY", "")]);
        let signed = signed_in(dir.path(), &dir.path().join("config.json"), &env);
        assert_eq!(signed, ["Anthropic", "OpenAI"], "a stored login, not an empty env var");
        let env = Env::fixed([("GEMINI_API_KEY", "k")]);
        let signed = signed_in(dir.path(), &dir.path().join("config.json"), &env);
        assert!(signed.contains(&"Gemini".to_owned()));
        assert!(
            !signed.iter().any(|label| label == "Anthropic API"),
            "its own store id is anthropic-api"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_api_key_is_stored_under_the_lock_and_reported_by_provider_only() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#,
        )
        .unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        login_at(
            &ui,
            &path,
            "anthropic-api",
            Arc::new(move |p| log.lock().unwrap().push(p.to_owned())),
        );
        let Some(UiRequest::Input { reply, masked, .. }) = rx.recv().await else {
            panic!("an input")
        };
        assert!(masked);
        reply.send(Some(" sk-test-key ".into())).unwrap();
        let Some(UiRequest::Notify { text, .. }) = rx.recv().await else {
            panic!("a notice")
        };
        assert_eq!(text, "Logged in to anthropic-api: API key stored.");
        let map = oauth::read_store(&path).unwrap();
        assert_eq!(map["anthropic-api"]["key"], "sk-test-key");
        assert_eq!(map["anthropic"]["type"], "oauth", "the subscription login stays");
        assert_eq!(*seen.lock().unwrap(), vec!["anthropic-api".to_owned()]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn anthropic_asks_for_pis_two_methods_and_copy_code_shows_the_url() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        login_at(&ui, &dir.path().join("auth.json"), "anthropic", noop());
        let Some(UiRequest::Select { title, items, reply }) = rx.recv().await else {
            panic!("a select")
        };
        assert_eq!(title, "Select Anthropic login method:");
        assert_eq!(items, METHODS.map(str::to_owned).to_vec());
        reply.send(Some(1)).unwrap();
        let Some(UiRequest::InputDescribed { description, reply, .. }) = rx.recv().await else {
            panic!("the code input")
        };
        assert!(description.contains("https://claude.ai/oauth/authorize?"));
        assert!(description.contains("redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback"));
        reply.send(None).unwrap();
        let Some(UiRequest::Notify { text, .. }) = rx.recv().await else {
            panic!("a notice")
        };
        assert_eq!(text, "Login to Anthropic cancelled: nothing stored.");
    }

    fn node_available() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// Registers the real fake external provider under `name`.
    fn register_fake(name: &str) {
        let script = format!("{}/../../tools/fake-external-provider.mjs", env!("CARGO_MANIFEST_DIR"));
        let mut spec = external::ExternalSpec::new(name, "node");
        spec.args = vec![script];
        spec.env.insert("FAKE_PROVIDER_NAME".into(), name.to_owned());
        external::register(ExternalProvider::new(spec));
    }

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> UiRequest {
        tokio::time::timeout(std::time::Duration::from_mins(1), rx.recv())
            .await
            .expect("a request in time")
            .expect("an open channel")
    }

    async fn next_notice(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> String {
        let UiRequest::Notify { text, .. } = next(rx).await else {
            panic!("a notice")
        };
        text
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_external_login_bridges_its_dialogs_and_reports_the_outcome() {
        if !node_available() {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let name = "fake-login-ok";
        register_fake(name);
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        login_at(
            &ui,
            &dir.path().join("auth.json"),
            name,
            Arc::new(move |p| log.lock().unwrap().push(p.to_owned())),
        );
        let UiRequest::Select { title, items, reply } = next(&mut rx).await else {
            panic!("a select")
        };
        assert_eq!(title, "Pick an account");
        assert_eq!(items, ["work", "personal"]);
        reply.send(Some(0)).unwrap();
        let UiRequest::Input { masked, reply, .. } = next(&mut rx).await else {
            panic!("an input")
        };
        assert!(masked);
        reply.send(Some("t".into())).unwrap();
        assert_eq!(next_notice(&mut rx).await, "fake: signed in");
        assert_eq!(
            next_notice(&mut rx).await,
            format!("Logged in to {name}: Signed in as work")
        );
        assert_eq!(*seen.lock().unwrap(), vec![name.to_owned()]);
        external::get(name).unwrap().shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_external_login_is_not_completed_and_stores_nothing() {
        if !node_available() {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let name = "fake-login-cancel";
        register_fake(name);
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        login_at(
            &ui,
            &dir.path().join("auth.json"),
            name,
            Arc::new(move |p| log.lock().unwrap().push(p.to_owned())),
        );
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("a select")
        };
        reply.send(None).unwrap();
        assert_eq!(
            next_notice(&mut rx).await,
            format!("Login to {name} not completed: cancelled")
        );
        assert!(seen.lock().unwrap().is_empty());
        external::get(name).unwrap().shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_unknown_provider_notice_lists_external_names() {
        let name = "fake-login-listed";
        external::register(ExternalProvider::new(external::ExternalSpec::new(name, "node")));
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        login_at(&ui, &dir.path().join("auth.json"), "nope", noop());
        let text = next_notice(&mut rx).await;
        assert!(
            text.starts_with("Unknown provider nope.") && text.contains(name),
            "{text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_whose_window_is_gone_starts_nothing() {
        let (ui, rx) = unbounded_channel();
        drop(rx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let on_stored: OnStored = Arc::new(move |p| log.lock().unwrap().push(p.to_owned()));
        login_at(&ui, &path, "anthropic", Arc::clone(&on_stored));
        login_at(&ui, &path, "openai", on_stored);
        assert!(!path.exists());
        assert!(seen.lock().unwrap().is_empty(), "nothing is reported as stored");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dialog_of_a_gone_window_answers_nothing_and_a_pick_keeps_its_index() {
        let (ui, rx) = unbounded_channel();
        drop(rx);
        let bridge = Bridge { ui: ui.clone() };
        assert_eq!(bridge.select("t".into(), vec!["a".into()]).await, None);
        assert_eq!(bridge.input("t".into(), None, true).await, None);

        let (ui, mut rx) = unbounded_channel();
        let bridge = Bridge { ui: ui.clone() };
        let picked = tokio::spawn(async move { bridge.select("t".into(), vec!["a".into(), "b".into()]).await });
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("a select")
        };
        reply.send(Some(1)).unwrap();
        assert_eq!(picked.await.unwrap(), Some("b".into()));

        let bridge = Bridge { ui: ui.clone() };
        let out_of_range = tokio::spawn(async move { bridge.select("t".into(), vec!["a".into()]).await });
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("a select")
        };
        reply.send(Some(5)).unwrap();
        assert_eq!(
            out_of_range.await.unwrap(),
            None,
            "an index past the options picks nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bridge_notices_keep_their_level_and_a_warning_is_not_an_error() {
        let (ui, mut rx) = unbounded_channel();
        let bridge = Bridge { ui: ui.clone() };
        LoginUi::notify(&bridge, "careful".into(), NotifyLevel::Warning);
        LoginUi::notify(&bridge, "broken".into(), NotifyLevel::Error);
        let UiRequest::Notify { level, .. } = next(&mut rx).await else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Warning);
        let UiRequest::Notify { level, .. } = next(&mut rx).await else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Error);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_external_provider_that_does_not_start_says_it_failed() {
        let name = "fake-login-missing";
        external::register(ExternalProvider::new(external::ExternalSpec::new(
            name,
            "/nonexistent/spidair-test-binary",
        )));
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        login_at(&ui, &dir.path().join("auth.json"), name, noop());
        let text = next_notice(&mut rx).await;
        assert!(text.starts_with(&format!("Login to {name} failed:")), "{text}");
    }

    async fn a_key_answer_that_is_empty_or_cancelled_stores_nothing(answer: Option<String>) {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        login_at(&ui, &path, "openai", noop());
        let UiRequest::Input { reply, .. } = next(&mut rx).await else {
            panic!("an input")
        };
        reply.send(answer).unwrap();
        assert_eq!(next_notice(&mut rx).await, "Login to openai cancelled: no key stored.");
        assert!(!path.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_api_key_that_is_empty_or_cancelled_stores_nothing() {
        a_key_answer_that_is_empty_or_cancelled_stores_nothing(Some("   ".to_owned())).await;
        a_key_answer_that_is_empty_or_cancelled_stores_nothing(None).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_api_key_that_cannot_be_written_is_reported_and_not_stored() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        // The folder of auth.json is a file: the lock cannot be taken there.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        login_at(&ui, &blocker.join("auth.json"), "openai", noop());
        let UiRequest::Input { reply, .. } = next(&mut rx).await else {
            panic!("an input")
        };
        reply.send(Some("sk-x".into())).unwrap();
        let text = next_notice(&mut rx).await;
        assert!(text.starts_with("Login failed:"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_method_pick_that_is_cancelled_asks_nothing_more() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        login_at(&ui, &dir.path().join("auth.json"), "anthropic", noop());
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("a select")
        };
        reply.send(None).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err(), "no sign-in starts without a method");
    }

    /// Looks every 10 ms until `done`.
    async fn until(done: impl Fn() -> bool) {
        while !done() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_code_login_whose_window_closed_starts_nothing() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let on_stored: OnStored = Arc::new(|_| panic!("nothing is stored"));
        login_at(&ui, &path, "anthropic", Arc::clone(&on_stored));
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("a select")
        };
        drop(rx);
        reply.send(Some(1)).unwrap();
        // The copy-code flow owns the other handle and drops it when it returns.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            until(|| Arc::strong_count(&on_stored) == 1),
        )
        .await
        .expect("the copy-code flow returned");
        assert!(!path.exists());
    }

    fn ok_login_body() -> String {
        r#"{"access_token":"A","refresh_token":"R","expires_in":600}"#.to_owned()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pasted_code_is_exchanged_and_stored_as_the_anthropic_login() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let (url, t) = oauth::tests::fake_token_server(vec![(200, ok_login_body())]);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let on_stored: OnStored = Arc::new(move |p| log.lock().unwrap().push(p.to_owned()));
        let pkce = Pkce::from_verifier("ver".into());
        finish(
            &ui,
            &path,
            Ok(("code1".into(), "ver".into())),
            &pkce,
            "http://localhost:1/callback",
            &on_stored,
            &url,
        )
        .await;
        assert_eq!(
            next_notice(&mut rx).await,
            "Exchanging the authorization code for tokens..."
        );
        assert_eq!(next_notice(&mut rx).await, "Logged in to Anthropic (Claude Pro/Max).");
        let stored = oauth::stored_login(&path, "anthropic").unwrap().expect("stored");
        assert_eq!(stored.access.0, "A");
        assert_eq!(*seen.lock().unwrap(), vec!["anthropic".to_owned()]);
        let body: serde_json::Value = serde_json::from_str(&t.join().unwrap()[0]).unwrap();
        assert_eq!(body["code_verifier"], "ver");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_exchange_or_a_refused_paste_stores_nothing_and_says_why() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let pkce = Pkce::from_verifier("ver".into());
        let redirect = "http://localhost:1/callback";

        let (url, _t) = oauth::tests::fake_token_server(vec![(400, r#"{"error":"invalid_grant"}"#.into())]);
        finish(
            &ui,
            &path,
            Ok(("c".into(), "ver".into())),
            &pkce,
            redirect,
            &noop(),
            &url,
        )
        .await;
        assert_eq!(
            next_notice(&mut rx).await,
            "Exchanging the authorization code for tokens..."
        );
        let text = next_notice(&mut rx).await;
        assert!(
            text.starts_with("Login to Anthropic failed:") && text.contains("invalid_grant"),
            "{text}"
        );
        assert!(oauth::stored_login(&path, "anthropic").unwrap().is_none());

        finish(&ui, &path, Err("cancelled".into()), &pkce, redirect, &noop(), &url).await;
        assert_eq!(
            next_notice(&mut rx).await,
            "Login to Anthropic cancelled: nothing stored."
        );
        finish(
            &ui,
            &path,
            Err("OAuth state mismatch".into()),
            &pkce,
            redirect,
            &noop(),
            &url,
        )
        .await;
        assert_eq!(
            next_notice(&mut rx).await,
            "Login to Anthropic failed: OAuth state mismatch"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_that_cannot_be_stored_is_reported_after_the_exchange() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let (url, _t) = oauth::tests::fake_token_server(vec![(200, ok_login_body())]);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let on_stored: OnStored = Arc::new(move |p| log.lock().unwrap().push(p.to_owned()));
        let pkce = Pkce::from_verifier("ver".into());
        finish(
            &ui,
            &blocker.join("auth.json"),
            Ok(("c".into(), "ver".into())),
            &pkce,
            "http://localhost:1/callback",
            &on_stored,
            &url,
        )
        .await;
        let _exchanging = next_notice(&mut rx).await;
        let text = next_notice(&mut rx).await;
        assert!(text.starts_with("Login to Anthropic failed:"), "{text}");
        assert!(
            seen.lock().unwrap().is_empty(),
            "nothing stored, so nothing reported as stored"
        );
    }
}
