//! `reuse_scout`: does this feature, library, or change in a program we use already exist? A port of Node
//! `extensions/reuse-scout` (`harness/reuse-scout-scoring`) with the newer project-change search. One tool replaces
//! `web_search` mode=repos: the same GitHub-repository finding, live-checked and scored, plus issues, pull requests,
//! docs and release notes of a project.

#![expect(
    clippy::excessive_nesting,
    reason = "the scout pipeline follows the Node pipeline step by step, one nested check per source"
)]

mod cache;
mod concepts;
mod facts;
mod policy;
mod project;
mod render;
mod score;
mod sources;
mod time;
mod types;
mod verdict;
mod web;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use self::render::ReportMeta;
pub use self::sources::Bases;
use self::sources::Sources;
use self::types::{Candidate, PartResult, PartSpec};
use self::verdict::{decide, enforce_write};
#[cfg(test)]
use self::web::NoWeb;
pub(crate) use self::web::WebSource;
use self::web::repos_from_hits;
use crate::tool_common::{def, error, parse_args};

const SCOUT_TOOL: &str = "reuse_scout";
const DEFAULT_STACK: &str = "rust";
const MAX_PARTS: usize = 6;
const GITHUB_VERIFY_CAP: usize = 8;
const PYPI_CAP: usize = 5;
const NAMED_CAP: usize = 8;
const FACTS_NON_NAMED: usize = 6;
const FACTS_DEPENDENTS_TOP: usize = 4;

/// What the model sees. The WHEN sentence is here; no system prompt text is added for it, and the `web` bundle line
/// repeats the short when in one line (dormant like `web_search`, not charged to every request).
const DESCRIPTION: &str = "Check whether a feature, a library, or a change in a program we use already exists before \
writing it yourself; it is the alternative to writing it. Call it before you design or write more than about 100 \
lines, or patch somebody else's program. Live checks; a project searches issues, PRs, docs and releases (merged, \
open) and names the version with it and the one you run. At most 5 hits, one line why, verdict use, adapt, or write \
yourself.";

fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "goal": {"type": "string"},
            "stack": {"type": "string", "description": "rust, node, python (default rust)."},
            "parts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "role": {"type": "string"},
                        "candidates": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["name", "role"]
                },
                "maxItems": MAX_PARTS,
                "description": "Feature parts (1-6)."
            },
            "project": {
                "type": "string",
                "description": "owner/repo or program (change in a program we use)."
            },
            "running_version": {"type": "string", "description": "Version we run."}
        },
        "required": ["goal"],
        "additionalProperties": false
    })
}
#[derive(Debug, Deserialize)]
struct Args {
    goal: String,
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    parts: Option<Vec<PartSpec>>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    running_version: Option<String>,
}

impl Args {
    fn check(&self) -> Result<(), String> {
        if self.goal.trim().is_empty() {
            return Err("goal is empty".into());
        }
        if self.project.is_some() && self.parts.as_ref().is_some_and(|p| !p.is_empty()) {
            return Err("give project or parts, not both".into());
        }
        if let Some(parts) = &self.parts {
            if parts.len() > MAX_PARTS {
                return Err(format!("at most {MAX_PARTS} parts (got {})", parts.len()));
            }
            for part in parts {
                if part.name.trim().is_empty() || part.role.trim().is_empty() {
                    return Err("each part needs a name and a role".into());
                }
            }
        }
        Ok(())
    }
}

struct ReuseScout {
    sources: Sources,
    web: Arc<dyn WebSource>,
    agent_dir: PathBuf,
    /// Fixed clock (tests with recorded answers); `None` reads the system clock.
    fixed_now: Option<i64>,
}

impl ReuseScout {
    fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(time::now_ms)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the two argument forms (parts and a project) share one argument check and one output envelope"
    )]
    async fn run(&self, args: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
        let args: Args = match parse_args(SCOUT_TOOL, args) {
            Ok(args) => args,
            Err(out) => return Ok(ToolOutcome::Done(out)),
        };
        if let Err(problem) = args.check() {
            return Ok(ToolOutcome::Done(error(SCOUT_TOOL, problem)));
        }
        let now = self.now();
        let meta_time = time::iso_string(now);
        let stack = args.stack.as_deref().unwrap_or(DEFAULT_STACK).trim().to_owned();
        let stack = if stack.is_empty() {
            DEFAULT_STACK.to_owned()
        } else {
            stack
        };
        let out = if let Some(project) = args.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            let outcome = project::search_project(
                &self.sources,
                self.web.as_ref(),
                &args.goal,
                project,
                args.running_version.as_deref(),
                &cancel,
            )
            .await;
            if cancel.is_cancelled() {
                return Ok(ToolOutcome::Done(ToolOutput::error("reuse_scout cancelled.")));
            }
            let meta = ReportMeta {
                cached: false,
                generated_at: &meta_time,
            };
            let text = render::render_project_report(
                &args.goal,
                outcome.slug.as_deref().unwrap_or(project),
                &outcome.repo_line,
                &outcome.version_line,
                outcome.verdict,
                &outcome.verdict_reason,
                &outcome.hits,
                &outcome.notes,
                &meta,
            );
            let details = json!({
                "mode": "project",
                "goal": args.goal,
                "project": outcome.slug.unwrap_or_else(|| project.to_owned()),
                "runningVersion": args.running_version,
                "verdict": outcome.verdict.label(),
                "hits": outcome.hits,
                "notes": outcome.notes,
            });
            ToolOutput::text(text).with_details(details)
        } else {
            let allow: Vec<String> = policy::default_allow();
            let parts: Vec<PartSpec> = match args.parts.clone() {
                Some(parts) if !parts.is_empty() => parts,
                _ => vec![PartSpec {
                    name: args.goal.clone(),
                    role: args.goal.clone(),
                    candidates: None,
                }],
            };
            let mut results: Vec<PartResult> = Vec::new();
            let mut all_cached = true;
            for part in &parts {
                if cancel.is_cancelled() {
                    return Ok(ToolOutcome::Done(ToolOutput::error("reuse_scout cancelled.")));
                }
                let (result, cached) = self.run_part(part, &stack, &allow, now, &cancel).await;
                all_cached &= cached;
                results.push(result);
            }
            let results = enforce_write(&results);
            let meta = ReportMeta {
                cached: all_cached,
                generated_at: &meta_time,
            };
            let text = render::render_report(&args.goal, &stack, &results, &meta);
            let details = json!({
                "mode": "parts",
                "goal": args.goal,
                "stack": stack,
                "cached": all_cached,
                "parts": results,
            });
            ToolOutput::text(text).with_details(details)
        };
        Ok(ToolOutcome::Done(out))
    }

    #[expect(
        clippy::too_many_lines,
        clippy::cognitive_complexity,
        reason = "one part follows the Node pipeline: registries, GitHub, web, named checks, facts, score"
    )]
    async fn run_part(
        &self,
        part: &PartSpec,
        stack: &str,
        allow: &[String],
        now: i64,
        cancel: &CancelToken,
    ) -> (PartResult, bool) {
        let named_inputs = named_names_of(part);
        let key_part = sources::cache_key_part(part, &named_inputs);
        let key = sources::reply_cache_key(stack, &key_part, allow);
        if let Some(hit) = sources::reply_cache_get(&self.agent_dir, &key, now) {
            return (hit, true);
        }
        let mut notes: Vec<String> = Vec::new();
        let query = name_query(part, stack);

        // Registry search (rust: crates.io, node: npm; other stacks make no registry query).
        let mut registry_found: Vec<Candidate> = Vec::new();
        if stack == "rust" || stack == "node" {
            match self.sources.registry_candidates(stack, &query, cancel).await {
                Ok(found) => registry_found = found,
                Err(_) => notes.push("registry search failed".into()),
            }
        }

        // GitHub repository search.
        let mut github_names: Vec<String> = Vec::new();
        match self.sources.search_github(&short_query(&query, 8), cancel).await {
            Ok(found) => {
                github_names.extend(found.into_iter().map(|c| c.repo.unwrap_or(c.name)));
            }
            Err(_) => notes.push("GitHub search failed".into()),
        }

        // Web search (the old web_search mode=repos source) and Gemini hints.
        match self.web.web_hits(&format!("site:github.com {query}")).await {
            Ok(hits) => {
                for repo in repos_from_hits(&hits) {
                    if !github_names.iter().any(|n| n.eq_ignore_ascii_case(&repo)) {
                        github_names.insert(0, repo);
                    }
                }
            }
            Err(_) => notes.push("web search failed".into()),
        }
        let mut hints: Vec<String> = Vec::new();
        if self.web.gemini_available() {
            let question = repo_question(part, stack);
            match self.web.gemini_repo_hints(&question, cancel).await {
                Ok(names) => hints = names,
                Err(_) => notes.push("Gemini repo hints failed".into()),
            }
        }
        let hinted: HashSet<String> = hints.iter().map(|n| n.to_ascii_lowercase()).collect();

        // Caller-named candidates, verified live.
        let mut named_found: Vec<Candidate> = Vec::new();
        for name in &named_inputs {
            let candidate = self.verify_named(name, stack, cancel).await;
            named_found.push(candidate);
        }
        if named_found
            .iter()
            .any(|c| c.drop_reason.as_deref().is_some_and(|r| r.starts_with("lookup failed")))
        {
            notes.push("named lookup failed".into());
        }
        let named_failed: Vec<Candidate> = named_found.iter().filter(|c| !c.verified).cloned().collect();
        let named_dropped = named_failed.len();
        let named_ok = named_found.iter().filter(|c| c.verified).map(|c| Candidate {
            named: Some(true),
            ..c.clone()
        });

        // Gemini hints first, then GitHub search hits and web hits; capped so both sources get a share.
        let mut verify_names: Vec<String> = Vec::new();
        for name in hints.into_iter().chain(github_names) {
            if name.is_empty() || verify_names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                continue;
            }
            verify_names.push(name);
            if verify_names.len() >= GITHUB_VERIFY_CAP {
                break;
            }
        }
        let mut github_verified: Vec<Candidate> = Vec::new();
        for name in &verify_names {
            let c = self.sources.verify_github(name, cancel).await;
            if c.drop_reason.as_deref().is_some_and(|r| r.starts_with("lookup failed")) {
                notes.push("GitHub lookup failed".into());
            }
            github_verified.push(c);
        }

        // PyPI for a Python stack: the repo names looked up on PyPI.
        let mut pypi: Vec<Candidate> = Vec::new();
        if stack == "python" {
            let mut seen: Vec<String> = Vec::new();
            for name in verify_names.iter().take(PYPI_CAP) {
                let package = name.rsplit('/').next().unwrap_or(name).to_owned();
                if seen.iter().any(|s| s.eq_ignore_ascii_case(&package)) {
                    continue;
                }
                seen.push(package.clone());
                pypi.push(self.sources.lookup_pypi(&package, cancel).await);
            }
            if pypi
                .iter()
                .any(|c| c.drop_reason.as_deref().is_some_and(|r| r.starts_with("lookup failed")))
            {
                notes.push("PyPI lookup failed".into());
            }
        }
        if registry_found
            .iter()
            .any(|c| c.drop_reason.as_deref().is_some_and(|r| r.starts_with("lookup failed")))
        {
            notes.push("registry lookup failed".into());
        }

        let unique = unique_candidates(
            named_ok
                .chain(registry_found)
                .chain(github_verified)
                .chain(pypi)
                .collect(),
        );
        let candidates = self
            .with_facts(unique, part, &hinted, allow, now, &mut notes, cancel)
            .await;
        let scored: Vec<types::ScoredCandidate> = candidates
            .iter()
            .map(|c| score::score_candidate(c, part, allow, now))
            .collect();
        let decided = decide(part, &scored);
        let mut reasons = decided.reasons.clone();
        if named_dropped > 0 {
            reasons.push(format!("{named_dropped} named candidates do not exist or failed"));
        }
        let mut dropped_seen = 0usize;
        for c in &named_failed {
            if dropped_seen >= 5 {
                break;
            }
            if let Some(reason) = c.drop_reason.as_deref() {
                reasons.push(format!("dropped {}: {reason}", c.name));
                dropped_seen += 1;
            }
        }
        for c in &scored {
            if !c.verified
                && dropped_seen < 5
                && let Some(reason) = c.drop_reason.as_deref().filter(|r| !r.starts_with("lookup failed"))
                && !named_failed.iter().any(|n| n.name == c.name)
            {
                reasons.push(format!("dropped {}: {reason}", c.name));
                dropped_seen += 1;
            }
        }
        reasons.extend(notes.iter().cloned());
        let result = PartResult {
            reasons,
            ..decided.clone()
        };
        if notes.is_empty() {
            sources::reply_cache_put(&self.agent_dir, &key, &decided, now);
        }
        (result, false)
    }

    async fn verify_named(&self, name: &str, stack: &str, cancel: &CancelToken) -> Candidate {
        if name.contains('/') {
            return self.sources.verify_github(name, cancel).await;
        }
        match stack {
            "rust" => {
                let c = Candidate {
                    name: name.to_owned(),
                    url: format!("https://crates.io/crates/{name}"),
                    ..Candidate::default()
                };
                self.sources.verify_registry(&c, cancel).await
            }
            "node" => {
                let c = Candidate {
                    source: types::Source::Npm,
                    name: name.to_owned(),
                    url: format!("https://www.npmjs.com/package/{name}"),
                    ..Candidate::default()
                };
                self.sources.verify_registry(&c, cancel).await
            }
            "python" => self.sources.lookup_pypi(name, cancel).await,
            _ => Candidate {
                source: types::Source::Github,
                name: name.to_owned(),
                url: name.to_owned(),
                drop_reason: Some("not applicable to this stack".into()),
                ..Candidate::default()
            },
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the enrich step takes the part's context (allow list, clock, notes, cancellation) as Node's closure did"
    )]
    async fn with_facts(
        &self,
        candidates: Vec<Candidate>,
        part: &PartSpec,
        hinted: &HashSet<String>,
        allow: &[String],
        now: i64,
        notes: &mut Vec<String>,
        cancel: &CancelToken,
    ) -> Vec<Candidate> {
        let pre: Vec<types::ScoredCandidate> = candidates
            .iter()
            .map(|c| score::score_candidate(c, part, allow, now))
            .collect();
        let mut order: Vec<usize> = (0..candidates.len()).collect();
        order.sort_by(|&a, &b| {
            pre[b]
                .score
                .partial_cmp(&pre[a].score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(&b))
        });
        let mut pick: Vec<usize> = Vec::new();
        for &i in &order {
            if candidates[i].is_named() && candidates[i].verified {
                pick.push(i);
            }
        }
        let mut taken = 0usize;
        for &i in &order {
            if taken >= FACTS_NON_NAMED {
                break;
            }
            if !candidates[i].is_named()
                && candidates[i].verified
                && candidates[i].drop_reason.is_none()
                && candidates[i].archived != Some(true)
                && pre[i].license_ok
            {
                pick.push(i);
                taken += 1;
            }
        }
        // Keep the pre-score order of the enrich set (named first by score as `order` has).
        pick.sort_by_key(|i| order.iter().position(|x| x == i).unwrap_or(usize::MAX));
        let with_dependents: HashSet<usize> = pick
            .iter()
            .filter(|&&i| candidates[i].source == types::Source::Crates)
            .take(FACTS_DEPENDENTS_TOP)
            .copied()
            .collect();
        if pick.is_empty() {
            return candidates;
        }
        let mut out = candidates;
        let mut failed = false;
        for i in pick {
            let c = out[i].clone();
            let (mut facts, f) = self
                .sources
                .facts_of(&c, with_dependents.contains(&i), now, cancel)
                .await;
            if let Some(repo) = c.repo.as_deref()
                && hinted.contains(&repo.to_ascii_lowercase())
            {
                facts.gemini_hinted = Some(true);
            }
            out[i].facts = Some(facts);
            failed |= f;
        }
        if failed {
            notes.push("facts lookup failed".into());
        }
        out
    }
}

/// Called names for a part: trimmed, empty dropped, case-insensitive duplicates dropped, at most 8.
fn named_names_of(part: &PartSpec) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in part.candidates.clone().unwrap_or_default() {
        let name = raw.trim().to_owned();
        if name.is_empty() {
            continue;
        }
        if seen.insert(name.to_ascii_lowercase()) {
            out.push(name);
        }
    }
    out.truncate(NAMED_CAP);
    out
}

/// Registry and GitHub query: the part's name keywords (first 4) and the stack word; role words stay out.
fn name_query(part: &PartSpec, stack: &str) -> String {
    let named = score::name_keywords_of(part);
    let words: Vec<String> = if named.is_empty() {
        score::keywords_of(part).into_iter().take(4).collect()
    } else {
        named.into_iter().take(4).collect()
    };
    let mut all = words;
    if !stack.is_empty() {
        all.push(stack.to_owned());
    }
    all.join(" ")
}

fn short_query(text: &str, words: usize) -> String {
    text.split_whitespace().take(words).collect::<Vec<_>>().join(" ")
}

fn repo_question(part: &PartSpec, stack: &str) -> String {
    let role = part.role.trim_end_matches(['.', ' ', '\n']);
    format!(
        "Which open-source GitHub repositories implement {} for {stack} projects? The part must {role}. Reply with one github.com repository URL per line and no commentary.",
        part.name
    )
}

/// One candidate per dedupe key; a named one wins over a searched duplicate and keeps `named`.
fn unique_candidates(list: Vec<Candidate>) -> Vec<Candidate> {
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Candidate> = Vec::new();
    for c in list {
        let key = sources::dedupe_key(&c);
        if let Some(&at) = by_key.get(&key) {
            if c.is_named() && !out[at].is_named() {
                out[at] = c;
            }
        } else {
            by_key.insert(key, out.len());
            out.push(c);
        }
    }
    out
}

/// The `reuse_scout` tool for `tools()`, sharing the engine's web search and Gemini pool.
pub(crate) fn tool(web: Arc<dyn WebSource>, bases: Bases, agent_dir: PathBuf, fixed_now: Option<i64>) -> Arc<dyn Tool> {
    Arc::new(ReuseScout {
        sources: Sources::new(bases, agent_dir.clone()),
        web,
        agent_dir,
        fixed_now,
    })
}

/// The `reuse_scout` tool with a stand-in web source (crate tests).
#[cfg(test)]
pub(crate) fn tool_without_web(bases: Bases, agent_dir: PathBuf, fixed_now: Option<i64>) -> Arc<dyn Tool> {
    tool(Arc::new(NoWeb), bases, agent_dir, fixed_now)
}

impl Tool for ReuseScout {
    fn definition(&self) -> ToolDef {
        def(SCOUT_TOOL, DESCRIPTION, parameters())
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(self.run(args, ctx.cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::types::Verdict;

    #[test]
    fn definition_carries_the_when_sentence_and_schema() {
        let def = tool_without_web(Bases::default(), PathBuf::new(), None).definition();
        assert_eq!(def.name, "reuse_scout");
        assert!(
            def.description
                .contains("Call it before you design or write more than about 100 lines"),
            "{}",
            def.description
        );
        assert!(def.description.contains("use, adapt, or write yourself"));
        assert_eq!(def.parameters["required"], json!(["goal"]));
        assert_eq!(def.parameters["properties"]["parts"]["maxItems"], json!(6));
        assert_eq!(def.parameters["additionalProperties"], json!(false));
    }

    #[test]
    fn named_names_are_trimmed_deduped_and_capped() {
        let part = PartSpec {
            name: "x".into(),
            role: "y".into(),
            candidates: Some(
                [
                    " lopdf ", "lopdf", "", "serde", "a", "b", "c", "d", "e", "f", "g", "h", "i",
                ]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            ),
        };
        let got = named_names_of(&part);
        assert_eq!(got.len(), 8);
        assert_eq!(got[0], "lopdf");
        assert_eq!(got[1], "serde");
    }

    #[test]
    fn query_uses_name_keywords_and_stack() {
        let part = PartSpec {
            name: "PDF text extraction".into(),
            role: "parse PDF files".into(),
            candidates: None,
        };
        assert_eq!(name_query(&part, "rust"), "pdf text extraction rust");
        let named = PartSpec {
            name: "x".into(),
            role: String::new(),
            candidates: None,
        };
        assert_eq!(name_query(&named, "rust"), "rust");
    }

    #[test]
    fn unique_keeps_the_named_candidate() {
        let searched = Candidate {
            source: types::Source::Crates,
            name: "lopdf".into(),
            url: "u".into(),
            repo: Some("J-F-Liu/lopdf".into()),
            verified: true,
            ..Candidate::default()
        };
        let mut named = searched.clone();
        named.named = Some(true);
        let out = unique_candidates(vec![named, searched]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].named, Some(true));
    }

    #[test]
    fn a_dead_named_candidate_is_dropped_and_said_so() {
        // Pure test of the report shape: a part result marks the drop reason.
        let dropped = Candidate {
            source: types::Source::Crates,
            name: "invented-crate".into(),
            url: "https://crates.io/crates/invented-crate".into(),
            verified: false,
            drop_reason: Some("does not exist".into()),
            ..Candidate::default()
        };
        let scored = score::score_candidate(
            &dropped,
            &PartSpec {
                name: "x".into(),
                role: "y".into(),
                candidates: None,
            },
            &policy::default_allow(),
            time::now_ms(),
        );
        assert_eq!(scored.score, 0.0);
        assert!(scored.reasons.iter().any(|r| r == "dropped: does not exist"));
    }

    #[test]
    fn rendering_non_empty_uses_labels() {
        let results = vec![PartResult {
            part: PartSpec {
                name: "x".into(),
                role: "y".into(),
                candidates: None,
            },
            verdict: Verdict::Borrow,
            reasons: vec!["use x".into()],
            top: Vec::new(),
        }];
        let out = render::render_report(
            "g",
            "rust",
            &results,
            &ReportMeta {
                cached: false,
                generated_at: "t",
            },
        );
        assert!(out.contains("### x: use"));
    }
}

#[cfg(test)]
mod regression {
    use super::*;
    use crate::scout::types::{Candidate, Verdict};
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Fixture {
        id: String,
        part: PartSpec,
        expected: Vec<String>,
        #[serde(default)]
        expect_verdict: Option<Verdict>,
        #[serde(default)]
        expect_verdict_not: Option<Verdict>,
        pool: Vec<Candidate>,
    }

    /// The clock of the recorded regression set (2026-11-28T00:00:00Z).
    const FIXED_NOW: i64 = 1_795_824_000_000;

    /// The after column of Node `regression/PRECISION.md`: (case, best name, verdict).
    const PRECISION_AFTER: [(&str, &str, Verdict); 15] = [
        ("demo-file-text-search", "grep-searcher", Verdict::Kitbash),
        ("demo-code-emitter", "quote", Verdict::Borrow),
        ("demo-source-analysis", "oxc_parser", Verdict::Borrow),
        ("pdf-parser", "lopdf", Verdict::Kitbash),
        ("flate-decode", "flate2", Verdict::Borrow),
        ("fuzzy-matcher", "skim", Verdict::Borrow),
        ("json-serde", "serde_json", Verdict::Borrow),
        ("cron-schedule", "cron", Verdict::Borrow),
        ("date-time", "time", Verdict::Borrow),
        ("regex", "regex", Verdict::Borrow),
        ("arg-parse", "clap", Verdict::Borrow),
        ("toml-config", "toml", Verdict::Kitbash),
        ("node-yaml", "yaml", Verdict::Kitbash),
        ("node-fuzzy-search", "fuzzysort", Verdict::Borrow),
        ("node-glob", "micromatch", Verdict::Kitbash),
    ];

    fn fixtures() -> Vec<Fixture> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("reuse-scout");
        let mut out: Vec<Fixture> = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("fixtures dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("project-") || name.starts_with("library-") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("fixture text");
            out.push(serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display())));
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// The 15 recorded Node answers, scored by the Rust port: every best candidate and verdict matches the Node table.
    #[test]
    fn recorded_regression_set_matches_node_scoring() {
        let fixtures = fixtures();
        assert_eq!(fixtures.len(), 15);
        let allow = policy::default_allow();
        let mut hits = 0usize;
        for f in &fixtures {
            let scored: Vec<_> = f
                .pool
                .iter()
                .map(|c| score::score_candidate(c, &f.part, &allow, FIXED_NOW))
                .collect();
            let result = decide(&f.part, &scored);
            let best = result.top.first().map_or("-", |c| c.name.as_str());
            let want = PRECISION_AFTER
                .iter()
                .find(|(id, _, _)| *id == f.id)
                .unwrap_or_else(|| panic!("no table row for {}", f.id));
            assert_eq!(
                (best, result.verdict),
                (want.1, want.2),
                "{}: got {best} {:?}",
                f.id,
                result.verdict
            );
            let verdict_ok = f.expect_verdict.is_none_or(|v| v == result.verdict)
                && f.expect_verdict_not.is_none_or(|v| v != result.verdict);
            if f.expected.iter().any(|n| n.eq_ignore_ascii_case(best)) && verdict_ok {
                hits += 1;
            }
        }
        assert_eq!(hits, 14, "Node precision after the new scorer: 14/15");
    }

    #[test]
    fn args_check_tables_all_errors() {
        let ok = |goal: &str, parts: Option<Vec<PartSpec>>, project: Option<&str>| {
            Args {
                goal: goal.into(),
                stack: None,
                parts,
                project: project.map(str::to_owned),
                running_version: None,
            }
            .check()
        };
        let p = |n: &str, r: &str| PartSpec {
            name: n.into(),
            role: r.into(),
            candidates: None,
        };
        assert_eq!(ok("g", None, None), Ok(()));
        assert_eq!(ok(" ", None, None), Err("goal is empty".into()));
        assert_eq!(
            ok("g", Some(vec![p("a", "b")]), Some("o/r")),
            Err("give project or parts, not both".into())
        );
        assert_eq!(ok("g", Some(vec![]), Some("o/r")), Ok(()));
        assert_eq!(
            ok("g", Some(vec![p("a", "b"); 7]), None),
            Err("at most 6 parts (got 7)".into())
        );
        assert_eq!(ok("g", Some(vec![p("a", "b"); 6]), None), Ok(()));
        assert_eq!(
            ok("g", Some(vec![p("", "b")]), None),
            Err("each part needs a name and a role".into())
        );
        assert_eq!(
            ok("g", Some(vec![p("a", " ")]), None),
            Err("each part needs a name and a role".into())
        );
    }

    #[test]
    fn query_helpers_exact_strings() {
        assert_eq!(short_query("a b c d e", 3), "a b c");
        assert_eq!(short_query("a b", 5), "a b");
        let part = PartSpec {
            name: "PDF tool".into(),
            role: "Read PDFs. ".into(),
            candidates: None,
        };
        assert_eq!(
            repo_question(&part, "rust"),
            "Which open-source GitHub repositories implement PDF tool for rust projects? The part must Read PDFs. Reply with one github.com repository URL per line and no commentary."
        );
        let part = PartSpec {
            name: "x".into(),
            role: "r.\n".into(),
            candidates: None,
        };
        assert!(repo_question(&part, "node").contains("The part must r."));
    }

    #[test]
    fn unique_candidates_prefers_named_and_dedupes_by_key() {
        let c = |name: &str, named: bool, repo: Option<&str>| Candidate {
            source: types::Source::Crates,
            name: name.into(),
            url: format!("u/{name}"),
            repo: repo.map(str::to_owned),
            named: named.then_some(true),
            ..Candidate::default()
        };
        let out = unique_candidates(vec![
            c("A", false, None),
            c("a", false, None),
            c("B", true, Some("O/R")),
            c("other", false, Some("o/r")),
            c("C", true, None),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].name, "A");
        assert_eq!(out[1].name, "B");
        assert_eq!(out[1].named, Some(true));
        assert_eq!(out[2].name, "C");
        // a named duplicate replaces a searched one and is marked named.
        let out = unique_candidates(vec![c("A", false, None), c("a", true, None)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].named, Some(true));
        assert_eq!(out[0].name, "a");
        // a searched duplicate never replaces a named one.
        let out = unique_candidates(vec![c("A", true, None), c("a", false, None)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "A");
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one async test covers the enrich selection and limits"
    )]
    async fn with_facts_chooses_named_good_non_named_and_reports_failures() {
        use crate::scout::sources::Bases;
        use wiremock::matchers::{method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let uri = server.uri();
        let bases = Bases {
            crates: uri.clone(),
            npm: uri.clone(),
            pypi: uri.clone(),
            github: uri.clone(),
            raw: uri.clone(),
            docs_rs: uri,
        };
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v1/crates/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"crate": {}})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/failnpm$"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let scout = ReuseScout {
            sources: Sources::new(bases, dir.path().to_path_buf()),
            web: Arc::new(NoWeb),
            agent_dir: dir.path().to_path_buf(),
            fixed_now: Some(1_000),
        };
        let cr = |name: &str, source: types::Source, named: bool, verified: bool, mut extra: Candidate| {
            extra.name = name.into();
            extra.source = source;
            extra.named = named.then_some(true);
            extra.verified = verified;
            if extra.license.is_none() {
                extra.license = Some("MIT".into());
            }
            if extra.url.is_empty() {
                extra.url = "u".into();
            }
            extra
        };
        let cands = vec![
            cr(
                "named-good",
                types::Source::Crates,
                true,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "named-bad",
                types::Source::Crates,
                true,
                false,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-1",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "unverified",
                types::Source::Crates,
                false,
                false,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "dropped",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    drop_reason: Some("x".into()),
                    ..Candidate::default()
                },
            ),
            cr(
                "archived",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    archived: Some(true),
                    ..Candidate::default()
                },
            ),
            cr(
                "gpl",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    license: Some("GPL-3.0-only".into()),
                    ..Candidate::default()
                },
            ),
            cr(
                "failnpm",
                types::Source::Npm,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-2",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-3",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-4",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-5",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
            cr(
                "plain-6",
                types::Source::Crates,
                false,
                true,
                Candidate {
                    url: "u".into(),
                    ..Candidate::default()
                },
            ),
        ];
        let part = PartSpec {
            name: "pdf parser".into(),
            role: "read pdf".into(),
            candidates: None,
        };
        let mut notes = Vec::new();
        let hinted = HashSet::new();
        let out = scout
            .with_facts(
                cands,
                &part,
                &hinted,
                &policy::default_allow(),
                1_000,
                &mut notes,
                &CancelToken::new(),
            )
            .await;
        assert!(out[0].facts.is_some(), "named verified candidate is always enriched");
        assert!(out[1].facts.is_none(), "named but unverified is not enriched");
        assert!(out[2].facts.is_some(), "verified allowed non-named is enriched");
        assert!(out[3].facts.is_none(), "unverified is not enriched");
        assert!(out[4].facts.is_none(), "dropped is not enriched");
        assert!(out[5].facts.is_none(), "archived is not enriched");
        assert!(out[6].facts.is_none(), "license not allowed is not enriched");
        assert!(out[7].facts.is_some(), "npm enrich attempted, even though it failed");
        // FACTS_NON_NAMED is 6: plain-1, failnpm, plain-2..plain-5 are picked; plain-6 is not.
        assert!(out[8].facts.is_some());
        assert!(out[9].facts.is_some());
        assert!(out[10].facts.is_some());
        assert!(out[11].facts.is_some());
        assert!(out[12].facts.is_none(), "seventh non-named candidate is not enriched");
        assert!(notes.iter().any(|n| n == "facts lookup failed"), "{notes:?}");
        // Dependents are only asked for the first four Crates picks (named-good + plain-1 + plain-2 + plain-3).
        let requests = server.received_requests().await.unwrap();
        let revs: Vec<String> = requests
            .iter()
            .filter_map(|r| r.url.path().strip_prefix("/api/v1/crates/").map(str::to_owned))
            .filter(|p| p.ends_with("/reverse_dependencies"))
            .collect();
        assert_eq!(revs.len(), 4, "{revs:?}");
        assert!(
            revs.iter().all(|p| !p.starts_with("failnpm")
                && !p.starts_with("plain-4")
                && !p.starts_with("plain-5")
                && !p.starts_with("plain-6")),
            "{revs:?}"
        );
    }

    #[tokio::test]
    async fn now_uses_the_fixed_clock_or_the_wall_clock() {
        let make = |fixed_now| ReuseScout {
            sources: Sources::new(Bases::default(), PathBuf::new()),
            web: Arc::new(NoWeb),
            agent_dir: PathBuf::new(),
            fixed_now,
        };
        let wall = make(None).now();
        assert!(wall > 1_700_000_000_000 && wall < 2_000_000_000_000, "{wall}");
        assert_eq!(make(Some(1_234)).now(), 1_234);
    }

    #[tokio::test]
    async fn verify_named_sources_return_the_exact_candidate_fields() {
        use crate::scout::sources::Bases;
        use wiremock::matchers::{method, path as path_match};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let uri = server.uri();
        let bases = Bases {
            crates: uri.clone(),
            npm: uri.clone(),
            pypi: uri.clone(),
            github: uri.clone(),
            raw: uri.clone(),
            docs_rs: uri,
        };
        for (path, body) in [
            (
                "/api/v1/crates/foo",
                json!({
                    "crate": {"description": "crate desc", "downloads": 5, "newest_version": "1.0",
                              "repository": "https://github.com/o/c"},
                    "versions": [{"num": "1.0", "license": "MIT", "created_at": "2026-01-01T00:00:00Z"}]
                }),
            ),
            (
                "/foo",
                json!({"description": "npm desc", "dist-tags": {"latest": "1.0"},
                       "versions": {"1.0": {"license": "MIT"}}, "time": {"1.0": "2026-01-01T00:00:00Z"}}),
            ),
            (
                "/pypi/foo/json",
                json!({"info": {"summary": "pypi desc", "license": "MIT"}, "releases": {}}),
            ),
            (
                "/repos/o/r",
                json!({"full_name": "o/r", "html_url": "https://github.com/o/r"}),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path_match(path))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        let dir = tempfile::tempdir().unwrap();
        let scout = ReuseScout {
            sources: Sources::new(bases, dir.path().to_path_buf()),
            web: Arc::new(NoWeb),
            agent_dir: dir.path().to_path_buf(),
            fixed_now: Some(1_000),
        };
        let cancel = CancelToken::new();
        let c = scout.verify_named("foo", "rust", &cancel).await;
        assert!(c.verified);
        assert_eq!(c.source, types::Source::Crates);
        assert_eq!(c.name, "foo");
        assert_eq!(c.url, "https://crates.io/crates/foo");
        assert_eq!(c.description.as_deref(), Some("crate desc"));
        let c = scout.verify_named("foo", "node", &cancel).await;
        assert!(c.verified);
        assert_eq!(c.source, types::Source::Npm);
        assert_eq!(c.name, "foo");
        assert_eq!(c.url, "https://www.npmjs.com/package/foo");
        assert_eq!(c.description.as_deref(), Some("npm desc"));
        let c = scout.verify_named("foo", "python", &cancel).await;
        assert!(c.verified);
        assert_eq!(c.source, types::Source::Pypi);
        assert_eq!(c.name, "foo");
        assert_eq!(c.url, "https://pypi.org/project/foo/");
        assert_eq!(c.description.as_deref(), Some("pypi desc"));
        let c = scout.verify_named("https://github.com/o/r", "rust", &cancel).await;
        assert!(c.verified);
        assert_eq!(c.source, types::Source::Github);
        assert_eq!(c.name, "o/r");
        assert_eq!(c.url, "https://github.com/o/r");
        let c = scout.verify_named("weird", "go", &cancel).await;
        assert!(!c.verified);
        assert_eq!(c.source, types::Source::Github);
        assert_eq!(c.name, "weird");
        assert_eq!(c.url, "weird");
        assert_eq!(c.drop_reason.as_deref(), Some("not applicable to this stack"));
    }
}
