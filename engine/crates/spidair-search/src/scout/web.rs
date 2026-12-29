//! What `reuse_scout` needs from the shared search engine: web hits for a query, and Gemini repo hints when a browser
//! is available. The tool is built with the engine's own `Shared`; tests can pass a stand-in.

use spidair_types::{BoxFuture, CancelToken};

use crate::Hit;

/// Web search and Gemini repo hints, shared with `web_search` and `gemini_answer`.
pub(crate) trait WebSource: Send + Sync {
    /// Web hits for one query, or the reason each provider failed.
    fn web_hits<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<Hit>, Vec<String>>>;
    /// True when the Gemini browser pool can be asked.
    fn gemini_available(&self) -> bool;
    /// Gemini's repository hints for full-sentence question, as owner/repo names; an error is harmless.
    fn gemini_repo_hints<'a>(
        &'a self,
        question: &'a str,
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, Result<Vec<String>, String>>;
}

/// A stand-in with no web search and no Gemini (unit tests of the pure parts).
#[cfg(test)]
pub(crate) struct NoWeb;

#[cfg(test)]
impl WebSource for NoWeb {
    fn web_hits<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<Hit>, Vec<String>>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    fn gemini_available(&self) -> bool {
        false
    }

    fn gemini_repo_hints<'a>(
        &'a self,
        _question: &'a str,
        _cancel: &'a CancelToken,
    ) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }
}

/// GitHub paths that are not repositories.
const NOT_OWNERS: &[&str] = &[
    "about",
    "apps",
    "codespaces",
    "collections",
    "customer-stories",
    "enterprise",
    "events",
    "explore",
    "features",
    "issues",
    "join",
    "login",
    "marketplace",
    "notifications",
    "orgs",
    "pricing",
    "pulls",
    "readme",
    "resources",
    "search",
    "security",
    "settings",
    "signup",
    "site",
    "sponsors",
    "team",
    "teams",
    "topics",
    "trending",
    "users",
];

/// The owner/repo a github.com URL points into, or `None` for a page that is not a repository.
pub(crate) fn repo_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.host_str(), Some("github.com" | "www.github.com")) {
        return None;
    }
    let mut segments = parsed.path_segments()?.filter(|s| !s.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?.trim_end_matches(".git");
    if NOT_OWNERS.contains(&owner.to_ascii_lowercase().as_str()) {
        return None;
    }
    super::sources::parse_repo_ref(&format!("{owner}/{repo}"))
}

/// owner/repo names from web hits, in order, without duplicates.
pub(crate) fn repos_from_hits(hits: &[Hit]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for hit in hits {
        if let Some(repo) = repo_from_url(&hit.url)
            && !out.iter().any(|r| r.eq_ignore_ascii_case(&repo))
        {
            out.push(repo);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_repository_urls_become_names() {
        assert_eq!(
            repo_from_url("https://github.com/alacritty/vte"),
            Some("alacritty/vte".into())
        );
        assert_eq!(
            repo_from_url("https://github.com/alacritty/vte/issues/12"),
            Some("alacritty/vte".into())
        );
        assert_eq!(repo_from_url("https://github.com/topics/ansi"), None);
        assert_eq!(repo_from_url("https://gitlab.com/a/b"), None);
    }

    #[test]
    fn repos_from_hits_keeps_order_and_dedupes_case_insensitively() {
        let hit = |url: &str| Hit {
            title: String::new(),
            url: url.into(),
            snippet: String::new(),
            engine: String::new(),
            published: None,
        };
        let hits = vec![
            hit("https://github.com/alacritty/vte"),
            hit("https://github.com/Alacritty/VTE/issues/1"),
            hit("https://github.com/topics/ansi"),
            hit("https://gitlab.com/a/b"),
            hit("https://github.com/ggml-org/llama.cpp"),
        ];
        assert_eq!(repos_from_hits(&hits), ["alacritty/vte", "ggml-org/llama.cpp"]);
        assert_eq!(repos_from_hits(&[]), Vec::<String>::new());
    }
}
