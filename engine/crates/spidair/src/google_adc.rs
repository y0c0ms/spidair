//! Application Default Credentials for Vertex AI: an access token from `gcloud auth application-default
//! print-access-token`, or, when gcloud is missing or fails, from the ADC file (`application_default_credentials.json`
//! of the gcloud config dir, or `GOOGLE_APPLICATION_CREDENTIALS`) of type `authorized_user` (a refresh-token grant at
//! Google's token endpoint). A `service_account` file needs gcloud (no JWT signing here).
//!
//! gcloud does not print the token's lifetime, so the cache takes 3600 s from the run time (Google's access tokens
//! last one hour); both routes subtract a five minute margin. Messages never hold a token or a file value.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use spidair_import::Paths;
use spidair_import::google::run_program;
use spidair_provider::BearerToken;
use spidair_types::{Error, Result, Secret};

/// Google's token endpoint.
pub(crate) const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// A token with less than this left is refreshed.
const MARGIN_SECS: u64 = 5 * 60;
/// The lifetime assumed for a token gcloud printed.
const GCLOUD_LIFETIME_SECS: u64 = 3600;
const GCLOUD_TIMEOUT: Duration = Duration::from_secs(30);
const GCLOUD_ARGS: [&str; 3] = ["auth", "application-default", "print-access-token"];
const LOGIN_HINT: &str = "run `gcloud auth application-default login`";

/// Unix seconds now (the test seam replaces it).
type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;
/// Runs the gcloud executable it is given and returns its stdout (the test seam replaces it).
type Runner = Arc<dyn Fn(&Path) -> std::result::Result<String, String> + Send + Sync>;

struct Cached {
    token: Secret,
    /// Unix seconds at which the token must be replaced (the margin is already taken off).
    refresh_at: u64,
}

struct Inner {
    paths: Paths,
    /// `GOOGLE_APPLICATION_CREDENTIALS`.
    adc_env: Option<PathBuf>,
    token_url: String,
    clock: Clock,
    runner: Runner,
    cache: tokio::sync::Mutex<Option<Cached>>,
    /// Set by `invalidate`: the next read drops the cache.
    stale: AtomicBool,
}

/// The access token of the machine's Application Default Credentials, cached until shortly before it expires.
#[derive(Clone)]
pub(crate) struct AdcSource(Arc<Inner>);

impl fmt::Debug for AdcSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdcSource(..)")
    }
}

fn system_clock() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl AdcSource {
    /// The source of this process's environment: the real clock, gcloud on PATH, Google's token endpoint.
    pub(crate) fn from_env() -> Self {
        let adc_env = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::with_parts(
            Paths::current(),
            adc_env,
            TOKEN_URL.into(),
            Arc::new(system_clock),
            Arc::new(real_runner),
        )
    }

    /// A source over the given places (a fake gcloud on `paths.path_dirs` in tests); the real clock and token endpoint.
    #[cfg(test)]
    pub(crate) fn with_paths(paths: Paths) -> Self {
        Self::with_parts(
            paths,
            None,
            TOKEN_URL.into(),
            Arc::new(system_clock),
            Arc::new(real_runner),
        )
    }

    /// A source with every outside part given (tests).
    fn with_parts(paths: Paths, adc_env: Option<PathBuf>, token_url: String, clock: Clock, runner: Runner) -> Self {
        Self(Arc::new(Inner {
            paths,
            adc_env,
            token_url,
            clock,
            runner,
            cache: tokio::sync::Mutex::new(None),
            stale: AtomicBool::new(false),
        }))
    }

    /// The access token, from the cache while it is fresh, else a new one.
    pub(crate) async fn token(&self) -> Result<Secret> {
        self.token_with_expiry().await.map(|(t, _)| t)
    }

    /// Forgets the cached token (a 401): the next [`token`](Self::token) fetches a new one.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the 401 retry hook; the provider does not call it yet")
    )]
    #[cfg(test)]
    pub(crate) fn invalidate(&self) {
        self.0.stale.store(true, Ordering::SeqCst);
    }

    /// The token and the Unix second at which it must be replaced.
    async fn token_with_expiry(&self) -> Result<(Secret, u64)> {
        let mut cache = self.0.cache.lock().await;
        if self.0.stale.swap(false, Ordering::SeqCst) {
            *cache = None;
        }
        if let Some(c) = cache.as_ref().filter(|c| (self.0.clock)() < c.refresh_at) {
            return Ok((c.token.clone(), c.refresh_at));
        }
        let fresh = self.fetch().await?;
        let out = (fresh.token.clone(), fresh.refresh_at);
        *cache = Some(fresh);
        Ok(out)
    }

    async fn fetch(&self) -> Result<Cached> {
        let inner = &self.0;
        let gcloud = inner.paths.on_path("gcloud");
        let mut gcloud_note = "gcloud was not found on PATH";
        if let Some(program) = gcloud {
            let runner = Arc::clone(&inner.runner);
            let run = tokio::task::spawn_blocking(move || runner(&program)).await;
            let ran_at = (inner.clock)();
            match run {
                Ok(Ok(out)) if !out.trim().is_empty() => {
                    return Ok(Cached {
                        token: Secret(out.trim().to_owned()),
                        refresh_at: ran_at + GCLOUD_LIFETIME_SECS - MARGIN_SECS,
                    });
                }
                Ok(Ok(_)) => gcloud_note = "gcloud printed no token",
                _ => gcloud_note = "gcloud could not give a token",
            }
        }
        self.refresh_from_adc_file(gcloud_note).await
    }

    fn adc_file(&self) -> Option<PathBuf> {
        self.0.adc_env.clone().or_else(|| {
            self.0
                .paths
                .gcloud_config_dir()
                .map(|d| self.0.paths.join(&d, &["application_default_credentials.json"]))
        })
    }

    async fn refresh_from_adc_file(&self, gcloud_note: &str) -> Result<Cached> {
        let missing = || {
            Error::Config(format!(
                "Google ADC: {gcloud_note} and there is no usable ADC file; {LOGIN_HINT}"
            ))
        };
        let Some(path) = self.adc_file() else {
            return Err(missing());
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Err(missing());
        };
        let file: Value = serde_json::from_str(&text)
            .map_err(|_| Error::Config(format!("Google ADC file {} is not JSON; {LOGIN_HINT}", path.display())))?;
        match file.get("type").and_then(Value::as_str) {
            Some("authorized_user") => {}
            Some("service_account") => return Err(Error::Config("service-account ADC needs gcloud".into())),
            _ => {
                return Err(Error::Config(format!(
                    "Google ADC file {} has an unsupported type; {LOGIN_HINT}",
                    path.display()
                )));
            }
        }
        let field = |name: &str| {
            file.get(name).and_then(Value::as_str).ok_or_else(|| {
                Error::Config(format!(
                    "Google ADC file {} has no {name}; {LOGIN_HINT}",
                    path.display()
                ))
            })
        };
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", field("client_id")?),
            ("client_secret", field("client_secret")?),
            ("refresh_token", field("refresh_token")?),
        ];
        let client = spidair_http::client()
            .map_err(|e| Error::Config(format!("Google ADC token request failed: {}", e.without_url())))?;
        let response = client
            .post(&self.0.token_url)
            .header("Accept", "application/json")
            .form(&form)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| Error::Config(format!("Google ADC token request failed: {}", e.without_url())))?;
        let ran_at = (self.0.clock)();
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            // Google's error body names the problem (`invalid_grant`); keep only its `error` code.
            let code = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
                .filter(|c| c.len() < 64 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'));
            let code = code.map_or(String::new(), |c| format!(" ({c})"));
            return Err(Error::Config(format!(
                "Google ADC token refresh failed: HTTP {status}{code}; {LOGIN_HINT}"
            )));
        }
        let v: Value =
            serde_json::from_str(&body).map_err(|_| Error::Config("Google ADC token response is not JSON".into()))?;
        let token = v
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Config("Google ADC token response has no access_token".into()))?;
        let expires_in = v
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(GCLOUD_LIFETIME_SECS);
        Ok(Cached {
            token: Secret(token.to_owned()),
            refresh_at: ran_at + expires_in.saturating_sub(MARGIN_SECS),
        })
    }
}

fn real_runner(gcloud: &Path) -> std::result::Result<String, String> {
    run_program(gcloud, &GCLOUD_ARGS, GCLOUD_TIMEOUT)
}

/// Keeps `token` holding a fresh ADC access token: a new one is fetched before the cached one expires. A failure is
/// retried after a minute (requests meanwhile fail with the provider's 401). The task ends with the token's last
/// user.
pub(crate) fn spawn_adc_refresher(token: BearerToken, source: AdcSource) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        // Ends when the provider that used the token is gone (this task holds the last handle).
        while token.holders() > 1 {
            let wait = refresher_tick(&token, &source).await;
            tokio::time::sleep(wait.min(Duration::from_mins(30))).await;
        }
    });
}

/// One refresher step: hands the current access token to `token` and says how long to wait.
async fn refresher_tick(token: &BearerToken, source: &AdcSource) -> Duration {
    let Ok((secret, refresh_at)) = source.token_with_expiry().await else {
        return Duration::from_mins(1);
    };
    if secret != token.get() {
        token.set(secret);
    }
    Duration::from_secs(refresh_at.saturating_sub((source.0.clock)()).max(1))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    struct Fake {
        now: Arc<AtomicU64>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                now: Arc::new(AtomicU64::new(1_000_000)),
            }
        }
        fn clock(&self) -> Clock {
            let now = Arc::clone(&self.now);
            Arc::new(move || now.load(Ordering::SeqCst))
        }
        fn advance(&self, secs: u64) {
            self.now.fetch_add(secs, Ordering::SeqCst);
        }
    }

    fn paths(dirs: &[&Path], config: &Path) -> Paths {
        Paths {
            home: None,
            appdata: None,
            localappdata: None,
            xdg_data: None,
            xdg_config: None,
            path_dirs: dirs.iter().map(|d| d.to_path_buf()).collect(),
            windows: false,
            pi_agent_dir: None,
            cloudsdk_config: Some(config.to_path_buf()),
            gemini_direct: None,
        }
    }

    /// A `gcloud` script that counts its calls in `calls` and prints a fake token (or exits 1).
    #[cfg(unix)]
    fn fake_gcloud(bin: &Path, calls: &Path, fail: bool) {
        use std::os::unix::fs::PermissionsExt;
        let body = if fail { "exit 1" } else { "echo FAKE-ADC-ACCESS-0001" };
        let script = format!("#!/bin/sh\necho x >> '{}'\n{body}\n", calls.display());
        let path = bin.join("gcloud");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn call_count(calls: &Path) -> usize {
        std::fs::read_to_string(calls).map_or(0, |s| s.lines().count())
    }

    fn write_adc(config: &Path, json: &str) {
        std::fs::write(config.join("application_default_credentials.json"), json).unwrap();
    }

    const AUTHORIZED: &str = r#"{"type":"authorized_user","client_id":"FAKE-CLIENT-ID","client_secret":"FAKE-CLIENT-SECRET","refresh_token":"FAKE-ADC-REFRESH-0001"}"#;

    fn source(dirs: &[&Path], config: &Path, url: &str, fake: &Fake) -> AdcSource {
        AdcSource::with_parts(
            paths(dirs, config),
            None,
            url.into(),
            fake.clock(),
            Arc::new(real_runner),
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn google_adc_gcloud_token_is_cached_refreshed_and_invalidated() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        fake_gcloud(dir.path(), &calls, false);
        let fake = Fake::new();
        let src = source(&[dir.path()], dir.path(), "http://127.0.0.1:1/unused", &fake);
        assert_eq!(src.token().await.unwrap().0, "FAKE-ADC-ACCESS-0001");
        assert_eq!(src.token().await.unwrap().0, "FAKE-ADC-ACCESS-0001");
        assert_eq!(call_count(&calls), 1, "cached");
        fake.advance(3600 - 300 - 1);
        src.token().await.unwrap();
        assert_eq!(call_count(&calls), 1, "still fresh");
        fake.advance(1);
        src.token().await.unwrap();
        assert_eq!(call_count(&calls), 2, "refreshed after expiry");
        src.invalidate();
        src.token().await.unwrap();
        assert_eq!(call_count(&calls), 3, "invalidate forces a run");
    }

    #[tokio::test]
    async fn google_adc_file_refresh_when_gcloud_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        write_adc(dir.path(), AUTHORIZED);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"access_token": "FAKE-ADC-FILE-ACCESS-0002", "expires_in": 3599}),
                ),
            )
            .mount(&server)
            .await;
        let fake = Fake::new();
        let src = source(&[], dir.path(), &server.uri(), &fake);
        assert_eq!(src.token().await.unwrap().0, "FAKE-ADC-FILE-ACCESS-0002");
        src.token().await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1, "cached");
        let body = String::from_utf8(requests[0].body.clone()).unwrap();
        assert!(body.contains("grant_type=refresh_token"), "{body}");
        assert!(body.contains("refresh_token=FAKE-ADC-REFRESH-0001"), "{body}");
        assert!(body.contains("client_id=FAKE-CLIENT-ID"), "{body}");
        fake.advance(3599 - 300);
        src.token().await.unwrap();
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            2,
            "refreshed after expiry"
        );
    }

    #[tokio::test]
    async fn google_adc_service_account_file_needs_gcloud() {
        let dir = tempfile::tempdir().unwrap();
        write_adc(
            dir.path(),
            r#"{"type":"service_account","private_key":"FAKE-PRIVATE-KEY","client_email":"a@b"}"#,
        );
        let src = source(&[], dir.path(), "http://127.0.0.1:1/unused", &Fake::new());
        let err = src.token().await.unwrap_err().to_string();
        assert!(err.contains("service-account ADC needs gcloud"), "{err}");
        assert!(!err.contains("FAKE-PRIVATE-KEY"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn google_adc_gcloud_failure_without_file_names_the_login_command() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        fake_gcloud(dir.path(), &calls, true);
        let src = source(&[dir.path()], dir.path(), "http://127.0.0.1:1/unused", &Fake::new());
        let err = src.token().await.unwrap_err().to_string();
        assert!(err.contains("gcloud auth application-default login"), "{err}");
        assert!(!err.contains("FAKE"), "{err}");
        assert_eq!(call_count(&calls), 1);
    }

    #[tokio::test]
    async fn google_adc_refresh_error_holds_no_value() {
        let dir = tempfile::tempdir().unwrap();
        write_adc(dir.path(), AUTHORIZED);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": "invalid_grant"})))
            .mount(&server)
            .await;
        let src = source(&[], dir.path(), &server.uri(), &Fake::new());
        let err = src.token().await.unwrap_err().to_string();
        assert!(
            err.contains("invalid_grant") && err.contains("gcloud auth application-default login"),
            "{err}"
        );
        assert!(!err.contains("FAKE"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn google_adc_debug_shows_no_token() {
        let dir = tempfile::tempdir().unwrap();
        fake_gcloud(dir.path(), &dir.path().join("calls"), false);
        let src = source(&[dir.path()], dir.path(), "http://127.0.0.1:1/unused", &Fake::new());
        src.token().await.unwrap();
        let shown = format!("{src:?}");
        assert!(!shown.contains("FAKE-ADC-ACCESS-0001"), "{shown}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn google_adc_refresher_fills_the_bearer_token() {
        let dir = tempfile::tempdir().unwrap();
        fake_gcloud(dir.path(), &dir.path().join("calls"), false);
        let src = source(&[dir.path()], dir.path(), "http://127.0.0.1:1/unused", &Fake::new());
        let token = BearerToken::default();
        spawn_adc_refresher(token.clone(), src);
        let mut tries = 0;
        while token.get().0 != "FAKE-ADC-ACCESS-0001" {
            tries += 1;
            assert!(tries < 100, "the refresher did not set the token");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
