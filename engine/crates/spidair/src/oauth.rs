//! OAuth logins of `auth.json` (Pi's `auth/oauth/anthropic.js` and `auth/resolve.js`): the Anthropic Claude Pro/Max
//! sign-in (PKCE, browser callback or pasted code), the token exchange, and the refresh that keeps a login valid while
//! a session runs. `auth.json` is shared with Pi and Node spidair: every write holds Pi's lock (`proper-lockfile`: the
//! directory `<auth.json>.lock`, stale only once its holder stops touching it for [`LOCK_STALE`], which is longer than
//! any network step made under it), re-reads the file, and replaces it atomically with mode 0600.
//! Messages name the provider, never a token.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use spidair_provider::{BearerToken, Renew};
use spidair_types::settings_file::{FileKind, write_whole};
use spidair_types::{BoxFuture, Error, Result, Secret};

/// Anthropic's public OAuth client id (the one Pi and Claude Code use).
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
/// The token endpoint (exchange and refresh).
pub const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
/// The callback port Pi prefers (any loopback port is accepted; a busy one falls back to a free port).
const CALLBACK_PORT: u16 = 53692;
const CALLBACK_PATH: &str = "/callback";
/// The redirect of the copy-code login: Anthropic shows the code to paste.
const COPY_CODE_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers \
                      user:file_upload";
/// A token with less than this left is refreshed (Pi: five minutes).
const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;
/// Longest sleep of the refresher between two checks of the wall clock (see [`spawn_refresher`]).
const REFRESH_POLL: Duration = Duration::from_mins(1);
/// The timeout of one token-endpoint request (both providers) and of the Google userinfo call.
pub(crate) const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
/// Pi's lock: stale after this long without a touch by its holder, waited for at most [`LOCK_WAIT`].
///
/// The staleness clock is the lock directory's mtime, and taking a live lock over is what loses a rotated refresh
/// token: the second holder refreshes with the same token, the provider rotates it, the last writer wins, and the next
/// refresh is answered `invalid_grant` (a forced re-login). So the holder keeps its lock fresh ([`Lock::keep_fresh`]
/// before the refresh request) and no single step made under the lock may be able to age it into staleness — the
/// token request, the longest one, is bounded by `NETWORK_TIMEOUT`. The assert below is that invariant.
const LOCK_STALE: Duration = Duration::from_mins(2);
/// How long [`Lock::acquire`] waits for a live lock before giving up (Pi: 30 s). Waiting is not a takeover: nothing
/// is written and no token is spent.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// The file in the lock directory that names the holder: its pid, then a number of this one lock (so that a holder that
/// was taken over does not remove the next one's lock). Pi's lock has no such file: a lock without one stays
/// stale by its clock only. A holder that crashed (a power cut) leaves its lock behind, and the pid says it is gone.
const OWNER_FILE: &str = "owner";
/// The locks this process has taken, to tell one from the next.
static TAKEN: AtomicU64 = AtomicU64::new(0);
const _: () = assert!(
    LOCK_STALE.as_secs() >= 2 * NETWORK_TIMEOUT.as_secs(),
    "LOCK_STALE must stay above twice the longest network step made under the lock (NETWORK_TIMEOUT)"
);

/// A PKCE pair: the verifier (also sent as `state`, as Pi does) and its S256 challenge.
#[derive(Debug, Clone)]
pub struct Pkce {
    /// The secret verifier.
    pub verifier: String,
    /// `base64url(sha256(verifier))`.
    pub challenge: String,
}

impl Pkce {
    /// A fresh pair from 32 random bytes.
    pub fn new() -> Result<Self> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| Error::Config(format!("random bytes: {e}")))?;
        Ok(Self::from_verifier(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// The pair of a given verifier (tests).
    pub fn from_verifier(verifier: String) -> Self {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self { verifier, challenge }
    }
}

/// The sign-in URL for `pkce` with `redirect_uri`.
pub fn authorize_url(pkce: &Pkce, redirect_uri: &str) -> String {
    let params = [
        ("code", "true"),
        ("client_id", CLIENT_ID),
        ("response_type", "code"),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPES),
        ("code_challenge", &pkce.challenge),
        ("code_challenge_method", "S256"),
        ("state", &pkce.verifier),
    ];
    let query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
    format!("{AUTHORIZE_URL}?{}", query.join("&"))
}

/// The copy-code redirect (the code is shown by Anthropic and pasted back).
pub fn copy_code_redirect() -> &'static str {
    COPY_CODE_REDIRECT
}

pub(crate) fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The decoded value of `name` in a URL query string (`+` is a space, as in a form).
pub(crate) fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| decode(v))
    })
}

/// What the user pasted (Pi's `parseAuthorizationInput`): a redirect URL, `code#state`, a query string, or the code.
pub fn parse_input(input: &str) -> (Option<String>, Option<String>) {
    let value = input.trim();
    if value.is_empty() {
        return (None, None);
    }
    if let Some((_, query)) = value.split_once('?').filter(|_| value.contains("://")) {
        let query = query.split('#').next().unwrap_or_default();
        return (query_param(query, "code"), query_param(query, "state"));
    }
    if let Some((code, state)) = value.split_once('#') {
        return (Some(code.to_owned()), Some(state.to_owned()));
    }
    if value.contains("code=") {
        return (query_param(value, "code"), query_param(value, "state"));
    }
    (Some(value.to_owned()), None)
}

/// A stored OAuth login, in `auth.json`'s shape.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    /// The access token.
    pub access: Secret,
    /// The refresh token (Anthropic rotates it on every refresh).
    pub refresh: Secret,
    /// Expiry, Unix milliseconds (five minutes early, as Pi stores it).
    pub expires_ms: i64,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login {{ expires_ms: {} }}", self.expires_ms)
    }
}

impl Login {
    fn to_json(&self) -> Value {
        json!({"type": "oauth", "refresh": self.refresh.0, "access": self.access.0, "expires": self.expires_ms})
    }

    fn from_json(v: &Value) -> Option<Self> {
        (v.get("type")?.as_str()? == "oauth").then_some(())?;
        #[expect(clippy::cast_possible_truncation, reason = "JS millisecond timestamp")]
        let expires_ms = v.get("expires")?.as_f64().filter(|e| e.is_finite())? as i64;
        Some(Self {
            access: Secret(v.get("access")?.as_str()?.to_owned()),
            refresh: Secret(v.get("refresh")?.as_str()?.to_owned()),
            expires_ms,
        })
    }

    fn from_token_response(body: &str) -> Result<Self> {
        let v: Value = serde_json::from_str(body).map_err(|_| Error::Config("token response is not JSON".into()))?;
        let field = |name: &str| {
            v.get(name)
                .and_then(Value::as_str)
                .map(|s| Secret(s.to_owned()))
                .ok_or_else(|| Error::Config(format!("token response has no {name}")))
        };
        let expires_in = v
            .get("expires_in")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::Config("token response has no expires_in".into()))?;
        Ok(Self {
            access: field("access_token")?,
            refresh: field("refresh_token")?,
            expires_ms: now_ms() + expires_in * 1000 - REFRESH_MARGIN_MS,
        })
    }

    /// Less than five minutes left.
    pub fn expires_soon(&self) -> bool {
        self.expires_soon_at(now_ms())
    }

    /// Less than five minutes left at the wall-clock time `now` (Unix ms).
    pub fn expires_soon_at(&self, now: i64) -> bool {
        now + REFRESH_MARGIN_MS >= self.expires_ms
    }
}

/// Unix milliseconds now.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

async fn post_token(client: &reqwest::Client, url: &str, body: Value) -> Result<Login> {
    let response = client
        .post(url)
        .header("Accept", "application/json")
        .json(&body)
        .timeout(NETWORK_TIMEOUT)
        .send()
        .await
        .map_err(|e| Error::Config(format!("token request failed: {}", e.without_url())))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        // The body of an error names the problem (invalid_grant, ...); it holds no token.
        let short: String = text.chars().take(300).collect();
        return Err(Error::Config(format!("token request failed: HTTP {status}: {short}")));
    }
    Login::from_token_response(&text)
}

/// Exchanges the authorization `code` for a login.
pub async fn exchange(
    client: &reqwest::Client,
    token_url: &str,
    code: &str,
    state: &str,
    pkce: &Pkce,
    redirect_uri: &str,
) -> Result<Login> {
    let body = json!({
        "grant_type": "authorization_code",
        "client_id": CLIENT_ID,
        "code": code,
        "state": state,
        "redirect_uri": redirect_uri,
        "code_verifier": pkce.verifier,
    });
    post_token(client, token_url, body).await
}

/// A new login from `refresh` (the refresh token is rotated: the old one stops working).
pub async fn refresh(client: &reqwest::Client, token_url: &str, refresh: &Secret) -> Result<Login> {
    let body = json!({"grant_type": "refresh_token", "client_id": CLIENT_ID, "refresh_token": refresh.0});
    post_token(client, token_url, body).await
}

// ---------------------------------------------------------------------------------------------------------------
// auth.json under Pi's lock

/// Pi's lock on `path`: the directory `<realpath>.lock`. A lock untouched for [`LOCK_STALE`] is stale and taken over;
/// a live one is waited for at most [`LOCK_WAIT`].
pub(crate) struct Lock {
    dir: PathBuf,
    /// What the owner file says when this lock holds it; `None` when it could not be written.
    owner: Option<String>,
}

impl Lock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let dir = PathBuf::from(format!("{}.lock", real.display()));
        let deadline = Instant::now() + LOCK_WAIT;
        let mut delay = Duration::from_millis(10);
        while !Self::try_take(&dir, path)? {
            if Instant::now() >= deadline {
                return Err(Error::Config("auth.json is locked by another process".into()));
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(500));
        }
        // Best effort: without the file the lock is judged by its clock alone, as before.
        let owner = format!("{}\n{}", std::process::id(), TAKEN.fetch_add(1, Ordering::Relaxed));
        let written = std::fs::write(dir.join(OWNER_FILE), &owner);
        Ok(Self {
            dir,
            owner: written.is_ok().then_some(owner),
        })
    }

    /// Says the holder is alive: the lock directory's mtime is the staleness clock, so it is set to now before every
    /// step that can take long (a token request), and the lock cannot be mistaken for an abandoned one meanwhile.
    pub(crate) fn keep_fresh(&self) -> Result<()> {
        open_dir(&self.dir)?.set_modified(SystemTime::now())?;
        Ok(())
    }

    /// One attempt: true when the lock directory was created (a stale one is removed and retried at once).
    fn try_take(dir: &Path, path: &Path) -> Result<bool> {
        match std::fs::create_dir(dir) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !is_stale(dir) {
                    return Ok(false);
                }
                // One taker at a time, and judged again: another may have taken it over between the look and here, and
                // removing that one would leave two holders.
                let _takeover = spidair_types::lock_for_write(dir).ok();
                if !is_stale(dir) {
                    return Ok(false);
                }
                let _ = std::fs::remove_file(dir.join(OWNER_FILE));
                let _ = std::fs::remove_dir(dir);
                Ok(std::fs::create_dir(dir).is_ok())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // The folder of auth.json does not exist yet.
                std::fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))?;
                Ok(std::fs::create_dir(dir).is_ok())
            }
            // Windows: a lock directory another taker has just removed stays pending deletion while a handle on it is open
            // (the metadata read of `is_stale` on another thread), and creating it then fails with access denied (os 5).
            // The lock is being released, so it is waited for like a live one, until `LOCK_WAIT`.
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// A lock directory whose holder is gone: its owner pid is not running, or it was last touched more than [`LOCK_STALE`]
/// ago (its holder died or stopped touching it; Pi's `stale`). A live owner pid is not enough to keep the lock: the
/// clock still applies, so a holder that hangs without exiting is taken over like before.
fn is_stale(dir: &Path) -> bool {
    if let Some(pid) = std::fs::read_to_string(dir.join(OWNER_FILE))
        .ok()
        .and_then(|text| text.lines().next()?.trim().parse::<u32>().ok())
        && !holder_alive(pid)
    {
        return true;
    }
    std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > LOCK_STALE)
}

impl Drop for Lock {
    fn drop(&mut self) {
        let owner = self.dir.join(OWNER_FILE);
        // Taken over while this holder slept or hung: the lock there now is another's.
        if self.owner.is_some() && std::fs::read_to_string(&owner).ok() != self.owner {
            return;
        }
        let _ = std::fs::remove_file(owner);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Whether the process `pid` exists. A pid that cannot be probed counts as alive.
#[cfg(unix)]
fn holder_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None) {
        Ok(()) | Err(nix::errno::Errno::EPERM) => true,
        Err(_) => false,
    }
}

/// Whether the process `pid` exists (the Win32 probe lives in `spidair-proctree`).
#[cfg(windows)]
fn holder_alive(pid: u32) -> bool {
    spidair_proctree::pid_alive(pid)
}

/// `dir` open for its timestamps: `File::open` on a directory works on unix, while Windows refuses it without
/// `FILE_FLAG_BACKUP_SEMANTICS` (and `SetFileTime` wants write access), which is the only platform difference here.
fn open_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
    }
    #[cfg(not(windows))]
    std::fs::File::open(dir)
}

/// `auth.json` as a map (missing file: empty).
pub fn read_store(path: &Path) -> Result<Map<String, Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(Value::Object(map)) => Ok(map),
            _ => Err(Error::Config("auth.json is not a JSON object".into())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e.into()),
    }
}

/// Replaces `path` by `map` in one rename, readable by the owner only. The caller holds the [`Lock`].
pub(crate) fn write_store(path: &Path, map: &Map<String, Value>) -> Result<()> {
    Ok(write_whole(
        path,
        &format!("{:#}", Value::Object(map.clone())),
        FileKind::Secret,
    )?)
}

/// A refresh ends the token it sends, so the store is written once before it (as it is): a full disk or a read-only
/// folder then stops the refresh while the stored login still works.
pub(crate) fn check_writable(path: &Path, map: &Map<String, Value>) -> Result<()> {
    write_store(path, map).map_err(|e| {
        Error::Config(format!(
            "auth.json cannot be written, so the login is not refreshed: {e}"
        ))
    })
}

/// Stores a refreshed login. When even that fails now, the new token is still used by this process: the old one is gone.
pub(crate) fn keep_refreshed(path: &Path, map: &Map<String, Value>, provider: &str) {
    if let Err(e) = write_store(path, map) {
        spidair_types::log_line(&format!(
            "auth.json: the refreshed {provider} login could not be saved ({e}); /login again after a restart"
        ));
    }
}

/// Changes `auth.json` under the lock: `change` gets the current map (re-read under the lock) and returns its result.
pub fn update_store<R>(path: &Path, change: impl FnOnce(&mut Map<String, Value>) -> Result<R>) -> Result<R> {
    let _lock = Lock::acquire(path)?;
    let mut map = read_store(path)?;
    let out = change(&mut map)?;
    write_store(path, &map)?;
    Ok(out)
}

/// Stores `login` as `provider`'s credential.
pub fn store_login(path: &Path, provider: &str, login: &Login) -> Result<()> {
    update_store(path, |map| {
        map.insert(provider.to_owned(), login.to_json());
        Ok(())
    })
}

/// [`update_store`] off the async threads: the lock is a blocking wait ([`LOCK_WAIT`] at worst), so it must never run
/// on a runtime worker that also drives the UI channel.
pub(crate) async fn update_store_async<R: Send + 'static>(
    path: PathBuf,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<R> + Send + 'static,
) -> Result<R> {
    tokio::task::spawn_blocking(move || update_store(&path, change))
        .await
        .map_err(|e| Error::Config(format!("auth.json task: {e}")))?
}

/// [`store_login`] off the async threads, as [`update_store_async`].
pub(crate) async fn store_login_async(path: &Path, provider: &str, login: &Login) -> Result<()> {
    let (path, provider, login) = (path.to_owned(), provider.to_owned(), login.clone());
    update_store_async(path, move |map| {
        map.insert(provider, login.to_json());
        Ok(())
    })
    .await
}

/// The stored login of `provider`, if it is an OAuth one.
pub fn stored_login(path: &Path, provider: &str) -> Result<Option<Login>> {
    Ok(read_store(path)?.get(provider).and_then(Login::from_json))
}

/// A login of `provider` valid for at least five minutes: the stored one, or a refreshed one, refreshed at most once
/// across processes (Pi's double-checked lock: the expiry is re-read under the lock, a login another process
/// refreshed is taken as it is). The refresh request runs under the lock, so a rotated refresh token is never lost:
/// the lock is touched before the request, which is what keeps it from looking abandoned while the request runs.
pub async fn fresh_login(client: &reqwest::Client, token_url: &str, path: &Path, provider: &str) -> Result<Login> {
    fresh_login_at(client, token_url, path, provider, now_ms()).await
}

/// [`fresh_login`] at the wall-clock time `now` (Unix ms). The expiry is read from the wall clock, not a monotonic
/// timer: a machine that slept has an expiry that passed while it slept.
pub async fn fresh_login_at(
    client: &reqwest::Client,
    token_url: &str,
    path: &Path,
    provider: &str,
    now: i64,
) -> Result<Login> {
    let current = stored_login(path, provider)?
        .ok_or_else(|| Error::Config(format!("no {provider} login stored; run /login")))?;
    if !current.expires_soon_at(now) {
        return Ok(current);
    }
    refresh_under_lock(client, token_url, path, provider, move |login| {
        login.expires_soon_at(now)
    })
    .await
}

/// The login of `provider` after the server rejected its access token `rejected` (HTTP 401): refreshed under the lock,
/// unless the stored access token is no longer `rejected` (another process refreshed it), which is taken as it is.
pub async fn renew_login(
    client: &reqwest::Client,
    token_url: &str,
    path: &Path,
    provider: &str,
    rejected: &str,
) -> Result<Login> {
    let rejected = rejected.to_owned();
    refresh_under_lock(client, token_url, path, provider, move |login| {
        login.access.0 == rejected
    })
    .await
}

/// Refreshes the stored login of `provider` when `due` says so, under the file lock: the login is read again under the
/// lock, and the refreshed one is stored.
async fn refresh_under_lock(
    client: &reqwest::Client,
    token_url: &str,
    path: &Path,
    provider: &str,
    due: impl Fn(&Login) -> bool + Send + 'static,
) -> Result<Login> {
    let path = path.to_owned();
    let provider = provider.to_owned();
    let client = client.clone();
    let token_url = token_url.to_owned();
    // The lock is a blocking wait; the refresh request runs on this runtime while the lock is held.
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let lock = Lock::acquire(&path)?;
        let mut map = read_store(&path)?;
        let login = map
            .get(&provider)
            .and_then(Login::from_json)
            .ok_or_else(|| Error::Config(format!("no {provider} login stored; run /login")))?;
        if !due(&login) {
            return Ok(login);
        }
        check_writable(&path, &map)?;
        lock.keep_fresh()?;
        let new = handle
            .block_on(refresh(&client, &token_url, &login.refresh))
            .map_err(|e| Error::Config(format!("{provider} login refresh failed ({e}); run /login")))?;
        map.insert(provider.clone(), new.to_json());
        keep_refreshed(&path, &map, &provider);
        Ok(new)
    })
    .await
    .map_err(|e| Error::Config(format!("refresh task: {e}")))?
}

/// The host's [`Renew`] for one stored login: a 401 on a request sent with its access token refreshes the login.
pub struct Renewal {
    client: reqwest::Client,
    path: PathBuf,
    provider: String,
    token_url: String,
}

impl Renewal {
    /// Renews the login of `provider` stored in the auth file at `path`, through `token_url`.
    pub fn new(client: reqwest::Client, path: PathBuf, provider: String, token_url: String) -> Self {
        Self {
            client,
            path,
            provider,
            token_url,
        }
    }
}

impl Renew for Renewal {
    fn renew<'a>(&'a self, rejected: &'a str) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            renew_login(&self.client, &self.token_url, &self.path, &self.provider, rejected)
                .await
                .ok()
                .map(|login| login.access)
        })
    }
}

/// Keeps `token` valid while the process runs: before the stored login of `provider` expires it is refreshed (or a
/// login another process refreshed is picked up) and `token` takes the new access token. A failed refresh is retried
/// after a minute; the requests meanwhile fail with the provider's 401. The task ends with the token's last user.
/// It checks the wall clock at least every [`REFRESH_POLL`]: a sleep on the monotonic clock does not advance while the
/// machine sleeps, so an expiry that passed during a suspend would otherwise wait out the whole sleep.
pub fn spawn_refresher(token: BearerToken, path: PathBuf, provider: String, token_url: String) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let client = match spidair_http::client() {
        Ok(client) => client,
        Err(e) => {
            spidair_types::startup_notice(&format!("token refresh is off: {e}"));
            return;
        }
    };
    handle.spawn(async move {
        // Ends when the provider that used the token is gone (this task holds the last handle).
        while token.holders() > 1 {
            let wait = refresh_tick(&client, &token, &path, &provider, &token_url, now_ms()).await;
            tokio::time::sleep(wait.min(REFRESH_POLL)).await;
        }
    });
}

/// One refresher step: makes the stored login fresh, hands its access token to `token`, and says how long to wait.
/// A failure waits a minute (the requests meanwhile fail with the provider's 401, which names the problem). `now` is the
/// wall-clock time (Unix ms) the expiry is checked at.
async fn refresh_tick(
    client: &reqwest::Client,
    token: &BearerToken,
    path: &Path,
    provider: &str,
    token_url: &str,
    now: i64,
) -> Duration {
    let Ok(login) = fresh_login_at(client, token_url, path, provider, now).await else {
        return Duration::from_mins(1);
    };
    if login.access != token.get() {
        token.set(login.access.clone());
    }
    let left = login.expires_ms - REFRESH_MARGIN_MS - now;
    Duration::from_millis(u64::try_from(left.max(1000)).unwrap_or(1000))
}

// ---------------------------------------------------------------------------------------------------------------
// The browser callback

/// A one-shot callback server on 127.0.0.1: Pi's port when free, else any free port.
pub struct Callback {
    listener: TcpListener,
    /// The redirect URI to sign in with (`http://localhost:<port>/callback`).
    pub redirect_uri: String,
    /// The path the browser is redirected to, and the provider named on the result page.
    path: String,
    label: String,
}

impl Callback {
    /// Binds the server; `None` when no loopback port can be bound (the user pastes the code instead).
    pub fn bind() -> Option<Self> {
        Self::bind_on(CALLBACK_PORT).or_else(|| Self::bind_on(0))
    }

    fn bind_on(port: u16) -> Option<Self> {
        Self::bind_with(port, "localhost", CALLBACK_PATH, "Anthropic")
    }

    /// Binds `port` on 127.0.0.1 (a busy one falls back to a free port when `port` is nonzero); the redirect URI is
    /// `http://<host>:<port><path>` and the result page names `label`.
    pub(crate) fn bind_with(port: u16, host: &str, path: &str, label: &str) -> Option<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .ok()?;
        let port = listener.local_addr().ok()?.port();
        Some(Self {
            listener,
            redirect_uri: format!("http://{host}:{port}{path}"),
            path: path.to_owned(),
            label: label.to_owned(),
        })
    }

    /// Waits (blocking) for the browser's redirect and returns its code; requests with a wrong `state` or path get a
    /// 400 and are ignored. Ends when `stop` returns true (checked every 200 ms).
    pub fn wait(self, state: &str, stop: &dyn Fn() -> bool) -> Option<String> {
        self.listener.set_nonblocking(true).ok()?;
        while !stop() {
            if let Some(code) = self.next_code(state).ok()? {
                return Some(code);
            }
        }
        None
    }

    /// One poll: the code of the right redirect, `None` for nothing yet or a wrong request; `Err` when the listener
    /// failed.
    fn next_code(&self, state: &str) -> std::io::Result<Option<String>> {
        match self.listener.accept() {
            Ok((stream, _)) => Ok(answer(stream, state, &self.path, &self.label)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200));
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

fn answer(mut stream: TcpStream, state: &str, callback_path: &str, label: &str) -> Option<String> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    // The request line and headers may arrive in several reads: read up to the blank line (8 KiB at most).
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while buf.len() < 8192 && !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let target = request.lines().next()?.split_whitespace().nth(1)?.to_owned();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let code = query_param(query, "code");
    let ok = path == callback_path && query_param(query, "state").as_deref() == Some(state) && code.is_some();
    let (status, html) = if ok {
        (
            "200 OK",
            crate::oauth_page::page(
                "Authentication successful",
                &format!("Signed in to {label}. You may now close this page."),
                None,
            ),
        )
    } else {
        (
            "400 Bad Request",
            crate::oauth_page::page(
                "Authentication failed",
                "This sign-in link is not for the login spidair is waiting for.",
                Some("Start /login again in spidair and use the link it shows."),
            ),
        )
    };
    let _ = write!(stream, "{}", crate::oauth_page::response(status, &html));
    if ok { code } else { None }
}

/// Whether `url` is an address for a browser: `https`, or `http` to this machine. The system opens anything else with
/// whatever program claims its scheme (`file:`, another app's own), and a sign-in URL comes from a server.
pub(crate) fn web_address(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| match url.scheme() {
        "https" => true,
        "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        _ => false,
    })
}

/// Opens `url` in the user's browser (best effort; the URL is also shown to copy).
pub fn open_browser(url: &str) {
    if !web_address(url) {
        return;
    }
    #[cfg(target_os = "windows")]
    let cmd = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let cmd = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let cmd = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let _ = cmd;
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        // RFC 7636 appendix B.
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let a = Pkce::new().unwrap();
        let b = Pkce::new().unwrap();
        assert_ne!(a.verifier, b.verifier);
        assert_eq!(a.verifier.len(), 43);
    }

    #[test]
    fn authorize_url_carries_pis_parameters() {
        let p = Pkce::from_verifier("v".into());
        let url = authorize_url(&p, "http://localhost:53692/callback");
        assert!(url.starts_with("https://claude.ai/oauth/authorize?code=true&client_id=9d1c250a-"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A53692%2Fcallback"));
        assert!(url.contains("scope=org%3Acreate_api_key%20user%3Aprofile%20user%3Ainference"));
        assert!(url.contains("code_challenge_method=S256&state=v"));
    }

    #[test]
    fn pasted_input_forms_as_pi() {
        assert_eq!(parse_input("  "), (None, None));
        assert_eq!(parse_input("abc#st"), (Some("abc".into()), Some("st".into())));
        assert_eq!(
            parse_input("http://localhost:53692/callback?code=c%2B1&state=s"),
            (Some("c+1".into()), Some("s".into()))
        );
        assert_eq!(parse_input("code=c&state=s"), (Some("c".into()), Some("s".into())));
        assert_eq!(parse_input("plain"), (Some("plain".into()), None));
    }

    #[test]
    fn token_response_becomes_a_login_five_minutes_early() {
        let body = r#"{"access_token":"SECRET-A","refresh_token":"SECRET-R","expires_in":3600}"#;
        let l = Login::from_token_response(body).unwrap();
        let left = l.expires_ms - now_ms();
        assert!((3_290_000..=3_300_000).contains(&left), "{left}");
        assert!(!l.expires_soon());
        assert!(Login::from_token_response(r#"{"access_token":"a"}"#).is_err());
        let shown = format!("{l:?}");
        assert!(
            !shown.contains("SECRET-A") && !shown.contains("SECRET-R"),
            "Debug shows no token: {shown}"
        );
    }

    #[test]
    fn store_keeps_other_entries_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(&path, r#"{"openai":{"type":"api_key","key":"k"}}"#).unwrap();
        let login = Login {
            access: Secret("acc".into()),
            refresh: Secret("ref".into()),
            expires_ms: 42,
        };
        store_login(&path, "anthropic", &login).unwrap();
        let map = read_store(&path).unwrap();
        assert_eq!(map["openai"]["key"], "k");
        assert_eq!(stored_login(&path, "anthropic").unwrap(), Some(login));
        assert!(!dir.path().join("auth.json.lock").exists(), "the lock is released");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// What is handed to the system to open: a web address and nothing else. `PATH` belongs to the whole process, so
    /// each case is this test again in a process of its own, with an `xdg-open` that writes down what it was given.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn only_a_web_address_reaches_the_system_opener() {
        use std::os::unix::fs::PermissionsExt as _;
        const URL: &str = "SPIDAIR_TEST_OPEN";
        if let Ok(url) = std::env::var(URL) {
            open_browser(&url);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (opener, given) = (dir.path().join("xdg-open"), dir.path().join("given"));
        std::fs::write(
            &opener,
            format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> {}\n", given.display()),
        )
        .unwrap();
        std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o755)).unwrap();
        let name = "oauth::tests::only_a_web_address_reaches_the_system_opener";
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let open = |url: &str| {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(URL, url)
                .env("PATH", &path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        open("file:///tmp/evil");
        open("https://id.example.test/authorize");
        let read = || std::fs::read_to_string(&given).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while read().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The opener of the first call, had there been one, has had as long as the second.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(read(), "https://id.example.test/authorize\n");
    }

    /// A holder that was taken over (it slept past the stale time) leaves the next holder's lock alone.
    #[test]
    fn a_holder_that_was_taken_over_does_not_release_the_new_holders_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let lockdir = dir.path().join("auth.json.lock");
        let old = Lock::acquire(&path).unwrap();
        backdate(&lockdir, SystemTime::now() - 2 * LOCK_STALE);
        let new = Lock::acquire(&path).unwrap();
        drop(old);
        assert!(lockdir.exists(), "the new holder still has it");
        drop(new);
        assert!(!lockdir.exists());
    }

    fn six_at_once(run: &(dyn Fn() + Sync)) {
        std::thread::scope(|scope| (0..6).for_each(|_| drop(scope.spawn(run))));
    }

    /// Many takers meet one stale lock at once: never two of them hold it together.
    #[test]
    fn a_stale_lock_is_taken_over_by_one_at_a_time() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let lockdir = dir.path().join("auth.json.lock");
        let (holders, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        // The takers wait 10, 20, 40 ms and more for each other: a round takes up to 0.31 s, and 200 of them reached
        // the 60 s limit of a test.
        for _ in 0..40 {
            std::fs::create_dir(&lockdir).unwrap();
            std::fs::write(lockdir.join(OWNER_FILE), DEAD_PID.to_string()).unwrap();
            let start = Barrier::new(6);
            let hold = || {
                start.wait();
                let lock = Lock::acquire(&path).unwrap();
                most.fetch_max(holders.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_micros(200));
                holders.fetch_sub(1, Ordering::SeqCst);
                drop(lock);
            };
            six_at_once(&hold);
        }
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }

    /// Sets the mtime of the lock directory, as `open_dir` is the one place that knows how to hold a directory open.
    fn backdate(dir: &Path, when: SystemTime) {
        open_dir(dir).unwrap().set_modified(when).unwrap();
    }

    /// A pid no process has: above the kernel's pid limit, so a probe of it finds nothing (unix) or no such process
    /// (Windows).
    const DEAD_PID: u32 = 2_147_483_646;

    /// The owner pid is written on acquire and removed on release; a lock whose owner is gone is taken over at once,
    /// with a fresh clock, and a lock of a live owner (this process) is still waited for.
    #[test]
    fn a_lock_whose_owner_pid_is_gone_is_taken_over_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let lockdir = dir.path().join("auth.json.lock");
        let lock = Lock::acquire(&path).unwrap();
        assert!(
            std::fs::read_to_string(lockdir.join(OWNER_FILE))
                .unwrap()
                .starts_with(&format!("{}\n", std::process::id())),
            "the owner pid is written"
        );
        assert!(!Lock::try_take(&lockdir, &path).unwrap(), "a live owner is waited for");
        drop(lock);
        assert!(!lockdir.exists(), "the owner file goes with the lock");

        // A crashed holder: its lock is left behind with a fresh clock and a pid that no longer runs.
        std::fs::create_dir(&lockdir).unwrap();
        std::fs::write(lockdir.join(OWNER_FILE), DEAD_PID.to_string()).unwrap();
        assert!(
            Lock::try_take(&lockdir, &path).unwrap(),
            "a dead owner's lock is taken over without waiting for LOCK_STALE"
        );
    }

    #[test]
    fn a_stale_lock_is_taken_over_and_a_live_one_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let lock = dir.path().join("auth.json.lock");
        std::fs::create_dir(&lock).unwrap();
        let old = SystemTime::now() - LOCK_STALE - Duration::from_mins(1);
        backdate(&lock, old);
        store_login(
            &path,
            "anthropic",
            &Login {
                access: Secret("a".into()),
                refresh: Secret("r".into()),
                expires_ms: 1,
            },
        )
        .unwrap();
        assert!(!lock.exists());
    }

    /// Windows: a store over an `auth.json` another handle holds without delete sharing fails its rename at once (access
    /// denied). The handle is released after 150 ms, inside the retries of `replace_file`, so the store waits and writes.
    #[cfg(windows)]
    #[test]
    fn a_store_over_an_auth_json_another_handle_holds_waits_for_it() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let login = Login {
            access: Secret("a".into()),
            refresh: Secret("r".into()),
            expires_ms: 1,
        };
        store_login(&path, "anthropic", &login).unwrap();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(holder);
        });
        store_login(&path, "openai", &login).unwrap();
        closer.join().unwrap();
        assert!(stored_login(&path, "openai").unwrap().is_some());
    }

    /// Takes the lock at `path` `times` times, dropping each one at once.
    fn take_and_drop(path: &Path, times: usize) {
        for _ in 0..times {
            Lock::acquire(path).unwrap();
        }
    }

    /// Two takers hand one lock back and forth: each takes it, drops it (removing the directory) and takes it again. A
    /// taker that reads the directory's metadata while the other removes it leaves the removal pending, and creating the
    /// lock then fails with access denied on Windows: the store test of `google_oauth` failed this way (run 48941688144).
    /// Every acquire must succeed.
    #[test]
    fn a_lock_handed_back_and_forth_is_always_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::thread::scope(|s| {
            for _ in 0..2 {
                let path = &path;
                s.spawn(move || take_and_drop(path, 300));
            }
        });
    }

    /// The holder's touch is the defence: a lock that a long step under it aged past the threshold it used to have
    /// (30 s, now `LOCK_STALE`) is not taken over, while one nobody touched past `LOCK_STALE` still is.
    #[test]
    fn a_lock_kept_fresh_is_not_taken_over_and_an_abandoned_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let lockdir = dir.path().join("auth.json.lock");
        let lock = Lock::acquire(&path).unwrap();
        backdate(&lockdir, SystemTime::now() - LOCK_STALE - Duration::from_secs(5));
        assert!(
            is_stale(&lockdir),
            "untouched past LOCK_STALE: what a slow holder used to look like"
        );
        lock.keep_fresh().unwrap();
        assert!(!is_stale(&lockdir), "the holder's touch set the clock again");
        assert!(
            !Lock::try_take(&lockdir, &path).unwrap(),
            "so no second process takes the lock and refreshes with the same token"
        );
        assert!(lockdir.exists(), "the holder still owns it");
        drop(lock);
        assert!(!lockdir.exists(), "released on drop");
        std::fs::create_dir(&lockdir).unwrap();
        backdate(&lockdir, SystemTime::now() - LOCK_STALE - Duration::from_secs(5));
        assert!(
            Lock::try_take(&lockdir, &path).unwrap(),
            "a dead holder's lock is still taken over"
        );
    }

    #[test]
    fn callback_takes_the_code_of_the_right_state_only() {
        let cb = Callback::bind_on(0).unwrap();
        let port = cb
            .redirect_uri
            .split(':')
            .nth(2)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let t = std::thread::spawn(move || cb.wait("st", &|| false));
        let get = |target: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
            write!(s, "GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        };
        assert!(get("/callback?code=x&state=wrong").starts_with("HTTP/1.1 400"));
        let ok = get("/callback?code=good&state=st");
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("Content-Type: text/html; charset=utf-8\r\n"), "{ok}");
        assert!(
            ok.contains("<title>spidair — Authentication successful</title>"),
            "{ok}"
        );
        assert!(ok.contains("<h1>Authentication successful</h1>") && ok.contains("data-spidair=\"oauth-logo\""));
        assert!(
            ok.contains("Signed in to Anthropic. You may now close this page."),
            "{ok}"
        );
        assert_eq!(t.join().unwrap(), Some("good".into()));
    }

    /// A token endpoint on localhost answering each request with the next scripted body.
    pub(crate) fn fake_token_server(bodies: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/v1/oauth/token",
            listener.local_addr().unwrap().port()
        );
        let t = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in bodies {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 16384];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen.push(req.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned());
                write!(
                    s,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            seen
        });
        (url, t)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn exchange_posts_pis_body_and_stores_nothing_itself() {
        let (url, t) = fake_token_server(vec![(
            200,
            r#"{"access_token":"A1","refresh_token":"R1","expires_in":600}"#.into(),
        )]);
        let p = Pkce::from_verifier("ver".into());
        let login = exchange(
            &reqwest::Client::new(),
            &url,
            "code1",
            "ver",
            &p,
            "http://localhost:1/callback",
        )
        .await
        .unwrap();
        assert_eq!(login.access.0, "A1");
        let body: Value = serde_json::from_str(&t.join().unwrap()[0]).unwrap();
        assert_eq!(body["grant_type"], "authorization_code");
        assert_eq!(body["code_verifier"], "ver");
        assert_eq!(body["client_id"], CLIENT_ID);
        assert_eq!(body["code"], "code1");
        assert_eq!(body["state"], "ver");
        assert_eq!(body["redirect_uri"], "http://localhost:1/callback");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fresh_login_refreshes_an_expiring_login_once_and_keeps_a_valid_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiring = Login {
            access: Secret("old".into()),
            refresh: Secret("r0".into()),
            expires_ms: now_ms() + 1000,
        };
        store_login(&path, "anthropic", &expiring).unwrap();
        let (url, t) = fake_token_server(vec![(
            200,
            r#"{"access_token":"new","refresh_token":"r1","expires_in":3600}"#.into(),
        )]);
        let client = reqwest::Client::new();
        let got = fresh_login(&client, &url, &path, "anthropic").await.unwrap();
        assert_eq!(got.access.0, "new");
        assert_eq!(stored_login(&path, "anthropic").unwrap().unwrap().refresh.0, "r1");
        // Valid now: no second request (the fake server would not answer one).
        let again = fresh_login(&client, &url, &path, "anthropic").await.unwrap();
        assert_eq!(again.access.0, "new");
        let body: Value = serde_json::from_str(&t.join().unwrap()[0]).unwrap();
        assert_eq!(body["grant_type"], "refresh_token");
        assert_eq!(body["refresh_token"], "r0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_refresh_keeps_the_stored_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiring = Login {
            access: Secret("old".into()),
            refresh: Secret("r0".into()),
            expires_ms: now_ms(),
        };
        store_login(&path, "anthropic", &expiring).unwrap();
        let (url, _t) = fake_token_server(vec![(400, r#"{"error":"invalid_grant"}"#.into())]);
        let err = fresh_login(&reqwest::Client::new(), &url, &path, "anthropic")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid_grant") && err.contains("/login"), "{err}");
        assert_eq!(stored_login(&path, "anthropic").unwrap(), Some(expiring));
    }

    /// The provider has ended the old token by the time it answers: when the store cannot be written then, the new access
    /// token is still the one to use. And a store that cannot be written at all says so before anything is sent.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refreshed_login_that_cannot_be_saved_is_still_used() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiring = Login {
            access: Secret("old".into()),
            refresh: Secret("r0".into()),
            expires_ms: now_ms(),
        };
        store_login(&path, "anthropic", &expiring).unwrap();
        let folder = dir.path().to_owned();
        let lock_down =
            move |mode: u32| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        let during = lock_down.clone();
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                during(0o500);
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "new", "refresh_token": "r1", "expires_in": 3600}))
            })
            .mount(&server)
            .await;
        let got = fresh_login(&reqwest::Client::new(), &server.uri(), &path, "anthropic").await;
        // Root writes read-only folders: then the login is simply saved.
        let unsaved = std::fs::write(dir.path().join("probe"), "").is_err();
        let cannot = check_writable(&path, &read_store(&path).unwrap());
        lock_down(0o700);
        assert_eq!(got.unwrap().access.0, "new");
        if unsaved {
            assert!(cannot.unwrap_err().to_string().contains("not refreshed"));
            assert_eq!(stored_login(&path, "anthropic").unwrap(), Some(expiring));
        }
    }

    #[test]
    fn a_login_needs_an_oauth_entry_with_both_tokens_and_a_numeric_expiry() {
        assert!(Login::from_json(&json!({"type": "api_key", "key": "k"})).is_none());
        assert!(
            Login::from_json(&json!({"type": "api_key", "access": "a", "refresh": "r", "expires": 1})).is_none(),
            "the type alone makes it no login"
        );
        assert!(
            Login::from_json(&json!({"type": "oauth", "access": "a", "refresh": "r", "expires": "soon"})).is_none()
        );
        assert!(Login::from_json(&json!({"type": "oauth", "access": "a", "expires": 1})).is_none());
        assert!(Login::from_json(&json!({"type": "oauth", "refresh": "r", "expires": 1})).is_none());
        let login = Login::from_json(&json!({"type": "oauth", "access": "a", "refresh": "r", "expires": 1.5e12}))
            .expect("a complete oauth entry");
        assert_eq!(login.expires_ms, 1_500_000_000_000);
    }

    #[test]
    fn a_token_response_missing_a_field_is_named_in_the_error() {
        let err = |body: &str| Login::from_token_response(body).expect_err("an error").to_string();
        assert!(err("nope").contains("not JSON"));
        assert!(err(r#"{"access_token":"a","expires_in":60}"#).contains("no refresh_token"));
        assert!(err(r#"{"access_token":"a","refresh_token":"r"}"#).contains("no expires_in"));
        assert!(err(r#"{"refresh_token":"r","expires_in":60}"#).contains("no access_token"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_token_request_that_cannot_connect_names_the_request_not_a_token() {
        let p = Pkce::from_verifier("ver".into());
        let err = exchange(
            &reqwest::Client::new(),
            "http://127.0.0.1:1/v1/oauth/token",
            "code1",
            "ver",
            &p,
            "http://localhost:1/callback",
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("token request failed"), "{err}");
        assert!(!err.contains("code1") && !err.contains("code_verifier"), "{err}");
        assert!(!err.contains("\"ver\""), "{err}");
    }

    #[test]
    fn a_lock_in_a_folder_that_does_not_exist_yet_creates_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("auth.json");
        let lock = Lock::acquire(&path).unwrap();
        assert!(dir.path().join("new").join("auth.json.lock").is_dir());
        drop(lock);
        assert!(!dir.path().join("new").join("auth.json.lock").exists());
    }

    #[test]
    fn an_auth_file_that_is_not_an_object_is_refused_and_a_missing_one_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        assert!(read_store(&path).unwrap().is_empty());
        std::fs::write(&path, "[1,2]").unwrap();
        assert!(read_store(&path).unwrap_err().to_string().contains("not a JSON object"));
    }

    #[test]
    fn a_change_that_fails_writes_nothing_and_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let res = update_store(&path, |_| -> Result<()> { Err(Error::Config("refused".into())) });
        assert!(res.unwrap_err().to_string().contains("refused"));
        assert!(!path.exists());
        assert!(!dir.path().join("auth.json.lock").exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_async_store_writes_the_same_file_as_the_blocking_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let login = Login {
            access: Secret("acc".into()),
            refresh: Secret("ref".into()),
            expires_ms: 7,
        };
        store_login_async(&path, "anthropic", &login).await.unwrap();
        assert_eq!(stored_login(&path, "anthropic").unwrap(), Some(login));
        let count = update_store_async(path.clone(), |map| Ok(map.len())).await.unwrap();
        assert_eq!(count, 1);
        let err = update_store_async::<()>(path.clone(), |_| Err(Error::Config("refused".into())))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("refused"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_login_asks_for_a_sign_in_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let err = fresh_login(&reqwest::Client::new(), "http://127.0.0.1:1/unused", &path, "anthropic")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no anthropic login stored") && err.contains("/login"),
            "{err}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresher_step_takes_the_stored_access_token_and_waits_until_its_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let login = Login {
            access: Secret("acc".into()),
            refresh: Secret("r".into()),
            expires_ms: now_ms() + 3_600_000,
        };
        store_login(&path, "anthropic", &login).unwrap();
        let token = BearerToken::new(Secret("old".into()));
        let wait = refresh_tick(
            &reqwest::Client::new(),
            &token,
            &path,
            "anthropic",
            "http://127.0.0.1:1/unused",
            now_ms(),
        )
        .await;
        assert_eq!(token.get().0, "acc");
        assert!(
            (3_290_000..=3_300_000).contains(&wait.as_millis()),
            "an hour out, refreshed five minutes before: {wait:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresher_step_without_a_stored_login_retries_in_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let token = BearerToken::new(Secret("old".into()));
        let wait = refresh_tick(
            &reqwest::Client::new(),
            &token,
            &path,
            "anthropic",
            "http://127.0.0.1:1/unused",
            now_ms(),
        )
        .await;
        assert_eq!(wait, Duration::from_mins(1));
        assert_eq!(token.get().0, "old");
    }

    /// A stored login of `provider` with `access` that expires at `expires_ms`.
    fn stored(path: &Path, provider: &str, access: &str, expires_ms: i64) {
        let login = Login {
            access: Secret(access.into()),
            refresh: Secret("r0".into()),
            expires_ms,
        };
        store_login(path, provider, &login).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_hour_before_the_expiry_the_stored_login_is_kept_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiry = now_ms() + 3_600_000;
        stored(&path, "anthropic", "old", expiry);
        // No response is scripted: a request would fail to connect, and the call would not return this login.
        let (url, seen) = fake_token_server(vec![]);
        let login = fresh_login_at(&reqwest::Client::new(), &url, &path, "anthropic", expiry - 3_600_000)
            .await
            .unwrap();
        assert_eq!(login.access.0, "old");
        assert_eq!(seen.join().unwrap(), Vec::<String>::new());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_wall_clock_jump_past_the_expiry_refreshes_the_login_at_once() {
        // The machine slept through the expiry: the clock the check reads is the wall clock, which has moved on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiry = now_ms() + 3_600_000;
        stored(&path, "anthropic", "old", expiry);
        let (url, seen) = fake_token_server(vec![(
            200,
            r#"{"access_token":"new","refresh_token":"r1","expires_in":3600}"#.into(),
        )]);
        let login = fresh_login_at(&reqwest::Client::new(), &url, &path, "anthropic", expiry + 1_000)
            .await
            .unwrap();
        assert_eq!(login.access.0, "new");
        assert_eq!(seen.join().unwrap().len(), 1, "exactly one refresh request");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresher_step_after_a_suspend_refreshes_and_waits_for_the_new_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiry = now_ms() + 60_000;
        stored(&path, "anthropic", "old", expiry);
        let token = BearerToken::new(Secret("old".into()));
        let (url, seen) = fake_token_server(vec![(
            200,
            r#"{"access_token":"new","refresh_token":"r1","expires_in":3600}"#.into(),
        )]);
        let wait = refresh_tick(
            &reqwest::Client::new(),
            &token,
            &path,
            "anthropic",
            &url,
            expiry + 1_000,
        )
        .await;
        assert_eq!(token.get().0, "new");
        assert_eq!(seen.join().unwrap().len(), 1);
        assert!(
            wait > Duration::from_mins(30),
            "the wait follows the new login, not the one-minute retry: {wait:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresher_step_two_hours_early_keeps_the_token_and_waits_until_five_minutes_before_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let expiry = now_ms() + 7_200_000;
        stored(&path, "anthropic", "old", expiry);
        let token = BearerToken::new(Secret("old".into()));
        let (url, seen) = fake_token_server(vec![]);
        let wait = refresh_tick(
            &reqwest::Client::new(),
            &token,
            &path,
            "anthropic",
            &url,
            expiry - 7_200_000,
        )
        .await;
        assert_eq!(token.get().0, "old");
        assert_eq!(seen.join().unwrap(), Vec::<String>::new());
        assert_eq!(wait, Duration::from_mins(115), "two hours less the five-minute margin");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_rejected_token_is_renewed_under_the_lock_unless_another_process_already_did() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        stored(&path, "anthropic", "old", now_ms() + 3_600_000);
        let client = reqwest::Client::new();
        let (url, seen) = fake_token_server(vec![(
            200,
            r#"{"access_token":"new","refresh_token":"r1","expires_in":3600}"#.into(),
        )]);
        let login = renew_login(&client, &url, &path, "anthropic", "old").await.unwrap();
        assert_eq!(login.access.0, "new");
        assert_eq!(seen.join().unwrap().len(), 1);
        // The stored token is no longer the rejected one: it is taken as it is, with no request.
        let (url, seen) = fake_token_server(vec![]);
        let login = renew_login(&client, &url, &path, "anthropic", "old").await.unwrap();
        assert_eq!(login.access.0, "new");
        assert_eq!(seen.join().unwrap(), Vec::<String>::new());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_bearer_token_renewed_on_a_401_stores_the_fresh_login_access_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        stored(&path, "anthropic", "old", now_ms() + 3_600_000);
        let (url, _seen) = fake_token_server(vec![(
            200,
            r#"{"access_token":"new","refresh_token":"r1","expires_in":3600}"#.into(),
        )]);
        let renewal = Renewal::new(reqwest::Client::new(), path, "anthropic".into(), url);
        let token = BearerToken::with_renewer(Secret("old".into()), std::sync::Arc::new(renewal));
        assert_eq!(token.renew("old").await.map(|s| s.0), Some("new".to_owned()));
        assert_eq!(token.get().0, "new");
    }

    #[test]
    fn a_refresher_without_a_runtime_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        spawn_refresher(
            BearerToken::new(Secret("old".into())),
            dir.path().join("auth.json"),
            "anthropic".into(),
            "http://127.0.0.1:1/unused".into(),
        );
    }

    /// Looks every 10 ms until `done`.
    async fn until(done: impl Fn() -> bool) {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresher_whose_token_has_no_other_holder_ends_at_once() {
        let dir = tempfile::tempdir().unwrap();
        spawn_refresher(
            BearerToken::new(Secret("old".into())),
            dir.path().join("auth.json"),
            "anthropic".into(),
            "http://127.0.0.1:1/unused".into(),
        );
        let tasks = tokio::runtime::Handle::current().metrics();
        tokio::time::timeout(Duration::from_secs(5), until(|| tasks.num_alive_tasks() == 0))
            .await
            .expect("the refresher task ends");
    }

    #[test]
    fn a_busy_callback_port_falls_back_to_a_free_one() {
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        let cb = Callback::bind_with(port, "localhost", "/callback", "Anthropic").unwrap();
        assert!(cb.redirect_uri.starts_with("http://localhost:"), "{}", cb.redirect_uri);
        assert!(!cb.redirect_uri.contains(&format!(":{port}/")), "{}", cb.redirect_uri);
    }

    #[test]
    fn the_callback_gets_pis_port_or_any_free_one() {
        let cb = Callback::bind().expect("a loopback port");
        assert!(cb.redirect_uri.starts_with("http://localhost:") && cb.redirect_uri.ends_with("/callback"));
        // Another port is right only while someone else holds Pi's.
        if cb.redirect_uri != "http://localhost:53692/callback" {
            assert!(
                TcpListener::bind(("127.0.0.1", 53692)).is_err(),
                "Pi's port was free, yet the callback got {}",
                cb.redirect_uri
            );
        }
    }

    #[test]
    fn a_callback_that_is_told_to_stop_returns_no_code() {
        let cb = Callback::bind_on(0).unwrap();
        assert_eq!(cb.wait("st", &|| true), None);
    }

    #[test]
    fn a_request_for_another_path_or_without_a_request_line_is_refused_and_the_right_one_still_answers() {
        let cb = Callback::bind_on(0).unwrap();
        let port = cb.listener.local_addr().unwrap().port();
        let t = std::thread::spawn(move || cb.wait("st", &|| false));
        let send = |raw: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        };
        let other = send("GET /other?code=x&state=st HTTP/1.1\r\n\r\n");
        assert!(other.starts_with("HTTP/1.1 400"), "{other}");
        assert!(other.contains("not for the login"), "{other}");
        assert_eq!(send("\r\n\r\n"), "", "no request line: no answer");
        assert!(send("GET /callback?code=good&state=st HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200"));
        assert_eq!(t.join().unwrap(), Some("good".into()));
    }
}
