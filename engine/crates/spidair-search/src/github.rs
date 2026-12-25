//! GitHub pages for `fetch_content`, read without a token: a file (`blob`) from the raw host, and an issue or a pull
//! request from the REST API. Other GitHub URLs (repo roots, trees, releases, ...) are not handled here: [`parse`]
//! returns `None` and they take the normal readable path.
//!
//! Limits, by design:
//! - Blob refs: the first path segment after `blob` is the ref. A branch name with a slash is not supported: its first
//!   part is taken as the ref and the file then 404s. A commit SHA always works.
//! - Only the bare `/issues/N` and `/pull/N` pages are read; subpages (`/pull/N/files`, ...) take the readable path.
//! - Comments, review comments and changed files are the first page of 100 of each list.
//! - Unauthenticated: GitHub allows 60 requests an hour per IP. No token and no `gh` config is ever read.

use std::time::Duration;

use reqwest::{StatusCode, Url, header};
use serde_json::Value;

use crate::fetch::{self, MAX_BODY, Mode, Page};
use crate::searxng::http_error;
use crate::{Cidr, SearchError, ssrf};

const TIMEOUT: Duration = Duration::from_secs(20);
/// Characters of a file shown inline at most. A larger file is cut here; the store keeps all of it.
pub(crate) const MAX_INLINE_CHARS: usize = 100_000;
/// The page size asked for each list (GitHub's maximum): the first page only.
const PAGE: usize = 100;
const USER_AGENT: &str = "spidair-search (fetch_content)";
const ACCEPT: &str = "application/vnd.github+json";

/// A GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repo {
    owner: String,
    name: String,
}

/// The GitHub pages this module reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// One file at `path` in `git_ref` (the first segment after `blob`).
    Blob { repo: Repo, git_ref: String, path: String },
    /// An issue.
    Issue { repo: Repo, number: u64 },
    /// A pull request.
    Pull { repo: Repo, number: u64 },
}

/// Where the requests go. The defaults are GitHub's; tests point them at a mock server.
#[derive(Debug, Clone)]
pub(crate) struct Bases {
    /// The REST API, without a trailing slash.
    pub api: String,
    /// The raw file host, without a trailing slash.
    pub raw: String,
}

impl Default for Bases {
    fn default() -> Self {
        Self {
            api: "https://api.github.com".to_owned(),
            raw: "https://raw.githubusercontent.com".to_owned(),
        }
    }
}

impl Repo {
    /// `owner/name`, as GitHub writes it.
    fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// The repo from two URL segments, `.git` dropped from the name; `None` unless both are valid GitHub names.
    fn new(owner: &str, name: &str) -> Option<Self> {
        let name = name.strip_suffix(".git").unwrap_or(name);
        let b = owner.as_bytes();
        let owner_ok = (1..=39).contains(&b.len())
            && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
            && b[0] != b'-'
            && b[b.len() - 1] != b'-'
            && !owner.contains("--");
        let nb = name.as_bytes();
        let name_ok = (1..=100).contains(&nb.len())
            && nb
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            && name != "."
            && name != "..";
        (owner_ok && name_ok).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// A positive decimal number, as an issue or pull request number.
fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok().filter(|n| *n > 0)
}

/// A ref that can name a file: 1 to 1024 characters, none of them control characters.
fn valid_ref(s: &str) -> bool {
    (1..=1024).contains(&s.len()) && !s.chars().any(char::is_control)
}

/// The GitHub page `url` names, or `None` for anything this module does not read (including non-GitHub hosts,
/// repo roots and trees). Query and fragment are ignored; a trailing slash is fine.
pub(crate) fn parse(url: &str) -> Option<Target> {
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !matches!(parsed.host_str()?, "github.com" | "www.github.com") {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let [owner, name, rest @ ..] = segments.as_slice() else {
        return None;
    };
    let repo = Repo::new(owner, name)?;
    match rest {
        ["blob", git_ref, path @ ..] if !path.is_empty() && valid_ref(git_ref) => Some(Target::Blob {
            repo,
            git_ref: (*git_ref).to_owned(),
            path: path.join("/"),
        }),
        ["issues", n] => Some(Target::Issue {
            repo,
            number: number(n)?,
        }),
        ["pull", n] => Some(Target::Pull {
            repo,
            number: number(n)?,
        }),
        _ => None,
    }
}

/// The fetch context: the guarded client, its allowed ranges and the base URLs.
pub(crate) struct Fetcher<'a> {
    pub client: &'a reqwest::Client,
    pub allow: &'a [Cidr],
    pub bases: &'a Bases,
}

impl Fetcher<'_> {
    /// The page for `target`. `url` is the URL as the caller gave it (the page keeps it).
    pub(crate) async fn fetch(&self, url: &str, target: &Target) -> Result<Page, SearchError> {
        match target {
            Target::Blob { repo, git_ref, path } => self.blob(url, repo, git_ref, path).await,
            Target::Issue { repo, number } => self.issue(url, repo, *number).await,
            Target::Pull { repo, number } => self.pull(url, repo, *number).await,
        }
    }

    /// One file, from the raw host, as text (the same refusals as raw mode: binary bodies).
    async fn blob(&self, url: &str, repo: &Repo, git_ref: &str, path: &str) -> Result<Page, SearchError> {
        let raw = format!("{}/{}/{git_ref}/{path}", self.bases.raw, repo.slug());
        let file = fetch::fetch_page(self.client, self.allow, &raw, Mode::Raw).await?;
        Ok(Page {
            title: format!("{} - {path}", repo.slug()),
            url: url.to_owned(),
            text: format!("**{path}** at `{git_ref}`\n\n{}", fenced(&file.text)),
            inline_limit: Some(MAX_INLINE_CHARS),
            mime: file.mime,
            bytes: file.bytes,
            cut: file.cut,
        })
    }

    async fn issue(&self, url: &str, repo: &Repo, number: u64) -> Result<Page, SearchError> {
        let base = self.api_url(repo, &format!("issues/{number}"));
        let issue = self.get_json(&base).await?;
        let comments = self.get_json(&format!("{base}/comments?per_page={PAGE}")).await?;
        let text = [
            meta("issue", &issue),
            format!("## Body\n{}", body_text(&issue)),
            format!(
                "## Comments (first page, up to {PAGE})\n{}",
                comment_items(&comments, false)
            ),
        ];
        Ok(page(repo, number, url, &issue, text.join("\n\n")))
    }

    async fn pull(&self, url: &str, repo: &Repo, number: u64) -> Result<Page, SearchError> {
        let base = self.api_url(repo, &format!("pulls/{number}"));
        let issue_base = self.api_url(repo, &format!("issues/{number}"));
        let comments_url = format!("{issue_base}/comments?per_page={PAGE}");
        let reviews_url = format!("{base}/comments?per_page={PAGE}");
        let files_url = format!("{base}/files?per_page={PAGE}");
        let (pr, comments, reviews, files) = futures::try_join!(
            self.get_json(&base),
            self.get_json(&comments_url),
            self.get_json(&reviews_url),
            self.get_json(&files_url),
        )?;
        let total = pr.get("changed_files").and_then(Value::as_u64).unwrap_or(0);
        let text = [
            meta("pull request", &pr),
            format!("## Body\n{}", body_text(&pr)),
            format!(
                "## Changed files (first page, up to {PAGE} of {total} in total)\n{}",
                file_items(&files)
            ),
            format!(
                "## Review comments (first page, up to {PAGE})\n{}",
                comment_items(&reviews, true)
            ),
            format!(
                "## Comments (first page, up to {PAGE})\n{}",
                comment_items(&comments, false)
            ),
        ];
        Ok(page(repo, number, url, &pr, text.join("\n\n")))
    }

    fn api_url(&self, repo: &Repo, rest: &str) -> String {
        format!("{}/repos/{}/{rest}", self.bases.api, repo.slug())
    }

    /// One unauthenticated GET of a JSON document. A rate limit (403 or 429) is an error that says so; nothing is
    /// retried.
    async fn get_json(&self, url: &str) -> Result<Value, SearchError> {
        let parsed = Url::parse(url).map_err(|e| SearchError::Parse(format!("bad URL {url}: {e}")))?;
        ssrf::check_literal(&parsed, self.allow).map_err(SearchError::Blocked)?;
        let mut resp = self
            .client
            .get(parsed)
            .timeout(TIMEOUT)
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, ACCEPT)
            .send()
            .await
            .map_err(|e| http_error(&e))?;
        let status = resp.status();
        if matches!(status, StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) {
            return Err(SearchError::Blocked(format!(
                "GitHub API answered {status} for {url}: the unauthenticated rate limit (60 requests an hour per IP) \
                 is probably used up. Wait before trying again; it is not retried here."
            )));
        }
        if !status.is_success() {
            return Err(SearchError::Http(format!("GitHub API answered {status} for {url}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| http_error(&e))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err(SearchError::Parse(format!(
                    "GitHub API reply for {url} is larger than {} MiB",
                    MAX_BODY >> 20
                )));
            }
        }
        serde_json::from_slice(&body).map_err(|e| SearchError::Parse(format!("GitHub API reply for {url}: {e}")))
    }
}

/// The page of an issue or pull request: the title line, then `text`.
fn page(repo: &Repo, number: u64, url: &str, item: &Value, text: String) -> Page {
    Page {
        title: format!("{}#{number}: {}", repo.slug(), str_at(item, "/title")),
        url: url.to_owned(),
        bytes: text.len(),
        text,
        inline_limit: None,
        mime: "application/json".to_owned(),
        cut: false,
    }
}

/// A string at `ptr`, or `""`.
fn str_at<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or_default()
}

/// The metadata bullets of an issue (`kind` "issue") or a pull request (`kind` "pull request").
fn meta(kind: &str, v: &Value) -> String {
    let dated = |key: &str, word: &str| v.get(key).and_then(Value::as_str).map(|at| format!("{word} {at}"));
    let mut state = vec![str_at(v, "/state").to_owned()];
    state.extend(dated("merged_at", "merged").or_else(|| dated("closed_at", "closed")));
    if v["draft"] == true {
        state.push("draft".to_owned());
    }
    let mut lines = vec![
        format!("- type: {kind}"),
        format!("- state: {}", state.join(", ")),
        format!("- author: {}", str_at(v, "/user/login")),
    ];
    if kind == "pull request" {
        let count = |key: &str| v.get(key).and_then(Value::as_u64).unwrap_or(0);
        lines.push(format!(
            "- branch: {} <- {}",
            str_at(v, "/base/ref"),
            str_at(v, "/head/ref")
        ));
        lines.push(format!(
            "- changes: +{} -{}, {} files",
            count("additions"),
            count("deletions"),
            count("changed_files")
        ));
    }
    lines.push(format!("- created: {}", str_at(v, "/created_at")));
    lines.join("\n")
}

/// The body of an issue or pull request, or `(empty)`.
fn body_text(v: &Value) -> &str {
    let body = str_at(v, "/body");
    if body.trim().is_empty() { "(empty)" } else { body }
}

/// A JSON array as text: `item` of each element joined by `sep`, or `none` when the array is empty or missing.
fn list_or_none(list: &Value, sep: &str, item: impl Fn(&Value) -> String) -> String {
    let items = list.as_array().map_or(&[][..], Vec::as_slice);
    if items.is_empty() {
        return "none".to_owned();
    }
    items.iter().map(item).collect::<Vec<_>>().join(sep)
}

/// The comments of a list, each under its author; review comments also name their file and line. `none` if empty.
fn comment_items(list: &Value, review: bool) -> String {
    list_or_none(list, "\n\n", |c| {
        let place = match c.get("line").and_then(Value::as_u64) {
            Some(line) if review => format!(" on {}:{line}", str_at(c, "/path")),
            None if review => format!(" on {}", str_at(c, "/path")),
            _ => String::new(),
        };
        let body = str_at(c, "/body");
        format!(
            "### {} {}{place}\n{}",
            str_at(c, "/user/login"),
            str_at(c, "/created_at"),
            if body.is_empty() { "(empty)" } else { body }
        )
    })
}

/// The changed files of a pull request, one bullet each (status and name). `none` if empty.
fn file_items(list: &Value) -> String {
    list_or_none(list, "\n", |f| {
        format!("- {} {}", str_at(f, "/status"), str_at(f, "/filename"))
    })
}

/// `body` in a code fence that its own backtick runs cannot close.
fn fenced(body: &str) -> String {
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{body}\n{fence}")
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
