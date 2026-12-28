//! OAuth for HTTP MCP servers: the per-server token file, and the login that fills it.
//!
//! rmcp does the protocol: metadata discovery (RFC 9728 and 8414), dynamic client registration, PKCE, refresh, and the
//! 401 retry (its `AuthClient`). This module supplies the token file ([`TokenStore`], a rmcp `CredentialStore`) and the
//! two steps of `spidair mcp auth` ([`Login`]). Error text names files and states, never token or code values.

use std::future::Future;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, Instant};

use oauth2::TokenResponse;
use reqwest::Url;
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialRefreshGuard,
    CredentialStore, StoredCredentials,
};

use spidair_types::settings_file::{FileKind, write_whole};

use crate::McpError;
use crate::platform;
use crate::tool::valid_tool_name;

/// How long one HTTP call of a login (discovery, client registration, token exchange) may take before it fails. A call
/// that never answers must not hold the login.
pub const LOGIN_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs one HTTP step of a login under [`LOGIN_HTTP_TIMEOUT`] and logs its name, outcome and time. The log never holds
/// the step's values (tokens, codes, the redirect).
async fn login_step<T>(
    server: &str,
    name: &str,
    call: impl Future<Output = Result<T, McpError>>,
) -> Result<T, McpError> {
    let began = Instant::now();
    let result = tokio::time::timeout(LOGIN_HTTP_TIMEOUT, call)
        .await
        .unwrap_or_else(|_| Err(McpError::Auth(format!("{name} did not answer within 15 s"))));
    let outcome = if result.is_ok() { "ok" } else { "failed" };
    spidair_types::log_line(&format!(
        "mcp login {server}: {name} {outcome} in {}ms",
        began.elapsed().as_millis()
    ));
    result
}

/// The directory under the agent dir that holds one token file per HTTP server.
pub const AUTH_DIR: &str = "mcp-auth";

/// The token file of one server: `<auth_dir>/<server>.json`. Holds the client id and the tokens; the file is 0600.
#[derive(Debug, Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    /// The store of `server` under `auth_dir`. The name must be a plain file name (letters, digits, `_` and `-`).
    pub fn new(auth_dir: &Path, server: &str) -> Result<Self, McpError> {
        if !valid_tool_name(server) {
            return Err(McpError::Auth(format!("server name {server} is not a plain name")));
        }
        Ok(Self {
            path: auth_dir.join(format!("{server}.json")),
        })
    }

    /// The token file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unix seconds when the stored access token expires, or `None` when there is no token or the server gave no
    /// expiry.
    pub fn expires_at(&self) -> Result<Option<u64>, McpError> {
        let Some(creds) = self.read()? else {
            return Ok(None);
        };
        let lifetime = creds.token_response.as_ref().and_then(TokenResponse::expires_in);
        Ok(lifetime
            .zip(creds.token_received_at)
            .map(|(life, at)| at + life.as_secs()))
    }

    /// Reads the file. Refuses a file that other users can read: its tokens would be exposed.
    fn read(&self) -> Result<Option<StoredCredentials>, McpError> {
        let mut file = match spidair_types::open_shared(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(McpError::Auth(format!("open {}: {e}", self.path.display()))),
        };
        if !platform::is_private(&file).map_err(|e| McpError::Auth(format!("stat {}: {e}", self.path.display())))? {
            return Err(McpError::Auth(format!(
                "{} is readable by other users; set mode 600 or remove it and log in again",
                self.path.display()
            )));
        }
        let mut bytes = Vec::new();
        // The handle is the one that was checked for mode 0600: read it, not the path again.
        #[expect(clippy::verbose_file_reads, reason = "reads the checked handle, not the path")]
        file.read_to_end(&mut bytes)
            .map_err(|e| McpError::Auth(format!("read {}: {e}", self.path.display())))?;
        serde_json::from_slice(&bytes).map(Some).map_err(|_| {
            McpError::Auth(format!(
                "{} is not a token file; remove it and log in again",
                self.path.display()
            ))
        })
    }

    /// Replaces the file by `creds` in one rename, the owner's alone. The write lock of the file is held across it.
    fn write(&self, creds: &StoredCredentials) -> Result<(), McpError> {
        let failed = |e: std::io::Error| McpError::Auth(format!("write {}: {e}", self.path.display()));
        let text = serde_json::to_string(creds).map_err(|_| McpError::Auth("cannot encode the token file".into()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(failed)?;
        }
        let _lock = spidair_types::lock_for_write(&self.path).map_err(failed)?;
        write_whole(&self.path, &text, FileKind::Secret).map_err(failed)
    }
}

fn store_error(e: &McpError) -> AuthError {
    AuthError::CredentialStoreError(e.to_string())
}

/// Boxed future, the shape rmcp's `#[async_trait]` `CredentialStore` methods return. Written out by hand so the crate
/// needs no async-trait dependency (the workspace dependency budget counts it).
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// [`spidair_types::lock_for_write`], with the folder made first: nothing may be saved there yet.
fn lock_in_its_folder(path: &Path) -> std::io::Result<spidair_types::WriteLock> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    spidair_types::lock_for_write(path)
}

impl CredentialStore for TokenStore {
    /// One refresh of this token at a time, in every spidair of the machine: a provider that rotates its refresh tokens
    /// answers the second of two requests with `invalid_grant`. rmcp reads the file again once it has the guard, so the
    /// second one refreshes with the token the first one got. The lock file is not the one `save` takes.
    fn acquire_refresh_guard<'life0, 'async_trait>(
        &'life0 self,
    ) -> BoxFuture<'async_trait, Result<Option<CredentialRefreshGuard>, AuthError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        let path = self.path.with_extension("refresh");
        Box::pin(async move {
            let locked = tokio::task::spawn_blocking(move || lock_in_its_folder(&path));
            match locked.await {
                Ok(Ok(lock)) => Ok(Some(CredentialRefreshGuard::new(lock))),
                // A file system without locks: as one spidair.
                _ => Ok(None),
            }
        })
    }

    fn load<'life0, 'async_trait>(&'life0 self) -> BoxFuture<'async_trait, Result<Option<StoredCredentials>, AuthError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.read().map_err(|e| store_error(&e)) })
    }

    fn save<'life0, 'async_trait>(
        &'life0 self,
        credentials: StoredCredentials,
    ) -> BoxFuture<'async_trait, Result<(), AuthError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.write(&credentials).map_err(|e| store_error(&e)) })
    }

    fn clear<'life0, 'async_trait>(&'life0 self) -> BoxFuture<'async_trait, Result<(), AuthError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            match std::fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(AuthError::CredentialStoreError(format!(
                    "remove {}: {e}",
                    self.path.display()
                ))),
            }
        })
    }
}

/// The parameters of the redirect that the authorization server sends back to the login listener.
#[derive(Debug, PartialEq, Eq)]
pub struct Callback {
    /// The authorization code (exchanged for tokens, never shown).
    pub code: String,
    /// The state, which must match the one in the authorization URL.
    pub state: String,
    /// The `iss` parameter (RFC 9207), when the server sends one.
    pub issuer: Option<String>,
}

/// Parses the query string of a redirect (`code=...&state=...`). A redirect carrying `error` is refused with the error
/// code only (the description is the server's text and is not shown).
pub fn parse_callback(query: &str) -> Result<Callback, McpError> {
    let url =
        Url::parse(&format!("http://localhost/callback?{query}")).map_err(|_| McpError::Auth("bad redirect".into()))?;
    let mut code = None;
    let mut state = None;
    let mut issuer = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "error" => return Err(McpError::Auth(format!("authorization refused: {value}"))),
            "code" => code = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            "iss" => issuer = Some(value.into_owned()),
            _ => {}
        }
    }
    match (code, state) {
        (Some(code), Some(state)) => Ok(Callback { code, state, issuer }),
        _ => Err(McpError::Auth("redirect has no code or no state".into())),
    }
}

/// Checks that `state` is the one in the authorization URL the login opened.
pub fn verify_state(auth_url: &str, state: &str) -> Result<(), McpError> {
    let url = Url::parse(auth_url).map_err(|_| McpError::Auth("bad authorization URL".into()))?;
    let expected = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value);
    match expected {
        Some(expected) if expected == state => Ok(()),
        _ => Err(McpError::Auth(
            "state does not match the login request; start the login again".into(),
        )),
    }
}

/// The URL as it may be shown, logged or told to the model: no query, no fragment, and no user or password.
pub(crate) fn shown(url: &str) -> String {
    let url = without_query(url);
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(host_end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{path}")
}

/// The URL without its query and fragment: discovery is by host and path, and errors that print the URL must not show
/// a credential that may sit in the query.
pub(crate) fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn auth_error(e: &AuthError) -> McpError {
    McpError::Auth(e.to_string())
}

/// One login: the metadata is discovered and a client registered when the session starts; [`Login::finish`] exchanges
/// the code from the redirect and stores the token.
pub struct Login {
    session: AuthorizationSession,
    store: TokenStore,
    /// The server URL without its query, for the step log.
    server: String,
}

impl Login {
    /// Starts a login for the MCP server at `server_url`. `redirect_uri` is the local address the browser returns to.
    pub async fn start(server_url: &str, store: TokenStore, redirect_uri: &str) -> Result<Self, McpError> {
        let server = without_query(server_url);
        let mut manager = login_step(server, "manager", async {
            AuthorizationManager::new(server).await.map_err(|e| auth_error(&e))
        })
        .await?;
        manager.set_credential_store(store.clone());
        let resolution = login_step(server, "discovery", async {
            manager.resolve_metadata().await.map_err(|e| auth_error(&e))
        })
        .await?;
        manager.set_metadata(resolution.metadata);
        let request = AuthorizationRequest::new(redirect_uri).with_client_name("spidair");
        let session = login_step(server, "registration", async {
            AuthorizationSession::new(manager, request)
                .await
                .map_err(|(_, e)| auth_error(&e))
        })
        .await?;
        Ok(Self {
            session,
            store,
            server: shown(server),
        })
    }

    /// The URL the operator opens in a browser.
    pub fn authorization_url(&self) -> &str {
        self.session.get_authorization_url()
    }

    /// Finishes the login with the query string of the redirect. Checks the state, exchanges the code (PKCE) and stores
    /// the token. Returns the expiry (see [`TokenStore::expires_at`]).
    pub async fn finish(self, query: &str) -> Result<Option<u64>, McpError> {
        let callback = parse_callback(query)?;
        verify_state(self.authorization_url(), &callback.state)?;
        let server = self.server.clone();
        login_step(&server, "token exchange", async {
            self.session
                .handle_callback_with_issuer(&callback.code, &callback.state, callback.issuer.as_deref())
                .await
                .map_err(|e| auth_error(&e))
        })
        .await?;
        self.store.expires_at()
    }
}

#[cfg(test)]
mod tests {
    use rmcp::transport::auth::StoredCredentials;

    use super::{TokenStore, parse_callback, verify_state};
    use crate::McpError;

    #[test]
    fn callback_parses_code_state_and_issuer() {
        let cb = parse_callback("code=C1&state=S1&iss=https%3A%2F%2Fas").expect("parses");
        assert_eq!(cb.code, "C1");
        assert_eq!(cb.state, "S1");
        assert_eq!(cb.issuer.as_deref(), Some("https://as"));
    }

    #[test]
    fn callback_refused_with_error_code_only() {
        let err = parse_callback("error=access_denied&error_description=secret+text&state=S").unwrap_err();
        assert_eq!(err.to_string(), "mcp auth: authorization refused: access_denied");
    }

    #[test]
    fn callback_needs_code_and_state() {
        assert!(parse_callback("code=C1").is_err());
        assert!(parse_callback("state=S1").is_err());
    }

    #[test]
    fn state_must_match_the_authorization_url() {
        let url = "https://as/authorize?response_type=code&state=abc&code_challenge_method=S256";
        assert!(verify_state(url, "abc").is_ok());
        assert!(matches!(verify_state(url, "other"), Err(McpError::Auth(_))));
        assert!(verify_state("https://as/authorize?x=1", "abc").is_err());
    }

    #[test]
    fn store_rejects_names_that_are_not_plain() {
        let dir = std::path::Path::new("/tmp");
        assert!(TokenStore::new(dir, "../evil").is_err());
        assert!(TokenStore::new(dir, "a/b").is_err());
        assert!(TokenStore::new(dir, "").is_err());
        assert!(TokenStore::new(dir, "good-name_1").is_ok());
    }

    #[test]
    fn missing_file_has_no_token_and_no_expiry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = TokenStore::new(dir.path(), "web").expect("store");
        assert_eq!(store.expires_at().expect("reads"), None);
    }

    #[test]
    fn concurrent_token_writes_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let store = TokenStore::new(dir.path(), "srv").unwrap();
        let creds: StoredCredentials =
            serde_json::from_value(serde_json::json!({"client_id": "c", "token_response": null})).unwrap();
        // There is a file from the start and a write replaces it whole, so every read finds a token file.
        store.write(&creds).expect("the first write");
        let write = |_: usize, _: usize| {
            store.write(&creds).expect("a concurrent write");
        };
        let read = || {
            let back = store.read().expect("a whole token file").expect("never absent");
            assert_eq!(back.client_id, "c");
        };
        std::thread::scope(|s| {
            let write = &write;
            let read = &read;
            s.spawn(move || (0..400).for_each(|_| read()));
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
    }
}

#[cfg(test)]
mod refresh_guard_tests {
    use super::*;

    /// Two processes are two stores of one file: the second waits until the first has saved what it refreshed.
    #[tokio::test]
    async fn only_one_refresh_of_a_token_runs_at_a_time() {
        let dir = tempfile::tempdir().expect("dir");
        let store = || TokenStore::new(&dir.path().join("auth"), "web").expect("store");
        let (first, second) = (store(), store());
        let held = first.acquire_refresh_guard().await.expect("first");
        assert!(held.is_some());
        let waiting = tokio::spawn(async move { second.acquire_refresh_guard().await.map(|g| g.is_some()) });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "the second refresh waits");
        drop(held);
        let got = tokio::time::timeout(Duration::from_secs(5), waiting).await;
        assert!(got.expect("in time").expect("joined").expect("no error"));
    }
}
