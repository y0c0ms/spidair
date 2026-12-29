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
            if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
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
                url: format!("https://crates.io/crates/{name}"),
                description: str_of(k.get("description")),
                downloads: num_of(k.get("downloads")),
                last_release: str_of(k.get("updated_at")),
                repo: github_repo(str_of(k.get("repository")).as_deref()),
                name,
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

    fn failure(c: &Candidate, status: u16) -> Candidate {
        let reason = if status == 404 {
            "does not exist".to_owned()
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
            return Ok(Self::failure(c, status));
        }
        let Some(krate) = body.get("crate") else {
            return Ok(Self::failure(c, status));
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
            return Ok(Self::failure(c, status));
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
            return Ok(Self::failure(c, status));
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
                    drop_reason: Some(reason),
                    ..Candidate::default()
                }
            }
            Err(_) => Candidate {
                source: Source::Github,
                name: slug.clone(),
                url: repo_url,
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
            if let Some(time) = time {
                latest = Some(match latest {
                    Some(old) => old.max(time),
                    None => time,
                });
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

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "one table test covers the URL, repository and cache-key helper edges"
    )]
    fn url_repo_and_key_helpers_exact() {
        assert_eq!(with_query("https://x/", "/p", &[]), "https://x/p?");
        assert_eq!(
            with_query("https://x", "p", &[("q", "a b"), ("n", "1")]),
            "https://x/p?q=a+b&n=1"
        );
        assert_eq!(with_query("not a url", "/p", &[]), "not a url/p");
        assert_eq!(encode_segment("a/b@c ~_.-"), "a%2Fb%40c%20~_.-");
        assert_eq!(encode_segment("é"), "%C3%A9");
        for (u, want) in [
            (Some("git+https://github.com/o/r.git"), Some("o/r")),
            (Some("https://www.github.com/o/r?x=1#y"), Some("o/r")),
            (Some("git@github.com:o/r.git"), Some("o/r")),
            (Some("https://gitlab.com/o/r"), None),
            (None, None),
        ] {
            assert_eq!(github_repo(u), want.map(str::to_owned), "{u:?}");
        }
        for (r, want) in [
            ("https://github.com/o/r/", Some("o/r")),
            ("www.github.com/o/r?x#y", Some("o/r")),
            ("http://github.com/o/r.git", Some("o/r")),
            ("o/r", Some("o/r")),
            (" o/r ", Some("o/r")),
            ("o/r/x", None),
            ("o", None),
            ("-o/r", None),
            ("o-/r", None),
            ("o--o/r", None),
            ("o/.", None),
            ("o/r.", Some("o/r.")),
            ("o/..", None),
            ("o/r s", None),
        ] {
            assert_eq!(parse_repo_ref(r), want.map(str::to_owned), "{r:?}");
        }
        let max_o = "a".repeat(39);
        assert_eq!(parse_repo_ref(&format!("{max_o}/r")), Some(format!("{max_o}/r")));
        assert_eq!(parse_repo_ref(&format!("{}/r", "a".repeat(40))), None);
        let max_r = "a".repeat(100);
        assert_eq!(parse_repo_ref(&format!("o/{max_r}")), Some(format!("o/{max_r}")));
        assert_eq!(parse_repo_ref(&format!("o/{}", "a".repeat(101))), None);
        assert!(is_slug("o/r"));
        assert!(is_slug("https://github.com/o/r"));
        assert!(!is_slug("not a slug"));
        let c = Candidate {
            source: Source::Crates,
            name: "Serde".into(),
            repo: Some("Rust-Lang/Serde".into()),
            ..Default::default()
        };
        assert_eq!(dedupe_key(&c), "rust-lang/serde");
        let c = Candidate {
            source: Source::Npm,
            name: "Serde".into(),
            ..Default::default()
        };
        assert_eq!(dedupe_key(&c), "npm:serde");
        let part = PartSpec {
            name: "p".into(),
            role: "r".into(),
            candidates: None,
        };
        assert_eq!(cache_key_part(&part, &[]).role, "r");
        assert_eq!(cache_key_part(&part, &["a".into(), "b".into()]).role, "r [named: a, b]");
        assert_eq!(
            reply_cache_key("rust", &part, &["MIT".into()]),
            cache_key("rust", &part, &["MIT".into()])
        );
        assert_eq!(flag_of(Some(&Value::Bool(true))), Some(true));
        assert_eq!(flag_of(Some(&Value::Bool(false))), Some(false));
        assert_eq!(flag_of(Some(&Value::Null)), None);
        assert_eq!(strings_of(Some(&serde_json::json!(["a", 1, "b"]))), ["a", "b"]);
    }

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "the SPDX and PyPI license mappings are checked in one table test"
    )]
    fn spdx_and_pypi_license_tables_exact() {
        let j = |v: Value| spdx_of(Some(&v));
        assert_eq!(spdx_of(None), None);
        assert_eq!(j(Value::Null), None);
        assert_eq!(j(serde_json::json!({"spdx_id": "MIT"})), Some("MIT".into()));
        assert_eq!(
            j(serde_json::json!({"spdxId": "Apache-2.0"})),
            Some("Apache-2.0".into())
        );
        assert_eq!(
            j(serde_json::json!({"spdx_id": "NOASSERTION", "key": "mit"})),
            Some("MIT".into())
        );
        assert_eq!(j(serde_json::json!({"key": "MIT"})), Some("MIT".into()));
        for (key, want) in [
            ("apache-2.0", "Apache-2.0"),
            ("gpl-2.0", "GPL-2.0-only"),
            ("gpl-3.0", "GPL-3.0-only"),
            ("lgpl-2.1", "LGPL-2.1-only"),
            ("lgpl-3.0", "LGPL-3.0-only"),
            ("agpl-3.0", "AGPL-3.0-only"),
            ("bsd-2-clause", "BSD-2-Clause"),
            ("bsd-3-clause", "BSD-3-Clause"),
            ("mpl-2.0", "MPL-2.0"),
            ("isc", "ISC"),
            ("unlicense", "Unlicense"),
            ("cc0-1.0", "CC0-1.0"),
        ] {
            assert_eq!(j(serde_json::json!({"key": key})), Some(want.into()), "{key}");
        }
        assert_eq!(j(serde_json::json!({"key": "other"})), None);
        assert_eq!(j(serde_json::json!({"key": ""})), None);
        let p = |info: Value| pypi_license(&info);
        assert_eq!(p(serde_json::json!({"license": "MIT"})), Some("MIT".into()));
        assert_eq!(p(serde_json::json!({"license": "a\nb"})), None);
        assert_eq!(p(serde_json::json!({"license": "x".repeat(65)})), None);
        assert_eq!(
            p(serde_json::json!({"classifiers": ["License :: OSI Approved :: MIT License"]})),
            Some("MIT".into())
        );
        assert_eq!(
            p(serde_json::json!({"classifiers": ["x", "License :: OSI Approved :: Apache Software License"]})),
            Some("Apache-2.0".into())
        );
        assert_eq!(
            p(serde_json::json!({"classifiers": ["License :: OSI Approved :: Mozilla Public License 2.0 (MPL 2.0)"]})),
            Some("MPL-2.0".into())
        );
        assert_eq!(p(serde_json::json!({"classifiers": ["x"]})), None);
        let releases = serde_json::json!({
            "1.0": [{"upload_time_iso_8601": "2024-01-02T00:00:00Z"}, {"upload_time": "2024-01-01T00:00:00"}],
            "0.9": [{"upload_time_iso_8601": "2023-01-01T00:00:00Z"}]
        });
        assert_eq!(pypi_latest_upload(Some(&releases)), Some("2024-01-02T00:00:00Z".into()));
        assert_eq!(pypi_latest_upload(None), None);
        assert_eq!(pypi_latest_upload(Some(&serde_json::json!({}))), None);
    }

    fn test_bases(server: &wiremock::MockServer) -> Bases {
        let uri = server.uri();
        Bases {
            crates: uri.clone(),
            npm: uri.clone(),
            pypi: uri.clone(),
            github: uri.clone(),
            raw: uri,
            docs_rs: server.uri(),
        }
    }

    async fn mount_json(server: &wiremock::MockServer, path: &str, body: Value) {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path_match(path))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn mount_status(server: &wiremock::MockServer, path: &str, status: u16) {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path_match(path))
            .respond_with(ResponseTemplate::new(status).set_body_json(serde_json::json!({"message":"no"})))
            .mount(server)
            .await;
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one async test covers the adapter fields and failure statuses"
    )]
    async fn crates_and_npm_search_and_verify_fill_every_field() {
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        let cancel = CancelToken::new();
        mount_json(
            &server,
            "/api/v1/crates",
            serde_json::json!({"crates": [
                {"name": "serde", "description": "serde desc", "downloads": 123,
                 "updated_at": "2026-01-01T00:00:00Z", "repository": "https://github.com/serde-rs/serde"},
                {"name": "serde", "description": "duplicate"}
            ]}),
        )
        .await;
        let found = sources.search_crates("serde json", &cancel).await.unwrap();
        assert_eq!(found.len(), 2);
        let c = &found[0];
        assert_eq!(c.source, Source::Crates);
        assert_eq!(c.name, "serde");
        assert_eq!(c.url, "https://crates.io/crates/serde");
        assert_eq!(c.description.as_deref(), Some("serde desc"));
        assert_eq!(c.downloads, Some(123));
        assert_eq!(c.last_release.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(c.repo.as_deref(), Some("serde-rs/serde"));
        assert!(!c.verified);
        let reg = sources.registry_candidates("rust", "serde", &cancel).await.unwrap();
        assert_eq!(
            reg.len(),
            1,
            "the crate verify mock is absent, so the candidate is dropped"
        );
        assert!(!reg[0].verified);
        assert_eq!(
            sources.registry_candidates("other", "serde", &cancel).await.unwrap(),
            vec![]
        );

        mount_json(
            &server,
            "/api/v1/crates/serde",
            serde_json::json!({
                "crate": {"name": "serde", "description": "serde desc", "downloads": 456,
                          "newest_version": "1.2.3", "repository": "https://github.com/serde-rs/serde"},
                "versions": [
                    {"num": "1.2.0", "license": "MIT", "created_at": "2025-01-01T00:00:00Z"},
                    {"num": "1.2.3", "license": "Apache-2.0", "created_at": "2026-01-02T00:00:00Z"}
                ]
            }),
        )
        .await;
        let input = Candidate {
            name: "serde".into(),
            url: "u".into(),
            ..Candidate::default()
        };
        let v = sources.verify_registry(&input, &cancel).await;
        assert!(v.verified);
        assert_eq!(v.source, Source::Crates);
        assert_eq!(v.name, "serde");
        assert_eq!(v.url, "u");
        assert_eq!(v.description.as_deref(), Some("serde desc"));
        assert_eq!(v.downloads, Some(456));
        assert_eq!(v.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(v.last_release.as_deref(), Some("2026-01-02T00:00:00Z"));
        assert_eq!(v.repo.as_deref(), Some("serde-rs/serde"));
        assert_eq!(v.drop_reason, None);
        let reg = sources.registry_candidates("rust", "serde", &cancel).await.unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].name, "serde");

        mount_status(&server, "/api/v1/crates/missing", 404).await;
        mount_status(&server, "/api/v1/crates/refused", 403).await;
        mount_status(&server, "/api/v1/crates/bad", 500).await;
        for (name, want) in [
            ("missing", "does not exist"),
            ("refused", "lookup failed (403)"),
            ("bad", "lookup failed (500)"),
        ] {
            let input = Candidate {
                name: name.into(),
                url: "u".into(),
                verified: true,
                ..Candidate::default()
            };
            let v = sources.verify_registry(&input, &cancel).await;
            assert_eq!(v.drop_reason.as_deref(), Some(want), "{name}");
            assert!(!v.verified);
            assert_eq!(v.source, Source::Crates);
            assert_eq!(v.name, name);
            assert_eq!(v.url, "u");
        }

        mount_json(
            &server,
            "/-/v1/search",
            serde_json::json!({"objects": [
                {"package": {"name": "left-pad", "description": "npm desc", "date": "2026-01-03T00:00:00Z",
                             "links": {"repository": "https://github.com/o/left-pad"}}},
                {"package": {"name": "left-pad", "description": "dup"}}
            ]}),
        )
        .await;
        let found = sources.search_npm("left pad", &cancel).await.unwrap();
        assert_eq!(found.len(), 2);
        let c = &found[0];
        assert_eq!(c.source, Source::Npm);
        assert_eq!(c.name, "left-pad");
        assert_eq!(c.url, "https://www.npmjs.com/package/left-pad");
        assert_eq!(c.description.as_deref(), Some("npm desc"));
        assert_eq!(c.last_release.as_deref(), Some("2026-01-03T00:00:00Z"));
        assert_eq!(c.repo.as_deref(), Some("o/left-pad"));
        assert!(!c.verified);
        assert_eq!(
            sources.registry_candidates("other", "left pad", &cancel).await.unwrap(),
            vec![]
        );

        mount_json(
            &server,
            "/left-pad",
            serde_json::json!({
                "description": "npm desc",
                "dist-tags": {"latest": "1.0.0"},
                "versions": {"1.0.0": {"license": "MIT"}},
                "time": {"1.0.0": "2026-01-03T00:00:00Z"},
                "repository": {"url": "git+https://github.com/o/left-pad.git"}
            }),
        )
        .await;
        let input = Candidate {
            source: Source::Npm,
            name: "left-pad".into(),
            url: "u".into(),
            ..Candidate::default()
        };
        let v = sources.verify_registry(&input, &cancel).await;
        assert!(v.verified);
        assert_eq!(v.source, Source::Npm);
        assert_eq!(v.name, "left-pad");
        assert_eq!(v.url, "u");
        assert_eq!(v.description.as_deref(), Some("npm desc"));
        assert_eq!(v.license.as_deref(), Some("MIT"));
        assert_eq!(v.last_release.as_deref(), Some("2026-01-03T00:00:00Z"));
        assert_eq!(v.repo.as_deref(), Some("o/left-pad"));
        assert_eq!(v.drop_reason, None);
        let reg = sources.registry_candidates("node", "left pad", &cancel).await.unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg[0].name, "left-pad");

        mount_status(&server, "/missing-npm", 404).await;
        mount_status(&server, "/bad-npm", 500).await;
        for (name, want) in [("missing-npm", "does not exist"), ("bad-npm", "lookup failed (500)")] {
            let input = Candidate {
                source: Source::Npm,
                name: name.into(),
                url: "u".into(),
                ..Candidate::default()
            };
            let v = sources.verify_registry(&input, &cancel).await;
            assert_eq!(v.drop_reason.as_deref(), Some(want), "{name}");
            assert!(!v.verified);
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one async test covers the adapter fields and failure statuses"
    )]
    async fn pypi_and_github_search_and_verify_fill_every_field() {
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        let cancel = CancelToken::new();
        mount_json(&server, "/pypi/requests/json", serde_json::json!({
            "info": {"summary": "http for humans", "license": "Apache-2.0",
                     "project_urls": {"Homepage": "https://python-requests.org", "Source": "https://github.com/psf/requests"},
                     "classifiers": ["License :: OSI Approved :: MIT License"]},
            "releases": {"2.0": [{"upload_time_iso_8601": "2026-01-04T00:00:00Z"}]}
        })).await;
        let v = sources.lookup_pypi("requests", &cancel).await;
        assert!(v.verified);
        assert_eq!(v.source, Source::Pypi);
        assert_eq!(v.name, "requests");
        assert_eq!(v.url, "https://python-requests.org");
        assert_eq!(v.description.as_deref(), Some("http for humans"));
        assert_eq!(v.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(v.last_release.as_deref(), Some("2026-01-04T00:00:00Z"));
        assert_eq!(v.repo.as_deref(), Some("psf/requests"));
        assert_eq!(v.drop_reason, None);
        mount_json(
            &server,
            "/pypi/only-home/json",
            serde_json::json!({
                "info": {"summary": "s", "home_page": "https://github.com/o/only-home",
                         "classifiers": ["License :: OSI Approved :: MIT License"]},
                "releases": {}
            }),
        )
        .await;
        let v = sources.lookup_pypi("only-home", &cancel).await;
        assert_eq!(v.license.as_deref(), Some("MIT"));
        assert_eq!(v.repo.as_deref(), Some("o/only-home"));
        assert_eq!(v.url, "https://pypi.org/project/only-home/");
        assert_eq!(v.last_release, None);
        mount_status(&server, "/pypi/missing/json", 404).await;
        let v = sources.lookup_pypi("missing", &cancel).await;
        assert_eq!(v.drop_reason.as_deref(), Some("does not exist"));
        assert_eq!(v.source, Source::Pypi);
        assert_eq!(v.name, "missing");
        assert_eq!(v.url, "https://pypi.org/project/missing/");
        assert!(!v.verified);

        mount_json(
            &server,
            "/search/repositories",
            serde_json::json!({"items": [
                {"full_name": "o/repo", "html_url": "https://github.com/o/repo", "description": "repo desc",
                 "stargazers_count": 77, "pushed_at": "2026-01-05T00:00:00Z", "archived": true, "fork": false,
                 "license": {"spdx_id": "MIT"}}
            ]}),
        )
        .await;
        let found = sources.search_github("repo", &cancel).await.unwrap();
        assert_eq!(found.len(), 1);
        let c = &found[0];
        assert_eq!(c.source, Source::Github);
        assert_eq!(c.name, "o/repo");
        assert_eq!(c.url, "https://github.com/o/repo");
        assert_eq!(c.description.as_deref(), Some("repo desc"));
        assert_eq!(c.stars, Some(77));
        assert_eq!(c.last_release.as_deref(), Some("2026-01-05T00:00:00Z"));
        assert_eq!(c.archived, Some(true));
        assert_eq!(c.fork, Some(false));
        assert_eq!(c.license.as_deref(), Some("MIT"));
        assert_eq!(c.repo.as_deref(), Some("o/repo"));
        assert!(!c.verified);

        mount_json(
            &server,
            "/repos/o/live",
            serde_json::json!({
                "full_name": "o/live", "html_url": "https://github.com/o/live", "description": "live desc",
                "stargazers_count": 88, "pushed_at": "2026-01-06T00:00:00Z", "archived": false, "fork": true,
                "license": {"spdx_id": "Apache-2.0"}
            }),
        )
        .await;
        let v = sources.verify_github("o/live", &cancel).await;
        assert!(v.verified);
        assert_eq!(v.source, Source::Github);
        assert_eq!(v.name, "o/live");
        assert_eq!(v.url, "https://github.com/o/live");
        assert_eq!(v.description.as_deref(), Some("live desc"));
        assert_eq!(v.stars, Some(88));
        assert_eq!(v.last_release.as_deref(), Some("2026-01-06T00:00:00Z"));
        assert_eq!(v.archived, Some(false));
        assert_eq!(v.fork, Some(true));
        assert_eq!(v.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(v.repo.as_deref(), Some("o/live"));
        assert_eq!(v.drop_reason, None);
        // Minimum repo object: fallbacks to slug/repo_url and defaults.
        mount_json(&server, "/repos/o/min", serde_json::json!({})).await;
        let v = sources.verify_github("o/min", &cancel).await;
        assert!(v.verified);
        assert_eq!(v.source, Source::Github);
        assert_eq!(v.name, "o/min");
        assert_eq!(v.url, "https://github.com/o/min");
        assert_eq!(v.repo.as_deref(), Some("o/min"));
        assert_eq!(v.stars, None);
        assert_eq!(v.description, None);
        for (reference, slug, want) in [("not-a-repo", "not-a-repo", "not a repository")] {
            let v = sources.verify_github(reference, &cancel).await;
            assert_eq!(v.drop_reason.as_deref(), Some(want));
            assert_eq!(v.name, slug);
            assert_eq!(v.url, reference);
            assert_eq!(v.source, Source::Github);
            assert!(!v.verified);
        }
        mount_status(&server, "/repos/o/missing", 404).await;
        mount_status(&server, "/repos/o/rate", 403).await;
        mount_status(&server, "/repos/o/limit", 429).await;
        mount_status(&server, "/repos/o/bad", 500).await;
        for (slug, want) in [
            ("o/missing", "does not exist"),
            ("o/rate", "lookup failed (403; GitHub API rate limit or refusal)"),
            ("o/limit", "lookup failed (429; GitHub API rate limit or refusal)"),
            ("o/bad", "lookup failed (500)"),
        ] {
            let v = sources.verify_github(slug, &cancel).await;
            assert_eq!(v.drop_reason.as_deref(), Some(want), "{slug}");
            assert!(!v.verified);
            assert_eq!(v.source, Source::Github);
            assert_eq!(v.name, slug);
            assert_eq!(v.url, format!("https://github.com/{slug}"));
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one async test covers the adapter fields and failure statuses"
    )]
    async fn search_failures_readme_docs_and_commits_statuses() {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, ResponseTemplate};
        let cancel = CancelToken::new();
        // search failures propagate the exact status text.
        for (func, path, expected) in [
            ("crates", "/api/v1/crates", "crates search failed (503)"),
            ("npm", "/-/v1/search", "npm search failed (503)"),
            ("github", "/search/repositories", "GitHub search failed (503)"),
        ] {
            let server = wiremock::MockServer::start().await;
            mount_status(&server, path, 503).await;
            let dir = tempfile::tempdir().unwrap();
            let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
            let err = match func {
                "crates" => sources.search_crates("q", &cancel).await.unwrap_err(),
                "npm" => sources.search_npm("q", &cancel).await.unwrap_err(),
                _ => sources.search_github("q", &cancel).await.unwrap_err(),
            };
            assert_eq!(err, expected, "{func}");
        }
        // README: 200 raw text, 404 missing, 500 failure, invalid slug.
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        for (path, status, body) in [
            ("/repos/o/readme/readme", 200, "Readme text"),
            ("/repos/o/missing/readme", 404, "no"),
        ] {
            Mock::given(method("GET"))
                .and(path_match(path))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount(&server)
                .await;
        }
        mount_status(&server, "/repos/o/bad/readme", 500).await;
        assert_eq!(
            sources.github_readme("o/readme", &cancel).await,
            Ok(Some("Readme text".into()))
        );
        assert_eq!(sources.github_readme("o/missing", &cancel).await, Ok(None));
        assert_eq!(sources.github_readme("o/bad", &cancel).await, Err(()));
        assert_eq!(sources.github_readme("bad slug", &cancel).await, Err(()));
        // last_commit: date on 200, None on non-2xx/empty/malformed.
        mount_json(
            &server,
            "/repos/o/c/commits",
            serde_json::json!([
                {"commit": {"committer": {"date": "2026-02-03T04:05:06Z"}}}
            ]),
        )
        .await;
        mount_status(&server, "/repos/o/none/commits", 500).await;
        mount_json(&server, "/repos/o/empty/commits", serde_json::json!([])).await;
        mount_json(&server, "/repos/o/badshape/commits", serde_json::json!({"not":"array"})).await;
        assert_eq!(
            sources.last_commit("o/c", &cancel).await.as_deref(),
            Some("2026-02-03T04:05:06Z")
        );
        assert_eq!(sources.last_commit("o/none", &cancel).await, None);
        assert_eq!(sources.last_commit("o/empty", &cancel).await, None);
        assert_eq!(sources.last_commit("o/badshape", &cancel).await, None);
        // docs.rs all.html: 200 items, 404 None, 500 Err.
        Mock::given(method("GET"))
            .and(path_match("/pdf-extract/latest/pdf_extract/all.html"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"<a href="struct.Reader.html">R</a>"#))
            .mount(&server)
            .await;
        mount_status(&server, "/missing/latest/missing/all.html", 404).await;
        mount_status(&server, "/bad/latest/bad/all.html", 500).await;
        assert_eq!(
            sources.docs_items("pdf-extract", &cancel).await,
            Ok(Some(vec!["Reader".into()]))
        );
        assert_eq!(sources.docs_items("missing", &cancel).await, Ok(None));
        assert_eq!(sources.docs_items("bad", &cancel).await, Err(()));
        // verify_registry rejects a source it does not verify.
        let input = Candidate {
            source: Source::Github,
            name: "x/y".into(),
            url: "u".into(),
            ..Candidate::default()
        };
        let v = sources.verify_registry(&input, &cancel).await;
        assert_eq!(
            v.drop_reason.as_deref(),
            Some("lookup failed (unsupported source github)")
        );
        assert!(!v.verified);
    }

    #[test]
    fn bases_loopback_checks_every_base_and_ignores_raw() {
        let mut bases = Bases {
            crates: "http://127.0.0.1:1".into(),
            npm: "http://localhost:1".into(),
            pypi: "http://127.0.0.1:1".into(),
            github: "http://127.0.0.1:1".into(),
            raw: "https://raw.githubusercontent.com".into(),
            docs_rs: "http://127.0.0.1:1".into(),
        };
        assert!(bases.loopback());
        for field in ["crates", "npm", "pypi", "github", "docs_rs"] {
            let mut one = bases.clone();
            match field {
                "crates" => one.crates = "https://crates.io".into(),
                "npm" => one.npm = "https://registry.npmjs.org".into(),
                "pypi" => one.pypi = "https://pypi.org".into(),
                "github" => one.github = "https://api.github.com".into(),
                _ => one.docs_rs = "https://docs.rs".into(),
            }
            assert!(!one.loopback(), "{field}");
        }
        bases.crates = "not a url".into();
        assert!(!bases.loopback());
        assert_eq!(MAX_RESPONSE_BYTES, 8 * 1024 * 1024);
        assert_eq!(CRATES_INTERVAL, Duration::from_secs(1));
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(20));
    }

    #[tokio::test]
    async fn client_error_and_loopback_crates_do_not_touch_the_throttle() {
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        mount_json(&server, "/api/v1/crates", serde_json::json!({})).await;
        let bases = test_bases(&server);
        let sources = Sources::new(bases.clone(), dir.path().to_path_buf());
        assert!(sources.crates_gate.lock().unwrap().is_none());
        let cancel = CancelToken::new();
        let url = format!("{}/api/v1/crates", server.uri());
        assert_eq!(sources.get(&url, None, true, &cancel).await, Ok((200, "{}".into())));
        assert!(
            sources.crates_gate.lock().unwrap().is_none(),
            "loopback crates calls are not throttled"
        );
        let broken = Sources {
            client: Err("boom".into()),
            bases,
            github_token: None,
            agent_dir: PathBuf::new(),
            crates_gate: Mutex::new(None),
        };
        assert_eq!(broken.client().err().as_deref(), Some("boom"));
        assert_eq!(broken.get(&url, None, false, &cancel).await, Err("boom".into()));
    }

    #[tokio::test]
    async fn non_loopback_crates_get_waits_between_calls() {
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        mount_json(&server, "/api/v1/crates", serde_json::json!({})).await;
        let mut bases = test_bases(&server);
        bases.crates = server.uri().replace("127.0.0.1", "localhost.localdomain");
        assert!(!bases.loopback());
        let sources = Sources::new(bases, dir.path().to_path_buf());
        let cancel = CancelToken::new();
        let url = format!(
            "{}/api/v1/crates",
            server.uri().replace("127.0.0.1", "localhost.localdomain")
        );
        let t0 = Instant::now();
        assert_eq!(sources.get(&url, None, true, &cancel).await, Ok((200, "{}".into())));
        assert!(t0.elapsed() < Duration::from_millis(900), "{:?}", t0.elapsed());
        let t1 = Instant::now();
        assert_eq!(sources.get(&url, None, true, &cancel).await, Ok((200, "{}".into())));
        let d1 = t1.elapsed();
        assert!(d1 >= Duration::from_millis(700), "{d1:?}");
        let t2 = Instant::now();
        assert_eq!(sources.get(&url, None, true, &cancel).await, Ok((200, "{}".into())));
        let d2 = t2.elapsed();
        assert!(d2 >= Duration::from_millis(700), "{d2:?}");
        assert!(sources.crates_gate.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn transport_errors_mark_candidates_unverified() {
        let bases = Bases {
            crates: "http://127.0.0.1:1".into(),
            npm: "http://127.0.0.1:1".into(),
            pypi: "http://127.0.0.1:1".into(),
            github: "http://127.0.0.1:1".into(),
            raw: "http://127.0.0.1:1".into(),
            docs_rs: "http://127.0.0.1:1".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(bases, dir.path().to_path_buf());
        let cancel = CancelToken::new();
        let input = Candidate {
            source: Source::Crates,
            name: "x".into(),
            verified: true,
            ..Candidate::default()
        };
        let v = sources.verify_registry(&input, &cancel).await;
        assert!(!v.verified);
        assert!(v.drop_reason.is_some());
        let g = sources.verify_github("o/r", &cancel).await;
        assert!(!g.verified);
        assert_eq!(g.source, Source::Github);
        assert_eq!(g.name, "o/r");
        assert_eq!(g.url, "https://github.com/o/r");
        assert_eq!(g.drop_reason.as_deref(), Some("lookup failed"));
    }

    #[tokio::test]
    async fn response_size_limit_is_exactly_eight_megabytes() {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        let cancel = CancelToken::new();
        Mock::given(method("GET"))
            .and(path_match("/exact"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(MAX_RESPONSE_BYTES)))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_match("/over"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(MAX_RESPONSE_BYTES + 1)))
            .mount(&server)
            .await;
        let (status, body) = sources
            .get(&format!("{}/exact", server.uri()), None, false, &cancel)
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body.len(), MAX_RESPONSE_BYTES);
        assert_eq!(
            sources
                .get(&format!("{}/over", server.uri()), None, false, &cancel)
                .await,
            Err("answer too large".into())
        );
    }
}
