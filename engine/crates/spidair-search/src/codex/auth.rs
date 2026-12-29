//! The `openai-codex` login Pi stores in the agent `auth.json`: the `ChatGPT` subscription token, the account id the
//! Codex endpoint wants, and the refresh of an expired token written back the way Pi writes it.
//!
//! The file is Pi's (one credential per provider): `openai-codex` is an OAuth entry
//! `{type: "oauth", access, refresh, expires, accountId}` (`@earendil-works/pi-ai` `auth/oauth/openai-codex.js`).
//! Every write holds Pi's lock (`proper-lockfile`: the directory `<auth.json>.lock`, stale only once its holder stops
//! touching it for [`LOCK_STALE`]) and replaces the file atomically with mode 0600 — the rules `spidair/src/oauth.rs`
//! follows for the engine's own logins. Messages name the provider, never a token.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};
use spidair_types::settings_file::{FileKind, write_whole};
use spidair_types::{CancelToken, Secret};

use super::excerpt;
use crate::SearchError;
use crate::searxng::http_error;

/// The provider key of the entry in `auth.json` (Pi's `openai-codex`).
pub(crate) const PROVIDER: &str = "openai-codex";
/// The client id of the Codex OAuth app: the token endpoint wants it on a refresh (Pi's `CLIENT_ID`).
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// The access token's claim that carries the `ChatGPT` account id, and the field inside it.
pub(super) const ACCOUNT_CLAIM: &str = "https://api.openai.com/auth";
const ACCOUNT_FIELD: &str = "chatgpt_account_id";
/// A token with less than this left is refreshed (Pi: five minutes).
const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;
/// The timeout of the token request.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
/// Pi's lock: stale after this long without a touch by its holder, waited for at most [`LOCK_WAIT`]. The staleness
/// clock is the lock directory's mtime, and the holder touches it before the token request, so the longest step made
/// under the lock ([`NETWORK_TIMEOUT`]) can never age it into staleness (the invariant `spidair/src/oauth.rs` asserts).
const LOCK_STALE: Duration = Duration::from_mins(2);
/// The file in the lock directory that holds the pid of its holder, as `spidair/src/oauth.rs` writes it.
const OWNER_FILE: &str = "owner";
/// How long [`Lock::acquire`] waits for a live lock before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// What the model is told when a login is there but unusable (no account id, rejected, a refresh refused): the tools
/// it can use instead. A missing login gets `NOT_CONFIGURED`. Neither points at the `/login` of another product,
/// which an agent cannot use.
pub(super) const LOGIN_HINT: &str = "use gemini_answer or web_search meanwhile";

/// What the model is told when there is no login at all: what is missing, and what to use instead. `path` is the agent
/// `auth.json` the login is read from.
pub(super) fn not_configured(path: &Path) -> String {
    format!(
        "codex_answer is not configured on this machine (no openai-codex login in {}); use gemini_answer or web_search",
        path.display()
    )
}

/// A usable access token and the account it belongs to.
#[derive(Debug, Clone)]
pub(crate) struct Token {
    /// The bearer token of the request. Never shown: [`Secret`]'s `Debug` prints asterisks.
    pub(crate) access: Secret,
    /// The `ChatGPT` account id (`chatgpt-account-id` header).
    pub(crate) account_id: String,
}

/// The `auth.json` entry of [`PROVIDER`], as Pi stores it.
#[derive(Debug, Clone)]
struct Login {
    access: Secret,
    refresh: Secret,
    /// Expiry, Unix milliseconds.
    expires_ms: i64,
    /// The account id Pi stored at login (taken from the token when it is missing).
    account_id: Option<String>,
}

impl Login {
    /// The entry of `value`, or `None` when it is not an OAuth login.
    fn from_value(value: &Value) -> Option<Self> {
        if value.get("type").and_then(Value::as_str)? != "oauth" {
            return None;
        }
        let string = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            access: Secret(string("access")?),
            refresh: Secret(string("refresh")?),
            expires_ms: expires_ms(value.get("expires")?)?,
            account_id: string("accountId").filter(|id| !id.is_empty()),
        })
    }

    /// The entry Pi writes: the same keys and the same millisecond expiry (`accountId` only when it is known).
    fn to_value(&self) -> Value {
        let mut entry = json!({
            "type": "oauth",
            "access": self.access.0,
            "refresh": self.refresh.0,
            "expires": self.expires_ms,
        });
        if let (Some(account_id), Some(object)) = (&self.account_id, entry.as_object_mut()) {
            object.insert("accountId".to_owned(), json!(account_id));
        }
        entry
    }

    /// True when less than [`REFRESH_MARGIN_MS`] is left.
    fn expires_soon(&self) -> bool {
        self.expires_ms - now_ms() < REFRESH_MARGIN_MS
    }

    /// The token to send, with the account id the token itself carries when the entry names none.
    fn token(&self) -> Result<Token, SearchError> {
        let account_id = self
            .account_id
            .clone()
            .or_else(|| account_id(&self.access.0))
            .ok_or_else(|| {
                SearchError::Unavailable(format!(
                    "the openai-codex login in auth.json carries no account id; {LOGIN_HINT}"
                ))
            })?;
        Ok(Token {
            access: self.access.clone(),
            account_id,
        })
    }
}

/// A stored login valid for at least [`REFRESH_MARGIN_MS`], refreshed when it is not.
pub(crate) async fn token(
    client: &reqwest::Client,
    token_url: &str,
    auth_file: &Path,
    cancel: &CancelToken,
) -> Result<Token, SearchError> {
    match stored_login(auth_file)? {
        Some(login) if !login.expires_soon() => login.token(),
        Some(_) => refreshed(client, token_url, auth_file, cancel).await,
        None => Err(SearchError::Unavailable(not_configured(auth_file))),
    }
}

/// True when `auth_file` holds the `openai-codex` login: the cheap check the tool set makes before it offers
/// `codex_answer`. A login that is merely expired still counts, since the first call refreshes it.
pub(crate) fn configured(auth_file: &Path) -> bool {
    matches!(stored_login(auth_file), Ok(Some(_)))
}

/// The `auth.json` of `path`, or `None` when it has no OAuth login for [`PROVIDER`].
fn stored_login(path: &Path) -> Result<Option<Login>, SearchError> {
    Ok(read_store(path)?.get(PROVIDER).and_then(Login::from_value))
}

/// The login of `auth.json` refreshed under Pi's lock, as `spidair/src/oauth.rs` does it: the expiry is re-read
/// under the lock (a login another process refreshed is taken as it is), the lock is touched before the request, and
/// the new login is written back before the lock is released, so a rotated refresh token is never lost. A cancel ends the
/// caller's wait, not a refresh that is under way: the server may have rotated the token already.
async fn refreshed(
    client: &reqwest::Client,
    token_url: &str,
    auth_file: &Path,
    cancel: &CancelToken,
) -> Result<Token, SearchError> {
    let (path, url) = (auth_file.to_owned(), token_url.to_owned());
    let client = client.clone();
    let stop = cancel.clone();
    // The lock is a blocking wait; the token request runs on the runtime while the lock is held.
    let handle = tokio::runtime::Handle::current();
    let refresh = tokio::task::spawn_blocking(move || {
        let lock = Lock::acquire(&path)?;
        let mut map = read_store(&path)?;
        let login = map
            .get(PROVIDER)
            .and_then(Login::from_value)
            .ok_or_else(|| SearchError::Unavailable(not_configured(&path)))?;
        if !login.expires_soon() {
            return login.token();
        }
        lock.keep_fresh()?;
        if stop.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        let mut fresh = handle.block_on(refresh(&client, &url, &login.refresh))?;
        if fresh.account_id.is_none() {
            fresh.account_id.clone_from(&login.account_id);
        }
        map.insert(PROVIDER.to_owned(), fresh.to_value());
        write_store(&path, &map)?;
        fresh.token()
    });
    let done = tokio::select! {
        done = refresh => done,
        () = cancel.cancelled() => return Err(SearchError::Cancelled),
    };
    done.map_err(|e| SearchError::Unavailable(format!("openai-codex login refresh task: {e}")))?
}

/// A new login from `refresh` (the refresh token is rotated: the old one stops working).
async fn refresh(client: &reqwest::Client, token_url: &str, refresh: &Secret) -> Result<Login, SearchError> {
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.0.as_str()),
        ("client_id", CLIENT_ID),
    ];
    let sent = client.post(token_url).form(&form).timeout(NETWORK_TIMEOUT).send();
    let response = sent.await.map_err(|e| http_error(&e))?;
    let status = response.status();
    let body = response.text().await.map_err(|e| http_error(&e))?;
    if !status.is_success() {
        return Err(SearchError::Unavailable(format!(
            "the openai-codex login could not be refreshed (HTTP {}): {}; {LOGIN_HINT}",
            status.as_u16(),
            excerpt(&body)
        )));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|e| SearchError::Parse(format!("openai-codex token refresh: invalid JSON: {e}")))?;
    login_from_token(&parsed).ok_or_else(|| {
        SearchError::Parse(
            "openai-codex token refresh: response without access_token, refresh_token, expires_in".into(),
        )
    })
}

/// The login a token response describes: the account id comes from the new access token.
fn login_from_token(response: &Value) -> Option<Login> {
    let access = Secret(response.get("access_token")?.as_str()?.to_owned());
    let refresh = Secret(response.get("refresh_token")?.as_str()?.to_owned());
    let expires_in = Duration::try_from_secs_f64(response.get("expires_in")?.as_f64()?.max(0.0)).ok()?;
    Some(Login {
        account_id: account_id(&access.0),
        access,
        refresh,
        expires_ms: now_ms().saturating_add(i64::try_from(expires_in.as_millis()).ok()?),
    })
}

/// The `ChatGPT` account id of an access token: the `chatgpt_account_id` claim in its payload.
pub(super) fn account_id(access: &str) -> Option<String> {
    let payload = access.split('.').nth(1)?.trim_end_matches('=');
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    claims
        .get(ACCOUNT_CLAIM)?
        .get(ACCOUNT_FIELD)?
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// The milliseconds since the epoch (Pi's `Date.now()`).
pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok())
        .unwrap_or(0)
}

/// An expiry as milliseconds: Pi writes a number, and a JSON number may arrive as an integer or a float.
fn expires_ms(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    number.as_i64().or_else(|| {
        let float = number.as_f64()?;
        (float.is_finite() && float >= 0.0)
            .then(|| Duration::try_from_secs_f64(float / 1000.0).ok())
            .flatten()
            .and_then(|since| i64::try_from(since.as_millis()).ok())
    })
}

// ---------------------------------------------------------------------------------------------------------------
// auth.json under Pi's lock

/// Pi's lock on `path`: the directory `<realpath>.lock`. A lock untouched for [`LOCK_STALE`] is stale and taken over;
/// a live one is waited for at most [`LOCK_WAIT`].
pub(super) struct Lock {
    dir: PathBuf,
    /// What the owner file says when this lock holds it; `None` when it could not be written.
    owner: Option<String>,
}

/// The locks this process has taken here, for a name of its own for each.
static TAKEN: AtomicU64 = AtomicU64::new(0);

impl Lock {
    pub(super) fn acquire(path: &Path) -> Result<Self, SearchError> {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let dir = PathBuf::from(format!("{}.lock", real.display()));
        let deadline = Instant::now() + LOCK_WAIT;
        let mut delay = Duration::from_millis(10);
        while !Self::try_take(&dir, path)? {
            if Instant::now() >= deadline {
                return Err(SearchError::Unavailable(
                    "auth.json is locked by another process".to_owned(),
                ));
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(500));
        }
        // Best effort: without the file the lock is judged by its clock alone.
        let owner = format!(
            "{}\ncodex {}",
            std::process::id(),
            TAKEN.fetch_add(1, Ordering::Relaxed)
        );
        let written = std::fs::write(dir.join(OWNER_FILE), &owner);
        Ok(Self {
            dir,
            owner: written.is_ok().then_some(owner),
        })
    }

    /// Says the holder is alive: the lock directory's mtime is the staleness clock, so it is set to now before the
    /// token request, the longest step made under the lock.
    pub(super) fn keep_fresh(&self) -> Result<(), SearchError> {
        open_dir(&self.dir)
            .map_err(|e| store_error(&e))?
            .set_modified(SystemTime::now())
            .map_err(|e| store_error(&e))?;
        Ok(())
    }

    /// One attempt: true when the lock directory was created (a stale one is removed and retried at once).
    fn try_take(dir: &Path, path: &Path) -> Result<bool, SearchError> {
        match std::fs::create_dir(dir) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !is_stale(dir) {
                    return Ok(false);
                }
                // One taker at a time, and judged again, as the engine's copy of this lock does: the same guard file.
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
                std::fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
                    .map_err(|e| store_error(&e))?;
                Ok(std::fs::create_dir(dir).is_ok())
            }
            Err(e) => Err(store_error(&e)),
        }
    }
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

/// A lock directory whose holder is gone, by the rule of `spidair/src/oauth.rs`, which takes the same lock: its owner pid is not
/// running, or it was last touched more than [`LOCK_STALE`] ago. A live owner pid is not enough to keep it: a holder that hangs
/// is taken over, and a pid can be another program's by then.
fn is_stale(dir: &Path) -> bool {
    if let Some(pid) = std::fs::read_to_string(dir.join(OWNER_FILE))
        .ok()
        .and_then(|text| text.lines().next()?.trim().parse::<u32>().ok())
        && !spidair_proctree::pid_alive(pid)
    {
        return true;
    }
    std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age > LOCK_STALE)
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
    {
        std::fs::File::open(dir)
    }
}

/// `auth.json` as a map; a missing file is an empty one.
fn read_store(path: &Path) -> Result<Map<String, Value>, SearchError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(SearchError::Unavailable(format!("auth.json: {e}"))),
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(SearchError::Unavailable("auth.json is not a JSON object".to_owned())),
        Err(e) => Err(SearchError::Unavailable(format!(
            "auth.json: invalid JSON at line {}",
            e.line()
        ))),
    }
}

/// Replaces `path` by `map` in one rename, readable by the owner only. The caller holds the lock.
fn write_store(path: &Path, map: &Map<String, Value>) -> Result<(), SearchError> {
    let text = format!("{:#}", Value::Object(map.clone()));
    write_whole(path, &text, FileKind::Secret).map_err(|e| store_error(&e))
}

/// A file failure about `auth.json`, named as such and never carrying a value.
fn store_error(e: &std::io::Error) -> SearchError {
    SearchError::Unavailable(format!("auth.json: {e}"))
}
