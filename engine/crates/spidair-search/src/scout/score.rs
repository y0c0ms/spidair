//! Deterministic scoring of one candidate against one part: the port of Node `score.ts`. Pure: the clock is passed in.

#![expect(
    clippy::cast_precision_loss,
    reason = "counts and stars become f64 for the Node log-scale formulas"
)]

use std::collections::HashSet;

use super::concepts::{
    concepts_of, doc_text_of, head_concept_of, measured_concepts_of, name_concepts, purpose_text_of,
};
use super::policy::license_allowed;
use super::time::parse_iso_date_ms;
use super::types::{Candidate, CandidateFacts, PartSpec, ScoredCandidate};

/// Milliseconds in a day.
const DAY_MS: i64 = 86_400_000;

/// Words dropped from keywords (Node `STOPWORDS`).
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "your", "our", "use", "uses", "using", "part", "one",
    "each", "must",
];

/// Lowercase tokens of a text: length >= 3, minus stopwords, deduplicated, in order.
fn tokens_of(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.len() >= 3 && !STOPWORDS.contains(&token) && !out.iter().any(|t| t == token) {
            out.push(token.to_owned());
        }
    }
    out
}

/// Lowercase keywords of name + role: tokens of length >= 3, minus stopwords, deduplicated.
pub(crate) fn keywords_of(part: &PartSpec) -> Vec<String> {
    tokens_of(&format!("{} {}", part.name, part.role))
}

/// Keywords of the part's name: what the part is called. Used for registry and GitHub queries.
pub(crate) fn name_keywords_of(part: &PartSpec) -> Vec<String> {
    tokens_of(&part.name)
}

/// Keywords of the part's role that the name does not already have.
#[cfg(test)]
pub(crate) fn role_keywords_of(part: &PartSpec) -> Vec<String> {
    let name: HashSet<String> = name_keywords_of(part).into_iter().collect();
    tokens_of(&part.role)
        .into_iter()
        .filter(|k| !name.contains(k))
        .collect()
}

/// The concepts a candidate must cover: the role's measured concepts, or the name's when the role has none.
fn role_of(part: &PartSpec) -> Vec<String> {
    let role = measured_concepts_of(part);
    if role.is_empty() { name_concepts(part) } else { role }
}

/// Share of the role's concepts that the text has: |R ∩ S| / |R|, 0 when the role is empty.
fn coverage(role: &[String], concepts: &[String]) -> f64 {
    if role.is_empty() {
        return 0.0;
    }
    let found: HashSet<&String> = concepts.iter().collect();
    let hit = role.iter().filter(|r| found.contains(r)).count();
    hit as f64 / role.len() as f64
}

fn clamp01(x: f64) -> f64 {
    x.clamp(0.0, 1.0)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Coverage of the role by each sampled dependent: its own name, description, keywords and categories.
fn dependent_coverages(facts: Option<&CandidateFacts>, role: &[String]) -> Vec<f64> {
    facts
        .and_then(|f| f.dependents.as_ref())
        .map(|deps| {
            deps.iter()
                .map(|dep| {
                    let text = format!(
                        "{} {} {} {}",
                        dep.name,
                        dep.description.as_deref().unwrap_or(""),
                        dep.keywords.join(" "),
                        dep.categories.join(" ")
                    );
                    coverage(role, &concepts_of(&text))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The purpose measures of one candidate for one part (Node `PurposeOf`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PurposeOf {
    /// 0..1 share of the role's concepts in the candidate's purpose text.
    pub(crate) purpose: f64,
    /// True when the purpose text has the part's head concept; absent when the part has no head.
    pub(crate) head_covered: Option<bool>,
    /// 0..1 share of the role's concepts in its README and docs.rs items; absent when neither is known.
    pub(crate) doc: Option<f64>,
    /// 0..1 mean role coverage of its sampled dependents; absent when none are sampled.
    pub(crate) dependent_fit: Option<f64>,
    /// 0..1 dependentFit above purpose: a helper of role-fitting dependents, not a solution.
    pub(crate) adjacency: f64,
}

/// What the candidate does, measured as concept coverage of the part's role.
pub(crate) fn purpose_of(c: &Candidate, part: &PartSpec) -> PurposeOf {
    let role = role_of(part);
    let purpose_concepts = concepts_of(&purpose_text_of(c));
    let purpose = coverage(&role, &purpose_concepts);
    let head = head_concept_of(part);
    let head_covered = head.map(|h| purpose_concepts.contains(&h));
    let facts = c.facts.as_ref();
    let doc = facts
        .filter(|f| f.readme.is_some() || f.doc_items.is_some())
        .map(|_| coverage(&role, &concepts_of(&doc_text_of(c))));
    let covered = dependent_coverages(facts, &role);
    let dependent_fit = if covered.is_empty() {
        None
    } else {
        Some(covered.iter().sum::<f64>() / covered.len() as f64)
    };
    let adjacency = dependent_fit.map_or(0.0, |d| clamp01(d - purpose));
    PurposeOf {
        purpose,
        head_covered,
        doc,
        dependent_fit,
        adjacency,
    }
}

/// Fit from the purpose measures: purpose alone, or 0.6 purpose + 0.4 doc; halved without the head; halved for adjacency.
fn fit_from(p: &PurposeOf) -> f64 {
    let base = match p.doc {
        Some(doc) => 0.6 * p.purpose + 0.4 * doc,
        None => p.purpose,
    };
    let head_factor = if p.head_covered == Some(false) { 0.5 } else { 1.0 };
    round2(base * head_factor * (1.0 - 0.5 * p.adjacency))
}

/// Fit 0..1 (2 decimals): how well the candidate's purpose, documentation and dependents fit the part's role.
#[cfg(test)]
pub(crate) fn fit_of(c: &Candidate, part: &PartSpec) -> f64 {
    fit_from(&purpose_of(c, part))
}

/// True when the last release is within 365 days of `now` (epoch milliseconds).
pub(crate) fn is_maintained(last_release: Option<&str>, now: i64) -> bool {
    last_release
        .and_then(parse_iso_date_ms)
        .is_some_and(|t| now - t <= 365 * DAY_MS)
}

/// Scores one candidate. `ctx.now` is epoch milliseconds.
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "the score is the Node formula in one place, with its reasons in order"
)]
pub(crate) fn score_candidate(c: &Candidate, part: &PartSpec, allow: &[String], now: i64) -> ScoredCandidate {
    let license_ok = license_allowed(c.license.as_deref(), allow);
    let maintained = is_maintained(c.last_release.as_deref(), now);
    let mut reasons: Vec<String> = Vec::new();

    let unusable = !c.verified || c.drop_reason.is_some() || c.archived == Some(true) || !license_ok;
    if !c.verified {
        reasons.push("not verified".to_owned());
    }
    if let Some(reason) = &c.drop_reason {
        reasons.push(format!("dropped: {reason}"));
    }
    if c.archived == Some(true) {
        reasons.push("archived".to_owned());
    }
    if !license_ok {
        reasons.push(format!(
            "license not allowed: {}",
            c.license.as_deref().unwrap_or("unknown")
        ));
    }
    if unusable {
        return ScoredCandidate {
            candidate: c.clone(),
            score: 0.0,
            fit: 0.0,
            purpose: None,
            head_covered: None,
            adjacency: None,
            dependent_fit: None,
            maintained,
            license_ok,
            reasons,
        };
    }

    let p = purpose_of(c, part);
    let fit = fit_from(&p);
    let facts = c.facts.as_ref();

    // Popularity on a log scale: stars saturate at 10^4, downloads at 10^9.
    let stars = c.stars.unwrap_or(0) as f64;
    let downloads = c.downloads.unwrap_or(0) as f64;
    let popularity = ((1.0 + stars).log10() / 4.0)
        .max((1.0 + downloads).log10() / 9.0)
        .min(1.0);
    let fork_score = if c.fork == Some(true) { 0.0 } else { 1.0 };
    let dependents_total = facts.and_then(|f| f.dependents_total);
    let used_by = dependents_total.map_or(0.0, |total| {
        p.dependent_fit.unwrap_or(0.0) * ((1.0 + total as f64).log10() / 5.0).min(1.0)
    });
    let gemini = facts.and_then(|f| f.gemini_hinted) == Some(true) && p.purpose >= 0.5;
    let gemini_bonus = if gemini { 0.05 } else { 0.0 };
    let raw = 0.45 * fit
        + 0.15 * if maintained { 1.0 } else { 0.0 }
        + 0.2 * popularity
        + 0.1 * fork_score
        + 0.1 * used_by
        + gemini_bonus;
    let score = (raw.min(1.0) * 1000.0).round() / 1000.0;

    if c.is_named() {
        reasons.push("named by the caller, verified live".to_owned());
    }
    reasons.push(format!("license {}", c.license.as_deref().unwrap_or("unknown")));
    if let Some(last) = &c.last_release {
        let day = &last[..last.len().min(10)];
        if maintained {
            reasons.push(format!("last release {day}"));
        } else {
            reasons.push(format!("stale: last release {day}"));
        }
    }
    reasons.push(format!("fit {fit:.2}"));
    reasons.push(format!("purpose {:.2}", p.purpose));
    if let Some(doc) = p.doc {
        reasons.push(format!("doc {doc:.2}"));
    }
    if p.head_covered == Some(false)
        && let Some(head) = head_concept_of(part)
    {
        reasons.push(format!("does not cover the head of the part: {head}"));
    }
    if p.adjacency >= 0.5 {
        reasons.push("adjacent: used by dependents that fit the role, but it does not do the role itself".to_owned());
    }
    if let (Some(dep_fit), Some(total)) = (p.dependent_fit, dependents_total)
        && dep_fit >= 0.5
    {
        let role = role_of(part);
        let fitting = dependent_coverages(facts, &role).iter().filter(|x| **x >= 0.5).count();
        reasons.push(format!("used by {fitting} fitting dependents (of {total})"));
    }
    if gemini {
        reasons.push("corroborated by Gemini".to_owned());
    }
    if c.fork == Some(true) {
        reasons.push("fork".to_owned());
    }

    ScoredCandidate {
        candidate: c.clone(),
        score,
        fit,
        purpose: Some(p.purpose),
        head_covered: p.head_covered,
        adjacency: Some(p.adjacency),
        dependent_fit: p.dependent_fit,
        maintained,
        license_ok,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::types::{CandidateFacts, DependentFact, Source};

    fn base() -> Candidate {
        Candidate {
            source: Source::Crates,
            name: "pdf-extract".into(),
            url: "https://crates.io/crates/pdf-extract".into(),
            description: Some("Extract text from PDF files".into()),
            license: Some("MIT".into()),
            last_release: Some("2025-11-02".into()),
            downloads: Some(100_000),
            verified: true,
            ..Candidate::default()
        }
    }

    fn cand(name: &str, description: &str) -> Candidate {
        Candidate {
            name: name.into(),
            description: Some(description.into()),
            ..base()
        }
    }

    fn part(name: &str, role: &str) -> PartSpec {
        PartSpec {
            name: name.into(),
            role: role.into(),
            candidates: None,
        }
    }

    #[test]
    fn keywords_and_fit_follow_node() {
        let p = part("PDF text extraction", "Extract the text layer from each page.");
        assert_eq!(
            keywords_of(&p),
            ["pdf", "text", "extraction", "extract", "layer", "page"]
        );
        assert_eq!(name_keywords_of(&p), ["pdf", "text", "extraction"]);
        assert_eq!(role_keywords_of(&p), ["extract", "layer", "page"]);
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let allow = vec!["MIT".to_owned(), "Apache-2.0".to_owned()];
        let s = score_candidate(&base(), &p, &allow, now);
        assert_eq!(s.purpose, Some(0.5));
        assert_eq!(s.fit, 0.5);
        assert_eq!(s.adjacency, Some(0.0));
        assert!(s.license_ok && s.maintained);
        assert!(s.reasons.iter().any(|r| r == "license MIT"));
        assert!(s.reasons.iter().any(|r| r == "last release 2025-11-02"));
        assert!(s.reasons.iter().any(|r| r == "fit 0.50"));
        assert!(s.reasons.iter().any(|r| r == "purpose 0.50"));
    }

    #[test]
    fn head_concept_and_doc_weighing() {
        let p = part(
            "TypeScript analysis",
            "parse a TypeScript extension file and walk its AST",
        );
        let oxc = {
            let mut c = cand("oxc_parser", "JavaScript and TypeScript parser");
            c.facts = Some(CandidateFacts {
                keywords: vec!["parser".into(), "typescript".into(), "ast".into()],
                readme: Some("Parse TypeScript and walk its AST".into()),
                fetched_at: 0,
                ..Default::default()
            });
            c
        };
        let purpose = purpose_of(&oxc, &p);
        assert!((purpose.purpose - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(purpose.head_covered, Some(true));
        assert_eq!(purpose.doc, Some(1.0));
        assert_eq!(fit_of(&oxc, &p), 0.8);
    }

    #[test]
    fn adjacency_and_dependents() {
        let p = part(
            "code emitter",
            "generate Rust code and a plugin scaffold from the analysis",
        );
        let syn = {
            let mut c = cand("syn", "Parser for Rust source code");
            c.facts = Some(CandidateFacts {
                dependents: Some(vec![
                    DependentFact {
                        name: "derive-builder-gen".into(),
                        description: Some(
                            "Derive macro that generates builder impls from the analysis of a struct".into(),
                        ),
                        ..Default::default()
                    },
                    DependentFact {
                        name: "impl-gen".into(),
                        description: Some("Procedural macro that generates an impl plugin scaffold".into()),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            });
            c
        };
        let purpose = purpose_of(&syn, &p);
        assert_eq!(purpose.purpose, 0.0);
        assert_eq!(purpose.head_covered, Some(false));
        assert_eq!(purpose.dependent_fit, Some(1.0));
        assert_eq!(purpose.adjacency, 1.0);
        assert_eq!(fit_of(&syn, &p), 0.0);
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let s = score_candidate(&syn, &p, &["MIT".to_owned()], now);
        assert!(s.reasons.iter().any(|r| r.starts_with("adjacent:")));
    }

    #[test]
    fn unusable_candidates_score_zero_with_reasons() {
        let p = part("PDF parser", "read PDF objects");
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let allow = vec!["MIT".to_owned()];
        let archived = Candidate {
            archived: Some(true),
            ..base()
        };
        let s = score_candidate(&archived, &p, &allow, now);
        assert_eq!(s.score, 0.0);
        assert!(s.reasons.iter().any(|r| r == "archived"));
        let gpl = Candidate {
            license: Some("GPL-3.0-only".into()),
            ..base()
        };
        let s = score_candidate(&gpl, &p, &allow, now);
        assert_eq!(s.score, 0.0);
        assert!(s.reasons.iter().any(|r| r == "license not allowed: GPL-3.0-only"));
    }

    #[test]
    fn every_unusable_reason_zeroes_the_score() {
        let p = part("zip archive", "read zip archive");
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let allow = vec!["MIT".to_owned()];
        let cases = vec![
            (
                Candidate {
                    verified: false,
                    ..base()
                },
                "not verified",
            ),
            (
                Candidate {
                    drop_reason: Some("dead".into()),
                    ..base()
                },
                "dropped: dead",
            ),
            (
                Candidate {
                    archived: Some(true),
                    ..base()
                },
                "archived",
            ),
            (
                Candidate {
                    license: Some("GPL-3.0-only".into()),
                    ..base()
                },
                "license not allowed: GPL-3.0-only",
            ),
        ];
        for (c, reason) in cases {
            let s = score_candidate(&c, &p, &allow, now);
            assert_eq!(s.score, 0.0, "{reason}");
            assert_eq!(s.fit, 0.0, "{reason}");
            assert!(s.reasons.iter().any(|r| r == reason), "{reason}: {:?}", s.reasons);
        }
        let ok = Candidate {
            archived: Some(false),
            ..base()
        };
        assert!(score_candidate(&ok, &p, &allow, now).score > 0.0);
    }

    #[test]
    fn score_formula_exact_popularity_forks_and_used_by() {
        let p = part("zip archive", "read zip archive");
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let allow = vec!["MIT".to_owned()];
        let exact = |stars: Option<u64>, downloads: Option<u64>, fork: Option<bool>, facts: Option<CandidateFacts>| {
            let c = Candidate {
                name: "zip-archive".into(),
                description: Some("read zip archive".into()),
                stars,
                downloads,
                fork,
                facts,
                ..base()
            };
            score_candidate(&c, &p, &allow, now)
        };
        // stars 99: popularity = log10(100)/4 = 0.5; fit=1, maintained, not a fork.
        let s = exact(Some(99), Some(0), None, None);
        assert_eq!(s.fit, 1.0);
        assert_eq!(s.purpose, Some(1.0));
        assert_eq!(s.score, 0.8);
        // stars 9: popularity = log10(10)/4 = 0.25, so score = 0.45 + 0.15 + 0.05 + 0.1 = 0.75.
        assert_eq!(exact(Some(9), Some(0), None, None).score, 0.75);
        // downloads 1: popularity = log10(2)/9; score rounds to 0.707.
        assert_eq!(exact(None, Some(1), None, None).score, 0.707);
        // downloads 999 999 999: popularity = log10(1e9)/9 = 1; score = 0.9.
        assert_eq!(exact(None, Some(999_999_999), None, None).score, 0.9);
        // a fork loses the 0.1 fork score and adds the fork reason.
        let fork = exact(Some(99), Some(0), Some(true), None);
        assert_eq!(fork.score, 0.7);
        assert!(fork.reasons.iter().any(|r| r == "fork"));
        // used_by: 1 fitting dependent and 999 999 999 dependents total → popularity 1.0 for used_by.
        let mut facts = CandidateFacts {
            dependents_total: Some(999_999_999),
            dependents: Some(vec![DependentFact {
                name: "zip-archive-tool".into(),
                description: Some("read zip archive".into()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let s = exact(Some(99), Some(0), None, Some(facts.clone()));
        assert_eq!(s.score, 0.9);
        assert!(
            s.reasons
                .iter()
                .any(|r| r == "used by 1 fitting dependents (of 999999999)"),
            "{:?}",
            s.reasons
        );
        facts.dependents_total = Some(1);
        let s = exact(Some(99), Some(0), None, Some(facts));
        assert!(
            s.reasons.iter().any(|r| r.starts_with("used by 1 fitting dependents")),
            "{:?}",
            s.reasons
        );
    }

    #[test]
    fn gemini_bonus_needs_half_purpose_and_head_reason_has_both_sides() {
        let p = part("zip archive", "parse archive");
        let now = parse_iso_date_ms("2026-01-01T00:00:00Z").unwrap();
        let allow = vec!["MIT".to_owned()];
        // role concepts are parse and archive; the name has archive (the head). Description "archive" covers 1/2,
        // keeps the head, fit 0.5, maintained; stars/downloads 0, fork score 1, Gemini bonus 0.05.
        // raw = .45*.5 + .15 + 0 + .1 + .05 = .525.
        let half = score_candidate(
            &Candidate {
                name: "zip-archive".into(),
                description: Some("archive".into()),
                stars: Some(0),
                downloads: Some(0),
                facts: Some(CandidateFacts {
                    gemini_hinted: Some(true),
                    ..Default::default()
                }),
                ..base()
            },
            &p,
            &allow,
            now,
        );
        assert_eq!(half.purpose, Some(0.5));
        assert_eq!(half.head_covered, Some(true));
        assert_eq!(half.fit, 0.5);
        assert_eq!(half.score, 0.525);
        assert!(half.reasons.iter().any(|r| r == "corroborated by Gemini"));
        assert!(!half.reasons.iter().any(|r| r.starts_with("does not cover the head")));
        // purpose 0.25 (4 role concepts, 1 found): no bonus and no Gemini reason.
        let p4 = part("parse document json xml", "parse document json xml");
        let low = score_candidate(
            &Candidate {
                name: "zzz".into(),
                description: Some("parse".into()),
                stars: Some(0),
                downloads: Some(0),
                facts: Some(CandidateFacts {
                    gemini_hinted: Some(true),
                    ..Default::default()
                }),
                ..base()
            },
            &p4,
            &allow,
            now,
        );
        assert_eq!(low.purpose, Some(0.25));
        assert!(
            !low.reasons.iter().any(|r| r == "corroborated by Gemini"),
            "{:?}",
            low.reasons
        );
        // The head is the part name's last concept in the role (archive here). A candidate whose purpose text
        // has only parse leaves it uncovered: purpose 0.5, fit halved to 0.25, and the head reason is added.
        let uncovered = score_candidate(
            &Candidate {
                name: "zzz".into(),
                description: Some("parse".into()),
                stars: Some(0),
                downloads: Some(0),
                ..base()
            },
            &p,
            &allow,
            now,
        );
        assert_eq!(uncovered.purpose, Some(0.5));
        assert_eq!(uncovered.head_covered, Some(false));
        assert_eq!(uncovered.fit, 0.25);
        assert!(
            uncovered
                .reasons
                .iter()
                .any(|r| r.contains("does not cover the head of the part: archiv")),
            "{:?}",
            uncovered.reasons
        );
    }

    #[test]
    fn fit_from_halves_head_and_adjacency_exactly() {
        let p = PurposeOf {
            purpose: 0.8,
            head_covered: Some(false),
            doc: Some(0.5),
            dependent_fit: Some(0.8),
            adjacency: 0.4,
        };
        // base = 0.6*0.8 + 0.4*0.5 = 0.68; *0.5 head; *(1 - 0.5*0.4) = *0.8 → 0.272.
        assert_eq!(fit_from(&p), 0.27);
        let head_true = PurposeOf {
            head_covered: Some(true),
            ..p
        };
        assert_eq!(fit_from(&head_true), 0.54);
        let no_doc = PurposeOf {
            purpose: 0.8,
            head_covered: Some(false),
            doc: None,
            dependent_fit: Some(0.8),
            adjacency: 0.0,
        };
        assert_eq!(fit_from(&no_doc), 0.4);
    }
}
