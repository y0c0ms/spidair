//! Text output of `reuse_scout`: the markdown report of the library/feature search (port of Node `render.ts`, shorter:
//! at most 5 hits per part with the verdict words use / adapt / write yourself) and of the project-change search.

use std::fmt::Write as _;

use super::types::{PartResult, ProjectHit, ScoredCandidate, Verdict};

/// When and how the report was made.
pub(crate) struct ReportMeta<'a> {
    /// True when every part came from the reply cache.
    pub(crate) cached: bool,
    /// ISO-8601 time the report was generated.
    pub(crate) generated_at: &'a str,
}

/// Markdown report of one or more parts: the split instruction is no longer a separate call; a single goal is one part.
pub(crate) fn render_report(goal: &str, stack: &str, results: &[PartResult], meta: &ReportMeta<'_>) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# reuse_scout: {goal}"));
    lines.push(String::new());
    lines.push(format!(
        "Stack: {stack} · cached: {} · generated {}",
        if meta.cached { "yes" } else { "no" },
        meta.generated_at
    ));
    for r in results {
        lines.push(String::new());
        lines.push(format!("### {}: {}", r.part.name, r.verdict.label()));
        for reason in &r.reasons {
            lines.push(format!("- {reason}"));
        }
        for c in r.top.iter().take(5) {
            lines.push(candidate_line(c));
        }
    }
    if !results.is_empty() && !results.iter().any(|r| r.verdict == Verdict::Write) {
        lines.push(String::new());
        lines.push(
            "Note: write yourself must appear at least once; no part is a write yourself, re-split the goal if this is wrong."
                .to_owned(),
        );
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// One candidate line: name, licence, last release, popularity, and why (fit and maintenance).
pub(crate) fn candidate_line(c: &ScoredCandidate) -> String {
    let date = c
        .last_release
        .as_deref()
        .map_or_else(|| "-".to_owned(), |r| r[..r.len().min(10)].to_owned());
    let pop = match (c.stars, c.downloads) {
        (Some(stars), _) => format!("{stars} stars"),
        (None, Some(downloads)) => format!("{downloads} downloads"),
        _ => "-".to_owned(),
    };
    let why = format!(
        "fit {:.2}, {}",
        c.fit,
        if c.maintained { "maintained" } else { "not maintained" }
    );
    format!(
        "- [{}]({}) · {} · last release {date} · {pop} · why: {why}",
        c.name,
        c.url,
        c.license.as_deref().unwrap_or("-")
    )
}

/// The project-change report: the repository facts, the version answer, the verdict and at most 5 hits.
#[expect(
    clippy::too_many_arguments,
    reason = "the report's pieces are all named at the call site"
)]
pub(crate) fn render_project_report(
    goal: &str,
    project: &str,
    repo_line: &str,
    version_line: &str,
    verdict: Verdict,
    verdict_reason: &str,
    hits: &[ProjectHit],
    notes: &[String],
    meta: &ReportMeta<'_>,
) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "# reuse_scout: {goal} in {project}");
    if !repo_line.is_empty() {
        let _ = writeln!(text, "{repo_line}");
    }
    if !version_line.is_empty() {
        let _ = writeln!(text, "{version_line}");
    }
    let _ = writeln!(
        text,
        "cached: {} · generated {}",
        if meta.cached { "yes" } else { "no" },
        meta.generated_at
    );
    let _ = writeln!(text);
    let _ = writeln!(text, "### Verdict: {}", verdict.label());
    let _ = writeln!(text, "- {verdict_reason}");
    for hit in hits.iter().take(5) {
        let version = hit.version.as_deref().map_or_else(String::new, |v| format!(", in {v}"));
        let title = one_line(&hit.title, 140);
        let why = one_line(&hit.why, 100);
        let _ = writeln!(
            text,
            "- {} ({}, {}{version}): {title} · why: {why}",
            hit.id, hit.kind, hit.status
        );
    }
    for note in notes {
        let _ = writeln!(text, "- {note}");
    }
    text
}

fn one_line(text: &str, max: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        joined
    } else {
        let cut: String = joined.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::types::{Candidate, PartSpec, ScoredCandidate, Source};

    fn cand() -> ScoredCandidate {
        ScoredCandidate {
            candidate: Candidate {
                source: Source::Crates,
                name: "pdf-extract".into(),
                url: "https://crates.io/crates/pdf-extract".into(),
                license: Some("MIT".into()),
                last_release: Some("2025-11-02T10:00:00Z".into()),
                downloads: Some(100_000),
                verified: true,
                ..Candidate::default()
            },
            score: 0.679,
            fit: 0.75,
            purpose: None,
            head_covered: None,
            adjacency: None,
            dependent_fit: None,
            maintained: true,
            license_ok: true,
            reasons: vec!["license MIT".into()],
        }
    }

    #[test]
    fn report_has_title_meta_verdict_and_one_line_hits() {
        let part = PartSpec {
            name: "PDF text".into(),
            role: "Extract text.".into(),
            candidates: None,
        };
        let borrow = PartResult {
            part,
            verdict: Verdict::Borrow,
            reasons: vec!["use pdf-extract".into(), "best: pdf-extract, fit 0.75".into()],
            top: vec![cand()],
        };
        let out = render_report(
            "goal",
            "rust",
            &[borrow],
            &ReportMeta {
                cached: true,
                generated_at: "2026-01-01T00:00:00Z",
            },
        );
        assert!(out.starts_with("# reuse_scout: goal\n"));
        assert!(out.contains("Stack: rust · cached: yes · generated 2026-01-01T00:00:00Z"));
        assert!(out.contains("### PDF text: use"));
        assert!(out.contains("- [pdf-extract](https://crates.io/crates/pdf-extract) · MIT · last release 2025-11-02 · 100000 downloads · why: fit 0.75, maintained"));
    }

    #[test]
    fn at_most_five_hits_are_rendered() {
        let part = PartSpec {
            name: "x".into(),
            role: "y".into(),
            candidates: None,
        };
        let result = PartResult {
            part,
            verdict: Verdict::Borrow,
            reasons: Vec::new(),
            top: vec![cand(), cand(), cand(), cand(), cand(), cand()],
        };
        let out = render_report(
            "goal",
            "rust",
            &[result],
            &ReportMeta {
                cached: false,
                generated_at: "t",
            },
        );
        assert_eq!(out.lines().filter(|l| l.starts_with("- [pdf-extract]")).count(), 5);
    }

    #[test]
    fn project_report_has_version_and_hits() {
        let hits = vec![ProjectHit {
            kind: "pull".into(),
            id: "#33248".into(),
            title: "expert cache".into(),
            url: "https://github.com/ggml-org/llama.cpp/pull/33248".into(),
            status: "merged".into(),
            version: Some("b7200".into()),
            why: "matches expert, disk".into(),
            score: 2.0,
        }];
        let out = render_project_report(
            "experts loaded from disk",
            "ggml-org/llama.cpp",
            "Repository: ggml-org/llama.cpp",
            "Version: b7200 has it; you run b7100",
            Verdict::Borrow,
            "merged upstream: update to b7200",
            &hits,
            &[],
            &ReportMeta {
                cached: false,
                generated_at: "t",
            },
        );
        assert!(out.contains("### Verdict: use"));
        assert!(out.contains("Version: b7200 has it; you run b7100"));
        assert!(out.contains("#33248 (pull, merged, in b7200): expert cache"));
    }

    #[test]
    fn candidate_line_prefers_stars_and_one_line_exact_limit() {
        let mut c = cand();
        c.candidate.stars = Some(42);
        c.candidate.downloads = Some(999);
        let line = candidate_line(&c);
        assert!(line.contains("42 stars"), "{line}");
        assert!(!line.contains("999 downloads"), "{line}");
        let mut no_stars = cand();
        no_stars.candidate.stars = None;
        no_stars.candidate.downloads = Some(999);
        assert!(candidate_line(&no_stars).contains("999 downloads"));
        assert_eq!(one_line("abc", 3), "abc");
        assert_eq!(one_line("abcd", 3), "ab…");
        assert_eq!(one_line("  a   b  ", 5), "a b");
    }

    #[test]
    fn write_note_only_for_nonempty_results_without_write() {
        let make = |verdict| PartResult {
            part: PartSpec {
                name: "x".into(),
                role: "y".into(),
                candidates: None,
            },
            verdict,
            reasons: Vec::new(),
            top: Vec::new(),
        };
        let meta = ReportMeta {
            cached: false,
            generated_at: "t",
        };
        let note = "Note: write yourself must appear at least once";
        let empty = render_report("g", "r", &[], &meta);
        assert!(!empty.contains(note), "{empty}");
        let borrow = render_report("g", "r", &[make(Verdict::Borrow)], &meta);
        assert!(borrow.contains(note), "{borrow}");
        let write = render_report("g", "r", &[make(Verdict::Write)], &meta);
        assert!(!write.contains(note), "{write}");
        let mixed = render_report("g", "r", &[make(Verdict::Write), make(Verdict::Borrow)], &meta);
        assert!(!mixed.contains(note), "{mixed}");
    }
}
