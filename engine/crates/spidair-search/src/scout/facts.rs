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
        if !failed {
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
        let Some((href, tail)) = after.split_once('"') else {
            break;
        };
        rest = tail;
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
    let prefix: String = joined.chars().take(room).collect();
    if joined.chars().nth(room) == Some(' ') {
        return format!("{}...", prefix.trim_end());
    }
    let cut: String = match prefix.rfind(' ') {
        Some(at) => prefix[..at].to_owned(),
        None => prefix,
    };
    format!("{}...", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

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

    #[test]
    fn facts_constants_and_json_coercions_are_exact() {
        assert_eq!(FACTS_TTL_MS, 7 * 24 * 60 * 60 * 1000);
        let obj = serde_json::json!({"s":" x ", "e":"", "n":7, "neg":-1, "a":["a", 2, "b"], "x":null});
        assert_eq!(str_of(obj.get("s")).as_deref(), Some(" x "));
        assert_eq!(str_of(obj.get("e")), None);
        assert_eq!(str_of(obj.get("n")), None);
        assert_eq!(str_of(obj.get("x")), None);
        assert_eq!(str_of(None), None);
        assert_eq!(num_of(obj.get("n")), Some(7));
        assert_eq!(num_of(obj.get("neg")), None);
        assert_eq!(num_of(obj.get("s")), None);
        assert_eq!(num_of(None), None);
        assert_eq!(strings_of(obj.get("a")), ["a", "b"]);
        assert_eq!(strings_of(obj.get("s")), Vec::<String>::new());
        assert_eq!(strings_of(None), Vec::<String>::new());
    }

    #[test]
    fn docs_items_all_kinds_limits_and_dedup() {
        let mut html = String::new();
        for kind in [
            "struct", "enum", "trait", "type", "constant", "static", "union", "fn", "macro",
        ] {
            let _ = write!(html, r#"<a href="{kind}.Thing.html">t</a>"#);
        }
        html.push_str(r#"<a href="struct.Empty.html"></a><a href="struct..html"></a><a href="struct.X.html#f">x</a><a href="struct.X.html">x</a><a href="other.Y.html">y</a><a href="struct.Slash/Name.html">s</a><a href="struct.Hash#Name.html">h</a><a href="struct.Query?Name.html">q</a>"#);
        assert_eq!(parse_docs_items(&html), ["Thing", "Empty", "X"]);
        let mut many = String::new();
        for i in 0..205 {
            let _ = write!(many, r#"<a href="fn.f{i}.html">f</a>"#);
        }
        let out = parse_docs_items(&many);
        assert_eq!(out.len(), 200);
        assert_eq!(out[0], "f0");
        assert_eq!(out[199], "f199");
    }

    #[test]
    fn first_paragraph_rules_exact() {
        let cases = [
            ("<!-- a\n-->\n\n   \nHello   world\n", "Hello world"),
            ("A\n===\nB\n", "B"),
            ("A\n---\nB\n", "B"),
            ("~~~\ncode\n~~~\nText\n", "Text"),
            ("[ref]: http://x\n![alt](x)\n[![b](x)](y)\n<img src=x>\nText\n", "Text"),
            ("# H\n- item\n1. item\n| a |\n> quoted\n", "quoted"),
            ("First\n# H\nnot included\n", "First"),
            ("First\n- item\nnot included\n", "First"),
            (
                "Text with <b>tags</b> and [label](http://x) and ![im](y)",
                "Text with tags and label and",
            ),
            ("Open <tag without close", "Open <tag without close"),
            ("Open ![alt](url", "Open ![alt](url"),
            ("Open [label](url", "Open [label](url"),
            ("[label](url)", "label"),
            ("[ref]: x (y)", "[ref]: x (y)"),
            ("#NoSpace\nprose", "#NoSpace prose"),
            ("* star\n+ plus\n1) paren\nprose", "prose"),
            ("First\n<b></b>\nSecond", "First"),
            ("```\ncode\n```\nText\n", "Text"),
            ("  ```\ncode\n  ```\nText\n", "Text"),
            ("Text <!-- never closed", "Text"),
            ("A\n\nB", "A"),
            ("Text\n```\ncode\n```\nmore", "Text"),
            ("[![a](x)] tail", ""),
            ("<img src=x> tail", ""),
        ];
        for (md, want) in cases {
            assert_eq!(first_paragraph(md, 600), want, "{md:?}");
        }
        let long = first_paragraph(&"word ".repeat(200), 20);
        assert!(long.len() <= 23 && long.ends_with("..."), "{long}");
        assert_eq!(first_paragraph("abc", 3), "abc");
        assert_eq!(first_paragraph("abcde", 4), "a...");
        assert_eq!(first_paragraph("hello world", 8), "hello...");
        assert_eq!(first_paragraph("abcdefghij", 5), "ab...");
        assert_eq!(first_paragraph("abc def", 5), "ab...");
        assert_eq!(first_paragraph("word word", 5), "wo...");
        assert_eq!(first_paragraph("a bcdef", 6), "a...");
        assert_eq!(first_paragraph("abcde fghij", 8), "abcde...");
    }

    fn test_bases(server: &wiremock::MockServer) -> crate::scout::sources::Bases {
        let uri = server.uri();
        crate::scout::sources::Bases {
            crates: uri.clone(),
            npm: uri.clone(),
            pypi: uri.clone(),
            github: uri.clone(),
            raw: uri.clone(),
            docs_rs: uri,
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

    async fn mount_text(server: &wiremock::MockServer, path: &str, body: &str) {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path_match(path))
            .respond_with(ResponseTemplate::new(200).set_body_string(body.to_owned()))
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

    async fn mount_json_status(server: &wiremock::MockServer, path: &str, status: u16, body: Value) {
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, ResponseTemplate};
        Mock::given(method("GET"))
            .and(path_match(path))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one async test covers npm, PyPI and crates facts")]
    async fn npm_pypi_and_crates_facts_fill_and_fail_cleanly() {
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        let cancel = CancelToken::new();
        mount_json(
            &server,
            "/pkg",
            serde_json::json!({"keywords": ["a", "b"], "readme": "First paragraph.\n\nSecond."}),
        )
        .await;
        let c = Candidate {
            source: Source::Npm,
            name: "pkg".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.npm_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.keywords, ["a", "b"]);
        assert_eq!(facts.readme.as_deref(), Some("First paragraph."));
        mount_json(
            &server,
            "/no-readme",
            serde_json::json!({"keywords": [], "readme": "No README data found"}),
        )
        .await;
        let c = Candidate {
            source: Source::Npm,
            name: "no-readme".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.npm_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.readme, None);
        mount_json(
            &server,
            "/empty-readme",
            serde_json::json!({"keywords": [], "readme": ""}),
        )
        .await;
        let c = Candidate {
            source: Source::Npm,
            name: "empty-readme".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.npm_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.readme, None);
        mount_status(&server, "/bad", 500).await;
        let c = Candidate {
            source: Source::Npm,
            name: "bad".into(),
            ..Candidate::default()
        };
        assert_eq!(sources.npm_facts(&c, &cancel).await, (CandidateFacts::default(), true));

        mount_json(
            &server,
            "/pypi/pkg/json",
            serde_json::json!({"info": {"keywords": "a, b c", "description": "Para one.\n\nMore"}}),
        )
        .await;
        let c = Candidate {
            source: Source::Pypi,
            name: "pkg".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.pypi_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.keywords, ["a", "b", "c"]);
        assert_eq!(facts.readme.as_deref(), Some("Para one."));
        mount_json(
            &server,
            "/pypi/empty/json",
            serde_json::json!({"info": {"keywords": "", "description": ""}}),
        )
        .await;
        let c = Candidate {
            source: Source::Pypi,
            name: "empty".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.pypi_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.readme, None);
        assert_eq!(facts.keywords, Vec::<String>::new());
        mount_status(&server, "/pypi/bad/json", 404).await;
        let c = Candidate {
            source: Source::Pypi,
            name: "bad".into(),
            ..Candidate::default()
        };
        assert_eq!(sources.pypi_facts(&c, &cancel).await, (CandidateFacts::default(), true));
        mount_json(&server, "/pypi/noinfo/json", serde_json::json!({})).await;
        let c = Candidate {
            source: Source::Pypi,
            name: "noinfo".into(),
            ..Candidate::default()
        };
        assert_eq!(
            sources.pypi_facts(&c, &cancel).await,
            (CandidateFacts::default(), false)
        );

        // Crates facts: crate keywords/categories, docs items, README and dependents.
        let c = Candidate {
            source: Source::Crates,
            name: "main".into(),
            repo: Some("o/main".into()),
            ..Candidate::default()
        };
        mount_json(
            &server,
            "/api/v1/crates/main",
            serde_json::json!({
                "crate": {"keywords": ["kw"], "categories": ["cat"]}
            }),
        )
        .await;
        mount_text(
            &server,
            "/main/latest/main/all.html",
            r#"<a href="struct.Item.html">I</a>"#,
        )
        .await;
        mount_text(&server, "/repos/o/main/readme", "Readme body").await;
        mount_json(
            &server,
            "/api/v1/crates/main/reverse_dependencies",
            serde_json::json!({
                "meta": {"total": 2},
                "versions": [{"id": 10, "crate": "dep-a"}, {"id": 11, "crate": "dep-b"}],
                "dependencies": [{"version_id": 10}, {"version_id": 10}, {"version_id": 11}, {"version_id": 99}]
            }),
        )
        .await;
        mount_json(
            &server,
            "/api/v1/crates/dep-a",
            serde_json::json!({
                "crate": {"description": "a desc", "categories": ["ca"], "keywords": ["ka"], "downloads": 50}
            }),
        )
        .await;
        mount_json(
            &server,
            "/api/v1/crates/dep-b",
            serde_json::json!({
                "crate": {"description": "b desc", "categories": ["cb"], "keywords": ["kb"], "downloads": 10}
            }),
        )
        .await;
        let (facts, failed) = sources.crates_facts(&c, true, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.keywords, ["kw"]);
        assert_eq!(facts.categories, ["cat"]);
        assert_eq!(facts.doc_items, Some(vec!["Item".into()]));
        assert_eq!(facts.readme.as_deref(), Some("Readme body"));
        assert_eq!(facts.dependents_total, Some(2));
        let deps = facts.dependents.unwrap();
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "dep-a");
        assert_eq!(deps[0].description.as_deref(), Some("a desc"));
        assert_eq!(deps[0].categories, ["ca"]);
        assert_eq!(deps[0].keywords, ["ka"]);
        assert_eq!(deps[0].downloads, Some(50));
        assert_eq!(deps[1].name, "dep-b");
        // Missing crate object marks failure; dependents failure is reported too.
        mount_json(&server, "/api/v1/crates/noobj", serde_json::json!({})).await;
        mount_json(
            &server,
            "/api/v1/crates/noobj/reverse_dependencies",
            serde_json::json!({}),
        )
        .await;
        let c = Candidate {
            source: Source::Crates,
            name: "noobj".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.crates_facts(&c, true, &cancel).await;
        assert!(failed);
        assert_eq!(facts.dependents_total, None);
        mount_json(&server, "/api/v1/crates/depsbad", serde_json::json!({"crate": {}})).await;
        mount_status(&server, "/api/v1/crates/depsbad/reverse_dependencies", 500).await;
        let c = Candidate {
            source: Source::Crates,
            name: "depsbad".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.crates_facts(&c, true, &cancel).await;
        assert!(failed);
        assert_eq!(facts.dependents, None);
        mount_json(&server, "/api/v1/crates/depsstr", serde_json::json!({"crate": {}})).await;
        mount_json(
            &server,
            "/api/v1/crates/depsstr/reverse_dependencies",
            serde_json::json!("nope"),
        )
        .await;
        let c = Candidate {
            source: Source::Crates,
            name: "depsstr".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.crates_facts(&c, true, &cancel).await;
        assert!(failed);
        assert_eq!(facts.dependents, None);
        mount_json_status(
            &server,
            "/api/v1/crates/errcrate",
            500,
            serde_json::json!({"crate": {"keywords": ["bad"]}}),
        )
        .await;
        let c = Candidate {
            source: Source::Crates,
            name: "errcrate".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.crates_facts(&c, false, &cancel).await;
        assert!(failed);
        assert_eq!(facts, CandidateFacts::default());
        mount_json(&server, "/api/v1/crates/depfail", serde_json::json!({"crate": {}})).await;
        mount_json(
            &server,
            "/api/v1/crates/depfail/reverse_dependencies",
            serde_json::json!({
                "meta": {"total": 1},
                "versions": [{"id": 7, "crate": "bad-dep"}],
                "dependencies": [{"version_id": 7}]
            }),
        )
        .await;
        mount_json_status(
            &server,
            "/api/v1/crates/bad-dep",
            500,
            serde_json::json!({"crate": {"description": "should not be accepted"}}),
        )
        .await;
        let c = Candidate {
            source: Source::Crates,
            name: "depfail".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.crates_facts(&c, true, &cancel).await;
        assert!(failed);
        assert_eq!(facts.dependents, Some(Vec::new()));
        // Gemini has no fetched facts.
        let c = Candidate {
            source: Source::Gemini,
            name: "g".into(),
            ..Candidate::default()
        };
        assert_eq!(
            sources.fetch_facts(&c, false, &cancel).await,
            (CandidateFacts::default(), false)
        );
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one async test covers github facts and the facts cache"
    )]
    async fn github_facts_and_facts_of_cache_round_trip() {
        use wiremock::matchers::{method, path_regex};
        let server = wiremock::MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sources = Sources::new(test_bases(&server), dir.path().to_path_buf());
        let cancel = CancelToken::new();
        mount_json(
            &server,
            "/repos/o/r/topics",
            serde_json::json!({"names": ["pdf", "rust"]}),
        )
        .await;
        mount_text(&server, "/repos/o/r/readme", "Github readme paragraph").await;
        let c = Candidate {
            source: Source::Github,
            name: "r".into(),
            repo: Some("o/r".into()),
            ..Candidate::default()
        };
        let (facts, failed) = sources.github_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.keywords, ["pdf", "rust"]);
        assert_eq!(facts.readme.as_deref(), Some("Github readme paragraph"));
        // Invalid repo slug fails without a request.
        let c = Candidate {
            source: Source::Github,
            name: "o/r".into(),
            ..Candidate::default()
        };
        let (facts, failed) = sources.github_facts(&c, &cancel).await;
        assert!(!failed);
        assert_eq!(facts.keywords, ["pdf", "rust"]);
        wiremock::Mock::given(method("GET"))
            .and(path_regex(r"^/repos/bad.*slug/topics$"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({"names": ["bad"]})))
            .mount(&server)
            .await;
        let c = Candidate {
            source: Source::Github,
            name: "bad".into(),
            repo: Some("bad slug".into()),
            ..Candidate::default()
        };
        let (facts, failed) = sources.github_facts(&c, &cancel).await;
        assert!(failed);
        assert_eq!(facts, CandidateFacts::default());
        // Status failures on topics or readme mark failure.
        mount_status(&server, "/repos/o/badtopics/topics", 500).await;
        mount_status(&server, "/repos/o/badtopics/readme", 404).await;
        let c = Candidate {
            source: Source::Github,
            name: "b".into(),
            repo: Some("o/badtopics".into()),
            ..Candidate::default()
        };
        let (_, failed) = sources.github_facts(&c, &cancel).await;
        assert!(failed);
        mount_json(&server, "/repos/o/badreadme/topics", serde_json::json!({"names": []})).await;
        mount_status(&server, "/repos/o/badreadme/readme", 500).await;
        let c = Candidate {
            source: Source::Github,
            name: "b".into(),
            repo: Some("o/badreadme".into()),
            ..Candidate::default()
        };
        let (_, failed) = sources.github_facts(&c, &cancel).await;
        assert!(failed);

        // facts_of writes the cache on success and reads it back on the second call.
        mount_json(
            &server,
            "/pypi/cached/json",
            serde_json::json!({"info": {"keywords": "k", "description": "d"}}),
        )
        .await;
        let c = Candidate {
            source: Source::Pypi,
            name: "cached".into(),
            ..Candidate::default()
        };
        let (first, failed) = sources.facts_of(&c, false, 1_000, &cancel).await;
        assert!(!failed);
        assert_eq!(first.keywords, ["k"]);
        assert_eq!(first.fetched_at, 1_000);
        let (second, failed) = sources.facts_of(&c, false, 2_000, &cancel).await;
        assert!(!failed);
        assert_eq!(second, first);
        assert!(dir.path().join("reuse-scout/cache").is_dir());
        // A failed fetch is not cached and its flag stays true.
        mount_status(&server, "/pypi/failed/json", 500).await;
        let c = Candidate {
            source: Source::Pypi,
            name: "failed".into(),
            ..Candidate::default()
        };
        let (_, failed) = sources.facts_of(&c, false, 1_000, &cancel).await;
        assert!(failed);
        let (_, failed_again) = sources.facts_of(&c, false, 2_000, &cancel).await;
        assert!(failed_again, "a failed facts fetch is not cached");
    }
}
