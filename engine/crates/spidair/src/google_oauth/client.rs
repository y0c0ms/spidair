//! The Google installed-app OAuth client of the Antigravity sign-in, loaded at runtime: spidair carries no vendor
//! client of its own. Looked up in this order: the environment (`SPIDAIR_ANTIGRAVITY_CLIENT_ID` and
//! `SPIDAIR_ANTIGRAVITY_CLIENT_SECRET`, both needed), the `antigravity` key of `user-settings.json`
//! (`{"antigravity": {"clientId": "...", "clientSecret": "..."}}`), an installed Antigravity IDE (the first client pair
//! of the OAuth module in its bundle), an installed Google CLI (its `~/.gemini/oauth_creds.json`, then its settings
//! files, then the dist sources of a global `@google/gemini-cli` or `gemini-cli` install), then the sources of an
//! installed omp (pi-ai) or Pi package, where the client is read from the code that already holds it. The Google CLI's
//! credential file also holds a sign-in, which the `/login` row imports into spidair's own store ([`CliLogin`]). Values
//! are never logged or put in an error.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use spidair_import::Paths;
use spidair_types::Secret;

/// The environment variable of the client id.
pub(crate) const ENV_ID: &str = "SPIDAIR_ANTIGRAVITY_CLIENT_ID";
/// The environment variable of the client secret.
pub(crate) const ENV_SECRET: &str = "SPIDAIR_ANTIGRAVITY_CLIENT_SECRET";
/// The credential file an installed Gemini CLI writes its sign-in to, as the notices name it.
pub(crate) const CREDS_LABEL: &str = "~/.gemini/oauth_creds.json";
/// The biggest file read when looking for the client.
const MAX_FILE: u64 = 1024 * 1024;
/// The biggest IDE bundle read: the Antigravity IDE's `main.js` is about 13 MB.
const MAX_BUNDLE: u64 = 64 * 1024 * 1024;
/// The module of the Antigravity IDE's bundle that holds its OAuth client, as the bundle quotes its name; the module's
/// constants follow the name.
const IDE_MODULE: &str = r#""out-build/vs/platform/cloudCode/common/oauthClient.js""#;
/// How many characters after [`IDE_MODULE`] are searched for the client pair (the constants come first in it).
const IDE_WINDOW: usize = 4096;
/// The most files read in one shallow directory scan.
const MAX_SCAN: usize = 40;
/// What a Google access token is taken to live when the credential file does not say (Google: one hour).
const DEFAULT_LIFETIME_MS: i64 = 55 * 60 * 1000;

/// The client id and secret of the sign-in. `Debug` shows neither.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GoogleClient {
    pub id: String,
    pub secret: Secret,
}

impl GoogleClient {
    pub(crate) fn new(id: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            secret: Secret(secret.into()),
        }
    }
}

impl std::fmt::Debug for GoogleClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoogleClient { id: ***, secret: *** }")
    }
}

/// No client was found; `looked` names the places tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClientMissing {
    pub looked: Vec<String>,
}

impl ClientMissing {
    /// The note that follows the import of an omp or Gemini CLI sign-in: importing needed no client, refreshing does.
    pub(crate) fn for_import(&self) -> String {
        format!("{self}\nAn imported sign-in works until it expires; refreshing it needs the client.")
    }
}

impl std::fmt::Display for ClientMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Google AI subscription sign-in needs the Antigravity OAuth client. Any one of these gives it:\n\
             1. sign in with `gemini` once: it writes {CREDS_LABEL}\n\
             2. set {ENV_ID} and {ENV_SECRET}\n\
             3. add \"antigravity\" to user-settings.json (clientId and clientSecret)\n\
             (looked in: {})",
            self.looked.join(", ")
        )
    }
}

impl std::error::Error for ClientMissing {}

/// Where a found OAuth client came from: a label for the row's notice, never a path and never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientSource {
    /// `SPIDAIR_ANTIGRAVITY_CLIENT_ID` and `SPIDAIR_ANTIGRAVITY_CLIENT_SECRET`.
    Environment,
    /// The `antigravity` key of user-settings.json.
    UserSettings,
    /// The OAuth module of an installed Antigravity IDE's bundle.
    AntigravityIde,
    /// The credential file an installed Gemini CLI signed in with.
    GeminiCreds,
    /// A settings file of an installed Gemini CLI.
    GeminiSettings,
    /// The dist sources of a global `@google/gemini-cli` or `gemini-cli` install.
    GeminiCli,
    /// The sources of an installed omp (pi-ai) or Pi package.
    Package,
}

impl ClientSource {
    /// How the row's notice names it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Environment => "the environment",
            Self::UserSettings => "user-settings.json",
            Self::AntigravityIde => "the installed Antigravity IDE",
            Self::GeminiCreds => CREDS_LABEL,
            Self::GeminiSettings => "a Gemini CLI settings file",
            Self::GeminiCli => "the installed Gemini CLI",
            Self::Package => "an installed omp or Pi package",
        }
    }
}

/// A sign-in an installed Google CLI wrote, to import into spidair's own store. `Debug` shows no token.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CliLogin {
    /// The access token.
    pub(crate) access: Secret,
    /// The refresh token.
    pub(crate) refresh: Secret,
    /// Unix milliseconds: the file's expiry, or the usual hour of a Google access token when it names none.
    pub(crate) expires_ms: i64,
}

impl std::fmt::Debug for CliLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CliLogin {{ expires_ms: {} }}", self.expires_ms)
    }
}

/// What this machine has for the Antigravity sign-in: a client, a login to import, both, or neither. `Debug` shows
/// neither a value nor a token.
#[derive(Clone, Default)]
pub(crate) struct Discovery {
    /// The OAuth client, when one was found.
    pub(crate) client: Option<GoogleClient>,
    /// Where it came from, for the row's notice.
    pub(crate) client_from: Option<ClientSource>,
    /// The sign-in an installed Google CLI wrote, when it can be imported.
    pub(crate) login: Option<CliLogin>,
    /// The places tried, for the message when no client was found.
    pub(crate) looked: Vec<String>,
}

impl Discovery {
    /// The places tried, as the missing message lists them.
    pub(crate) fn missing(&self) -> ClientMissing {
        ClientMissing {
            looked: self.looked.clone(),
        }
    }
}

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Discovery {{ client: {}, from: {:?}, login: {} }}",
            self.client.is_some(),
            self.client_from,
            self.login.is_some()
        )
    }
}

/// How a flow gets its client and an importable login: production looks them up once, tests give fakes.
#[derive(Clone)]
pub(crate) struct ClientLookup(Arc<dyn Fn() -> Discovery + Send + Sync>);

impl ClientLookup {
    /// What this machine has now: the client (if any) and the sign-in to import (if any).
    pub(crate) fn discovery(&self) -> Discovery {
        (self.0)()
    }

    /// The client alone, or the places it was looked for in.
    pub(crate) fn get(&self) -> Result<GoogleClient, ClientMissing> {
        let found = self.discovery();
        match found.client {
            Some(client) => Ok(client),
            None => Err(found.missing()),
        }
    }

    /// A lookup that never finds a client and has no login.
    #[cfg(test)]
    pub(crate) fn missing(missing: ClientMissing) -> Self {
        Self(Arc::new(move || Discovery {
            looked: missing.looked.clone(),
            ..Discovery::default()
        }))
    }

    /// A lookup that always gives `client`, with no login.
    #[cfg(test)]
    pub(crate) fn fixed(client: GoogleClient) -> Self {
        Self(Arc::new(move || Discovery {
            client: Some(client.clone()),
            client_from: Some(ClientSource::Environment),
            ..Discovery::default()
        }))
    }

    /// A lookup that always gives `discovery`.
    #[cfg(test)]
    pub(crate) fn of(discovery: Discovery) -> Self {
        Self(Arc::new(move || discovery.clone()))
    }
}

impl Default for ClientLookup {
    fn default() -> Self {
        Self(Arc::new(|| discover(&|k| std::env::var(k).ok(), &Paths::current())))
    }
}

impl std::fmt::Debug for ClientLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientLookup")
    }
}

/// A fake client for tests.
#[cfg(test)]
pub(crate) fn fake_client() -> GoogleClient {
    GoogleClient::new("FAKE-CLIENT-ID-0001", "FAKE-CLIENT-SECRET-0001")
}

/// What this machine has: the environment, then user settings, then an installed Antigravity IDE, then an installed
/// Google CLI (its credential file, its settings, its global install), then an installed omp or Pi package. The
/// credential file's sign-in is read whatever the client's source is (the best case is both from there).
pub(crate) fn discover(env: &dyn Fn(&str) -> Option<String>, paths: &Paths) -> Discovery {
    let settings = settings_path(paths);
    let ide = antigravity_ide_files(paths);
    let creds = gemini_creds_file(paths);
    let gemini_settings = gemini_settings_files(paths);
    let roots = node_roots(env, paths);
    let mut looked = vec!["the environment".to_owned()];
    looked.extend(settings.iter().map(|p| p.display().to_string()));
    looked.extend(ide.iter().map(|p| p.display().to_string()));
    looked.extend(creds.iter().map(|p| p.display().to_string()));
    looked.extend(gemini_settings.iter().map(|p| p.display().to_string()));
    looked.extend(roots.iter().take(3).map(|r| r.display().to_string()));
    if roots.len() > 3 {
        looked.push(format!("{} more places", roots.len() - 3));
    }
    let mut found = Discovery {
        looked,
        ..Discovery::default()
    };
    let get = |k: &str| env(k).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if let (Some(id), Some(secret)) = (get(ENV_ID), get(ENV_SECRET)) {
        found.client = Some(GoogleClient::new(id, secret));
        found.client_from = Some(ClientSource::Environment);
    }
    if found.client.is_none()
        && let Some(client) = settings.as_deref().and_then(from_settings)
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::UserSettings);
    }
    if found.client.is_none()
        && let Some(client) = ide
            .iter()
            .find_map(|file| read_bundle(file).and_then(|t| ide_client(&t)))
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::AntigravityIde);
    }
    // An installed Google CLI: its credential file can give the client and the login, its settings a client.
    let Creds { client, login } = creds.as_deref().and_then(read_creds).unwrap_or_default();
    if found.client.is_none()
        && let Some(client) = client
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::GeminiCreds);
    }
    found.login = login;
    if found.client.is_none()
        && let Some(client) = gemini_settings.iter().find_map(|path| from_settings(path))
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::GeminiSettings);
    }
    // Then a global `@google/gemini-cli` install, and after it the omp and Pi packages.
    if found.client.is_none() {
        let files = gemini_dist_files(paths, &roots);
        let dirs = gemini_dist_dirs(paths, &roots);
        let client = files
            .iter()
            .find_map(|file| read_small(file).and_then(|t| extract(&t)))
            .or_else(|| dirs.iter().find_map(|dir| scan_dir(dir)));
        if client.is_some() {
            found.client = client;
            found.client_from = Some(ClientSource::GeminiCli);
        }
    }
    if found.client.is_none()
        && let Some(client) = package_files(paths, &roots)
            .iter()
            .find_map(|file| read_small(file).and_then(|t| extract(&t)))
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::Package);
    }
    if found.client.is_none()
        && let Some(client) = package_dirs(paths, &roots).iter().find_map(|dir| scan_dir(dir))
    {
        found.client = Some(client);
        found.client_from = Some(ClientSource::Package);
    }
    found
}

/// The client alone: environment, then user settings, then an installed Antigravity IDE, then an installed Google CLI,
/// then an installed omp or Pi package.
pub(crate) fn resolve_client(
    env: &dyn Fn(&str) -> Option<String>,
    paths: &Paths,
) -> Result<GoogleClient, ClientMissing> {
    let found = discover(env, paths);
    match found.client {
        Some(client) => Ok(client),
        None => Err(found.missing()),
    }
}

/// The note for a user who may not have a client: `Some(line)` when none is found now.
pub(crate) fn missing_note(paths: &Paths) -> Option<ClientMissing> {
    resolve_client(&|k| std::env::var(k).ok(), paths).err()
}

fn settings_path(paths: &Paths) -> Option<PathBuf> {
    let home = paths.home.as_ref()?;
    Some(paths.join(home, &[".config", "spidair", "user-settings.json"]))
}

/// The credential file an installed Gemini CLI writes its sign-in to.
fn gemini_creds_file(paths: &Paths) -> Option<PathBuf> {
    let home = paths.home.as_ref()?;
    Some(paths.join(home, &[".gemini", "oauth_creds.json"]))
}

/// The settings files of an installed Google CLI that may name a client: `~/.gemini/settings.json`, then
/// `<config>/gemini*/settings.json`.
fn gemini_settings_files(paths: &Paths) -> Vec<PathBuf> {
    let mut files = paths
        .home
        .as_ref()
        .map(|h| paths.join(h, &[".gemini", "settings.json"]))
        .into_iter()
        .collect::<Vec<_>>();
    let mut dirs: Vec<PathBuf> = paths
        .config_dir()
        .and_then(|c| std::fs::read_dir(c).ok())
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("gemini")))
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    files.extend(dirs.iter().map(|d| paths.join(d, &["settings.json"])));
    files
}

/// What a credential file has: a client, a login, both, or neither (a broken file is simply nothing).
#[derive(Default)]
struct Creds {
    client: Option<GoogleClient>,
    login: Option<CliLogin>,
}

/// The client and the login of `~/.gemini/oauth_creds.json`: a file that signed a Google CLI in can give both.
fn read_creds(path: &Path) -> Option<Creds> {
    let v: serde_json::Value = serde_json::from_str(&read_small(path)?).ok()?;
    let text = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let client = match (text("client_id"), text("client_secret")) {
        (Some(id), Some(secret)) if looks_like_id(id) && looks_like_secret(secret) => {
            Some(GoogleClient::new(id, secret))
        }
        _ => None,
    };
    let login = match (text("access_token"), text("refresh_token")) {
        (Some(access), Some(refresh)) => Some(CliLogin {
            access: Secret(access.to_owned()),
            refresh: Secret(refresh.to_owned()),
            expires_ms: expiry_ms(&v),
        }),
        _ => None,
    };
    Some(Creds { client, login })
}

/// The expiry of a credential file in Unix milliseconds: `expiry_date` or `expires_at` as milliseconds (seconds when
/// they are too small to be milliseconds), `expires_in` as a count from now; else the usual hour of a Google token.
fn expiry_ms(v: &serde_json::Value) -> i64 {
    let number = |k: &str| v.get(k).and_then(serde_json::Value::as_f64).filter(|n| n.is_finite());
    let absolute = number("expiry_date").or_else(|| number("expires_at")).map(|n| {
        #[expect(clippy::cast_possible_truncation, reason = "JS millisecond timestamp")]
        let n = n as i64;
        if n < 10_000_000_000 { n * 1000 } else { n }
    });
    if let Some(ms) = absolute {
        return ms;
    }
    if let Some(seconds) = number("expires_in") {
        #[expect(clippy::cast_possible_truncation, reason = "a token lifetime in seconds")]
        let seconds = seconds as i64;
        return crate::oauth::now_ms() + seconds * 1000;
    }
    crate::oauth::now_ms() + DEFAULT_LIFETIME_MS
}

/// The dist sources of a global `@google/gemini-cli` (or `gemini-cli`, or its core package) install.
fn gemini_dist_files(paths: &Paths, roots: &[PathBuf]) -> Vec<PathBuf> {
    const CLI: &str = "@google/gemini-cli";
    const CORE: &str = "@google/gemini-cli-core";
    let layouts: [&[&str]; 7] = [
        &[CORE, "dist", "src", "code_assist", "oauth2.js"],
        &[CLI, "dist", "src", "code_assist", "oauth2.js"],
        &[CLI, "dist", "src", "code_assist", "oauth2.ts"],
        &[CLI, "dist", "index.js"],
        &[CLI, "bundle", "gemini.js"],
        &["gemini-cli", "dist", "index.js"],
        &[CLI, "dist", "src", "core", "code_assist", "oauth2.js"],
    ];
    roots
        .iter()
        .flat_map(|root| layouts.iter().map(|parts| paths.join(root, parts)))
        .collect()
}

/// The directories of a global `@google/gemini-cli` install, scanned shallowly.
fn gemini_dist_dirs(paths: &Paths, roots: &[PathBuf]) -> Vec<PathBuf> {
    const CLI: &str = "@google/gemini-cli";
    const CORE: &str = "@google/gemini-cli-core";
    let layouts: [&[&str]; 5] = [
        &[CORE, "dist", "src", "code_assist"],
        &[CLI, "dist", "src", "code_assist"],
        &[CLI, "dist"],
        &[CLI, "bundle"],
        &["gemini-cli", "dist"],
    ];
    roots
        .iter()
        .flat_map(|root| layouts.iter().map(|parts| paths.join(root, parts)))
        .collect()
}

fn read_small(path: &Path) -> Option<String> {
    read_capped(path, MAX_FILE)
}

/// The text of an installed IDE's bundle, read up to [`MAX_BUNDLE`].
fn read_bundle(path: &Path) -> Option<String> {
    read_capped(path, MAX_BUNDLE)
}

fn read_capped(path: &Path, cap: u64) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > cap {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

/// The `main.js` bundles of an installed Antigravity IDE: `resources/app/out/main.js` under each install root (macOS:
/// `app/out/main.js` under the app's `Resources`). Windows looks only under `%LOCALAPPDATA%\Programs`.
fn antigravity_ide_files(paths: &Paths) -> Vec<PathBuf> {
    if paths.windows {
        return paths
            .localappdata
            .as_ref()
            .map(|local| {
                paths.join(
                    local,
                    &["Programs", "Antigravity", "resources", "app", "out", "main.js"],
                )
            })
            .into_iter()
            .collect();
    }
    let mut files = Vec::new();
    if let Some(home) = &paths.home {
        for name in ["Antigravity IDE", "Antigravity"] {
            files.push(paths.join(home, &[".local", "opt", name, "resources", "app", "out", "main.js"]));
        }
    }
    for root in ["/opt/Antigravity", "/opt/antigravity", "/usr/share/antigravity"] {
        files.push(paths.join(Path::new(root), &["resources", "app", "out", "main.js"]));
    }
    files.push(paths.join(
        Path::new("/Applications/Antigravity.app/Contents/Resources"),
        &["app", "out", "main.js"],
    ));
    files
}

/// The client of an IDE bundle: the first pair of the OAuth module, which the IDE signs in with (its second pair is an
/// alternate flow and is not read). The module's name is followed by its minified constants, in the form
/// `X="<id>",Y="GOCSPX-…",Z="<id2>",W="GOCSPX-…"`.
fn ide_client(bundle: &str) -> Option<GoogleClient> {
    bundle.match_indices(IDE_MODULE).find_map(|(at, _)| {
        let rest = &bundle[at + IDE_MODULE.len()..];
        let end = rest.char_indices().nth(IDE_WINDOW).map_or(rest.len(), |(i, _)| i);
        first_pair(&rest[..end])
    })
}

/// The first client id in `text` and the first `GOCSPX-` secret after it and before the next client id. Literals are
/// double-quoted, as minified code writes them.
fn first_pair(text: &str) -> Option<GoogleClient> {
    let mut literals = text.split('"').skip(1).step_by(2);
    let id = literals.by_ref().find(|v| looks_like_id(v))?;
    let secret = literals
        .take_while(|v| !looks_like_id(v))
        .find(|v| v.starts_with("GOCSPX-") && looks_like_secret(v))?;
    Some(GoogleClient::new(id, secret))
}

fn from_settings(path: &Path) -> Option<GoogleClient> {
    let v: serde_json::Value = serde_json::from_str(&read_small(path)?).ok()?;
    let a = v.get("antigravity")?;
    let text = |k: &str| {
        a.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    Some(GoogleClient::new(text("clientId")?, text("clientSecret")?))
}

/// The `node_modules` directories of global installs (bun, npm), in order.
fn node_roots(env: &dyn Fn(&str) -> Option<String>, paths: &Paths) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(bun) = env("BUN_INSTALL").filter(|b| !b.is_empty()) {
        roots.push(paths.join(Path::new(&bun), &["install", "global", "node_modules"]));
    }
    if let Some(home) = &paths.home {
        roots.push(paths.join(home, &[".bun", "install", "global", "node_modules"]));
    }
    if paths.windows {
        if let Some(appdata) = &paths.appdata {
            roots.push(paths.join(appdata, &["npm", "node_modules"]));
        }
    } else {
        roots.push(PathBuf::from("/usr/lib/node_modules"));
        roots.push(PathBuf::from("/usr/local/lib/node_modules"));
        if let Some(home) = &paths.home {
            roots.push(paths.join(home, &[".npm-global", "lib", "node_modules"]));
        }
    }
    for pi in paths.pi_dirs() {
        roots.push(paths.join(&pi, &["npm", "node_modules"]));
        roots.push(paths.join(&pi, &["node_modules"]));
    }
    let mut seen = Vec::new();
    roots.retain(|r| {
        let fresh = !seen.contains(r);
        seen.push(r.clone());
        fresh
    });
    roots
}

/// The files of omp's pi-ai (current and older layouts) and of Pi's pi-ai, under every root.
fn package_files(paths: &Paths, roots: &[PathBuf]) -> Vec<PathBuf> {
    const OMP: &str = "@oh-my-pi";
    const PI: &str = "@earendil-works";
    let layouts: [&[&str]; 8] = [
        &[OMP, "pi-ai", "src", "registry", "oauth", "google-antigravity.ts"],
        &[OMP, "pi-ai", "src", "registry", "oauth", "google-oauth-shared.ts"],
        &[OMP, "pi-ai", "src", "providers", "google-gemini-cli.ts"],
        &[PI, "pi-ai", "src", "utils", "oauth", "google-antigravity.ts"],
        &[PI, "pi-ai", "dist", "utils", "oauth", "google-antigravity.js"],
        &[PI, "pi-ai", "src", "providers", "google-gemini-cli.ts"],
        &[PI, "pi-ai", "dist", "providers", "google-gemini-cli.js"],
        &[OMP, "pi-ai", "src", "utils", "oauth", "google-antigravity.ts"],
    ];
    roots
        .iter()
        .flat_map(|root| layouts.iter().map(|parts| paths.join(root, parts)))
        .collect()
}

/// The directories of a Pi Antigravity package, scanned shallowly.
fn package_dirs(paths: &Paths, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for root in roots {
        for pkg in ["pi-antigravity", "pi-antigravity-auth"] {
            let base = paths.join(root, &[pkg]);
            for sub in [&[][..], &["src"], &["dist"]] {
                dirs.push(paths.join(&base, sub));
            }
        }
    }
    dirs
}

fn scan_dir(dir: &Path) -> Option<GoogleClient> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "ts" | "js" | "mjs" | "cjs"))
        })
        .take(MAX_SCAN)
        .find_map(|p| read_small(&p).and_then(|t| extract(&t)))
}

// ---------------------------------------------------------------------------------------------------------------
// Reading the client out of source text

/// The client of a source file: the values assigned to `client_id` / `client_secret` names (any case, `_` or
/// camel), each a string literal that may be plain or base64 (omp wraps it in `decode(...)`).
fn extract(text: &str) -> Option<GoogleClient> {
    let id = assigned(text, &["client_id", "clientid"]).find(|v| looks_like_id(v))?;
    let secret = assigned(text, &["client_secret", "clientsecret"]).find(|v| looks_like_secret(v))?;
    Some(GoogleClient::new(id, secret))
}

/// Every string value assigned (`=` or `:`) to one of `names`, decoded when it is base64.
fn assigned<'a>(text: &'a str, names: &'a [&'a str]) -> impl Iterator<Item = String> + 'a {
    let lower = text.to_ascii_lowercase();
    let mut at = Vec::new();
    for name in names {
        at.extend(lower.match_indices(name).map(|(i, _)| i + name.len()));
    }
    at.sort_unstable();
    at.into_iter().filter_map(move |end| {
        let rest = text.get(end..)?;
        let window: String = rest.chars().take(200).take_while(|c| !matches!(c, ',' | ';')).collect();
        let after = window.trim_start_matches(['"', '\'', '`', ' ', '\t']);
        if !after.starts_with(['=', ':']) {
            return None;
        }
        first_literal(&window).map(|lit| decode_if_base64(&lit))
    })
}

/// The first quoted string of `s`.
fn first_literal(s: &str) -> Option<String> {
    let start = s.find(['"', '\'', '`'])?;
    let quote = s[start..].chars().next()?;
    let body = &s[start + 1..];
    Some(body[..body.find(quote)?].to_owned())
}

/// `lit` decoded when it is standard base64 of printable text, else `lit`.
fn decode_if_base64(lit: &str) -> String {
    let plain = lit.len() >= 16
        && lit.len().is_multiple_of(4)
        && lit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    if plain
        && let Ok(bytes) = STANDARD.decode(lit)
        && let Ok(text) = String::from_utf8(bytes)
        && text.chars().all(|c| c.is_ascii_graphic())
    {
        return text;
    }
    lit.to_owned()
}

/// `<digits>-<alphanumerics>.apps.googleusercontent.com`.
fn looks_like_id(v: &str) -> bool {
    let Some(head) = v.strip_suffix(".apps.googleusercontent.com") else {
        return false;
    };
    let Some((digits, rest)) = head.split_once('-') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn looks_like_secret(v: &str) -> bool {
    (8..=200).contains(&v.len()) && v.chars().all(|c| c.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const FIXTURE_ID: &str = "999999-fakefakefake.apps.googleusercontent.com";
    const FIXTURE_SECRET: &str = "FAKE-CLIENT-SECRET-0001";
    const OMP_TS: &str = include_str!("../../tests/fixtures/antigravity_client/google-antigravity.ts");
    const PLAIN_TS: &str = include_str!("../../tests/fixtures/antigravity_client/plain.ts");
    const GEMINI_CLI_JS: &str = include_str!("../../tests/fixtures/antigravity_client/gemini-cli-oauth2.js");
    const IDE_MAIN_JS: &str = include_str!("../../tests/fixtures/antigravity_client/antigravity-ide-main.js");
    const IDE_ID: &str = "999999-fakefakefake.apps.googleusercontent.com";
    const IDE_SECRET: &str = "GOCSPX-fakefakefake0001";
    const IDE_ALT_ID: &str = "777777-fakealtfake.apps.googleusercontent.com";
    const IDE_ALT_SECRET: &str = "GOCSPX-fakealtfake0002";
    const CREDS_ID: &str = "888888-fakefakefake.apps.googleusercontent.com";
    const CREDS_SECRET: &str = "FAKE-CLIENT-SECRET-0003";
    const ACCESS: &str = "FAKE-ACCESS-0001";
    const REFRESH: &str = "FAKE-REFRESH-0001";
    /// 2100-01-01, so a fixture login is not expired.
    const FAR_FUTURE_MS: i64 = 4_102_444_800_000;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        move |k| map.get(k).cloned()
    }

    fn paths(home: &Path) -> Paths {
        Paths {
            home: Some(home.to_path_buf()),
            ..Paths::default()
        }
    }

    fn put(file: &Path, text: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn omp_file(home: &Path) -> PathBuf {
        home.join(".bun/install/global/node_modules/@oh-my-pi/pi-ai/src/registry/oauth/google-antigravity.ts")
    }

    fn settings(home: &Path, text: &str) {
        put(&home.join(".config/spidair/user-settings.json"), text);
    }

    fn gemini_creds(home: &Path, text: &str) {
        put(&home.join(".gemini/oauth_creds.json"), text);
    }

    /// The credential file an installed Gemini CLI writes: a client, an access token and a refresh token.
    fn creds_with_client() -> String {
        format!(
            r#"{{"client_id": "{CREDS_ID}", "client_secret": "{CREDS_SECRET}",
               "access_token": "{ACCESS}", "refresh_token": "{REFRESH}", "expiry_date": {FAR_FUTURE_MS}}}"#
        )
    }

    const SETTINGS: &str =
        r#"{"antigravity": {"clientId": "FAKE-CLIENT-ID-0002", "clientSecret": "FAKE-SETTINGS-SECRET-0002"}}"#;

    #[test]
    fn the_environment_wins_over_settings_and_the_omp_package() {
        let home = tempfile::tempdir().unwrap();
        settings(home.path(), SETTINGS);
        put(&omp_file(home.path()), OMP_TS);
        let env = env_of(&[(ENV_ID, "FAKE-CLIENT-ID-0001"), (ENV_SECRET, "FAKE-CLIENT-SECRET-0001")]);
        let got = resolve_client(&env, &paths(home.path())).unwrap();
        assert_eq!(got, fake_client());
    }

    #[test]
    fn one_env_variable_alone_is_not_enough() {
        let home = tempfile::tempdir().unwrap();
        let env = env_of(&[(ENV_ID, "FAKE-CLIENT-ID-0001")]);
        assert!(resolve_client(&env, &paths(home.path())).is_err());
        settings(home.path(), SETTINGS);
        let got = resolve_client(&env, &paths(home.path())).unwrap();
        assert_eq!(
            got,
            GoogleClient::new("FAKE-CLIENT-ID-0002", "FAKE-SETTINGS-SECRET-0002")
        );
    }

    #[test]
    fn settings_win_over_the_omp_package() {
        let home = tempfile::tempdir().unwrap();
        settings(home.path(), SETTINGS);
        put(&omp_file(home.path()), OMP_TS);
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(got.id, "FAKE-CLIENT-ID-0002");
    }

    #[test]
    fn the_omp_package_is_read_in_omps_base64_syntax_and_in_plain_syntax() {
        let home = tempfile::tempdir().unwrap();
        put(&omp_file(home.path()), OMP_TS);
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!((got.id.as_str(), got.secret.0.as_str()), (FIXTURE_ID, FIXTURE_SECRET));
        let other = tempfile::tempdir().unwrap();
        put(
            &other
                .path()
                .join(".npm-global/lib/node_modules/@oh-my-pi/pi-ai/src/providers/google-gemini-cli.ts"),
            PLAIN_TS,
        );
        let got = resolve_client(&env_of(&[]), &paths(other.path())).unwrap();
        assert_eq!((got.id.as_str(), got.secret.0.as_str()), (FIXTURE_ID, FIXTURE_SECRET));
    }

    #[test]
    fn bun_install_and_a_pi_package_are_looked_in_too() {
        let bun = tempfile::tempdir().unwrap();
        put(
            &bun.path()
                .join("install/global/node_modules/@oh-my-pi/pi-ai/src/registry/oauth/google-oauth-shared.ts"),
            PLAIN_TS,
        );
        let env = env_of(&[("BUN_INSTALL", bun.path().to_str().unwrap())]);
        let nowhere = tempfile::tempdir().unwrap();
        assert!(resolve_client(&env, &paths(nowhere.path())).is_ok());

        let home = tempfile::tempdir().unwrap();
        put(
            &home
                .path()
                .join(".pi/agent/npm/node_modules/pi-antigravity/src/auth.ts"),
            PLAIN_TS,
        );
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(got.id, FIXTURE_ID);
    }

    #[test]
    fn windows_rules_look_under_appdata_npm_and_the_home_bun_dir() {
        let p = Paths {
            home: Some(PathBuf::from(r"C:\Users\me")),
            appdata: Some(PathBuf::from(r"C:\Users\me\AppData\Roaming")),
            windows: true,
            ..Paths::default()
        };
        let roots = node_roots(&env_of(&[("BUN_INSTALL", r"D:\bun")]), &p);
        let shown: Vec<String> = roots.iter().map(|r| r.to_string_lossy().into_owned()).collect();
        assert_eq!(shown[0], r"D:\bun\install\global\node_modules");
        assert!(
            shown.contains(&r"C:\Users\me\.bun\install\global\node_modules".to_owned()),
            "{shown:?}"
        );
        assert!(
            shown.contains(&r"C:\Users\me\AppData\Roaming\npm\node_modules".to_owned()),
            "{shown:?}"
        );
        assert!(shown.iter().all(|r| !r.starts_with("/usr")), "{shown:?}");
        let files = package_files(&p, &roots);
        let want =
            r"C:\Users\me\AppData\Roaming\npm\node_modules\@oh-my-pi\pi-ai\src\registry\oauth\google-antigravity.ts";
        assert!(files.iter().any(|f| f.to_string_lossy() == want), "{files:?}");
        assert_eq!(
            settings_path(&p).unwrap().to_string_lossy(),
            r"C:\Users\me\.config\spidair\user-settings.json"
        );
    }

    #[test]
    fn linux_rules_include_the_system_and_user_npm_dirs() {
        let p = Paths {
            home: Some(PathBuf::from("/home/me")),
            ..Paths::default()
        };
        let roots = node_roots(&env_of(&[]), &p);
        for want in [
            "/home/me/.bun/install/global/node_modules",
            "/usr/lib/node_modules",
            "/usr/local/lib/node_modules",
            "/home/me/.npm-global/lib/node_modules",
        ] {
            assert!(roots.iter().any(|r| r == Path::new(want)), "{want}");
        }
    }

    #[test]
    fn a_missing_client_lists_the_three_next_steps_and_the_places_looked_in() {
        let home = tempfile::tempdir().unwrap();
        let err = resolve_client(&env_of(&[]), &paths(home.path())).unwrap_err();
        let text = err.to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5, "an intro, three steps and the places: {text}");
        assert!(
            lines[0].starts_with("Google AI subscription sign-in needs the Antigravity OAuth client."),
            "{text}"
        );
        assert!(
            lines[1].contains("`gemini` once") && lines[1].contains("~/.gemini/oauth_creds.json"),
            "{text}"
        );
        assert!(lines[2].contains(ENV_ID) && lines[2].contains(ENV_SECRET), "{text}");
        assert!(
            lines[3].contains("\"antigravity\"") && lines[3].contains("user-settings.json"),
            "{text}"
        );
        assert!(
            lines[4].starts_with("(looked in: ") && lines[4].ends_with(')'),
            "{text}"
        );
        assert!(lines[4].starts_with("(looked in: the environment, "), "{text}");
        let spidair_paths = paths(home.path());
        for place in [
            [".config", "spidair", "user-settings.json"].as_slice(),
            &[".gemini", "oauth_creds.json"],
        ] {
            let place = spidair_paths.join(home.path(), place).display().to_string();
            assert!(lines[4].contains(&place), "{place} in {text}");
        }
        assert!(err.for_import().contains("refreshing it needs the client"));
    }

    #[test]
    fn the_gemini_creds_file_gives_the_client_and_a_login_to_import() {
        let home = tempfile::tempdir().unwrap();
        gemini_creds(home.path(), &creds_with_client());
        let found = discover(&env_of(&[]), &paths(home.path()));
        assert_eq!(
            found.client,
            Some(GoogleClient::new(CREDS_ID, CREDS_SECRET)),
            "the file's own client"
        );
        assert_eq!(found.client_from, Some(ClientSource::GeminiCreds));
        let login = found.login.expect("a login to import");
        assert_eq!((login.access.0.as_str(), login.refresh.0.as_str()), (ACCESS, REFRESH));
        assert_eq!(login.expires_ms, FAR_FUTURE_MS);
        assert_eq!(
            resolve_client(&env_of(&[]), &paths(home.path())).unwrap(),
            GoogleClient::new(CREDS_ID, CREDS_SECRET)
        );
    }

    #[test]
    fn a_creds_file_without_a_client_still_gives_the_login_and_no_client() {
        let home = tempfile::tempdir().unwrap();
        gemini_creds(
            home.path(),
            &format!(r#"{{"access_token": "{ACCESS}", "refresh_token": "{REFRESH}", "expiry_date": {FAR_FUTURE_MS}}}"#),
        );
        let found = discover(&env_of(&[]), &paths(home.path()));
        assert!(found.client.is_none() && found.client_from.is_none());
        assert!(found.login.is_some(), "the login needs no client to be imported");
        let err = resolve_client(&env_of(&[]), &paths(home.path())).unwrap_err();
        assert!(
            err.to_string().contains("Any one of these"),
            "the row still says what gives a client: {err}"
        );
        assert!(err.for_import().contains("works until it expires"), "{err}");
    }

    #[test]
    fn a_global_gemini_cli_install_gives_the_client_from_its_dist() {
        let home = tempfile::tempdir().unwrap();
        put(
            &home
                .path()
                .join(".npm-global/lib/node_modules/@google/gemini-cli/dist/src/code_assist/oauth2.js"),
            GEMINI_CLI_JS,
        );
        let found = discover(&env_of(&[]), &paths(home.path()));
        assert_eq!(found.client_from, Some(ClientSource::GeminiCli));
        let client = found.client.expect("the client from the CLI's dist");
        assert_eq!(
            (client.id.as_str(), client.secret.0.as_str()),
            (FIXTURE_ID, FIXTURE_SECRET)
        );
        assert!(found.login.is_none(), "a client alone is not a login");
    }

    #[test]
    fn the_environment_beats_the_settings_which_beat_the_gemini_cli() {
        let home = tempfile::tempdir().unwrap();
        put(
            &home
                .path()
                .join(".npm-global/lib/node_modules/@google/gemini-cli/dist/index.js"),
            GEMINI_CLI_JS,
        );
        let cli = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(cli.id, FIXTURE_ID, "the CLI install");
        settings(home.path(), SETTINGS);
        let with_settings = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(with_settings.id, "FAKE-CLIENT-ID-0002", "user-settings.json wins");
        let env = env_of(&[(ENV_ID, "FAKE-CLIENT-ID-0001"), (ENV_SECRET, "FAKE-CLIENT-SECRET-0001")]);
        assert_eq!(resolve_client(&env, &paths(home.path())).unwrap(), fake_client());
    }

    #[test]
    fn an_empty_antigravity_object_is_ignored_not_an_error() {
        let home = tempfile::tempdir().unwrap();
        settings(home.path(), r#"{"antigravity": {}}"#);
        let err = resolve_client(&env_of(&[]), &paths(home.path()))
            .expect_err("an empty object is no client, so the row lists the steps");
        assert!(err.to_string().contains("Any one of these"), "{err}");
        // The lookup carries on: the installed CLI's client is found behind it.
        put(
            &home
                .path()
                .join(".npm-global/lib/node_modules/@google/gemini-cli/dist/index.js"),
            GEMINI_CLI_JS,
        );
        assert_eq!(
            resolve_client(&env_of(&[]), &paths(home.path())).unwrap().id,
            FIXTURE_ID
        );
    }

    #[test]
    fn a_client_is_only_ever_taken_from_the_four_sources() {
        // A client-looking string anywhere else is not a source.
        let unrelated = tempfile::tempdir().unwrap();
        for file in ["notes.txt", ".config/other/keys.js", ".gemini/antigravity/oauth.js"] {
            put(&unrelated.path().join(file), PLAIN_TS);
        }
        let found = discover(&env_of(&[]), &paths(unrelated.path()));
        assert!(found.client.is_none(), "no source holds a client here: {found:?}");

        let env_home = tempfile::tempdir().unwrap();
        let env = env_of(&[(ENV_ID, FIXTURE_ID), (ENV_SECRET, FIXTURE_SECRET)]);
        assert_eq!(
            discover(&env, &paths(env_home.path())).client_from,
            Some(ClientSource::Environment)
        );

        let settings_home = tempfile::tempdir().unwrap();
        settings(settings_home.path(), SETTINGS);
        assert_eq!(
            discover(&env_of(&[]), &paths(settings_home.path())).client_from,
            Some(ClientSource::UserSettings)
        );

        let cli = tempfile::tempdir().unwrap();
        put(
            &cli.path()
                .join(".npm-global/lib/node_modules/@google/gemini-cli/dist/index.js"),
            GEMINI_CLI_JS,
        );
        assert_eq!(
            discover(&env_of(&[]), &paths(cli.path())).client_from,
            Some(ClientSource::GeminiCli)
        );

        let package = tempfile::tempdir().unwrap();
        put(&omp_file(package.path()), OMP_TS);
        assert_eq!(
            discover(&env_of(&[]), &paths(package.path())).client_from,
            Some(ClientSource::Package)
        );

        let creds = tempfile::tempdir().unwrap();
        gemini_creds(creds.path(), &creds_with_client());
        assert_eq!(
            discover(&env_of(&[]), &paths(creds.path())).client_from,
            Some(ClientSource::GeminiCreds)
        );
    }

    #[test]
    fn a_big_or_unrelated_file_gives_nothing() {
        let home = tempfile::tempdir().unwrap();
        let file = omp_file(home.path());
        put(&file, &format!("{}{}", OMP_TS, " ".repeat(1_100_000)));
        assert!(resolve_client(&env_of(&[]), &paths(home.path())).is_err());
        put(
            &file,
            "const CLIENT_ID = \"not-an-id\";\nconst CLIENT_SECRET = \"x\";\n",
        );
        assert!(resolve_client(&env_of(&[]), &paths(home.path())).is_err());
        assert_eq!(
            extract(
                "client_id: \"999999-fakefakefake.apps.googleusercontent.com\", client_secret: CLIENT_SECRET, code: \"abcdefghijkl\""
            ),
            None
        );
    }

    /// The main.js of a fake installed Antigravity IDE under `home`.
    fn ide_main(home: &Path) -> PathBuf {
        let file = home.join(".local/opt/Antigravity IDE/resources/app/out/main.js");
        put(&file, IDE_MAIN_JS);
        file
    }

    #[test]
    fn the_antigravity_ide_gives_the_first_pair_of_its_oauth_module() {
        let home = tempfile::tempdir().unwrap();
        ide_main(home.path());
        let found = discover(&env_of(&[]), &paths(home.path()));
        assert_eq!(found.client_from, Some(ClientSource::AntigravityIde));
        let client = found.client.clone().expect("the IDE's client");
        assert_eq!(
            (client.id.as_str(), client.secret.0.as_str()),
            (IDE_ID, IDE_SECRET),
            "the first pair, not the alternate"
        );
        assert_ne!(client.id, IDE_ALT_ID);
        assert!(!format!("{found:?}").contains(IDE_ID), "Debug shows no value");
    }

    #[test]
    fn a_bundle_without_the_oauth_module_gives_no_client() {
        let home = tempfile::tempdir().unwrap();
        put(
            &home.path().join(".local/opt/Antigravity/resources/app/out/main.js"),
            PLAIN_TS,
        );
        let found = discover(&env_of(&[]), &paths(home.path()));
        assert!(found.client.is_none() && found.client_from.is_none(), "{found:?}");
        assert!(resolve_client(&env_of(&[]), &paths(home.path())).is_err());
    }

    #[test]
    fn the_missing_notice_lists_the_antigravity_ide_install_root() {
        let home = tempfile::tempdir().unwrap();
        let main = paths(home.path()).join(
            home.path(),
            &[".local", "opt", "Antigravity IDE", "resources", "app", "out", "main.js"],
        );
        let err = resolve_client(&env_of(&[]), &paths(home.path())).unwrap_err();
        assert!(err.to_string().contains(&main.display().to_string()), "{err}");
        assert!(err.to_string().contains("Any one of these"), "{err}");
    }

    #[test]
    fn the_antigravity_ide_comes_after_user_settings_and_before_the_gemini_cli() {
        let home = tempfile::tempdir().unwrap();
        ide_main(home.path());
        put(
            &home
                .path()
                .join(".npm-global/lib/node_modules/@google/gemini-cli/dist/index.js"),
            GEMINI_CLI_JS,
        );
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(got.id, IDE_ID, "the IDE before the CLI install");
        settings(home.path(), SETTINGS);
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        assert_eq!(got.id, "FAKE-CLIENT-ID-0002", "user-settings.json before the IDE");
        let env = env_of(&[(ENV_ID, "FAKE-CLIENT-ID-0001"), (ENV_SECRET, "FAKE-CLIENT-SECRET-0001")]);
        assert_eq!(resolve_client(&env, &paths(home.path())).unwrap(), fake_client());
    }

    #[test]
    fn the_antigravity_ide_install_roots_per_platform() {
        let linux = Paths {
            home: Some(PathBuf::from("/home/me")),
            ..Paths::default()
        };
        let files: Vec<String> = antigravity_ide_files(&linux)
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            files,
            [
                "/home/me/.local/opt/Antigravity IDE/resources/app/out/main.js",
                "/home/me/.local/opt/Antigravity/resources/app/out/main.js",
                "/opt/Antigravity/resources/app/out/main.js",
                "/opt/antigravity/resources/app/out/main.js",
                "/usr/share/antigravity/resources/app/out/main.js",
                "/Applications/Antigravity.app/Contents/Resources/app/out/main.js",
            ]
        );
        let windows = Paths {
            home: Some(PathBuf::from(r"C:\Users\me")),
            localappdata: Some(PathBuf::from(r"C:\Users\me\AppData\Local")),
            windows: true,
            ..Paths::default()
        };
        let files: Vec<String> = antigravity_ide_files(&windows)
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            files,
            [r"C:\Users\me\AppData\Local\Programs\Antigravity\resources\app\out\main.js"]
        );
    }

    #[test]
    fn the_first_pair_needs_a_gocspx_secret_before_the_second_id() {
        let bundle =
            format!(r#"{IDE_MODULE},X="{IDE_ID}",Y="https://example.invalid/x",Z="{IDE_ALT_ID}",W="{IDE_ALT_SECRET}""#);
        assert_eq!(ide_client(&bundle), None);
    }

    #[test]
    fn debug_and_errors_never_show_the_values() {
        let home = tempfile::tempdir().unwrap();
        put(&omp_file(home.path()), OMP_TS);
        let got = resolve_client(&env_of(&[]), &paths(home.path())).unwrap();
        let shown = format!("{got:?} {:?}", ClientLookup::fixed(got.clone()));
        for v in [FIXTURE_ID, FIXTURE_SECRET, "fakefake", "FAKE-CLIENT"] {
            assert!(!shown.contains(v), "{shown}");
        }
        let gone = tempfile::tempdir().unwrap();
        let err = resolve_client(&env_of(&[]), &paths(gone.path())).unwrap_err();
        let shown = format!("{err} {err:?} {}", err.for_import());
        assert!(
            !shown.contains(FIXTURE_ID) && !shown.contains(FIXTURE_SECRET),
            "{shown}"
        );
        let creds = tempfile::tempdir().unwrap();
        gemini_creds(creds.path(), &creds_with_client());
        let found = discover(&env_of(&[]), &paths(creds.path()));
        let shown = format!("{found:?} {:?}", found.login.clone());
        for value in [ACCESS, REFRESH, CREDS_ID, CREDS_SECRET] {
            assert!(!shown.contains(value), "{shown}");
        }
    }
}
