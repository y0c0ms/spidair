//! Where the releases come from: `update.baseUrl`, `update.repo` and `update.token` in `settings.json`, overridden by
//! `SPIDAIR_UPDATE_URL`, `SPIDAIR_UPDATE_REPO` and `SPIDAIR_UPDATE_TOKEN`. The default is the public GitHub releases of
//! `y0c0ms/spidair`; a Forgejo server (`update.baseUrl` of its host) is read through its own releases API.

use std::fmt;

/// The public GitHub host: the default release source. Its listing is read from the GitHub API
/// (`GITHUB_API_URL`) and its downloads from this host.
pub const DEFAULT_BASE_URL: &str = "https://github.com";

/// The GitHub REST API host, which lists the releases of a `github.com` source.
const GITHUB_API_URL: &str = "https://api.github.com";

/// The repository whose releases are installed by default.
pub const DEFAULT_REPO: &str = "y0c0ms/spidair";

/// Points at another base URL (a mirror, a test server, a Forgejo server).
pub const URL_VAR: &str = "SPIDAIR_UPDATE_URL";

/// Points at another repository (`owner/name`) on the same source.
pub const REPO_VAR: &str = "SPIDAIR_UPDATE_REPO";

/// The token sent with the release API and download requests (needed outside the LAN).
pub const TOKEN_VAR: &str = "SPIDAIR_UPDATE_TOKEN";

/// How many releases one listing asks for; the newest stable one is always in it.
const LIST_LIMIT: u32 = 50;

/// The release source: a base URL, the repository and an optional token.
///
/// The token is a secret: it never shows in `Debug` or in an error, and it is only ever put in an `Authorization`
/// header, never in a URL.
#[derive(Clone)]
pub struct UpdateConfig {
    base_url: String,
    repo: String,
    token: Option<String>,
}

impl UpdateConfig {
    /// A source from its parts; `base_url` without a trailing slash, `repo` as `owner/name`.
    pub fn new(base_url: impl Into<String>, repo: impl Into<String>, token: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            repo: repo.into(),
            token: token.filter(|token| !token.trim().is_empty()),
        }
    }

    /// The public GitHub releases of [`DEFAULT_REPO`], no token.
    pub fn github() -> Self {
        Self::new(DEFAULT_BASE_URL, DEFAULT_REPO, None)
    }

    /// The `update` block of `settings.json` on top of [`UpdateConfig::github`]: `baseUrl`, `repo` and `token` when
    /// they are strings. A malformed block keeps the defaults.
    pub fn from_settings(update: &serde_json::Value) -> Self {
        let field = |key: &str| update.get(key).and_then(serde_json::Value::as_str);
        let mut config = Self::github();
        if let Some(url) = field("baseUrl").filter(|url| usable_url(url)) {
            url.trim_end_matches('/').clone_into(&mut config.base_url);
        }
        if let Some(repo) = field("repo").filter(|repo| usable_repo(repo)) {
            repo.trim().clone_into(&mut config.repo);
        }
        config.token = field("token")
            .map(str::to_owned)
            .filter(|token| !token.trim().is_empty());
        config
    }

    /// [`UpdateConfig::from_settings`] with the process environment on top: `SPIDAIR_UPDATE_URL`,
    /// `SPIDAIR_UPDATE_REPO`, then `SPIDAIR_UPDATE_TOKEN`.
    pub fn from_process(update: &serde_json::Value) -> Self {
        let mut config = Self::from_settings(update);
        if let Some(url) = std::env::var(URL_VAR).ok().filter(|url| usable_url(url)) {
            url.trim_end_matches('/').clone_into(&mut config.base_url);
        }
        if let Some(repo) = std::env::var(REPO_VAR).ok().filter(|repo| usable_repo(repo)) {
            repo.trim().clone_into(&mut config.repo);
        }
        if let Some(token) = std::env::var(TOKEN_VAR).ok().filter(|token| !token.trim().is_empty()) {
            config.token = Some(token);
        }
        config
    }

    /// The base URL, without a trailing slash.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// `owner/name`.
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// The token, if one is configured.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Where to download an asset the API named by URL.
    ///
    /// Forgejo answers `browser_download_url` with its configured `ROOT_URL` as the host (`https://forge.example.test`
    /// even when the API was asked over the LAN), so the path is what counts: it is fetched from the configured base
    /// URL, which is the network the caller chose. GitHub's downloads live under the same path on `github.com`.
    pub fn download_url(&self, url: &str) -> String {
        let path = match reqwest::Url::parse(url) {
            Ok(parsed) => {
                let mut path = parsed.path().to_owned();
                if let Some(query) = parsed.query() {
                    path.push('?');
                    path.push_str(query);
                }
                path
            }
            Err(_) => url.to_owned(),
        };
        if path.starts_with('/') {
            format!("{}{path}", self.base_url)
        } else {
            format!("{}/{path}", self.base_url)
        }
    }

    /// The release listing URL (`GET`), newest first: the GitHub API for `github.com`, else the Forgejo API of the
    /// base URL.
    pub fn releases_url(&self) -> String {
        if self.base_url == DEFAULT_BASE_URL {
            return format!("{GITHUB_API_URL}/repos/{}/releases?per_page={LIST_LIMIT}", self.repo);
        }
        format!(
            "{}/api/v1/repos/{}/releases?limit={LIST_LIMIT}",
            self.base_url, self.repo
        )
    }

    /// The URL of `engine/tools/install.sh` at the `v<version>` tag of the configured repository, for a user who has to
    /// run the installer by hand (the public copy of the script, not a path on the machine that built this binary).
    /// GitHub's page is `blob/`; a Forgejo server's is `src/tag/`.
    pub fn install_script_url(&self, version: &semver::Version) -> String {
        const SCRIPT: &str = "engine/tools/install.sh";
        if self.base_url == DEFAULT_BASE_URL {
            return format!("{}/{}/blob/v{version}/{SCRIPT}", self.base_url, self.repo);
        }
        format!("{}/{}/src/tag/v{version}/{SCRIPT}", self.base_url, self.repo)
    }
}

/// What makes a configured URL usable: an http(s) URL, so a typo cannot point the updater at a local file.
fn usable_url(url: &str) -> bool {
    let url = url.trim();
    (url.starts_with("http://") || url.starts_with("https://")) && url.len() > "https://".len()
}

/// What makes a configured repository usable: `owner/name`, two non-empty parts.
fn usable_repo(repo: &str) -> bool {
    repo.trim()
        .split_once('/')
        .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
}

impl fmt::Debug for UpdateConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateConfig")
            .field("base_url", &self.base_url)
            .field("repo", &self.repo)
            .field("token", &if self.token.is_some() { "set" } else { "unset" })
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_public_github_releases_are_the_default() {
        let config = UpdateConfig::from_settings(&json!({}));
        assert_eq!(config.base_url(), "https://github.com");
        assert_eq!(config.repo(), "y0c0ms/spidair");
        assert_eq!(config.token(), None);
        assert_eq!(
            config.releases_url(),
            "https://api.github.com/repos/y0c0ms/spidair/releases?per_page=50"
        );
    }

    #[test]
    fn a_forgejo_source_is_read_through_its_own_api() {
        let config =
            UpdateConfig::from_settings(&json!({"baseUrl": "http://forge.example.test:3000", "repo": "me/spidair"}));
        assert_eq!(config.repo(), "me/spidair");
        assert_eq!(
            config.releases_url(),
            "http://forge.example.test:3000/api/v1/repos/me/spidair/releases?limit=50"
        );
    }

    #[test]
    fn a_repo_must_be_owner_and_name() {
        assert!(usable_repo("o/r"));
        assert!(!usable_repo("o"));
        assert!(!usable_repo("o/r/x"));
        assert!(!usable_repo("/r"));
        assert_eq!(
            UpdateConfig::from_settings(&json!({"repo": "nope"})).repo(),
            DEFAULT_REPO
        );
    }

    #[test]
    fn the_settings_block_names_the_url_and_the_token() {
        let config = UpdateConfig::from_settings(
            &json!({
                "update": { "baseUrl": "https://forge.example.test/", "token": "abc" }
            })
            .get("update")
            .cloned()
            .unwrap_or_default(),
        );
        assert_eq!(config.base_url(), "https://forge.example.test");
        assert_eq!(config.token(), Some("abc"));
    }

    #[test]
    fn a_malformed_block_keeps_the_defaults() {
        let config = UpdateConfig::from_settings(&json!({"baseUrl": "file:///etc/passwd", "token": ""}));
        assert_eq!(config.base_url(), DEFAULT_BASE_URL);
        assert_eq!(config.token(), None);
    }

    #[test]
    fn a_url_needs_a_host_after_the_scheme() {
        assert!(usable_url("http://h:1"));
        assert!(usable_url(" https://forge.example.test "));
        // Exactly the scheme is not a URL: it would make every request a malformed one.
        assert!(!usable_url("https://"));
        assert!(!usable_url("file:///etc/passwd"));
    }

    #[test]
    fn the_token_never_shows_in_debug() {
        let config = UpdateConfig::new("https://x", "o/r", Some("hunter2".to_owned()));
        let text = format!("{config:?}");
        assert!(text.contains("token: \"set\""), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn a_download_is_taken_from_the_configured_base_url() {
        let config = UpdateConfig::new("http://192.0.2.10:30080", "y0c0ms/spidair", None);
        // Forgejo names its ROOT_URL host, not the host the API was asked on.
        assert_eq!(
            config.download_url("https://forge.example.test/y0c0ms/spidair/releases/download/v0.1.1/SHA384SUMS"),
            "http://192.0.2.10:30080/y0c0ms/spidair/releases/download/v0.1.1/SHA384SUMS"
        );
        assert_eq!(
            config.download_url("/releases/download/v0.1.1/SHA384SUMS"),
            "http://192.0.2.10:30080/releases/download/v0.1.1/SHA384SUMS"
        );
        assert_eq!(config.download_url("a/b?x=1"), "http://192.0.2.10:30080/a/b?x=1");
        let github = UpdateConfig::github();
        assert_eq!(
            github.download_url("https://github.com/y0c0ms/spidair/releases/download/v0.2.4/SHA384SUMS"),
            "https://github.com/y0c0ms/spidair/releases/download/v0.2.4/SHA384SUMS"
        );
    }

    #[test]
    fn the_install_script_is_named_by_its_url_at_the_version_tag() {
        let version = semver::Version::new(0, 2, 11);
        assert_eq!(
            UpdateConfig::github().install_script_url(&version),
            "https://github.com/y0c0ms/spidair/blob/v0.2.11/engine/tools/install.sh"
        );
        let forgejo = UpdateConfig::new("http://192.0.2.10:30080", "y0c0ms/spidair", None);
        assert_eq!(
            forgejo.install_script_url(&version),
            "http://192.0.2.10:30080/y0c0ms/spidair/src/tag/v0.2.11/engine/tools/install.sh"
        );
    }

    #[test]
    fn a_trailing_slash_does_not_double() {
        let config = UpdateConfig::new("http://h:1/", "o/r", None);
        assert_eq!(config.releases_url(), "http://h:1/api/v1/repos/o/r/releases?limit=50");
    }

    /// The environment belongs to the whole process, so each case is this test again in a process of its own.
    #[test]
    fn a_token_in_the_environment_replaces_the_saved_one_and_a_blank_one_does_not() {
        const EXPECTED: &str = "SPIDAIR_TEST_EXPECTED_TOKEN";
        if let Ok(expected) = std::env::var(EXPECTED) {
            let config = UpdateConfig::from_process(&json!({"token": "saved"}));
            assert_eq!(config.token(), Some(expected.as_str()));
            return;
        }
        for (set, expected) in [("fresh", "fresh"), (" ", "saved")] {
            let name = "config::tests::a_token_in_the_environment_replaces_the_saved_one_and_a_blank_one_does_not";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(TOKEN_VAR, set)
                .env(EXPECTED, expected)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{set:?}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
}
