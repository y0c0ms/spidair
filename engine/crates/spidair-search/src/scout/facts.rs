//! Facts of a candidate for `reuse_scout` (keywords, categories, a README paragraph, docs.rs items, crates.io reverse
//! dependents), the docs.rs page parser and the README first-paragraph rule. Port of Node `sources/facts.ts` and
//! `sources/docs-rs.ts`.

use serde_json::Value;
use spidair_types::CancelToken;

use super::cache::{cache_get, cache_put, facts_cache_key};
use super::sources::Sources;
use super::types::{Candidate, CandidateFacts, DependentFact, Source};

const FACTS_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub(crate) const MAX_README: usize = 600;
const MAX_DEPENDENTS: usize = 5;
const DEPENDENT_LOOKUPS: usize = 10;

fn str_of(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn num_of(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}

fn strings_of(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

use super::sources::{encode_segment, is_slug};

impl Sources {
    // ---------- facts ----------

    /// Facts of one candidate, cache first (7 days), then the source's registry or GitHub. Never throws.
    pub(crate) async fn facts_of(
        &self,
        c: &Candidate,
        dependents: bool,
        now_ms: i64,
        cancel: &CancelToken,
    ) -> (CandidateFacts, bool) {
        let key = facts_cache_key(c.source, &c.name, c.repo.as_deref(), dependents);
        if let Some(hit) = cache_get::<CandidateFacts>(&key, &self.agent_dir, now_ms, FACTS_TTL_MS) {
            return (hit, false);
        }
        let (mut facts, failed) = self.fetch_facts(c, dependents, cancel).await;
        facts.fetched_at = now_ms;
        if !failed && !self.agent_dir.as_os_str().is_empty() {
            cache_put(&key, &facts, &self.agent_dir, now_ms);
        }
        (facts, failed)
    }

    async fn fetch_facts(&self, c: &Candidate, dependents: bool, cancel: &CancelToken) -> (CandidateFacts, bool) {
        match c.source {
            Source::Crates => self.crates_facts(c, dependents, cancel).await,
            Source::Npm => self.npm_facts(c, cancel).await,
            Source::Pypi => self.pypi_facts(c, cancel).await,
            Source::Github => self.github_facts(c, cancel).await,
            Source::Gemini => (CandidateFacts::default(), false),
        }
    }

    async fn crates_facts(&self, c: &Candidate, dependents: bool, cancel: &CancelToken) -> (CandidateFacts, bool) {
        let mut facts = CandidateFacts::default();
        let mut failed = false;
        let name = encode_segment(&c.name);
        let url = format!("{}/api/v1/crates/{name}", self.bases.crates.trim_end_matches('/'));
        match self.get_json(&url, true, cancel).await {
            Ok((status, body)) if (200..300).contains(&status) => {
                if let Some(krate) = body.get("crate").filter(|k| k.is_object()) {
                    facts.keywords = strings_of(krate.get("keywords"));
                    facts.categories = strings_of(krate.get("categories"));
                } else {
                    failed = true;
                }
            }
            _ => failed = true,
        }
        match self.docs_items(&c.name, cancel).await {
            Ok(Some(items)) => facts.doc_items = Some(items),
            Ok(None) => {}
            Err(()) => failed = true,
        }
        if let Some(repo) = &c.repo {
            match self.github_readme(repo, cancel).await {
                Ok(Some(readme)) => facts.readme = Some(readme),
                Ok(None) => {}
                Err(()) => failed = true,
            }
        }
        if dependents {
            let (total, list, dep_failed) = self.crate_dependents(&c.name, cancel).await;
            if let Some(total) = total {
                facts.dependents_total = Some(total);
            }
            if let Some(list) = list {
                facts.dependents = Some(list);
            }
            if dep_failed {
                failed = true;
            }
        }
        (facts, failed)
    }

    async fn crate_dependents(
        &self,
        name: &str,
        cancel: &CancelToken,
    ) -> (Option<u64>, Option<Vec<DependentFact>>, bool) {
        let url = format!(
            "{}/api/v1/crates/{}/reverse_dependencies?per_page={DEPENDENT_LOOKUPS}",
            self.bases.crates.trim_end_matches('/'),
            encode_segment(name)
        );
        let Ok((status, body)) = self.get_json(&url, true, cancel).await else {
            return (None, None, true);
        };
        if !(200..300).contains(&status) || !body.is_object() {
            return (None, None, true);
        }
        let total = body.pointer("/meta/total").and_then(Value::as_u64);
        let mut crate_of_version: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
        for v in body.get("versions").and_then(Value::as_array).into_iter().flatten() {
            if let (Some(id), Some(crate_name)) = (v.get("id").and_then(Value::as_u64), str_of(v.get("crate"))) {
                crate_of_version.insert(id, crate_name);
            }
        }
        let mut names: Vec<String> = Vec::new();
        for row in body.get("dependencies").and_then(Value::as_array).into_iter().flatten() {
            let Some(n) = row
                .get("version_id")
                .and_then(Value::as_u64)
                .and_then(|id| crate_of_version.get(&id))
            else {
                continue;
            };
            if !names.contains(n) {
                names.push(n.clone());
            }
            if names.len() >= DEPENDENT_LOOKUPS {
                break;
            }
        }
        let mut failed = false;
        let mut list: Vec<DependentFact> = Vec::new();
        for dn in names {
            let url = format!(
                "{}/api/v1/crates/{}",
                self.bases.crates.trim_end_matches('/'),
                encode_segment(&dn)
            );
            let b = match self.get_json(&url, true, cancel).await {
                Ok((s, b)) if (200..300).contains(&s) => b,
                _ => {
                    failed = true;
                    continue;
                }
            };
            let Some(krate) = b.get("crate").filter(|k| k.is_object()) else {
                failed = true;
                continue;
            };
            list.push(DependentFact {
                name: dn,
                description: str_of(krate.get("description")),
                categories: strings_of(krate.get("categories")),
                keywords: strings_of(krate.get("keywords")),
                downloads: num_of(krate.get("downloads")),
            });
        }
        list.sort_by_key(|a| std::cmp::Reverse(a.downloads.unwrap_or(0)));
        list.truncate(MAX_DEPENDENTS);
        (total, Some(list), failed)
    }

    async fn npm_facts(&self, c: &Candidate, cancel: &CancelToken) -> (CandidateFacts, bool) {
        let url = format!("{}/{}", self.bases.npm.trim_end_matches('/'), encode_segment(&c.name));
        match self.get_json(&url, false, cancel).await {
            Ok((status, doc)) if (200..300).contains(&status) && doc.is_object() => {
                let mut facts = CandidateFacts {
                    keywords: strings_of(doc.get("keywords")),
                    ..Default::default()
                };
                let readme = str_of(doc.get("readme")).unwrap_or_default();
                if !readme.contains("No README data found") {
                    let paragraph = first_paragraph(&readme, MAX_README);
                    facts.readme = (!paragraph.is_empty()).then_some(paragraph);
                }
                (facts, false)
            }
            _ => (CandidateFacts::default(), true),
        }
    }

    async fn pypi_facts(&self, c: &Candidate, cancel: &CancelToken) -> (CandidateFacts, bool) {
        let url = format!(
            "{}/pypi/{}/json",
            self.bases.pypi.trim_end_matches('/'),
            encode_segment(&c.name)
        );
        match self.get_json(&url, false, cancel).await {
            Ok((status, body)) if (200..300).contains(&status) && body.is_object() => {
                let info = body.get("info").cloned().unwrap_or(Value::Null);
                let keywords = str_of(info.get("keywords"))
                    .map(|k| {
                        k.split(|ch: char| ch == ',' || ch.is_whitespace())
                            .filter(|k| !k.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut facts = CandidateFacts {
                    keywords,
                    ..Default::default()
                };
                let paragraph = first_paragraph(str_of(info.get("description")).as_deref().unwrap_or(""), MAX_README);
                facts.readme = (!paragraph.is_empty()).then_some(paragraph);
                (facts, false)
            }
            _ => (CandidateFacts::default(), true),
        }
    }

    async fn github_facts(&self, c: &Candidate, cancel: &CancelToken) -> (CandidateFacts, bool) {
        let slug = c.repo.clone().unwrap_or_else(|| c.name.clone());
        let mut facts = CandidateFacts::default();
        if !is_slug(&slug) {
            return (facts, true);
        }
        let mut failed = false;
        let url = format!("{}/repos/{slug}/topics", self.bases.github.trim_end_matches('/'));
        match self
            .get(&url, Some("application/vnd.github.mercy-preview+json"), false, cancel)
            .await
        {
            Ok((status, text)) if (200..300).contains(&status) => {
                let topics: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                facts.keywords = strings_of(topics.get("names"));
            }
            _ => failed = true,
        }
        match self.github_readme(&slug, cancel).await {
            Ok(Some(readme)) => facts.readme = Some(readme),
            Ok(None) => {}
            Err(()) => failed = true,
        }
        (facts, failed)
    }
}

/// Item names from a docs.rs all.html page, in page order, deduped, at most 200.
pub(crate) fn parse_docs_items(html: &str) -> Vec<String> {
    const KINDS: [&str; 9] = [
        "struct", "enum", "trait", "type", "constant", "static", "union", "fn", "macro",
    ];
    const MAX_ITEMS: usize = 200;
    let mut out: Vec<String> = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("href=\"") {
        let after = &rest[at + 6..];
        let Some(end) = after.find('"') else { break };
        let href = &after[..end];
        rest = &after[end + 1..];
        if out.len() >= MAX_ITEMS {
            break;
        }
        if href.contains('/') || href.contains('#') || href.contains('?') {
            continue;
        }
        let name = KINDS.iter().find_map(|kind| {
            let prefix = format!("{kind}.");
            let inner = href.strip_prefix(&prefix)?;
            inner.strip_suffix(".html").filter(|n| !n.is_empty())
        });
        let Some(name) = name else { continue };
        if !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// The docs.rs all.html URL of a crate.
pub(crate) fn docs_url(base: &str, name: &str) -> String {
    let underscored = name.replace('-', "_");
    format!(
        "{}/{}/latest/{}/all.html",
        base.trim_end_matches('/'),
        encode_segment(name),
        encode_segment(&underscored)
    )
}

/// The first run of prose lines of a markdown README, joined by spaces, at most `max` characters (cut at a word
/// boundary with "..."). Port of Node `firstParagraph`.
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "one markdown reader ported rule for rule from Node firstParagraph"
)]
pub(crate) fn first_paragraph(markdown: &str, max: usize) -> String {
    let mut text = String::new();
    let mut rest = markdown;
    // Strip HTML comments (across lines).
    while let Some(start) = rest.find("<!--") {
        text.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    text.push_str(rest);
    let mut para: Vec<String> = Vec::new();
    let mut fence: Option<String> = None;
    for raw in text.lines() {
        let trimmed_start = raw.trim_start();
        let fence_marker = if trimmed_start.starts_with("```") {
            Some("```")
        } else if trimmed_start.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        if let Some(current) = &fence {
            if fence_marker == Some(current.as_str()) {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = fence_marker {
            if !para.is_empty() {
                break;
            }
            fence = Some(marker.to_owned());
            continue;
        }
        let line = raw.trim();
        if line.is_empty() {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        if line.starts_with("![")
            || line.starts_with("[![")
            || line.to_ascii_lowercase().starts_with("<img")
            || (line.starts_with('[') && line.contains("]: ") && !line.contains('('))
        {
            continue;
        }
        if line.chars().all(|c| c == '=') || (line.starts_with('-') && line.chars().all(|c| c == '-')) {
            para.clear();
            continue;
        }
        let heading = line.starts_with('#') && line.trim_start_matches('#').starts_with([' ', '\t']);
        let list = line.starts_with('|')
            || line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || (line.chars().next().is_some_and(|c| c.is_ascii_digit())
                && line
                    .find(['.', ')'])
                    .is_some_and(|at| line[at + 1..].starts_with([' ', '\t'])));
        if heading || list {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        let mut prose = line
            .strip_prefix('>')
            .map_or_else(|| line.to_owned(), |rest| rest.trim_start().to_owned());
        // Drop HTML tags and image links, keep link text.
        while let Some(start) = prose.find('<') {
            let Some(close) = prose[start..].find('>') else {
                break;
            };
            prose.replace_range(start..=start + close, "");
        }
        while let Some(start) = prose.find("![") {
            let Some(mid) = prose[start..].find("](") else { break };
            let Some(end) = prose[start + mid..].find(')') else {
                break;
            };
            let stop = start + mid + end + 1;
            prose.replace_range(start..stop, "");
        }
        while let Some(start) = prose.find('[') {
            let Some(mid) = prose[start..].find("](") else { break };
            let Some(end) = prose[start + mid..].find(')') else {
                break;
            };
            let label = prose[start + 1..start + mid].to_owned();
            let stop = start + mid + end + 1;
            prose.replace_range(start..stop, &label);
        }
        let prose = prose.split_whitespace().collect::<Vec<_>>().join(" ");
        if prose.is_empty() {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        para.push(prose);
    }
    let joined = para.join(" ");
    let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        return joined;
    }
    let room = max.saturating_sub(3);
    let head: String = joined.chars().take(room + 1).collect();
    if head.ends_with(' ') {
        return format!("{}...", head.trim_end());
    }
    let cut: String = match head.rfind(' ') {
        Some(at) if at > 0 => head[..at].to_owned(),
        _ => head.chars().take(room).collect(),
    };
    format!("{}...", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_items_are_parsed_from_all_html() {
        let html = r#"<a href="struct.Reader.html">Reader</a>
            <a href="fn.from_str.html">from_str</a>
            <a href="macro.json.html">json</a>
            <a href="de/index.html">module</a>
            <a href="de/struct.X.html">nested</a>
            <a href="struct.Reader.html#x">Reader again</a>"#;
        assert_eq!(parse_docs_items(html), ["Reader", "from_str", "json"]);
        assert_eq!(
            docs_url("https://docs.rs", "pdf-extract"),
            "https://docs.rs/pdf-extract/latest/pdf_extract/all.html"
        );
    }

    #[test]
    fn first_paragraph_skips_badges_headings_and_code() {
        let md = "<!-- comment -->\n# Title\n\n[![badge](x)](y)\n\nA library for **PDF** parsing\nwith [links](http://x) and <b>tags</b>.\n\n## Next\nCode:\n```\nfn x() {}\n```\n";
        assert_eq!(
            first_paragraph(md, 600),
            "A library for **PDF** parsing with links and tags."
        );
        let long = "word ".repeat(200);
        let cut = first_paragraph(&long, 20);
        assert!(cut.len() <= 23, "{cut}");
        assert!(cut.ends_with("..."));
    }
}
