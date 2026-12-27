//! The two Google rows of `/login`: `google-antigravity` (the Google AI subscription: browser sign-in with the local
//! callback, or copy-code for a headless machine, then the tier check and the store) and `google-vertex` (no sign-in
//! here: Vertex AI uses gcloud Application Default Credentials; the row checks them and says what to run).
//! Notices never hold a token; an ineligible account shows Google's own text and validation URL.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{METHODS, OnStored, notify, pick};
use crate::google_adc::AdcSource;
use crate::google_oauth::{self as g, CREDS_LABEL, CliLogin, ClientSource, Discovery, Endpoints, GoogleClient};
use crate::oauth::{self, Pkce};

/// The title of the sign-in dialogs and the name in the notices.
const NAME: &str = "Google AI subscription (Antigravity)";

/// What the Vertex row says when gcloud ADC gives a token.
pub(super) const VERTEX_READY: &str = "Vertex AI uses your gcloud credentials (Application Default Credentials): ready. \
Add projects with /import-providers (Antigravity / Google) or `spidair providers import --harness google`.";

/// What the Vertex row says when it does not.
fn vertex_missing(why: &str) -> String {
    format!(
        "Vertex AI uses your gcloud credentials (Application Default Credentials), and they are not ready: {why}\n\
         Run `gcloud auth application-default login`, then /login google-vertex again."
    )
}

/// The text of an error for a notice: a Config error is its own message (Google's text and URL as they are).
fn message(e: spidair_types::Error) -> String {
    match e {
        spidair_types::Error::Config(m) => m,
        other => other.to_string(),
    }
}

/// `google-vertex`: checks that ADC gives a token (the token itself is dropped at once) and reports.
pub(super) fn vertex_check(ui: &UnboundedSender<UiRequest>, source: AdcSource) {
    let ui = ui.clone();
    tokio::spawn(async move {
        notify(&ui, "Checking gcloud Application Default Credentials…", Level::Info);
        match source.token().await {
            Ok(_) => notify(&ui, VERTEX_READY, Level::Info),
            Err(e) => notify(&ui, vertex_missing(&message(e)), Level::Warning),
        }
    });
}

/// The Antigravity row: one notice on what this machine has (a client, a Google CLI sign-in to import, both, or
/// neither and the steps that give a client), then the import of that sign-in when there is one, then the two methods
/// Anthropic's login offers. The import runs in a task, so the picker never waits for it. When another sign-in is
/// stored already, nothing is imported unasked: replacing it is a choice of the picker.
pub(super) fn antigravity(ui: &UnboundedSender<UiRequest>, path: PathBuf, ep: Endpoints, on_stored: OnStored) {
    let found = ep.discovery();
    let (has_client, has_login) = (found.client.is_some(), found.login.is_some());
    let level = if has_client || has_login {
        Level::Info
    } else {
        Level::Warning
    };
    // The refresh token says which sign-in it is: the access token changes at every refresh. (A store that cannot be
    // read cannot be written either: the import then says so.)
    let stored = g::stored(&path).ok().flatten();
    let replaces = found
        .login
        .as_ref()
        .zip(stored)
        .is_some_and(|(login, stored)| stored.tokens.refresh.0 != login.refresh.0);
    // A notice is one line, cut at the screen's width: short enough for 60 columns.
    let said = if replaces { KEPT.to_owned() } else { state_line(&found) };
    notify(ui, said, level);
    if let Some(login) = found.login.clone()
        && !replaces
    {
        import(ui, &path, &ep, login, has_client, &on_stored);
    }
    let google = found.client.clone();
    // Nothing at all: the state line already lists the steps. A sign-in that was imported needs them again for the
    // refresh to work; importing it needs none.
    if google.is_none() && has_login {
        notify(ui, found.missing().for_import(), Level::Warning);
    }
    let mut choices: Vec<String> = Vec::new();
    if google.is_some() {
        choices.extend(METHODS.iter().map(|m| (*m).to_owned()));
    }
    let methods = choices.len();
    let other = found.login.filter(|_| replaces);
    if other.is_some() {
        choices.push(REPLACE.to_owned());
    }
    if choices.is_empty() {
        return;
    }
    let answer = ui.clone();
    pick(
        ui,
        "Select Google AI subscription login method:",
        choices,
        move |index| match (picked(index, methods), google, other) {
            (Picked::Replace, _, Some(login)) => import(&answer, &path, &ep, login, has_client, &on_stored),
            (Picked::CopyCode, Some(google), _) => copy_code(&answer, path, ep, google, on_stored),
            (_, Some(google), _) => browser(&answer, path, ep, google, on_stored),
            (_, None, _) => {}
        },
    );
}

/// What a row of the picker is.
#[derive(Debug, PartialEq, Eq)]
enum Picked {
    Browser,
    CopyCode,
    Replace,
}

/// Row `index` of a picker that starts with `methods` sign-in methods (none without a client), then the replacing.
fn picked(index: usize, methods: usize) -> Picked {
    if index >= methods {
        Picked::Replace
    } else if index == 0 {
        Picked::Browser
    } else {
        Picked::CopyCode
    }
}

/// The choice that replaces a stored sign-in with the Google CLI's.
const REPLACE: &str = "Replace the stored sign-in with the Gemini CLI's";
/// Said when the Gemini CLI holds another sign-in than the stored one.
const KEPT: &str = "Your Google sign-in is kept unless you replace it.";

/// The row's discovery state, in the style of the Vertex row: what was found, else the steps that give a client.
fn state_line(found: &Discovery) -> String {
    let label = found.client_from.unwrap_or(ClientSource::Environment).label();
    match (found.client.is_some(), found.login.is_some()) {
        (true, true) if label == CREDS_LABEL => {
            format!("{NAME}: found the OAuth client and a sign-in to import in {CREDS_LABEL}.")
        }
        (true, true) => format!("{NAME}: found the OAuth client in {label} and a sign-in to import in {CREDS_LABEL}."),
        (true, false) => format!("{NAME}: found the OAuth client in {label}; no Google CLI sign-in to import."),
        (false, true) => {
            format!("{NAME}: found a sign-in to import in {CREDS_LABEL}; no OAuth client, so it cannot be refreshed.")
        }
        (false, false) => found.missing().to_string(),
    }
}

/// Imports a Google CLI sign-in into spidair's own store: the project comes from Google (`loadCodeAssist`), as the
/// browser sign-in's does, so the stored login is one a model call can use. Nothing is written when Google refuses it
/// and the CLI's own file is never touched. The same tokens already stored change nothing.
fn import(
    ui: &UnboundedSender<UiRequest>,
    path: &Path,
    ep: &Endpoints,
    login: CliLogin,
    has_client: bool,
    on_stored: &OnStored,
) {
    let (ui, path, ep, on_stored) = (ui.clone(), path.to_owned(), ep.clone(), Arc::clone(on_stored));
    tokio::spawn(async move {
        if let Ok(Some(current)) = g::stored(&path)
            && current.tokens.access.0 == login.access.0
            && current.tokens.refresh.0 == login.refresh.0
        {
            return notify(&ui, already_current(&current, has_client), Level::Info);
        }
        let client = match spidair_http::client() {
            Ok(client) => client,
            Err(e) => return notify(&ui, format!("Not imported: {e}"), Level::Error),
        };
        let onboarded = match g::onboard(&client, &ep, &login.access).await {
            Ok(o) => o,
            Err(e) => {
                return notify(
                    &ui,
                    format!(
                        "Not imported: the sign-in in {CREDS_LABEL} could not be used: {}",
                        message(e)
                    ),
                    Level::Error,
                );
            }
        };
        let email = g::userinfo_email(&client, &ep, &login.access).await;
        let tokens = g::Tokens {
            access: login.access,
            refresh: login.refresh,
            expires_ms: login.expires_ms,
        };
        let stored = g::login_of(tokens, &onboarded, email);
        match g::store_async(&path, &stored).await {
            Ok(()) => {
                on_stored(g::PROVIDER);
                notify(&ui, imported(&stored, has_client), Level::Info);
            }
            Err(e) => notify(
                &ui,
                format!(
                    "Not imported: the sign-in in {CREDS_LABEL} could not be stored: {}",
                    message(e)
                ),
                Level::Error,
            ),
        }
    });
}

/// The notice of a sign-in that was written: its expiry, and whether a client can refresh it.
fn imported(login: &g::GoogleLogin, has_client: bool) -> String {
    let when = expiry_text(login.tokens.expires_ms);
    if has_client {
        format!("Imported the sign-in from {CREDS_LABEL}; {when}; refresh is covered.")
    } else {
        format!(
            "Imported the sign-in from {CREDS_LABEL}; {when}; it works until then, and refreshing it needs the OAuth \
             client."
        )
    }
}

/// The notice of a sign-in that was already the stored one (a second run changes nothing).
fn already_current(login: &g::GoogleLogin, has_client: bool) -> String {
    let when = expiry_text(login.tokens.expires_ms);
    if has_client {
        format!("Already current: the sign-in in {CREDS_LABEL} is the login stored; {when}.")
    } else {
        format!(
            "Already current: the sign-in in {CREDS_LABEL} is the login stored; {when}, and refreshing it needs the \
             OAuth client."
        )
    }
}

/// "expires in 42m", else that the token is already due for a refresh.
fn expiry_text(expires_ms: i64) -> String {
    let left = expires_ms - oauth::now_ms();
    if left <= 0 {
        return "its access token has expired".to_owned();
    }
    let minutes = left / 60_000;
    let span = if minutes < 1 {
        format!("{}s", left / 1000)
    } else if minutes < 90 {
        format!("{minutes}m")
    } else if minutes < 48 * 60 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}d", minutes / (24 * 60))
    };
    format!("expires in {span}")
}

/// Browser sign-in: the page is opened, a callback server on localhost waits for the redirect, and an input takes the
/// pasted redirect URL when the browser is elsewhere. Whichever comes first is used.
pub(super) fn browser(
    ui: &UnboundedSender<UiRequest>,
    path: PathBuf,
    ep: Endpoints,
    google: GoogleClient,
    on_stored: OnStored,
) {
    let (pkce, state) = match (Pkce::new(), g::new_state()) {
        (Ok(p), Ok(s)) => (p, s),
        (Err(e), _) | (_, Err(e)) => return notify(ui, format!("Login failed: {}", message(e)), Level::Error),
    };
    let callback = g::bind_callback();
    let redirect = callback
        .as_ref()
        .map_or_else(g::copy_code_redirect, |c| c.redirect_uri.clone());
    let url = g::authorize_url(&ep, &google, &pkce, &state, &redirect);
    oauth::open_browser(&url);
    let (reply, typed) = oneshot::channel();
    let request = UiRequest::InputDescribed {
        title: format!("Sign in to {NAME}"),
        description: format!(
            "Complete the login in your browser (it was opened); this closes by itself when it is done. If the browser \
             is on another machine, open this URL there and paste the final address (the page may fail to load) \
             here:\n\n{url}"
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
            let (state, done) = (state.clone(), Arc::clone(&done));
            tokio::task::spawn_blocking(move || cb.wait(&state, &|| done.load(Ordering::Relaxed)))
        });
        let browser = async {
            match from_browser {
                Some(handle) => handle.await.ok().flatten(),
                None => std::future::pending().await,
            }
        };
        let code = tokio::select! {
            pasted = typed => match pasted.ok().flatten() {
                Some(text) => g::parse_pasted(&text, &state).map_err(message),
                None => Err("cancelled".to_owned()),
            },
            Some(code) = browser => Ok(code),
        };
        done.store(true, Ordering::Relaxed);
        let flow = Flow {
            path: &path,
            ep: &ep,
            google: &google,
            pkce: &pkce,
            redirect: &redirect,
            on_stored: &on_stored,
        };
        finish(&ui, flow, code).await;
    });
}

/// Copy-code sign-in for a headless machine: the user opens the URL anywhere and pastes the address back.
pub(super) fn copy_code(
    ui: &UnboundedSender<UiRequest>,
    path: PathBuf,
    ep: Endpoints,
    google: GoogleClient,
    on_stored: OnStored,
) {
    let (pkce, state) = match (Pkce::new(), g::new_state()) {
        (Ok(p), Ok(s)) => (p, s),
        (Err(e), _) | (_, Err(e)) => return notify(ui, format!("Login failed: {}", message(e)), Level::Error),
    };
    let redirect = g::copy_code_redirect();
    let url = g::authorize_url(&ep, &google, &pkce, &state, &redirect);
    let (reply, typed) = oneshot::channel();
    let request = UiRequest::InputDescribed {
        title: format!("Sign in to {NAME}"),
        description: format!(
            "Open this URL in a browser and sign in. The last page fails to load: copy its address from the address bar \
             and paste it here:\n\n{url}"
        ),
        placeholder: Some(redirect.clone()),
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    let ui = ui.clone();
    tokio::spawn(async move {
        let code = match typed.await.ok().flatten() {
            Some(text) => g::parse_pasted(&text, &state).map_err(message),
            None => Err("cancelled".to_owned()),
        };
        let flow = Flow {
            path: &path,
            ep: &ep,
            google: &google,
            pkce: &pkce,
            redirect: &redirect,
            on_stored: &on_stored,
        };
        finish(&ui, flow, code).await;
    });
}

/// What the end of a sign-in needs besides the code.
struct Flow<'a> {
    path: &'a Path,
    ep: &'a Endpoints,
    google: &'a GoogleClient,
    pkce: &'a Pkce,
    redirect: &'a str,
    on_stored: &'a OnStored,
}

/// Exchange, tier check, email, store. Every step's failure is one notice.
async fn finish(ui: &UnboundedSender<UiRequest>, flow: Flow<'_>, code: Result<String, String>) {
    let Flow {
        path,
        ep,
        google,
        pkce,
        redirect,
        on_stored,
    } = flow;
    let code = match code {
        Ok(c) => c,
        Err(e) if e == "cancelled" => {
            return notify(ui, format!("Login to {NAME} cancelled: nothing stored."), Level::Info);
        }
        Err(e) => return notify(ui, format!("Login to {NAME} failed: {e}"), Level::Error),
    };
    let client = match spidair_http::client() {
        Ok(client) => client,
        Err(e) => return notify(ui, format!("Login to {NAME} failed: {e}"), Level::Error),
    };
    notify(ui, "Exchanging the authorization code for tokens...", Level::Info);
    let tokens = match g::exchange(&client, ep, google, &code, &pkce.verifier, redirect).await {
        Ok(t) => t,
        Err(e) => return notify(ui, format!("Login to {NAME} failed: {}", message(e)), Level::Error),
    };
    notify(ui, "Checking your Google AI subscription tier…", Level::Info);
    let onboarded = match g::onboard(&client, ep, &tokens.access).await {
        Ok(o) => o,
        // An ineligible free tier: Google's text and validation URL, as they are.
        Err(e) => return notify(ui, message(e), Level::Error),
    };
    let email = g::userinfo_email(&client, ep, &tokens.access).await;
    let login = g::login_of(tokens, &onboarded, email);
    match g::store_async(path, &login).await {
        Ok(()) => {
            on_stored(g::PROVIDER);
            let who = login.email.as_deref().map(|e| format!(" as {e}")).unwrap_or_default();
            notify(
                ui,
                format!("Logged in to {NAME}{who} (tier: {}).", onboarded.tier),
                Level::Info,
            );
        }
        Err(e) => notify(ui, format!("Login to {NAME} failed: {}", message(e)), Level::Error),
    }
}

#[cfg(test)]
mod tests {
    use super::super::login_with;
    use super::*;
    use crate::google_oauth::{ClientLookup, ClientMissing, ClientSource, fake_client};
    use serde_json::json;
    use spidair_import::Paths;
    use spidair_types::Secret;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use wiremock::matchers::{method, path as url_path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ACCESS: &str = "FAKE-G-ACCESS-0001";
    const REFRESH: &str = "FAKE-G-REFRESH-0001";

    fn endpoints(server: &MockServer) -> Endpoints {
        Endpoints {
            auth_url: "https://accounts.example/auth".into(),
            token_url: format!("{}/token", server.uri()),
            userinfo_url: format!("{}/userinfo", server.uri()),
            code_assist: server.uri(),
            poll_interval: std::time::Duration::from_millis(10),
            onboard_timeout: std::time::Duration::from_secs(5),
            client: ClientLookup::fixed(fake_client()),
        }
    }

    async fn next(rx: &mut UnboundedReceiver<UiRequest>) -> UiRequest {
        tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
            .await
            .expect("a request in time")
            .expect("an open channel")
    }

    async fn notice(rx: &mut UnboundedReceiver<UiRequest>) -> String {
        let UiRequest::Notify { text, .. } = next(rx).await else {
            panic!("a notice")
        };
        text
    }

    /// `n` notices, as they arrive (the import's own notice comes from its task, so the order is not fixed).
    async fn notices(rx: &mut UnboundedReceiver<UiRequest>, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < n {
            out.push(notice(rx).await);
        }
        out
    }

    /// `auth.json` as JSON.
    fn store_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// How many `loadCodeAssist` calls the server has seen (the flow asks twice for a project without a paid tier).
    async fn asks(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/v1internal:loadCodeAssist")
            .count()
    }

    fn state_of(description: &str) -> String {
        let at = description.find("state=").expect("a state parameter") + 6;
        description[at..].split(['&', '\n', ' ']).next().unwrap().to_owned()
    }

    async fn token_and_user(server: &MockServer) {
        Mock::given(method("POST"))
            .and(url_path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": ACCESS, "refresh_token": REFRESH, "expires_in": 3600})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(url_path("/userinfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"email": "me@example.com"})))
            .mount(server)
            .await;
    }

    /// Starts the copy-code flow and returns the paste reply with the pasted address of this login.
    async fn paste_address(rx: &mut UnboundedReceiver<UiRequest>) -> (oneshot::Sender<Option<String>>, String) {
        let UiRequest::InputDescribed { description, reply, .. } = next(rx).await else {
            panic!("the paste input")
        };
        assert!(description.contains("https://accounts.example/auth?"), "{description}");
        let state = state_of(&description);
        (
            reply,
            format!("http://127.0.0.1:51121/oauth-callback?code=FAKE-CODE&state={state}"),
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn copy_code_signs_in_checks_the_tier_and_stores_the_login() {
        let server = MockServer::start().await;
        token_and_user(&server).await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": "fake-proj-1"}),
            ))
            .mount(&server)
            .await;
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        copy_code(
            &ui,
            path.clone(),
            endpoints(&server),
            fake_client(),
            Arc::new(move |p| log.lock().unwrap().push(p.to_owned())),
        );
        let (reply, pasted) = paste_address(&mut rx).await;
        reply.send(Some(pasted)).unwrap();
        let texts = [notice(&mut rx).await, notice(&mut rx).await, notice(&mut rx).await];
        assert_eq!(texts[0], "Exchanging the authorization code for tokens...");
        assert_eq!(texts[1], "Checking your Google AI subscription tier…");
        assert_eq!(
            texts[2],
            "Logged in to Google AI subscription (Antigravity) as me@example.com (tier: standard-tier)."
        );
        for t in &texts {
            assert!(!t.contains(ACCESS) && !t.contains(REFRESH), "{t}");
        }
        assert_eq!(*seen.lock().unwrap(), vec!["google-antigravity".to_owned()]);
        let login = g::stored(&path).unwrap().unwrap();
        assert_eq!(login.project_id, "fake-proj-1");
        assert_eq!(login.email.as_deref(), Some("me@example.com"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_ineligible_free_tier_shows_googles_text_and_url_and_stores_nothing() {
        let server = MockServer::start().await;
        token_and_user(&server).await;
        let reason = "Your account is not eligible: verify it, then retry.";
        let url = "https://accounts.google.com/validate?id=AbC&x=1";
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "allowedTiers": [],
                "ineligibleTiers": [{"tierId": "free-tier", "reasonMessage": reason, "validationUrl": url}]
            })))
            .mount(&server)
            .await;
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        copy_code(
            &ui,
            path.clone(),
            endpoints(&server),
            fake_client(),
            Arc::new(|_| panic!("nothing is stored")),
        );
        let (reply, pasted) = paste_address(&mut rx).await;
        reply.send(Some(pasted)).unwrap();
        notice(&mut rx).await;
        notice(&mut rx).await;
        assert_eq!(notice(&mut rx).await, format!("{reason}\n{url}"));
        assert!(g::stored(&path).unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_exchange_and_a_foreign_paste_are_notices_without_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
            .mount(&server)
            .await;
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        copy_code(&ui, path.clone(), endpoints(&server), fake_client(), Arc::new(|_| {}));
        let (reply, pasted) = paste_address(&mut rx).await;
        reply.send(Some(pasted)).unwrap();
        notice(&mut rx).await;
        let text = notice(&mut rx).await;
        assert!(
            text.starts_with("Login to Google AI subscription (Antigravity) failed:"),
            "{text}"
        );
        assert!(text.contains("invalid_grant"), "{text}");
        copy_code(&ui, path, endpoints(&server), fake_client(), Arc::new(|_| {}));
        let (reply, _) = paste_address(&mut rx).await;
        reply
            .send(Some("http://127.0.0.1:51121/oauth-callback?code=c&state=other".into()))
            .unwrap();
        let text = notice(&mut rx).await;
        assert!(text.contains("another login"), "{text}");
        copy_code(
            &ui,
            dir.path().join("x.json"),
            endpoints(&server),
            fake_client(),
            Arc::new(|_| {}),
        );
        let (reply, _) = paste_address(&mut rx).await;
        reply.send(None).unwrap();
        assert_eq!(
            notice(&mut rx).await,
            "Login to Google AI subscription (Antigravity) cancelled: nothing stored."
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn login_google_antigravity_states_the_client_and_offers_the_two_methods() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let ep = Endpoints {
            client: ClientLookup::fixed(fake_client()),
            ..Endpoints::default()
        };
        login_with(
            &ui,
            &dir.path().join("auth.json"),
            "google-antigravity",
            Arc::new(|_| {}),
            &ep,
        );
        assert_eq!(
            notice(&mut rx).await,
            format!("{NAME}: found the OAuth client in the environment; no Google CLI sign-in to import.")
        );
        let UiRequest::Select { title, items, reply } = next(&mut rx).await else {
            panic!("a select")
        };
        assert_eq!(title, "Select Google AI subscription login method:");
        assert_eq!(items, METHODS.map(str::to_owned).to_vec());
        reply.send(Some(1)).unwrap();
        let UiRequest::InputDescribed { description, reply, .. } = next(&mut rx).await else {
            panic!("the paste input")
        };
        assert!(
            description.contains("https://accounts.google.com/o/oauth2/v2/auth?"),
            "{description}"
        );
        reply.send(None).unwrap();
        assert!(notice(&mut rx).await.contains("cancelled"));
    }

    #[test]
    fn the_rows_of_the_picker_are_the_two_methods_then_the_replacing() {
        assert_eq!(picked(0, 2), Picked::Browser);
        assert_eq!(picked(1, 2), Picked::CopyCode);
        assert_eq!(picked(2, 2), Picked::Replace);
        assert_eq!(picked(0, 0), Picked::Replace);
    }

    /// Takes the row's notice and its picker, which has the replacing choice, and answers `choice`.
    async fn answer_the_picker(rx: &mut UnboundedReceiver<UiRequest>, choice: Option<usize>) {
        assert_eq!(notice(rx).await, KEPT);
        let UiRequest::Select { items, reply, .. } = next(rx).await else {
            panic!("a select")
        };
        assert_eq!(items, [METHODS[0], METHODS[1], REPLACE]);
        reply.send(choice).unwrap();
    }

    /// Opening the row to look (or to sign in to the same account again) must not swap the stored sign-in for another one
    /// the Gemini CLI happens to hold.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_stored_sign_in_is_replaced_only_when_picked() {
        let server = import_server().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let mut kept = stored_login();
        kept.tokens.refresh = Secret("FAKE-ACCOUNT-B-REFRESH".into());
        g::store(&path, &kept).unwrap();
        let before = std::fs::read(&path).unwrap();
        let ep = Endpoints {
            client: ClientLookup::of(Discovery {
                client: Some(fake_client()),
                login: Some(cli_login()),
                ..Discovery::default()
            }),
            ..endpoints(&server)
        };
        let quiet: OnStored = Arc::new(|_| {});
        let choose = async |choice: Option<usize>| {
            let (ui, mut rx) = unbounded_channel();
            login_with(&ui, &path, "google-antigravity", Arc::clone(&quiet), &ep);
            answer_the_picker(&mut rx, choice).await;
            rx
        };
        choose(None).await;
        assert_eq!(asks(&server).await, 0, "nothing was asked of Google");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut rx = choose(Some(2)).await;
        assert!(notice(&mut rx).await.starts_with("Imported the sign-in"));
        assert_eq!(
            store_json(&path)["google-antigravity"]["refresh"],
            cli_login().refresh.0.as_str()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn login_google_antigravity_without_a_client_lists_the_three_steps_and_opens_nothing() {
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let missing = ClientMissing {
            looked: vec!["the environment".into(), "/h/.config/spidair/user-settings.json".into()],
        };
        let ep = Endpoints {
            client: ClientLookup::missing(missing.clone()),
            ..Endpoints::default()
        };
        login_with(
            &ui,
            &dir.path().join("auth.json"),
            "google-antigravity",
            Arc::new(|_| {}),
            &ep,
        );
        let text = notice(&mut rx).await;
        assert_eq!(text, missing.to_string());
        for step in [
            "1. sign in with `gemini` once",
            "2. set SPIDAIR_ANTIGRAVITY_CLIENT_ID",
            "3. add \"antigravity\" to user-settings.json",
        ] {
            assert!(text.contains(step), "{step} in {text}");
        }
        assert!(rx.try_recv().is_err(), "one notice, then no method picker follows");
    }

    /// A sign-in a Gemini CLI would have written, 42 minutes from now.
    fn cli_login() -> CliLogin {
        CliLogin {
            access: Secret("FAKE-GEMINI-ACCESS-0001".into()),
            refresh: Secret("FAKE-GEMINI-REFRESH-0001".into()),
            expires_ms: oauth::now_ms() + 42 * 60_000 + 30_000,
        }
    }

    fn stored_login() -> g::GoogleLogin {
        let login = cli_login();
        g::GoogleLogin {
            tokens: g::Tokens {
                access: login.access,
                refresh: login.refresh,
                expires_ms: login.expires_ms,
            },
            project_id: "gemini-proj-1".into(),
            email: None,
        }
    }

    #[test]
    fn the_row_states_what_was_found_or_the_steps_that_give_a_client() {
        let client = GoogleClient::new(
            "888888-fakefakefake.apps.googleusercontent.com",
            "FAKE-CLIENT-SECRET-0003",
        );
        let both_here = Discovery {
            client: Some(client.clone()),
            client_from: Some(ClientSource::GeminiCreds),
            login: Some(cli_login()),
            ..Discovery::default()
        };
        assert_eq!(
            state_line(&both_here),
            format!("{NAME}: found the OAuth client and a sign-in to import in ~/.gemini/oauth_creds.json.")
        );
        let both_elsewhere = Discovery {
            client: Some(client),
            client_from: Some(ClientSource::Environment),
            login: Some(cli_login()),
            ..Discovery::default()
        };
        assert_eq!(
            state_line(&both_elsewhere),
            format!(
                "{NAME}: found the OAuth client in the environment and a sign-in to import in \
                 ~/.gemini/oauth_creds.json."
            )
        );
        let settings_only = Discovery {
            client: Some(fake_client()),
            client_from: Some(ClientSource::UserSettings),
            ..Discovery::default()
        };
        assert_eq!(
            state_line(&settings_only),
            format!("{NAME}: found the OAuth client in user-settings.json; no Google CLI sign-in to import.")
        );
        let login_only = Discovery {
            login: Some(cli_login()),
            ..Discovery::default()
        };
        assert_eq!(
            state_line(&login_only),
            format!(
                "{NAME}: found a sign-in to import in ~/.gemini/oauth_creds.json; no OAuth client, so it cannot be \
                 refreshed."
            )
        );
        let neither = Discovery {
            looked: vec!["the environment".into()],
            ..Discovery::default()
        };
        assert_eq!(state_line(&neither), neither.missing().to_string());
    }

    #[test]
    fn the_import_notices_say_whether_refresh_is_covered() {
        let login = stored_login();
        assert_eq!(
            imported(&login, true),
            "Imported the sign-in from ~/.gemini/oauth_creds.json; expires in 42m; refresh is covered."
        );
        assert_eq!(
            imported(&login, false),
            "Imported the sign-in from ~/.gemini/oauth_creds.json; expires in 42m; it works until then, and refreshing \
             it needs the OAuth client."
        );
        assert_eq!(
            already_current(&login, true),
            "Already current: the sign-in in ~/.gemini/oauth_creds.json is the login stored; expires in 42m."
        );
        assert!(already_current(&login, false).contains("refreshing it needs the OAuth client"));
        assert_eq!(
            expiry_text(oauth::now_ms() - 1),
            "its access token has expired",
            "an expired token is named as such"
        );
        let shown = format!("{:?} {:?}", cli_login(), login);
        assert!(!shown.contains("FAKE-GEMINI"), "{shown}");
    }

    /// A server that answers the project lookup and the account's email for an import.
    async fn import_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": "gemini-proj-1"}),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(url_path("/userinfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"email": "me@example.com"})))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_gemini_sign_in_is_imported_once_and_the_second_run_says_already_current() {
        let server = import_server().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"anthropic":{"type":"oauth","access":"a","refresh":"r","expires":1}}"#,
        )
        .unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let ep = Endpoints {
            client: ClientLookup::of(Discovery {
                login: Some(cli_login()),
                ..Discovery::default()
            }),
            ..endpoints(&server)
        };
        let on_stored = Arc::new(move |p: &str| log.lock().unwrap().push(p.to_owned()));

        let (ui, mut rx) = unbounded_channel();
        login_with(
            &ui,
            &path,
            "google-antigravity",
            Arc::clone(&on_stored) as OnStored,
            &ep,
        );
        let first = notices(&mut rx, 3).await;
        assert!(
            first
                .iter()
                .any(|t| t.starts_with("Imported the sign-in from ~/.gemini/oauth_creds.json; expires in 42m")),
            "{first:?}"
        );
        assert!(
            first.iter().any(|t| t.contains("1. sign in with `gemini` once")),
            "a sign-in imported, the client's steps still shown: {first:?}"
        );
        let asked_once = asks(&server).await;
        assert!(asked_once > 0, "the first run asks Google for the project");

        let (ui, mut rx) = unbounded_channel();
        login_with(&ui, &path, "google-antigravity", on_stored, &ep);
        let second = notices(&mut rx, 3).await;
        assert!(
            second
                .iter()
                .any(|t| t.starts_with("Already current: the sign-in in ~/.gemini/oauth_creds.json")),
            "{second:?}"
        );
        assert!(!second.iter().any(|t| t.starts_with("Imported")), "{second:?}");

        assert_eq!(
            *seen.lock().unwrap(),
            vec!["google-antigravity".to_owned()],
            "stored once"
        );
        assert_eq!(
            asks(&server).await,
            asked_once,
            "the second run does not ask Google again"
        );
        let store = store_json(&path);
        assert_eq!(
            store.as_object().unwrap().len(),
            2,
            "one entry per provider, the other kept: {store}"
        );
        let entry = &store["google-antigravity"];
        assert_eq!(
            (entry["projectId"].as_str(), entry["email"].as_str()),
            (Some("gemini-proj-1"), Some("me@example.com")),
            "{entry}"
        );
        assert_eq!(
            (entry["access"].as_str(), entry["refresh"].as_str()),
            (Some("FAKE-GEMINI-ACCESS-0001"), Some("FAKE-GEMINI-REFRESH-0001")),
            "{entry}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sign_in_google_refuses_is_not_stored() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(403).set_body_string("service disabled for this account"))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let ep = Endpoints {
            client: ClientLookup::of(Discovery {
                login: Some(cli_login()),
                ..Discovery::default()
            }),
            ..endpoints(&server)
        };
        let (ui, mut rx) = unbounded_channel();
        login_with(
            &ui,
            &path,
            "google-antigravity",
            Arc::new(|_| panic!("nothing is stored")),
            &ep,
        );
        let got = notices(&mut rx, 3).await;
        let refused = got
            .iter()
            .find(|t| t.starts_with("Not imported:"))
            .unwrap_or_else(|| panic!("a refusal: {got:?}"));
        assert!(
            refused.contains("Not imported: the sign-in in ~/.gemini/oauth_creds.json could not be used")
                && refused.contains("service disabled for this account"),
            "Google's own text: {refused}"
        );
        assert!(!refused.contains("FAKE-GEMINI"), "{refused}");
        assert!(!path.exists(), "no credential that no model call could use");
    }

    fn paths(bin: &Path) -> Paths {
        Paths {
            home: None,
            appdata: None,
            localappdata: None,
            xdg_data: None,
            xdg_config: None,
            path_dirs: vec![bin.to_path_buf()],
            windows: false,
            pi_agent_dir: None,
            cloudsdk_config: Some(bin.to_path_buf()),
            gemini_direct: None,
        }
    }

    #[cfg(unix)]
    fn fake_gcloud(bin: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let file = bin.join("gcloud");
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn vertex_reports_ready_when_adc_gives_a_token_and_never_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        fake_gcloud(dir.path(), "echo FAKE-ADC-ACCESS-0001");
        let (ui, mut rx) = unbounded_channel();
        vertex_check(&ui, AdcSource::with_paths(paths(dir.path())));
        notice(&mut rx).await;
        let text = notice(&mut rx).await;
        assert_eq!(text, VERTEX_READY);
        assert!(text.contains("/import-providers") && text.contains("spidair providers import --harness google"));
        assert!(!text.contains("FAKE"));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn vertex_without_adc_says_what_to_run() {
        let dir = tempfile::tempdir().unwrap();
        fake_gcloud(dir.path(), "exit 1");
        let (ui, mut rx) = unbounded_channel();
        vertex_check(&ui, AdcSource::with_paths(paths(dir.path())));
        notice(&mut rx).await;
        let text = notice(&mut rx).await;
        assert!(text.contains("`gcloud auth application-default login`"), "{text}");
        assert!(!text.contains("config:"), "{text}");
    }

    #[test]
    fn both_google_providers_are_known_to_login() {
        assert!(super::super::PROVIDERS.contains(&"google-antigravity"));
        assert!(super::super::PROVIDERS.contains(&"google-vertex"));
    }

    #[test]
    fn a_config_error_is_its_own_text_and_other_errors_are_named() {
        assert_eq!(
            message(spidair_types::Error::Config("Google's text".into())),
            "Google's text"
        );
        let io = spidair_types::Error::Io(std::io::Error::other("disk full"));
        assert!(message(io).contains("disk full"));
    }

    #[test]
    fn an_expiry_is_named_in_seconds_minutes_hours_or_days() {
        let from_now = |ms: i64| expiry_text(oauth::now_ms() + ms);
        assert!(matches!(
            from_now(45_000 + 500).as_str(),
            "expires in 44s" | "expires in 45s"
        ));
        assert_eq!(from_now(45 * 60_000 + 500), "expires in 45m");
        assert_eq!(from_now(5 * 3_600_000 + 500), "expires in 5h");
        assert_eq!(from_now(3 * 86_400_000 + 500), "expires in 3d");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sign_in_that_cannot_be_stored_is_named_and_a_client_less_row_says_what_refresh_needs() {
        let server = import_server().await;
        let dir = tempfile::tempdir().unwrap();
        // The folder of auth.json is a file: the store cannot be written there.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let ep = Endpoints {
            client: ClientLookup::of(Discovery {
                login: Some(cli_login()),
                ..Discovery::default()
            }),
            ..endpoints(&server)
        };
        let (ui, mut rx) = unbounded_channel();
        login_with(
            &ui,
            &blocker.join("auth.json"),
            "google-antigravity",
            Arc::new(|_| panic!("nothing is stored")),
            &ep,
        );
        let got = notices(&mut rx, 3).await;
        assert!(
            got.iter()
                .any(|t| t.starts_with("Not imported: the sign-in in ~/.gemini/oauth_creds.json could not be stored:")),
            "{got:?}"
        );
        assert!(
            got.iter().any(|t| t.contains("1. sign in with `gemini` once")),
            "no client: the steps to get one are still named: {got:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_code_sign_in_whose_window_closed_starts_nothing() {
        let (ui, rx) = unbounded_channel();
        drop(rx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        copy_code(
            &ui,
            path.clone(),
            Endpoints::default(),
            fake_client(),
            Arc::new(|_| panic!("nothing is stored")),
        );
        assert!(!path.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_code_login_whose_login_cannot_be_stored_says_so_after_the_tier_check() {
        let server = MockServer::start().await;
        token_and_user(&server).await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": "fake-proj-1"}),
            ))
            .mount(&server)
            .await;
        let (ui, mut rx) = unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        copy_code(
            &ui,
            blocker.join("auth.json"),
            endpoints(&server),
            fake_client(),
            Arc::new(|_| panic!("nothing is stored")),
        );
        let (reply, pasted) = paste_address(&mut rx).await;
        reply.send(Some(pasted)).unwrap();
        notices(&mut rx, 2).await;
        let text = notice(&mut rx).await;
        assert!(
            text.starts_with("Login to Google AI subscription (Antigravity) failed:"),
            "{text}"
        );
    }
}
