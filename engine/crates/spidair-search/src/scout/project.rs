//! The project-change search of `reuse_scout` (case c): does a program we use already have this change, in its issues,
//! pull requests, docs or release notes (merged and open), and which release has it against the one we run?

#![expect(
    clippy::cast_precision_loss,
    clippy::excessive_nesting,
    reason = "concept coverage ratios use small counts as f64 like Node; the search follows the boxed calls of the GitHub API"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::Div;

use reqwest::Url;
use serde_json::Value;
use spidair_types::CancelToken;

use super::concepts::concepts_of;
use super::facts::first_paragraph;
use super::sources::{Sources, parse_repo_ref};
use super::time::parse_iso_date_ms;
use super::types::{ProjectHit, Verdict};

const MAX_HITS: usize = 5;
const DOC_FETCH_CAP: usize = 6;
const PR_DETAIL_CAP: usize = 5;
const SEARCH_PAGE: usize = 10;
const RELEASES_PAGE: usize = 30;

/// One recorded answer of the project-change search.
pub(crate) struct ProjectOutcome {
    /// `owner/repo`, when resolved.
    pub(crate) slug: Option<String>,
    /// One line on the repository and its live checks.
    pub(crate) repo_line: String,
    /// Which version has the change and which one we run.
    pub(crate) version_line: String,
    /// use, adapt or write yourself.
    pub(crate) verdict: Verdict,
    /// Why the verdict.
    pub(crate) verdict_reason: String,
    /// At most 5 hits, best first.
    pub(crate) hits: Vec<ProjectHit>,
    /// Notes about failed or dropped lookups.
    pub(crate) notes: Vec<String>,
}

#[derive(Debug, Clone)]
struct Release {
    tag: String,
    name: String,
    body: String,
    published_ms: Option<i64>,
    url: String,
}

#[derive(Debug, Clone)]
struct IssueItem {
    number: u64,
    is_pr: bool,
    title: String,
    body: String,
    url: String,
    state: String,
    merged: bool,
    merged_at: Option<String>,
    milestone: Option<String>,
    score: f64,
}

/// The words of `goal` that GitHub search can match: lowercase, length >= 3, no stop words, at most 6.
fn search_terms(goal: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "into", "your", "our", "use", "uses", "using", "a", "an",
        "of", "to", "in", "on", "by", "is", "are", "be", "it", "as", "or", "was", "how", "does", "do",
    ];
    let mut out: Vec<String> = Vec::new();
    for token in goal.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.len() >= 3 && !STOP.contains(&token) && !out.iter().any(|t| t == token) {
            out.push(token.to_owned());
        }
        if out.len() >= 6 {
            break;
        }
    }
    out
}

fn coverage(goal_concepts: &[String], text: &str) -> f64 {
    if goal_concepts.is_empty() {
        return 0.0;
    }
    let found: HashSet<String> = concepts_of(text).into_iter().collect();
    let hits = goal_concepts.iter().filter(|c| found.contains(*c)).count();
    hits as f64 / goal_concepts.len() as f64
}

fn joined_terms(goal_concepts: &[String], text: &str, max: usize) -> String {
    let found: HashSet<String> = concepts_of(text).into_iter().collect();
    let list: Vec<&str> = goal_concepts
        .iter()
        .filter(|c| found.contains(*c))
        .take(max)
        .map(String::as_str)
        .collect();
    if list.is_empty() {
        "no term".into()
    } else {
        list.join(", ")
    }
}

fn one_line(text: &str, max: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max {
        clean
    } else {
        format!(
            "{}…",
            clean.chars().take(max.saturating_sub(1)).collect::<String>().trim_end()
        )
    }
}

fn repo_url(slug: &str) -> String {
    format!("https://github.com/{slug}")
}

fn is_doc_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("docs/") || lower.contains("/docs/") {
        return true;
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    ["readme", "changelog", "changes", "release", "news", "upgrading"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn doc_path_from_hit(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if !matches!(url.host_str(), Some("github.com" | "www.github.com")) {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let [_, _, kind, _git_ref, path @ ..] = segments.as_slice() else {
        return None;
    };
    if *kind != "blob" || path.is_empty() {
        return None;
    }
    Some(path.join("/"))
}

fn release_for(merged_at: Option<&str>, releases: &[Release], milestone: Option<&str>) -> Option<String> {
    if let Some(milestone) = milestone
        && let Some(r) = releases.iter().find(|r| r.tag == milestone)
    {
        return Some(r.tag.clone());
    }
    let merged_ms = merged_at.and_then(parse_iso_date_ms)?;
    releases
        .iter()
        .filter_map(|r| r.published_ms.map(|ms| (r, ms)))
        .filter(|(_, ms)| *ms >= merged_ms)
        .min_by_key(|(_, ms)| *ms)
        .map(|(r, _)| r.tag.clone())
}

fn version_has(releases: &[Release], running: &str, version: &str) -> Option<bool> {
    if running == version {
        return Some(true);
    }
    let pos = |tag: &str| releases.iter().position(|r| r.tag == tag);
    if let (Some(run_at), Some(has_at)) = (pos(running), pos(version)) {
        // Releases are sorted oldest first, so a later running release has the change.
        return Some(run_at >= has_at);
    }
    let numeric = |tag: &str| -> Option<Vec<u64>> {
        let cleaned: String = tag
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let parts: Option<Vec<u64>> = cleaned.split('.').map(|p| p.parse().ok()).collect();
        parts.filter(|p: &Vec<u64>| !p.is_empty())
    };
    match (numeric(running), numeric(version)) {
        (Some(a), Some(b)) => Some(a >= b),
        _ => None,
    }
}

/// Run the project-change search. Never panics; lookup failures become notes and a cautious verdict.
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "the project-change search is one recorded GitHub flow: repo, issues, docs, releases, version"
)]
pub(crate) async fn search_project(
    sources: &Sources,
    web: &dyn super::web::WebSource,
    goal: &str,
    project: &str,
    running_version: Option<&str>,
    cancel: &CancelToken,
) -> ProjectOutcome {
    let mut notes: Vec<String> = Vec::new();
    let goal_concepts = concepts_of(goal);
    let slug = match parse_repo_ref(project) {
        Some(slug) => slug,
        None => match sources.search_github(project, cancel).await {
            Ok(found) => match found
                .iter()
                .find_map(|c| c.repo.clone().or_else(|| parse_repo_ref(&c.name)))
            {
                Some(slug) => slug,
                None => {
                    return ProjectOutcome {
                        slug: None,
                        repo_line: format!("Repository: {project} (no GitHub repository found; dropped)"),
                        version_line: String::new(),
                        verdict: Verdict::Write,
                        verdict_reason: format!("no GitHub repository matches \"{project}\": write it yourself"),
                        hits: Vec::new(),
                        notes,
                    };
                }
            },
            Err(e) => {
                notes.push(format!("GitHub search failed: {e}"));
                return ProjectOutcome {
                    slug: None,
                    repo_line: format!("Repository: {project} (lookup failed)"),
                    version_line: String::new(),
                    verdict: Verdict::Write,
                    verdict_reason: "could not look up the project: write it yourself or retry".into(),
                    hits: Vec::new(),
                    notes,
                };
            }
        },
    };

    let api = sources.bases.github.trim_end_matches('/').to_owned();
    let repo_url_api = format!("{api}/repos/{slug}");
    let (repo_status, repo_json) = match sources.get_json(&repo_url_api, false, cancel).await {
        Ok(r) => r,
        Err(e) => {
            notes.push(format!("GitHub lookup failed: {e}"));
            return ProjectOutcome {
                slug: Some(slug.clone()),
                repo_line: format!("Repository: {slug} (lookup failed)"),
                version_line: String::new(),
                verdict: Verdict::Write,
                verdict_reason: "could not verify the repository live: write it yourself or retry".into(),
                hits: Vec::new(),
                notes,
            };
        }
    };
    if repo_status == 404 {
        return ProjectOutcome {
            slug: Some(slug.clone()),
            repo_line: format!("Repository: {slug}: does not exist (dropped)"),
            version_line: String::new(),
            verdict: Verdict::Write,
            verdict_reason: format!("{slug} does not exist: write it yourself"),
            hits: Vec::new(),
            notes,
        };
    }
    if !(200..300).contains(&repo_status) {
        notes.push(format!("GitHub repository lookup failed ({repo_status})"));
    }
    let full_name = repo_json
        .get("full_name")
        .and_then(Value::as_str)
        .map_or_else(|| slug.clone(), str::to_owned);
    let license = super::sources::spdx_of(repo_json.get("license"));
    let stars = repo_json.get("stargazers_count").and_then(Value::as_u64);
    let archived = repo_json.get("archived").and_then(Value::as_bool).unwrap_or(false);
    let pushed_at = repo_json.get("pushed_at").and_then(Value::as_str).map(str::to_owned);
    let default_branch = repo_json
        .get("default_branch")
        .and_then(Value::as_str)
        .unwrap_or("main")
        .to_owned();
    let description = repo_json.get("description").and_then(Value::as_str).unwrap_or("");
    let last_commit = sources
        .last_commit(&full_name, cancel)
        .await
        .or_else(|| pushed_at.clone());
    let commit_day = last_commit.as_deref().and_then(super::time::day_of).unwrap_or("-");
    let repo_line = format!(
        "Repository: {full_name} · {} · {} stars · last commit {commit_day} · archived: {} · {}",
        license.as_deref().unwrap_or("-"),
        stars.map_or_else(|| "-".to_owned(), |s| s.to_string()),
        if archived { "yes" } else { "no" },
        one_line(description, 80)
    );
    if archived {
        notes.push("the repository is archived".to_owned());
    }

    // Releases (release notes and version mapping).
    let releases_url = super::sources::with_query(
        &api,
        &format!("/repos/{full_name}/releases"),
        &[("per_page", &RELEASES_PAGE.to_string())],
    );
    let mut releases: Vec<Release> = Vec::new();
    match sources.get_json(&releases_url, false, cancel).await {
        Ok((status, body)) if (200..300).contains(&status) => {
            for r in body.as_array().into_iter().flatten() {
                let Some(tag) = r.get("tag_name").and_then(Value::as_str).map(str::to_owned) else {
                    continue;
                };
                if r.get("draft").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let published = r
                    .get("published_at")
                    .or_else(|| r.get("created_at"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                releases.push(Release {
                    tag,
                    name: r.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
                    body: r.get("body").and_then(Value::as_str).unwrap_or("").to_owned(),
                    published_ms: published.as_deref().and_then(parse_iso_date_ms),
                    url: r
                        .get("html_url")
                        .and_then(Value::as_str)
                        .unwrap_or(&repo_url(&full_name))
                        .to_owned(),
                });
            }
            releases.sort_by_key(|r| r.published_ms.unwrap_or(i64::MAX));
        }
        Ok((status, _)) => notes.push(format!("release lookup failed ({status})")),
        Err(e) => notes.push(format!("release lookup failed: {e}")),
    }

    // Issues and pull requests: all states, and open again so open work is not crowded out by merged hits.
    let terms = search_terms(goal);
    let query_terms = if terms.is_empty() {
        goal.trim().to_owned()
    } else {
        terms.join(" ")
    };
    let mut raw_items: BTreeMap<u64, Value> = BTreeMap::new();
    for open_only in [false, true] {
        let q = if open_only {
            format!("repo:{full_name} {query_terms} is:open")
        } else {
            format!("repo:{full_name} {query_terms}")
        };
        let search_url = super::sources::with_query(
            &api,
            "/search/issues",
            &[("q", &q), ("per_page", &SEARCH_PAGE.to_string())],
        );
        match sources.get_json(&search_url, false, cancel).await {
            Ok((status, body)) if (200..300).contains(&status) => {
                for item in body.get("items").and_then(Value::as_array).into_iter().flatten() {
                    if let Some(number) = item.get("number").and_then(Value::as_u64) {
                        raw_items.entry(number).or_insert_with(|| item.clone());
                    }
                }
            }
            Ok((status, _)) => {
                if status == 403 || status == 429 {
                    notes.push(format!("issue/PR search refused ({status}; GitHub search rate limit)"));
                    break;
                }
                notes.push(format!("issue/PR search failed ({status})"));
            }
            Err(e) => notes.push(format!("issue/PR search failed: {e}")),
        }
    }

    // A query with every term can be too narrow (GitHub ANDs them); if nothing matched the goal's words,
    // search the longest terms one by one in titles.
    let any_matching = raw_items.values().any(|item| {
        let title = item.get("title").and_then(Value::as_str).unwrap_or("");
        let body = item.get("body").and_then(Value::as_str).unwrap_or("");
        coverage(&goal_concepts, &format!("{title} {body}")) > 0.0
    });
    if !any_matching {
        let mut by_length = terms.clone();
        by_length.sort_by_key(|t| std::cmp::Reverse(t.len()));
        for term in by_length.iter().take(3) {
            let q = format!("repo:{full_name} {term} in:title");
            let search_url = super::sources::with_query(
                &api,
                "/search/issues",
                &[("q", &q), ("per_page", &SEARCH_PAGE.to_string())],
            );
            if let Ok((status, body)) = sources.get_json(&search_url, false, cancel).await
                && (200..300).contains(&status)
            {
                for item in body.get("items").and_then(Value::as_array).into_iter().flatten() {
                    if let Some(number) = item.get("number").and_then(Value::as_u64) {
                        raw_items.entry(number).or_insert_with(|| item.clone());
                    }
                }
            }
        }
    }

    let mut items: Vec<IssueItem> = Vec::new();
    let mut pr_fetches = 0usize;
    for item in raw_items.values() {
        let Some(number) = item.get("number").and_then(Value::as_u64) else {
            continue;
        };
        let is_pr = item.get("pull_request").is_some_and(Value::is_object);
        let title = item.get("title").and_then(Value::as_str).unwrap_or("").to_owned();
        let body = item.get("body").and_then(Value::as_str).unwrap_or("").to_owned();
        let state = item.get("state").and_then(Value::as_str).unwrap_or("open").to_owned();
        let url = item
            .get("html_url")
            .and_then(Value::as_str)
            .map_or_else(|| format!("{}/issues/{number}", repo_url(&full_name)), str::to_owned);
        // The search result already names merged_at for a pull request; a closed one without it is asked once
        // (a PR page tells merged from closed), an open one is open.
        let mut merged_at: Option<String> = item
            .get("pull_request")
            .and_then(|pr| pr.get("merged_at"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut merged = merged_at.is_some();
        let mut milestone = item
            .get("milestone")
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if is_pr && !merged && merged_at.is_none() && state == "closed" && pr_fetches < PR_DETAIL_CAP {
            pr_fetches += 1;
            let pr_url = format!("{api}/repos/{full_name}/pulls/{number}");
            if let Ok((status, pr)) = sources.get_json(&pr_url, false, cancel).await
                && (200..300).contains(&status)
            {
                merged = pr.get("merged").and_then(Value::as_bool).unwrap_or(false);
                merged_at = pr.get("merged_at").and_then(Value::as_str).map(str::to_owned);
                if let Some(ms) = pr.get("milestone").and_then(|m| m.get("title")).and_then(Value::as_str) {
                    milestone = Some(ms.to_owned());
                }
            }
        }
        let matched = coverage(&goal_concepts, &format!("{title} {body}"));
        let status_bonus = if merged {
            0.35
        } else if state == "open" {
            0.2
        } else {
            0.0
        };
        items.push(IssueItem {
            number,
            is_pr,
            title,
            body,
            url,
            state,
            merged,
            merged_at,
            milestone,
            score: matched + status_bonus,
        });
    }

    let mut hits: Vec<ProjectHit> = Vec::new();
    let mut open_work: Option<u64> = None;
    let mut best_merged: Option<&IssueItem> = None;
    let mut merged_version: Option<String> = None;
    for item in &items {
        let matched = coverage(&goal_concepts, &format!("{} {}", item.title, item.body));
        if matched <= 0.0 {
            continue;
        }
        let why_terms = joined_terms(&goal_concepts, &format!("{} {}", item.title, item.body), 3);
        if item.is_pr {
            let status = if item.merged {
                "merged"
            } else if item.state == "open" {
                "open"
            } else {
                "closed"
            };
            let version = if item.merged {
                release_for(item.merged_at.as_deref(), &releases, item.milestone.as_deref())
            } else {
                None
            };
            let day = item.merged_at.as_deref().and_then(super::time::day_of).unwrap_or("");
            let title = if day.is_empty() {
                one_line(&item.title, 120)
            } else {
                format!("{} (merged {day})", one_line(&item.title, 100))
            };
            if item.merged && best_merged.is_none() {
                best_merged = Some(item);
                merged_version.clone_from(&version);
            }
            if !item.merged && item.state == "open" && open_work.is_none() {
                open_work = Some(item.number);
            }
            hits.push(ProjectHit {
                kind: "pull".into(),
                id: format!("#{}", item.number),
                title,
                url: item.url.clone(),
                status: status.into(),
                version,
                why: format!("PR matches {why_terms}"),
                score: item.score,
            });
        } else {
            if item.state == "open" && open_work.is_none() {
                open_work = Some(item.number);
            }
            hits.push(ProjectHit {
                kind: "issue".into(),
                id: format!("#{}", item.number),
                title: one_line(&item.title, 120),
                url: item.url.clone(),
                status: if item.state == "open" { "open" } else { "closed" }.into(),
                version: None,
                why: format!("issue matches {why_terms}"),
                score: item.score,
            });
        }
    }

    // Docs: the repository tree, and any docs URLs the web search found.
    let mut doc_candidates: HashMap<String, f64> = HashMap::new();
    let tree_url = super::sources::with_query(
        &api,
        &format!("/repos/{full_name}/git/trees/{default_branch}"),
        &[("recursive", "1")],
    );
    match sources.get_json(&tree_url, false, cancel).await {
        Ok((status, body)) if (200..300).contains(&status) => {
            for entry in body.get("tree").and_then(Value::as_array).into_iter().flatten() {
                if entry.get("type").and_then(Value::as_str) != Some("blob") {
                    continue;
                }
                let Some(path) = entry.get("path").and_then(Value::as_str) else {
                    continue;
                };
                if !is_doc_path(path) {
                    continue;
                }
                let path_concepts = concepts_of(&path.replace(['/', '_', '-', '.'], " "));
                let overlap = goal_concepts.iter().filter(|c| path_concepts.contains(c)).count() as f64;
                let frac = if goal_concepts.is_empty() {
                    0.0
                } else {
                    overlap.div(goal_concepts.len() as f64)
                };
                doc_candidates.insert(path.to_owned(), frac);
            }
        }
        Ok((status, _)) => notes.push(format!("docs tree lookup failed ({status})")),
        Err(e) => notes.push(format!("docs tree lookup failed: {e}")),
    }
    // Web search for the change: URLs into the repository's docs are candidates too.
    match web.web_hits(&format!("site:github.com/{full_name} {goal}")).await {
        Ok(hits) => {
            for hit in hits {
                if let Some(path) = doc_path_from_hit(&hit.url)
                    && (path.starts_with("docs/") || is_doc_path(&path))
                {
                    let entry = doc_candidates.entry(path).or_insert(0.0);
                    *entry = entry.max(0.5);
                }
            }
        }
        Err(_) => notes.push("web search failed".to_owned()),
    }
    let mut ranked_docs: Vec<(String, f64)> = doc_candidates.into_iter().collect();
    ranked_docs.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    let raw_base = sources.bases.raw.trim_end_matches('/').to_owned();
    let fetch_path = |git_ref: &str, path: &str| -> String {
        format!(
            "{raw_base}/{full_name}/{}/{}",
            git_ref.trim_start_matches('/'),
            path.trim_start_matches('/')
        )
    };
    let latest_release = releases.last().cloned();
    let mut doc_hit_exists = false;
    for (path, path_score) in ranked_docs.into_iter().take(DOC_FETCH_CAP) {
        let url = fetch_path(&default_branch, &path);
        let Ok((status, text)) = sources.get(&url, None, false, cancel).await else {
            continue;
        };
        if !(200..300).contains(&status) {
            continue;
        }
        let content_coverage = coverage(
            &goal_concepts,
            &format!("{path} {}", text.chars().take(4000).collect::<String>()),
        );
        let score = content_coverage.max(path_score);
        if score <= 0.0 {
            continue;
        }
        // Is it in the latest release too?
        let mut version: Option<String> = None;
        let mut status_text = "in main only".to_owned();
        if let Some(release) = &latest_release {
            let at_tag = fetch_path(&release.tag, &path);
            if let Ok((s, _)) = sources.get(&at_tag, None, false, cancel).await
                && (200..300).contains(&s)
            {
                version = Some(release.tag.clone());
                status_text.clear();
                status_text.push_str("in main");
            }
        }
        let paragraph = first_paragraph(&text, 160);
        let title = if paragraph.is_empty() { path.clone() } else { paragraph };
        let why_terms = joined_terms(
            &goal_concepts,
            &format!("{path} {}", text.chars().take(4000).collect::<String>()),
            3,
        );
        doc_hit_exists = true;
        hits.push(ProjectHit {
            kind: "doc".into(),
            id: path.clone(),
            title: one_line(&title, 140),
            url: format!("{}/blob/{default_branch}/{path}", repo_url(&full_name)),
            status: status_text,
            version,
            why: format!("doc matches {why_terms}"),
            score: content_coverage.max(0.6),
        });
    }

    // Release notes that mention the change.
    for release in &releases {
        let text = format!("{} {} {}", release.tag, release.name, release.body);
        let matched = coverage(&goal_concepts, &text);
        if matched <= 0.0 {
            continue;
        }
        let why_terms = joined_terms(&goal_concepts, &text, 3);
        let title = if release.name.is_empty() {
            one_line(&release.body, 120)
        } else {
            one_line(&release.name, 120)
        };
        hits.push(ProjectHit {
            kind: "release".into(),
            id: release.tag.clone(),
            title,
            url: release.url.clone(),
            status: "released".into(),
            version: Some(release.tag.clone()),
            why: format!("release notes match {why_terms}"),
            score: matched + 0.1,
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)))
            .then_with(|| a.id.cmp(&b.id))
    });
    hits.truncate(MAX_HITS);

    let merged_hit = best_merged.is_some();
    let release_hit = hits.iter().any(|h| h.kind == "release");
    let open_hit = open_work.is_some() && hits.iter().any(|h| h.status == "open");
    let present = merged_hit || doc_hit_exists || release_hit;
    let (verdict, verdict_reason) = if present {
        let what = if let Some(item) = best_merged {
            format!("upstream has it in #{}", item.number)
        } else if doc_hit_exists {
            "upstream already documents it".to_owned()
        } else {
            "upstream release notes name it".to_owned()
        };
        (
            Verdict::Borrow,
            format!("{what}: use it (update or port from upstream)"),
        )
    } else if open_hit {
        (
            Verdict::Kitbash,
            format!(
                "open upstream work #{}: adapt it or wait for it",
                open_work.unwrap_or_default()
            ),
        )
    } else if !hits.is_empty() {
        (
            Verdict::Kitbash,
            "upstream mentions it but has not merged it: adapt the approach".to_owned(),
        )
    } else {
        (
            Verdict::Write,
            "no issue, pull request, doc or release note mentions it: write it yourself".to_owned(),
        )
    };

    // Which version has it, and which one we run.
    let has_version: Option<String> = merged_version
        .clone()
        .or_else(|| hits.iter().find(|h| h.kind == "doc").and_then(|h| h.version.clone()))
        .or_else(|| hits.iter().find(|h| h.kind == "release").map(|h| h.id.clone()));
    let mut version_line = String::new();
    if let Some(version) = &has_version {
        let how = if merged_hit {
            format!("first release after the change: {version}")
        } else {
            format!("in release {version}")
        };
        let _ = write!(version_line, "Version: has it in {version} ({how})");
    } else if present {
        version_line.push_str("Version: on main only, not in a release yet");
    } else {
        version_line.push_str("Version: no release has it");
    }
    if let Some(running) = running_version {
        let verdict = has_version
            .as_deref()
            .and_then(|version| version_has(&releases, running, version));
        match verdict {
            Some(true) => {
                let _ = write!(version_line, " · you run {running}: included");
            }
            Some(false) => {
                let _ = write!(
                    version_line,
                    " · you run {running}: not in your version ({} needed)",
                    has_version.as_deref().unwrap_or("-")
                );
            }
            None => {
                let _ = write!(
                    version_line,
                    " · you run {running}: not in the release list (needs {})",
                    has_version.as_deref().unwrap_or("-")
                );
            }
        }
    } else {
        version_line.push_str(" · you run: not given (pass running_version)");
    }

    ProjectOutcome {
        slug: Some(full_name),
        repo_line,
        version_line,
        verdict,
        verdict_reason,
        hits,
        notes,
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "pull" => 0,
        "doc" => 1,
        "release" => 2,
        "issue" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_terms_drop_stop_words_and_limit() {
        assert_eq!(
            search_terms("experts loaded from the disk"),
            ["experts", "loaded", "disk"]
        );
        assert_eq!(search_terms("a of to"), Vec::<String>::new());
    }

    #[test]
    fn docs_urls_and_paths_are_recognised() {
        assert_eq!(
            doc_path_from_hit("https://github.com/ggml-org/llama.cpp/blob/master/docs/moe-cache.md"),
            Some("docs/moe-cache.md".into())
        );
        assert!(is_doc_path("docs/moe-cache.md"));
        assert!(is_doc_path("CHANGELOG.md"));
        assert!(!is_doc_path("src/main.rs"));
    }

    #[test]
    fn release_mapping_uses_milestone_or_first_release_after_merge() {
        let releases = vec![
            Release {
                tag: "b7100".into(),
                name: String::new(),
                body: String::new(),
                published_ms: parse_iso_date_ms("2026-12-20T00:00:00Z"),
                url: String::new(),
            },
            Release {
                tag: "b7200".into(),
                name: String::new(),
                body: String::new(),
                published_ms: parse_iso_date_ms("2026-12-28T00:00:00Z"),
                url: String::new(),
            },
        ];
        assert_eq!(
            release_for(Some("2026-12-27T12:00:00Z"), &releases, None).as_deref(),
            Some("b7200")
        );
        assert_eq!(
            release_for(Some("2026-12-27T12:00:00Z"), &releases, Some("b7100")).as_deref(),
            Some("b7100")
        );
        assert_eq!(version_has(&releases, "b7100", "b7200"), Some(false));
        assert_eq!(version_has(&releases, "b7200", "b7200"), Some(true));
        assert_eq!(version_has(&releases, "b7300", "b7200"), Some(true));
        assert_eq!(version_has(&releases, "1.2.0", "1.3.0"), Some(false));
    }

    #[test]
    fn project_helpers_exact_strings_and_ranks() {
        assert_eq!(repo_url("ggml-org/llama.cpp"), "https://github.com/ggml-org/llama.cpp");
        assert_eq!(one_line("a   b", 3), "a b");
        assert_eq!(one_line("abc", 3), "abc");
        assert_eq!(one_line("abcd", 3), "ab…");
        assert_eq!(
            doc_path_from_hit("https://github.com/o/r/blob/main/docs/a.md"),
            Some("docs/a.md".into())
        );
        assert_eq!(doc_path_from_hit("https://github.com/o/r/tree/main/docs/a.md"), None);
        assert_eq!(doc_path_from_hit("https://github.com/o/r/blob/main/"), None);
        assert_eq!(
            joined_terms(&["expert".into(), "disk".into()], "experts on disk", 1),
            "expert"
        );
        assert_eq!(joined_terms(&["expert".into()], "nothing", 3), "no term");
        assert_eq!(coverage(&["expert".into(), "disk".into()], "experts"), 0.5);
        assert_eq!(coverage(&[], "anything"), 0.0);
        for (kind, rank) in [("pull", 0), ("doc", 1), ("release", 2), ("issue", 3), ("other", 4)] {
            assert_eq!(kind_rank(kind), rank, "{kind}");
        }
    }
}
