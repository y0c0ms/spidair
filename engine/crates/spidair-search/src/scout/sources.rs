//! The live sources of `reuse_scout`: crates.io, npm, `PyPI`, GitHub REST (unauthenticated, with its limits), docs.rs,
//! and the facts of a candidate (keywords, categories, README paragraph, docs.rs items, reverse dependents). The port
//! of Node `sources/registries.ts`, `sources/github.ts`, `sources/facts.ts` and `sources/docs-rs.ts`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT};
use serde_json::Value;
use spidair_types::CancelToken;

use super::cache::{CACHE_TTL_MS, cache_get, cache_key, cache_put};
use super::facts::{MAX_README, docs_url, first_paragraph, parse_docs_items};
use super::types::{Candidate, PartSpec, Source};

/// The default base URLs. Tests point them at loopback mock servers.
#[derive(Debug, Clone)]
pub struct Bases {
    /// crates.io (`https://crates.io`).
    pub crates: String,
    /// registry.npmjs.org (`https://registry.npmjs.org`).
    pub npm: String,
    /// pypi.org (`https://pypi.org`).
    pub pypi: String,
    /// api.github.com (`https://api.github.com`).
    pub github: String,
    /// raw.githubusercontent.com (`https://raw.githubusercontent.com`).
    pub raw: String,
    /// docs.rs (`https://docs.rs`).
    pub docs_rs: String,
}

impl Default for Bases {
    fn default() -> Self {
        Self {
            crates: "https://crates.io".into(),
            npm: "https://registry.npmjs.org".into(),
            pypi: "https://pypi.org".into(),
            github: "https://api.github.com".into(),
            raw: "https://raw.githubusercontent.com".into(),
            docs_rs: "https://docs.rs".into(),
        }
    }
}

impl Bases {
    fn loopback(&self) -> bool {
        [&self.crates, &self.npm, &self.pypi, &self.github, &self.docs_rs]
            .iter()
            .all(|base| {
                reqwest::Url::parse(base)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_owned))
                    .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1"))
            })
    }
}

const CRATES_INTERVAL: Duration = Duration::from_secs(1);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// The most bytes read from one response body; a larger answer is refused for that source, the others go on.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const SCOUT_USER_AGENT: &str = "spidair-reuse-scout/0.2 (+https://github.com/y0c0ms/spidair)";
const CRATES_AGENT: &str = "reuse-scout/0.2 (+https://github.com/y0c0ms/spidair)";

/// The HTTP sources and their caches.
pub(crate) struct Sources {
    pub(crate) client: Result<reqwest::Client, String>,
    pub(crate) bases: Bases,
    github_token: Option<String>,
    pub(crate) agent_dir: PathBuf,
    /// Throttle state for crates.io (one request per second, as crates.io asks).
    crates_gate: Mutex<Option<Instant>>,
}

impl Sources {
    pub(crate) fn new(bases: Bases, agent_dir: PathBuf) -> Self {
        let client = spidair_http::build_client(|builder| {
            builder
                .user_agent(SCOUT_USER_AGENT)
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::limited(5))
        })
        .map_err(|e| e.to_string());
        let github_token = std::env::var("GH_TOKEN")
            .or_else(|_| std::env::var("GITHUB_TOKEN"))
            .ok()
            .filter(|t| !t.trim().is_empty());
        Self {
            client,
            bases,
            github_token,
            agent_dir,
            crates_gate: Mutex::new(None),
        }
    }

    fn client(&self) -> Result<&reqwest::Client, String> {
        self.client.as_ref().map_err(Clone::clone)
    }

    /// One HTTP GET, as `(status, body)`; a transport failure or cancel is `Err`.
    pub(crate) async fn get(
        &self,
        url: &str,
        accept: Option<&str>,
        crates: bool,
        cancel: &CancelToken,
    ) -> Result<(u16, String), String> {
        if crates && !self.bases.loopback() {
            let gate = {
                let mut last = self
                    .crates_gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let now = Instant::now();
                let wait = last
                    .map(|t| t + CRATES_INTERVAL)
                    .and_then(|at| at.checked_duration_since(now));
                *last = Some(now + wait.unwrap_or_default());
                wait
            };
            if let Some(wait) = gate {
                tokio::time::sleep(wait).await;
            }
        }
        let client = self.client()?;
        let mut request = client.get(url).header(USER_AGENT, SCOUT_USER_AGENT);
        if let Some(accept) = accept {
            request = request.header(ACCEPT, accept);
        }
        if crates {
            request = request.header(USER_AGENT, CRATES_AGENT);
        }
        if url.starts_with(&self.bases.github)
            && let Some(token) = &self.github_token
            && let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}"))
        {
            request = request.header(AUTHORIZATION, value);
        }
        let mut response = tokio::select! {
            () = cancel.cancelled() => return Err("cancelled".to_owned()),
            result = request.send() => result.map_err(|e| e.to_string())?,
        };
        let status = response.status().as_u16();
        let mut body: Vec<u8> = Vec::new();
        loop {
            let chunk = tokio::select! {
                () = cancel.cancelled() => return Err("cancelled".to_owned()),
                result = response.chunk() => result.map_err(|e| e.to_string())?,
            };
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("answer too large".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }

    pub(crate) async fn get_json(&self, url: &str, crates: bool, cancel: &CancelToken) -> Result<(u16, Value), String> {
        let (status, text) = self.get(url, Some("application/json"), crates, cancel).await?;
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, value))
    }

    // ---------- registries ----------

    pub(crate) async fn search_crates(&self, query: &str, cancel: &CancelToken) -> Result<Vec<Candidate>, String> {
        let url = with_query(
            &self.bases.crates,
            "/api/v1/crates",
            &[("q", query), ("per_page", "5"), ("sort", "relevance")],
        );
        let (status, body) = self.get_json(&url, true, cancel).await?;
        if !(200..300).contains(&status) {
            return Err(format!("crates search failed ({status})"));
        }
        let mut out = Vec::new();
        for k in body.get("crates").and_then(Value::as_array).into_iter().flatten() {
            let Some(name) = str_of(k.get("name")) else { continue };
            out.push(Candidate {
                source: Source::Crates,
                url: format!("https://crates.io/crates/{name}"),
                description: str_of(k.get("description")),
                downloads: num_of(k.get("downloads")),
                last_release: str_of(k.get("updated_at")),
                repo: github_repo(str_of(k.get("repository")).as_deref()),
                name,
                verified: false,
                ..Candidate::default()
            });
        }
        Ok(out)
    }

    pub(crate) async fn search_npm(&self, query: &str, cancel: &CancelToken) -> Result<Vec<Candidate>, String> {
        let url = with_query(&self.bases.npm, "/-/v1/search", &[("text", query), ("size", "5")]);
        let (status, body) = self.get_json(&url, false, cancel).await?;
        if !(200..300).contains(&status) {
            return Err(format!("npm search failed ({status})"));
        }
        let mut out = Vec::new();
        for item in body.get("objects").and_then(Value::as_array).into_iter().flatten() {
            let Some(p) = item.get("package") else { continue };
            let Some(name) = str_of(p.get("name")) else { continue };
            let repo_value = p.get("links").and_then(|l| l.get("repository"));
            let repo = str_of(repo_value).and_then(|s| github_repo(Some(&s)));
            out.push(Candidate {
                source: Source::Npm,
                url: format!("https://www.npmjs.com/package/{name}"),
                description: str_of(p.get("description")),
                last_release: str_of(p.get("date")),
                repo,
                name,
                verified: false,
                ..Candidate::default()
            });
        }
        Ok(out)
    }

    /// Live lookup of one registry candidate. Never throws: 404 is "does not exist", another failure "lookup failed".
    pub(crate) async fn verify_registry(&self, c: &Candidate, cancel: &CancelToken) -> Candidate {
        let result = match c.source {
            Source::Crates => self.verify_crates(c, cancel).await,
            Source::Npm => self.verify_npm(c, cancel).await,
            Source::Pypi => self.verify_pypi(c, cancel).await,
            other => Err(format!("lookup failed (unsupported source {})", other.as_str())),
        };
        match result {
            Ok(c) => c,
            Err(reason) => Candidate {
                verified: false,
                drop_reason: Some(reason),
                ..c.clone()
            },
        }
    }

    fn failure(c: &Candidate, status: u16, refused: bool) -> Candidate {
        let reason = if status == 404 {
            "does not exist".to_owned()
        } else if refused && status == 403 {
            "lookup failed (403; GitHub API rate limit or refusal)".to_owned()
        } else {
            format!("lookup failed ({status})")
        };
        Candidate {
            verified: false,
            drop_reason: Some(reason),
            ..c.clone()
        }
    }

    async fn verify_crates(&self, c: &Candidate, cancel: &CancelToken) -> Result<Candidate, String> {
        let name = encode_segment(&c.name);
        let url = format!("{}/api/v1/crates/{name}", self.bases.crates.trim_end_matches('/'));
        let (status, body) = self.get_json(&url, true, cancel).await?;
        if !(200..300).contains(&status) {
            return Ok(Self::failure(c, status, false));
        }
        let Some(krate) = body.get("crate") else {
            return Ok(Self::failure(c, status, false));
        };
        let versions = body
            .get("versions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let newest_version = str_of(krate.get("newest_version"));
        let newest = versions
            .iter()
            .find(|v| str_of(v.get("num")) == newest_version)
            .or_else(|| versions.first());
        Ok(Candidate {
            verified: true,
            description: str_of(krate.get("description")),
            license: newest.and_then(|v| str_of(v.get("license"))),
            last_release: newest.and_then(|v| str_of(v.get("created_at"))),
            downloads: num_of(krate.get("downloads")),
            repo: github_repo(str_of(krate.get("repository")).as_deref()),
            ..c.clone()
        })
    }

    async fn verify_npm(&self, c: &Candidate, cancel: &CancelToken) -> Result<Candidate, String> {
        let url = format!("{}/{}", self.bases.npm.trim_end_matches('/'), encode_segment(&c.name));
        let (status, doc) = self.get_json(&url, false, cancel).await?;
        if !(200..300).contains(&status) {
            return Ok(Self::failure(c, status, false));
        }
        let latest = doc.get("dist-tags").and_then(|t| str_of(t.get("latest")));
        let versions = doc.get("versions");
        let latest_license = latest
            .as_deref()
            .and_then(|l| versions.and_then(|v| v.get(l)).and_then(|v| str_of(v.get("license"))));
        let last_release = latest
            .as_deref()
            .and_then(|l| doc.get("time").and_then(|t| str_of(t.get(l))));
        let repo = doc
            .get("repository")
            .and_then(|r| str_of(r.get("url")).or_else(|| str_of(Some(r))));
        Ok(Candidate {
            verified: true,
            description: str_of(doc.get("description")),
            license: latest_license.or_else(|| str_of(doc.get("license"))),
            last_release,
            repo: repo.as_deref().and_then(|r| github_repo(Some(r))),
            ..c.clone()
        })
    }

    async fn verify_pypi(&self, c: &Candidate, cancel: &CancelToken) -> Result<Candidate, String> {
        let url = format!(
            "{}/pypi/{}/json",
            self.bases.pypi.trim_end_matches('/'),
            encode_segment(&c.name)
        );
        let (status, body) = self.get_json(&url, false, cancel).await?;
        if !(200..300).contains(&status) {
            return Ok(Self::failure(c, status, false));
        }
        let info = body.get("info").cloned().unwrap_or(Value::Null);
        let project_urls = info.get("project_urls").cloned().unwrap_or(Value::Null);
        let link_url = str_of(project_urls.get("Homepage")).or_else(|| str_of(project_urls.get("Source")));
        let repo = github_repo(str_of(project_urls.get("Source")).as_deref())
            .or_else(|| github_repo(str_of(project_urls.get("Homepage")).as_deref()))
            .or_else(|| github_repo(str_of(info.get("home_page")).as_deref()));
        Ok(Candidate {
            verified: true,
            description: str_of(info.get("summary")),
            license: pypi_license(&info),
            last_release: pypi_latest_upload(body.get("releases")),
            url: link_url.unwrap_or_else(|| c.url.clone()),
            repo,
            ..c.clone()
        })
    }

    pub(crate) async fn lookup_pypi(&self, name: &str, cancel: &CancelToken) -> Candidate {
        let c = Candidate {
            source: Source::Pypi,
            name: name.to_owned(),
            url: format!("https://pypi.org/project/{name}/"),
            ..Candidate::default()
        };
        self.verify_registry(&c, cancel).await
    }

    /// Search and verify for a stack: rust -> crates.io, node -> npm, anything else -> []. Verification is sequential.
    pub(crate) async fn registry_candidates(
        &self,
        stack: &str,
        query: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<Candidate>, String> {
        let found = match stack {
            "rust" => self.search_crates(query, cancel).await?,
            "node" => self.search_npm(query, cancel).await?,
            _ => return Ok(Vec::new()),
        };
        let mut out: Vec<Candidate> = Vec::new();
        for c in dedupe_by_name(found) {
            out.push(self.verify_registry(&c, cancel).await);
        }
        Ok(dedupe_by_name(out))
    }

    // ---------- GitHub ----------

    pub(crate) async fn search_github(&self, query: &str, cancel: &CancelToken) -> Result<Vec<Candidate>, String> {
        let url = with_query(
            &self.bases.github,
            "/search/repositories",
            &[("q", query), ("per_page", "8")],
        );
        let (status, body) = self.get_json(&url, false, cancel).await?;
        if !(200..300).contains(&status) {
            return Err(format!("GitHub search failed ({status})"));
        }
        let mut out = Vec::new();
        for r in body.get("items").and_then(Value::as_array).into_iter().flatten() {
            let Some(full_name) = str_of(r.get("full_name")) else {
                continue;
            };
            out.push(Candidate {
                source: Source::Github,
                name: full_name.clone(),
                url: str_of(r.get("html_url")).unwrap_or_else(|| format!("https://github.com/{full_name}")),
                repo: Some(full_name),
                description: str_of(r.get("description")),
                stars: num_of(r.get("stargazers_count")),
                last_release: str_of(r.get("pushed_at")),
                archived: flag_of(r.get("archived")),
                fork: flag_of(r.get("fork")),
                license: spdx_of(r.get("license")),
                verified: false,
                ..Candidate::default()
            });
        }
        Ok(out)
    }

    /// Verify a repository live with `GET /repos/<slug>` (exists, archived, last commit/push, licence, stars).
    pub(crate) async fn verify_github(&self, reference: &str, cancel: &CancelToken) -> Candidate {
        let Some(slug) = parse_repo_ref(reference) else {
            return Candidate {
                source: Source::Github,
                name: reference.to_owned(),
                url: reference.to_owned(),
                verified: false,
                drop_reason: Some("not a repository".into()),
                ..Candidate::default()
            };
        };
        let url = format!("{}/repos/{slug}", self.bases.github.trim_end_matches('/'));
        let repo_url = format!("https://github.com/{slug}");
        match self.get_json(&url, false, cancel).await {
            Ok((status, r)) if (200..300).contains(&status) => Candidate {
                source: Source::Github,
                name: str_of(r.get("full_name")).unwrap_or_else(|| slug.clone()),
                url: str_of(r.get("html_url")).unwrap_or_else(|| repo_url.clone()),
                repo: Some(str_of(r.get("full_name")).unwrap_or(slug)),
                description: str_of(r.get("description")),
                stars: num_of(r.get("stargazers_count")),
                last_release: str_of(r.get("pushed_at")),
                archived: flag_of(r.get("archived")),
                fork: flag_of(r.get("fork")),
                license: spdx_of(r.get("license")),
                verified: true,
                ..Candidate::default()
            },
            Ok((status, _)) => {
                let reason = if status == 404 {
                    "does not exist".to_owned()
                } else if status == 403 || status == 429 {
                    format!("lookup failed ({status}; GitHub API rate limit or refusal)")
                } else {
                    format!("lookup failed ({status})")
                };
                Candidate {
                    source: Source::Github,
                    name: slug.clone(),
                    url: repo_url,
                    verified: false,
                    drop_reason: Some(reason),
                    ..Candidate::default()
                }
            }
            Err(_) => Candidate {
                source: Source::Github,
                name: slug.clone(),
                url: repo_url,
                verified: false,
                drop_reason: Some("lookup failed".into()),
                ..Candidate::default()
            },
        }
    }

    /// Last commit date of a repository (the commits endpoint), or `None` on any failure.
    pub(crate) async fn last_commit(&self, slug: &str, cancel: &CancelToken) -> Option<String> {
        let url = with_query(
            &self.bases.github,
            &format!("/repos/{slug}/commits"),
            &[("per_page", "1")],
        );
        let (status, body) = self.get_json(&url, false, cancel).await.ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        body.as_array()?
            .first()
            .and_then(|c| c.pointer("/commit/committer/date"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// A README via the raw media type; `Ok(None)` when the repo has no README (404), `Err` on another failure.
    pub(crate) async fn github_readme(&self, slug: &str, cancel: &CancelToken) -> Result<Option<String>, ()> {
        if !is_slug(slug) {
            return Err(());
        }
        let url = format!("{}/repos/{slug}/readme", self.bases.github.trim_end_matches('/'));
        match self.get(&url, Some("application/vnd.github.raw"), false, cancel).await {
            Ok((status, text)) if (200..300).contains(&status) => {
                let paragraph = first_paragraph(&text, MAX_README);
                Ok((!paragraph.is_empty()).then_some(paragraph))
            }
            Ok((404, _)) => Ok(None),
            _ => Err(()),
        }
    }

    // ---------- docs.rs ----------

    pub(crate) async fn docs_items(&self, name: &str, cancel: &CancelToken) -> Result<Option<Vec<String>>, ()> {
        let url = docs_url(&self.bases.docs_rs, name);
        match self.get(&url, Some("text/html"), false, cancel).await {
            Ok((status, html)) if (200..300).contains(&status) => Ok(Some(parse_docs_items(&html))),
            Ok((404, _)) => Ok(None),
            _ => Err(()),
        }
    }
}

fn str_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn num_of(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}

fn flag_of(v: Option<&Value>) -> Option<bool> {
    v.and_then(Value::as_bool)
}

fn strings_of(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

pub(crate) fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `base` + `path` with query parameters appended (percent-encoded).
pub(crate) fn with_query(base: &str, path: &str, params: &[(&str, &str)]) -> String {
    let joined = format!(
        "{}{}",
        base.trim_end_matches('/'),
        if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        }
    );
    let Ok(mut url) = reqwest::Url::parse(&joined) else {
        return joined;
    };
    {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in params {
            pairs.append_pair(k, v);
        }
    }
    url.to_string()
}

/// owner/repo for a GitHub URL (git+https, .git suffix, ssh forms accepted); `None` otherwise.
pub(crate) fn github_repo(url: Option<&str>) -> Option<String> {
    let url = url?.trim();
    let lower = url.to_ascii_lowercase();
    let at = lower.find("github.com")?;
    let rest = &url[at + "github.com".len()..];
    let rest = rest.trim_start_matches(['/', ':']);
    let rest = rest.split(['#', '?']).next().unwrap_or("");
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// The repository slug for owner/repo or a github.com URL; `None` otherwise.
pub(crate) fn parse_repo_ref(reference: &str) -> Option<String> {
    let trimmed = reference.trim();
    let path = if trimmed.to_ascii_lowercase().starts_with("http")
        || trimmed.to_ascii_lowercase().starts_with("www.github.com")
    {
        let at = trimmed.to_ascii_lowercase().find("github.com")?;
        let rest = &trimmed[at + "github.com".len()..];
        rest.trim_start_matches('/').split(['?', '#']).next()?.to_owned()
    } else {
        trimmed.to_owned()
    };
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() != 2 {
        return None;
    }
    let owner = parts[0];
    let repo = parts[1].trim_end_matches(".git");
    let owner_ok = (1..=39).contains(&owner.len())
        && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--");
    let repo_ok = (1..=100).contains(&repo.len())
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && repo != "."
        && repo != "..";
    (owner_ok && repo_ok).then(|| format!("{owner}/{repo}"))
}

pub(crate) fn is_slug(slug: &str) -> bool {
    parse_repo_ref(slug).is_some()
}

/// The dedupe key of a candidate: its repo, else source:name (Node `dedupeKey`).
pub(crate) fn dedupe_key(c: &Candidate) -> String {
    match &c.repo {
        Some(repo) => repo.to_ascii_lowercase(),
        None => format!("{}:{}", c.source.as_str(), c.name.to_ascii_lowercase()),
    }
}

fn dedupe_by_name(list: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = std::collections::HashSet::new();
    list.into_iter()
        .filter(|c| seen.insert(c.name.to_ascii_lowercase()))
        .collect()
}

/// SPDX id of a GitHub license object (`spdx_id` or `spdxId`, else the common key mapping).
pub(crate) fn spdx_of(license: Option<&Value>) -> Option<String> {
    let license = license?;
    if license.is_null() {
        return None;
    }
    let id = str_of(license.get("spdx_id")).or_else(|| str_of(license.get("spdxId")));
    if let Some(id) = id
        && id != "NOASSERTION"
    {
        return Some(id);
    }
    let key = str_of(license.get("key"))?.to_ascii_lowercase();
    let mapped = match key.as_str() {
        "mit" => "MIT",
        "apache-2.0" => "Apache-2.0",
        "gpl-2.0" => "GPL-2.0-only",
        "gpl-3.0" => "GPL-3.0-only",
        "lgpl-2.1" => "LGPL-2.1-only",
        "lgpl-3.0" => "LGPL-3.0-only",
        "agpl-3.0" => "AGPL-3.0-only",
        "bsd-2-clause" => "BSD-2-Clause",
        "bsd-3-clause" => "BSD-3-Clause",
        "mpl-2.0" => "MPL-2.0",
        "isc" => "ISC",
        "unlicense" => "Unlicense",
        "cc0-1.0" => "CC0-1.0",
        _ => return None,
    };
    Some(mapped.to_owned())
}

fn pypi_license(info: &Value) -> Option<String> {
    if let Some(field) = str_of(info.get("license"))
        && field.len() <= 64
        && !field.contains('\n')
    {
        return Some(field);
    }
    for classifier in strings_of(info.get("classifiers")) {
        let mapped = match classifier.as_str() {
            "License :: OSI Approved :: MIT License" => Some("MIT"),
            "License :: OSI Approved :: Apache Software License" => Some("Apache-2.0"),
            "License :: OSI Approved :: Mozilla Public License 2.0 (MPL 2.0)" => Some("MPL-2.0"),
            _ => None,
        };
        if let Some(mapped) = mapped {
            return Some(mapped.to_owned());
        }
    }
    None
}

fn pypi_latest_upload(releases: Option<&Value>) -> Option<String> {
    let mut latest: Option<String> = None;
    for files in releases?.as_object()?.values() {
        for f in files.as_array().into_iter().flatten() {
            let time =
                str_of(f.get("upload_time_iso_8601")).or_else(|| str_of(f.get("upload_time")).map(|t| format!("{t}Z")));
            if let Some(time) = time
                && latest.as_ref().is_none_or(|l| time > *l)
            {
                latest = Some(time);
            }
        }
    }
    latest
}

/// The Node pipeline's split of one part's names for cache keys: named names appended to role.
pub(crate) fn cache_key_part(part: &PartSpec, named: &[String]) -> PartSpec {
    if named.is_empty() {
        return part.clone();
    }
    PartSpec {
        name: part.name.clone(),
        role: format!("{} [named: {}]", part.role, named.join(", ")),
        candidates: None,
    }
}

/// The cached reply of one part, when there is one.
pub(crate) fn reply_cache_get(agent_dir: &std::path::Path, key: &str, now_ms: i64) -> Option<super::types::PartResult> {
    cache_get::<super::types::PartResult>(key, agent_dir, now_ms, CACHE_TTL_MS)
}

/// Store a reply.
pub(crate) fn reply_cache_put(agent_dir: &std::path::Path, key: &str, value: &super::types::PartResult, now_ms: i64) {
    cache_put(key, value, agent_dir, now_ms);
}

/// The cache key of one part.
pub(crate) fn reply_cache_key(stack: &str, part: &PartSpec, allow: &[String]) -> String {
    cache_key(stack, part, allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_helpers_build_queries_and_segments() {
        let url = with_query(
            "https://api.github.com",
            "/search/repositories",
            &[("q", "a b"), ("per_page", "8")],
        );
        assert_eq!(url, "https://api.github.com/search/repositories?q=a+b&per_page=8");
        assert_eq!(encode_segment("a/b@c"), "a%2Fb%40c");
        assert_eq!(github_repo(Some("git+https://github.com/o/r.git")), Some("o/r".into()));
        assert_eq!(github_repo(Some("https://gitlab.com/o/r")), None);
        assert_eq!(parse_repo_ref("https://github.com/o/r/"), Some("o/r".into()));
        assert_eq!(parse_repo_ref("o/r"), Some("o/r".into()));
        assert_eq!(parse_repo_ref("bad/ref/x"), None);
    }
}
