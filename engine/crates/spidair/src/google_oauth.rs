//! The Google AI subscription (Antigravity) sign-in, ported from omp's `registry/oauth/google-antigravity.ts` and
//! `google-oauth-shared.ts` (omp 18): the Google installed-app OAuth flow (PKCE, browser callback or the pasted
//! redirect URL on a headless machine), the token exchange at `oauth2.googleapis.com/token` (form-encoded), the Cloud
//! Code Assist `loadCodeAssist` / `onboardUser` calls (long-running operation polled) that give the tier and the
//! `cloudaicompanionProject`, the free-tier eligibility check (Google's text and validation URL, unchanged), and the
//! token refresh. The login is stored in `auth.json` under Pi's lock (see `oauth.rs`) as
//! `{type:"oauth", refresh, access, expires, projectId, email?}`. Messages never hold a token.

use std::path::{Path, PathBuf};
use std::time::Duration;

mod client;
mod onboard;
#[cfg(test)]
pub(crate) use client::fake_client;
pub(crate) use client::{
    CREDS_LABEL, CliLogin, ClientLookup, ClientMissing, ClientSource, Discovery, GoogleClient, missing_note,
};
pub(crate) use onboard::Onboarded;

use serde_json::{Value, json};
use spidair_provider::BearerToken;
use spidair_types::{Error, Result, Secret};

use crate::oauth::{self, Callback, Lock, Pkce};

/// The provider key of `auth.json`.
pub(crate) const PROVIDER: &str = "google-antigravity";
const CALLBACK_PORT: u16 = 51121;
const CALLBACK_PATH: &str = "/oauth-callback";
const SCOPES: [&str; 5] = [
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];
const FREE_TIER: &str = "free-tier";
/// omp's user agent for the control-plane calls.
const USER_AGENT: &str = "antigravity/1.104.0 darwin/arm64";
/// A token with less than this left is refreshed (as `oauth.rs`).
const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;

/// The endpoints of the flow; `Default` is production, tests point them at a fake server.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub auth_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    /// Cloud Code Assist base (`<base>/v1internal:loadCodeAssist`).
    pub code_assist: String,
    /// Wait between two polls of the onboarding operation (omp: 1 s).
    pub poll_interval: Duration,
    /// Total time for `onboardUser` and its polls (omp: 30 s).
    pub onboard_timeout: Duration,
    /// Where the installed-app OAuth client comes from (no vendor client is built in; see [`client`]).
    pub client: ClientLookup,
}

impl Endpoints {
    /// The OAuth client, looked up once per flow.
    pub(crate) fn client(&self) -> std::result::Result<GoogleClient, ClientMissing> {
        self.client.get()
    }

    /// What this machine has for the sign-in: the client (if any) and a Google CLI sign-in to import (if any).
    pub(crate) fn discovery(&self) -> Discovery {
        self.client.discovery()
    }
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            userinfo_url: "https://www.googleapis.com/oauth2/v1/userinfo?alt=json".into(),
            code_assist: "https://daily-cloudcode-pa.googleapis.com".into(),
            poll_interval: Duration::from_secs(1),
            onboard_timeout: Duration::from_secs(30),
            client: ClientLookup::default(),
        }
    }
}

/// The browser-callback server (omp: 127.0.0.1, port 51121 when free, path `/oauth-callback`).
pub(crate) fn bind_callback() -> Option<Callback> {
    Callback::bind_with(CALLBACK_PORT, "127.0.0.1", CALLBACK_PATH, "Google")
}

/// The redirect URI of the headless variant: nothing listens, the browser fails to load it, and the user pastes the
/// address bar back (omp's manual input).
pub(crate) fn copy_code_redirect() -> String {
    format!("http://127.0.0.1:{CALLBACK_PORT}{CALLBACK_PATH}")
}

/// A random `state` value.
pub(crate) fn new_state() -> Result<String> {
    Ok(Pkce::new()?.verifier)
}

/// The sign-in URL (PKCE S256, offline access, forced consent so a refresh token is issued).
pub(crate) fn authorize_url(ep: &Endpoints, google: &GoogleClient, pkce: &Pkce, state: &str, redirect: &str) -> String {
    let scope = SCOPES.join(" ");
    let params = [
        ("client_id", google.id.as_str()),
        ("response_type", "code"),
        ("redirect_uri", redirect),
        ("scope", scope.as_str()),
        ("code_challenge", pkce.challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ];
    let query: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", oauth::encode(v)))
        .collect();
    format!("{}?{}", ep.auth_url, query.join("&"))
}

/// The code of what the user pasted (a redirect URL, `code#state`, a query or the bare code); a pasted `state` that
/// is not `state` is refused.
pub(crate) fn parse_pasted(input: &str, state: &str) -> Result<String> {
    let (code, got_state) = oauth::parse_input(input);
    if got_state.as_deref().is_some_and(|s| s != state) {
        return Err(Error::Config(
            "the pasted sign-in address is for another login (state differs)".into(),
        ));
    }
    code.ok_or_else(|| Error::Config("no authorization code in the pasted text".into()))
}

/// The tokens of an exchange or refresh.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub access: Secret,
    pub refresh: Secret,
    /// Unix milliseconds, five minutes early (as omp and Pi store it).
    pub expires_ms: i64,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tokens {{ expires_ms: {} }}", self.expires_ms)
    }
}

async fn post_token(
    client: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
    keep_refresh: Option<&Secret>,
) -> Result<Tokens> {
    let response = client
        .post(url)
        .form(form)
        .timeout(oauth::NETWORK_TIMEOUT)
        .send()
        .await
        .map_err(|e| Error::Config(format!("token request failed: {}", e.without_url())))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let short: String = text.chars().take(300).collect();
        return Err(Error::Config(format!("token request failed: HTTP {status}: {short}")));
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| Error::Config("token response is not JSON".into()))?;
    let access = v
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Config("token response has no access_token".into()))?;
    let refresh = match (v.get("refresh_token").and_then(Value::as_str), keep_refresh) {
        (Some(r), _) if !r.is_empty() => Secret(r.to_owned()),
        (_, Some(old)) => old.clone(),
        _ => return Err(Error::Config("No refresh token received. Please try again.".into())),
    };
    let expires_in = v
        .get("expires_in")
        .and_then(Value::as_i64)
        .ok_or_else(|| Error::Config("token response has no expires_in".into()))?;
    Ok(Tokens {
        access: Secret(access.to_owned()),
        refresh,
        expires_ms: oauth::now_ms() + expires_in * 1000 - REFRESH_MARGIN_MS,
    })
}

/// Exchanges the authorization `code` (form-encoded `authorization_code` grant with the PKCE `verifier`).
pub(crate) async fn exchange(
    client: &reqwest::Client,
    ep: &Endpoints,
    google: &GoogleClient,
    code: &str,
    verifier: &str,
    redirect: &str,
) -> Result<Tokens> {
    let form = [
        ("client_id", google.id.as_str()),
        ("client_secret", google.secret.0.as_str()),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect),
        ("code_verifier", verifier),
    ];
    post_token(client, &ep.token_url, &form, None).await
}

/// The `refresh_token` grant; Google keeps the refresh token unless it sends a new one.
pub(crate) async fn refresh(
    client: &reqwest::Client,
    ep: &Endpoints,
    google: &GoogleClient,
    refresh: &Secret,
) -> Result<Tokens> {
    let form = [
        ("client_id", google.id.as_str()),
        ("client_secret", google.secret.0.as_str()),
        ("refresh_token", refresh.0.as_str()),
        ("grant_type", "refresh_token"),
    ];
    post_token(client, &ep.token_url, &form, Some(refresh)).await
}

/// The account's email (optional: any failure gives `None`, as omp).
pub(crate) async fn userinfo_email(client: &reqwest::Client, ep: &Endpoints, access: &Secret) -> Option<String> {
    let response = client
        .get(&ep.userinfo_url)
        .bearer_auth(&access.0)
        .timeout(oauth::NETWORK_TIMEOUT)
        .send()
        .await
        .ok()?;
    let v: Value = response.error_for_status().ok()?.json().await.ok()?;
    v.get("email").and_then(Value::as_str).map(str::to_owned)
}

// ---------------------------------------------------------------------------------------------------------------
// The stored login

/// A stored Antigravity login.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GoogleLogin {
    pub tokens: Tokens,
    pub project_id: String,
    pub email: Option<String>,
}

impl std::fmt::Debug for GoogleLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "GoogleLogin {{ project_id: {:?}, expires_ms: {} }}",
            self.project_id, self.tokens.expires_ms
        )
    }
}

impl GoogleLogin {
    fn to_json(&self) -> Value {
        let mut v = json!({
            "type": "oauth",
            "refresh": self.tokens.refresh.0,
            "access": self.tokens.access.0,
            "expires": self.tokens.expires_ms,
            "projectId": self.project_id,
        });
        if let Some(email) = &self.email {
            v["email"] = json!(email);
        }
        v
    }

    fn from_json(v: &Value) -> Option<Self> {
        (v.get("type")?.as_str()? == "oauth").then_some(())?;
        #[expect(clippy::cast_possible_truncation, reason = "JS millisecond timestamp")]
        let expires_ms = v.get("expires")?.as_f64().filter(|e| e.is_finite())? as i64;
        Some(Self {
            tokens: Tokens {
                access: Secret(v.get("access")?.as_str()?.to_owned()),
                refresh: Secret(v.get("refresh")?.as_str()?.to_owned()),
                expires_ms,
            },
            project_id: v.get("projectId")?.as_str()?.to_owned(),
            email: v.get("email").and_then(Value::as_str).map(str::to_owned),
        })
    }

    pub(crate) fn expires_soon(&self) -> bool {
        oauth::now_ms() + REFRESH_MARGIN_MS >= self.tokens.expires_ms
    }
}

/// The finished sign-in: the tokens, the onboarding result and the email, as one login.
pub(crate) fn login_of(tokens: Tokens, onboarded: &Onboarded, email: Option<String>) -> GoogleLogin {
    GoogleLogin {
        tokens,
        project_id: onboarded.project_id.clone(),
        email,
    }
}

/// Stores `login` as the `google-antigravity` credential (under the lock, other providers kept).
pub(crate) fn store(path: &Path, login: &GoogleLogin) -> Result<()> {
    oauth::update_store(path, |map| {
        map.insert(PROVIDER.to_owned(), login.to_json());
        Ok(())
    })
}

/// [`store`] off the async threads: the lock is a blocking wait, so it must not run on a runtime worker that also
/// drives the UI channel.
pub(crate) async fn store_async(path: &Path, login: &GoogleLogin) -> Result<()> {
    let (path, login) = (path.to_owned(), login.clone());
    tokio::task::spawn_blocking(move || store(&path, &login))
        .await
        .map_err(|e| Error::Config(format!("auth.json task: {e}")))?
}

/// The stored login, if there is one.
pub(crate) fn stored(path: &Path) -> Result<Option<GoogleLogin>> {
    Ok(oauth::read_store(path)?.get(PROVIDER).and_then(GoogleLogin::from_json))
}

/// A login valid for at least five minutes: the stored one, or one refreshed under the lock (the expiry is re-read
/// under it, so a login another process refreshed is taken as it is). Project and email are kept. The lock is touched
/// before the request, which runs under it, so it cannot be taken over as abandoned while the refresh is in flight.
pub(crate) async fn fresh_login(
    client: &reqwest::Client,
    ep: &Endpoints,
    google: &GoogleClient,
    path: &Path,
) -> Result<GoogleLogin> {
    let no_login = || Error::Config(format!("no {PROVIDER} login stored; run /login"));
    let current = stored(path)?.ok_or_else(no_login)?;
    if !current.expires_soon() {
        return Ok(current);
    }
    let (path, client, ep, google) = (path.to_owned(), client.clone(), ep.clone(), google.clone());
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let lock = Lock::acquire(&path)?;
        let mut map = oauth::read_store(&path)?;
        let login = map
            .get(PROVIDER)
            .and_then(GoogleLogin::from_json)
            .ok_or_else(no_login)?;
        if !login.expires_soon() {
            return Ok(login);
        }
        oauth::check_writable(&path, &map)?;
        lock.keep_fresh()?;
        let tokens = handle
            .block_on(refresh(&client, &ep, &google, &login.tokens.refresh))
            .map_err(|e| Error::Config(format!("{PROVIDER} login refresh failed ({e}); run /login")))?;
        let new = GoogleLogin { tokens, ..login };
        map.insert(PROVIDER.to_owned(), new.to_json());
        oauth::keep_refreshed(&path, &map, PROVIDER);
        Ok(new)
    })
    .await
    .map_err(|e| Error::Config(format!("refresh task: {e}")))?
}

/// The Code Assist transport's credential: `{"token":<access>,"projectId":<project>}`.
pub(crate) fn bearer_secret(login: &GoogleLogin) -> Secret {
    Secret(json!({"token": login.tokens.access.0, "projectId": login.project_id}).to_string())
}

/// The account's tier and Cloud Code Assist project; see [`onboard::onboard`].
pub(crate) async fn onboard(client: &reqwest::Client, ep: &Endpoints, access: &Secret) -> Result<Onboarded> {
    onboard::onboard(client, ep, access).await
}

/// Keeps `token` (the JSON of [`bearer_secret`]) valid while the process runs, as `oauth::spawn_refresher` does: a
/// failed refresh is retried after a minute, and the task ends with the token's last user.
pub(crate) fn spawn_refresher(token: BearerToken, path: PathBuf, ep: Endpoints, google: GoogleClient) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let client = match spidair_http::client() {
        Ok(client) => client,
        Err(e) => {
            spidair_types::startup_notice(&format!("Google token refresh is off: {e}"));
            return;
        }
    };
    handle.spawn(async move {
        while token.holders() > 1 {
            let wait = refresh_tick(&client, &ep, &google, &path, &token).await;
            tokio::time::sleep(wait.min(Duration::from_mins(30))).await;
        }
    });
}

/// One refresher step: makes the stored login fresh, hands it to `token`, and says how long to wait.
async fn refresh_tick(
    client: &reqwest::Client,
    ep: &Endpoints,
    google: &GoogleClient,
    path: &Path,
    token: &BearerToken,
) -> Duration {
    let Ok(login) = fresh_login(client, ep, google, path).await else {
        return Duration::from_mins(1);
    };
    let secret = bearer_secret(&login);
    if secret != token.get() {
        token.set(secret);
    }
    let left = login.tokens.expires_ms - REFRESH_MARGIN_MS - oauth::now_ms();
    Duration::from_millis(u64::try_from(left.max(1000)).unwrap_or(1000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Instant;
    use wiremock::matchers::{method, path as url_path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(super) const ACCESS: &str = "FAKE-G-ACCESS-0001";
    const REFRESH: &str = "FAKE-G-REFRESH-0001";

    pub(super) fn endpoints(server: &MockServer) -> Endpoints {
        Endpoints {
            auth_url: "https://accounts.example/auth".into(),
            token_url: format!("{}/token", server.uri()),
            userinfo_url: format!("{}/userinfo", server.uri()),
            code_assist: server.uri(),
            poll_interval: Duration::from_millis(10),
            onboard_timeout: Duration::from_secs(5),
            client: ClientLookup::fixed(fake_client()),
        }
    }

    pub(super) fn access() -> Secret {
        Secret(ACCESS.into())
    }

    fn login(expires_ms: i64) -> GoogleLogin {
        GoogleLogin {
            tokens: Tokens {
                access: access(),
                refresh: Secret(REFRESH.into()),
                expires_ms,
            },
            project_id: "proj-1".into(),
            email: Some("a@example.com".into()),
        }
    }

    pub(super) async fn bodies(server: &MockServer, at: &str) -> Vec<String> {
        let all = server.received_requests().await.unwrap();
        all.iter()
            .filter(|r| r.url.path() == at)
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect()
    }

    pub(super) fn json_ok(v: &Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(v)
    }

    #[test]
    fn authorize_url_carries_googles_parameters() {
        let p = Pkce::from_verifier("v".into());
        let url = authorize_url(
            &Endpoints::default(),
            &fake_client(),
            &p,
            "st",
            "http://127.0.0.1:51121/oauth-callback",
        );
        assert!(url.starts_with(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=FAKE-CLIENT-ID-0001&response_type=code"
        ));
        assert!(!url.contains("FAKE-CLIENT-SECRET"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A51121%2Foauth-callback"));
        assert!(url.contains("scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform%20https%3A%2F%2F"));
        assert!(url.contains("auth%2Fexperimentsandconfigs&code_challenge="));
        assert!(url.contains(&format!("code_challenge={}", p.challenge)));
        assert!(url.contains("code_challenge_method=S256&state=st&access_type=offline&prompt=consent"));
        assert_eq!(copy_code_redirect(), "http://127.0.0.1:51121/oauth-callback");
    }

    #[test]
    fn pasted_redirect_is_checked_against_the_state() {
        let url = "http://127.0.0.1:51121/oauth-callback?code=4%2Fabc&state=st";
        assert_eq!(parse_pasted(url, "st").unwrap(), "4/abc");
        assert_eq!(parse_pasted("4/abc", "st").unwrap(), "4/abc");
        assert!(
            parse_pasted(url, "other")
                .unwrap_err()
                .to_string()
                .contains("state differs")
        );
        assert!(parse_pasted("  ", "st").is_err());
    }

    #[tokio::test]
    async fn exchange_posts_the_form_encoded_grant() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/token"))
            .respond_with(json_ok(
                &json!({"access_token": ACCESS, "refresh_token": REFRESH, "expires_in": 3600}),
            ))
            .mount(&server)
            .await;
        let t = exchange(
            &reqwest::Client::new(),
            &endpoints(&server),
            &fake_client(),
            "4/code",
            "ver",
            "http://127.0.0.1:1/cb",
        )
        .await
        .unwrap();
        assert_eq!((t.access.0.as_str(), t.refresh.0.as_str()), (ACCESS, REFRESH));
        let left = t.expires_ms - oauth::now_ms();
        assert!((3_290_000..=3_300_000).contains(&left), "{left}");
        let req = &server.received_requests().await.unwrap()[0];
        assert_eq!(
            req.headers.get("content-type").unwrap(),
            "application/x-www-form-urlencoded"
        );
        let body = String::from_utf8_lossy(&req.body).into_owned();
        for part in [
            "grant_type=authorization_code",
            "code=4%2Fcode",
            "code_verifier=ver",
            "redirect_uri=http%3A%2F%2F127.0.0.1%3A1%2Fcb",
            "client_id=FAKE-CLIENT-ID-0001",
            "client_secret=FAKE-CLIENT-SECRET-0001",
        ] {
            assert!(body.contains(part), "{part} in {body}");
        }
    }

    #[tokio::test]
    async fn exchange_without_a_refresh_token_fails_without_naming_a_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(json_ok(&json!({"access_token": ACCESS, "expires_in": 3600})))
            .mount(&server)
            .await;
        let err = exchange(
            &reqwest::Client::new(),
            &endpoints(&server),
            &fake_client(),
            "c",
            "v",
            "r",
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("No refresh token received"), "{err}");
        assert!(!err.to_string().contains(ACCESS));
    }

    #[test]
    fn store_keeps_other_providers_and_uses_pis_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"anthropic":{"type":"oauth","refresh":"r","access":"a","expires":1}}"#,
        )
        .unwrap();
        let l = login(42);
        store(&path, &l).unwrap();
        let map = oauth::read_store(&path).unwrap();
        assert_eq!(map["anthropic"]["refresh"], "r");
        let entry = &map[PROVIDER];
        assert_eq!(entry["type"], "oauth");
        assert_eq!(entry["projectId"], "proj-1");
        assert_eq!(entry["email"], "a@example.com");
        assert_eq!(
            (entry["refresh"].as_str(), entry["expires"].as_i64()),
            (Some(REFRESH), Some(42))
        );
        assert_eq!(stored(&path).unwrap(), Some(l));
        assert!(!dir.path().join("auth.json.lock").exists());
    }

    #[test]
    fn bearer_secret_is_the_transports_json() {
        let v: Value = serde_json::from_str(&bearer_secret(&login(1)).0).unwrap();
        assert_eq!(v, json!({"token": ACCESS, "projectId": "proj-1"}));
    }

    /// Holds `path`'s lock for `span` (the other process of the test below), then releases it.
    fn hold_lock(path: &Path, held: &mpsc::Sender<()>, span: Duration) {
        let lock = Lock::acquire(path).unwrap();
        held.send(()).unwrap();
        std::thread::sleep(span);
        drop(lock);
    }

    /// Counts the runtime's 10 ms ticks until the test aborts the task.
    async fn ticking(ticks: Arc<AtomicUsize>) {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ticks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The lock wait under a store is a blocking spin (up to `LOCK_WAIT`): run on the async threads it would stall the
    /// worker that also drives the UI channel. On a current-thread runtime another task must keep running meanwhile.
    #[tokio::test]
    async fn storing_keeps_the_runtime_free_while_another_process_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        store(&path, &login(oauth::now_ms())).unwrap();
        // Another process holds `auth.json` for 400 ms: a store now has to wait that long for the lock.
        let (held, is_held) = mpsc::channel();
        let holder = {
            let path = path.clone();
            std::thread::spawn(move || hold_lock(&path, &held, Duration::from_millis(400)))
        };
        is_held.recv().unwrap();
        let ticks = Arc::new(AtomicUsize::new(0));
        let ticker = tokio::spawn(ticking(Arc::clone(&ticks)));
        let fresh = login(oauth::now_ms() + 3_600_000);
        let started = Instant::now();
        store_async(&path, &fresh).await.unwrap();
        let waited = started.elapsed();
        ticker.abort();
        holder.join().unwrap();
        assert!(
            waited >= Duration::from_millis(300),
            "the store waited for the lock: {waited:?}"
        );
        let ticks = ticks.load(Ordering::Relaxed);
        assert!(
            ticks >= 3,
            "the runtime kept driving another task meanwhile: {ticks} ticks"
        );
        assert_eq!(stored(&path).unwrap(), Some(fresh), "the wait ended in the write");
    }

    async fn refresh_server(new_access: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/token"))
            .respond_with(json_ok(&json!({"access_token": new_access, "expires_in": 3600})))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn fresh_login_refreshes_an_expiring_login_once_and_keeps_a_valid_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        store(&path, &login(oauth::now_ms() + 1000)).unwrap();
        let server = refresh_server("FAKE-G-ACCESS-0002").await;
        let (client, ep) = (reqwest::Client::new(), endpoints(&server));
        let got = fresh_login(&client, &ep, &fake_client(), &path).await.unwrap();
        assert_eq!(got.tokens.access.0, "FAKE-G-ACCESS-0002");
        // Google sent no new refresh token: the old one, the project and the email stay.
        assert_eq!(
            (got.tokens.refresh.0.as_str(), got.project_id.as_str()),
            (REFRESH, "proj-1")
        );
        assert_eq!(got.email.as_deref(), Some("a@example.com"));
        assert_eq!(stored(&path).unwrap(), Some(got.clone()));
        let again = fresh_login(&client, &ep, &fake_client(), &path).await.unwrap();
        assert_eq!(again, got);
        let sent = bodies(&server, "/token").await;
        assert_eq!(sent.len(), 1, "one refresh request: {sent:?}");
        for part in [
            "grant_type=refresh_token",
            "refresh_token=FAKE-G-REFRESH-0001",
            "client_id=FAKE-CLIENT-ID-0001",
            "client_secret=FAKE-CLIENT-SECRET-0001",
        ] {
            assert!(sent[0].contains(part), "{part}");
        }
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_login_and_leaks_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiring = login(oauth::now_ms());
        store(&path, &expiring).unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
            .mount(&server)
            .await;
        let err = fresh_login(&reqwest::Client::new(), &endpoints(&server), &fake_client(), &path)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid_grant") && err.contains("/login"), "{err}");
        assert!(!err.contains(REFRESH) && !err.contains(ACCESS), "{err}");
        assert_eq!(stored(&path).unwrap(), Some(expiring.clone()));
        let debug = format!("{expiring:?} {:?}", expiring.tokens);
        assert!(!debug.contains("FAKE-G"), "{debug}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_refresher_keeps_the_bearer_json_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let old = login(oauth::now_ms() + 1000);
        store(&path, &old).unwrap();
        let server = refresh_server("FAKE-G-ACCESS-0003").await;
        let token = BearerToken::new(bearer_secret(&old));
        spawn_refresher(token.clone(), path.clone(), endpoints(&server), fake_client());
        let deadline = Instant::now() + Duration::from_secs(10);
        while token.get() == bearer_secret(&old) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let v: Value = serde_json::from_str(&token.get().0).unwrap();
        assert_eq!(v, json!({"token": "FAKE-G-ACCESS-0003", "projectId": "proj-1"}));
    }
}
