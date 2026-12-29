//! Verdict model: use / adapt / write yourself per part, from the scored candidates. Port of Node `verdict.ts`.

use super::types::{PartResult, PartSpec, ScoredCandidate, Verdict};

/// Hard-domain terms (Node `HARD_DOMAINS`).
pub(crate) const HARD_DOMAINS: &[&str] = &[
    "pdf",
    "timezone",
    "time zone",
    "tz",
    "oauth",
    "unicode",
    "codec",
    "encoding",
    "tls",
    "crypto",
    "certificate",
    "jwt",
    "zip",
    "font",
    "mime",
    "xml",
    "parser",
    "image",
];

/// True when `term` starts a word in `text` (`(^|[^a-z0-9])term` in Node).
fn term_starts_word(text: &str, term: &str) -> bool {
    let bytes = text.as_bytes();
    let lowered = term.to_ascii_lowercase();
    for (at, _) in text.match_indices(&lowered) {
        if at == 0 || !bytes[at - 1].is_ascii_alphanumeric() {
            return true;
        }
    }
    false
}

/// True when a hard-domain term starts a word in the part's name or role.
pub(crate) fn is_hard_domain(part: &PartSpec) -> bool {
    let text = format!("{} {}", part.name, part.role).to_ascii_lowercase();
    HARD_DOMAINS.iter().any(|term| term_starts_word(&text, term))
}

/// Credible: popular enough to use as is (100+ stars or 5000+ downloads), or a close fit that is maintained.
pub(crate) fn is_credible(c: &ScoredCandidate) -> bool {
    c.stars.unwrap_or(0) >= 100 || c.downloads.unwrap_or(0) >= 5000 || (c.fit >= 0.5 && c.maintained)
}

/// Usable named candidates (caller-named and verified) rank first, then search-found ones; each group by score desc.
/// Stable on equal scores.
pub(crate) fn rank_candidates(scored: &[ScoredCandidate]) -> Vec<ScoredCandidate> {
    let usable: Vec<ScoredCandidate> = scored.iter().filter(|c| c.score > 0.0).cloned().collect();
    let mut named: Vec<ScoredCandidate> = usable.iter().filter(|c| c.is_named() && c.verified).cloned().collect();
    let mut found: Vec<ScoredCandidate> = usable
        .iter()
        .filter(|c| !(c.is_named() && c.verified))
        .cloned()
        .collect();
    named.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    found.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    named.extend(found);
    named
}

/// The verdict for one part from its scored candidates. `top` holds at most 5 usable candidates.
#[expect(
    clippy::too_many_lines,
    reason = "the verdict rules are the Node cascade in one place"
)]
pub(crate) fn decide(part: &PartSpec, scored: &[ScoredCandidate]) -> PartResult {
    let mut top = rank_candidates(scored);
    top.truncate(5);
    let Some(best) = top.first() else {
        return PartResult {
            part: part.clone(),
            verdict: Verdict::Write,
            reasons: vec!["no usable candidate".to_owned()],
            top: Vec::new(),
        };
    };
    let maint = if best.maintained {
        "maintained"
    } else {
        "not maintained"
    };
    let facts = match best.purpose {
        None => format!(
            "best: {}, fit {:.2}, score {:.3}, {maint}",
            best.name, best.fit, best.score
        ),
        Some(purpose) => format!(
            "best: {}, purpose {:.2}, fit {:.2}, score {:.3}, {maint}",
            best.name, purpose, best.fit, best.score
        ),
    };
    let hard = is_hard_domain(part);
    let credible = is_credible(best);
    let covers = match best.purpose {
        Some(p) => p >= 0.5,
        None => best.fit >= 0.5,
    };
    let head_ok = match best.head_covered {
        Some(true) => true,
        Some(false) => false,
        None => best.is_named() || best.fit >= 0.6 || (hard && best.fit >= 0.3),
    };
    let helper = best.adjacency.unwrap_or(0.0) > 0.0;
    let name = &best.name;

    // use: credible, good score, not a helper, the head is covered, and the purpose covers the part's capabilities.
    if credible && best.score >= 0.6 && !helper && head_ok && covers {
        return PartResult {
            part: part.clone(),
            verdict: Verdict::Borrow,
            reasons: vec![format!("use {name}"), facts],
            top,
        };
    }
    // adapt: some fit, some purpose, or a named candidate that does not borrow.
    if best.fit >= 0.25 || best.is_named() || best.purpose.unwrap_or(0.0) >= 0.25 {
        let mut reasons: Vec<String> = Vec::new();
        if helper {
            reasons.push(format!(
                "adapt {name}: a helper used by dependents that fit the role, not a solution to it: read it, do not use it as is"
            ));
            reasons.push(facts);
        } else if best.is_named() && !covers {
            reasons.push(format!("adapt {name}"));
            reasons.push("named, but it covers only part of the role".to_owned());
            reasons.push(facts);
        } else {
            reasons.push(format!("adapt {name}"));
            reasons.push(facts);
        }
        if best.head_covered == Some(false) && !helper {
            reasons.insert(
                0,
                format!("adapt {name}: it does not cover the head of the part, so it is not used as is"),
            );
        }
        if best.fit >= 0.5 && best.score >= 0.6 {
            reasons.insert(
                0,
                "best fit covers the part but it has few stars or downloads: adapt the approach".to_owned(),
            );
        }
        return PartResult {
            part: part.clone(),
            verdict: Verdict::Kitbash,
            reasons,
            top,
        };
    }
    PartResult {
        part: part.clone(),
        verdict: Verdict::Write,
        reasons: vec!["no candidate covers the part".to_owned(), facts],
        top,
    }
}

/// The glue rule: when no part is write yourself, one synthetic part is appended as such: the wiring is ours.
pub(crate) fn glue_part() -> PartSpec {
    PartSpec {
        name: "integration glue".into(),
        role: "wire the chosen parts together for this goal".into(),
        candidates: None,
    }
}

/// Appends the integration glue part as `write yourself` when no part already is; the other verdicts stay.
pub(crate) fn enforce_write(results: &[PartResult]) -> Vec<PartResult> {
    if results.is_empty() {
        return Vec::new();
    }
    if results.iter().any(|r| r.verdict == Verdict::Write) {
        return results.to_vec();
    }
    let mut out = results.to_vec();
    out.push(PartResult {
        part: glue_part(),
        verdict: Verdict::Write,
        reasons: vec![
            "our code: the wiring of the parts above into this goal (the write that is always ours)".to_owned(),
        ],
        top: Vec::new(),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::types::{Candidate, Source};

    fn part(name: &str, role: &str) -> PartSpec {
        PartSpec {
            name: name.into(),
            role: role.into(),
            candidates: None,
        }
    }

    fn sc(name: &str, score: f64, fit: f64, patch: impl FnOnce(&mut ScoredCandidate)) -> ScoredCandidate {
        let mut c = ScoredCandidate {
            candidate: Candidate {
                source: Source::Crates,
                name: name.into(),
                url: format!("https://example.test/{name}"),
                verified: true,
                ..Candidate::default()
            },
            score,
            fit,
            purpose: None,
            head_covered: None,
            adjacency: None,
            dependent_fit: None,
            maintained: true,
            license_ok: true,
            reasons: Vec::new(),
        };
        patch(&mut c);
        c
    }

    #[test]
    fn hard_domains_match_at_word_starts() {
        assert!(is_hard_domain(&part("PDF parsing", "Read pages.")));
        assert!(is_hard_domain(&part("Time zone", "convert")));
        assert!(is_hard_domain(&part("Clock", "Read the tz database")));
        assert!(is_hard_domain(&part("Images", "resize")));
        assert!(!is_hard_domain(&part(
            "Retry backoff",
            "Retry a call with exponential backoff."
        )));
        assert!(!is_hard_domain(&part("Stimulus", "dates")));
    }

    #[test]
    fn decide_uses_the_node_thresholds() {
        let plain = part("Retry backoff", "Retry a call with exponential backoff.");
        let pdf = part("PDF parsing", "Read pages.");
        assert_eq!(
            decide(&plain, &[sc("a", 0.0, 0.9, |_| {}), sc("b", 0.0, 0.9, |_| {})]).verdict,
            Verdict::Write
        );
        assert_eq!(decide(&plain, &[]).reasons, ["no usable candidate"]);
        assert_eq!(decide(&plain, &[sc("lib", 0.6, 0.6, |_| {})]).verdict, Verdict::Borrow);
        assert_eq!(decide(&plain, &[sc("lib", 0.6, 0.5, |_| {})]).verdict, Verdict::Kitbash);
        assert_eq!(
            decide(
                &pdf,
                &[sc("pdfium", 0.6, 0.3, |c| {
                    c.purpose = Some(0.5);
                    c.stars = Some(100);
                })]
            )
            .verdict,
            Verdict::Borrow
        );
        assert_eq!(
            decide(
                &pdf,
                &[sc("pdfium", 0.2, 0.3, |c| {
                    c.purpose = Some(0.5);
                    c.stars = Some(100);
                })]
            )
            .verdict,
            Verdict::Kitbash
        );
        assert_eq!(
            decide(
                &pdf,
                &[sc("pdfium", 0.6, 0.3, |c| {
                    c.purpose = Some(0.5);
                    c.downloads = Some(2);
                    c.maintained = false;
                })]
            )
            .verdict,
            Verdict::Kitbash
        );
        assert_eq!(decide(&plain, &[sc("x", 0.3, 0.3, |_| {})]).verdict, Verdict::Kitbash);
        assert_eq!(decide(&plain, &[sc("x", 0.7, 0.45, |_| {})]).verdict, Verdict::Kitbash);
        assert_eq!(decide(&plain, &[sc("x", 0.7, 0.25, |_| {})]).verdict, Verdict::Kitbash);
        let write = decide(&plain, &[sc("x", 0.9, 0.2, |_| {})]);
        assert_eq!(write.verdict, Verdict::Write);
        assert_eq!(write.reasons[0], "no candidate covers the part");
    }

    #[test]
    fn ranking_puts_named_first_and_keeps_at_most_five() {
        let plain = part("Retry backoff", "Retry a call with exponential backoff.");
        let scored = vec![
            sc("first", 0.8, 0.6, |_| {}),
            sc("named", 0.7, 0.6, |c| c.candidate.named = Some(true)),
            sc("second", 0.8, 0.6, |_| {}),
            sc("third", 0.7, 0.6, |_| {}),
            sc("fourth", 0.65, 0.6, |_| {}),
            sc("fifth", 0.61, 0.6, |_| {}),
            sc("dead", 0.0, 0.9, |_| {}),
        ];
        let r = decide(&plain, &scored);
        assert_eq!(r.verdict, Verdict::Borrow);
        assert_eq!(r.top.len(), 5);
        assert_eq!(r.top[0].name, "named");
        assert_eq!(r.top[1].name, "first");
        assert_eq!(r.top[2].name, "second");
    }

    #[test]
    fn enforce_write_appends_glue_only_when_no_part_is_write() {
        let borrow = PartResult {
            part: part("a", "b"),
            verdict: Verdict::Borrow,
            reasons: Vec::new(),
            top: Vec::new(),
        };
        let out = enforce_write(std::slice::from_ref(&borrow));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].verdict, Verdict::Write);
        assert_eq!(out[1].part.name, "integration glue");
        let with_write = PartResult {
            verdict: Verdict::Write,
            ..borrow
        };
        assert_eq!(enforce_write(&[with_write]).len(), 1);
    }
}
