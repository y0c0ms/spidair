//! Shared types of `reuse_scout`: the port of `extensions/reuse-scout/types.ts` (Node, `harness/reuse-scout-scoring`),
//! plus what the Rust sources add (`last_commit` and the project-change hits). JSON field names match the Node tool so a
//! result cached by Node can be read by the engine and the other way round.

use std::ops::Deref;

use serde::{Deserialize, Serialize};

/// A part of a goal, as the model splits it: a short name, what it must do, and names it already knows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct PartSpec {
    /// Short label, e.g. "PDF text extraction".
    pub(crate) name: String,
    /// What this part must do, one sentence.
    pub(crate) role: String,
    /// Names the caller knows: crate, npm or `PyPI` names, or owner/repo or GitHub URLs. Verified live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) candidates: Option<Vec<String>>,
}

/// Where the tool found a candidate. `Gemini` is a hint verified through GitHub, as in Node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    /// crates.io.
    #[default]
    Crates,
    /// registry.npmjs.org.
    Npm,
    /// pypi.org.
    Pypi,
    /// api.github.com.
    Github,
    /// A Gemini repo hint (always verified through GitHub afterwards).
    Gemini,
}

impl Source {
    /// The id in cache keys and details JSON.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Crates => "crates",
            Self::Npm => "npm",
            Self::Pypi => "pypi",
            Self::Github => "github",
            Self::Gemini => "gemini",
        }
    }
}

/// The verdict for a part or a project change. JSON uses Node's names so cached answers read across.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Verdict {
    /// Use an existing package (Node: BORROW).
    #[serde(rename = "BORROW")]
    Borrow,
    /// Adapt or combine existing pieces with glue (Node: KITBASH).
    #[serde(rename = "KITBASH")]
    Kitbash,
    /// Write it ourselves (Node: WRITE).
    #[serde(rename = "WRITE")]
    Write,
}

impl Verdict {
    /// The word the report shows: `use`, `adapt` or `write yourself`.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Borrow => "use",
            Self::Kitbash => "adapt",
            Self::Write => "write yourself",
        }
    }
}

/// One reverse dependent of a crate sampled from crates.io.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct DependentFact {
    /// Crate name of the reverse dependent.
    pub(crate) name: String,
    /// Its description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// Its crates.io categories.
    #[serde(default)]
    pub(crate) categories: Vec<String>,
    /// Its crates.io keywords.
    #[serde(default)]
    pub(crate) keywords: Vec<String>,
    /// Its downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) downloads: Option<u64>,
}

/// What a candidate's own pages say it does (Node `CandidateFacts`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CandidateFacts {
    /// Registry keywords as published (`[]` when none).
    #[serde(default)]
    pub(crate) keywords: Vec<String>,
    /// crates.io category slugs (`[]` elsewhere).
    #[serde(default)]
    pub(crate) categories: Vec<String>,
    /// First prose paragraph of the README, at most 600 chars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) readme: Option<String>,
    /// docs.rs top-level item names; absent when docs.rs has no page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) doc_items: Option<Vec<String>>,
    /// crates.io reverse dependency count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dependents_total: Option<u64>,
    /// Sample of reverse dependents, most downloaded first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dependents: Option<Vec<DependentFact>>,
    /// True when Gemini's repos answer named this repository (a second opinion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gemini_hinted: Option<bool>,
    /// Epoch milliseconds when the facts were fetched.
    #[serde(default)]
    pub(crate) fetched_at: i64,
}

/// One candidate for a part, before scoring (Node `Candidate`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Candidate {
    /// Where it was found.
    pub(crate) source: Source,
    /// Crate, npm or `PyPI` package name, or owner/repo.
    pub(crate) name: String,
    /// Canonical https URL.
    pub(crate) url: String,
    /// owner/repo of the source code, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repo: Option<String>,
    /// One-line description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    /// SPDX expression as published; absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) license: Option<String>,
    /// ISO-8601 date of the last release or push.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_release: Option<String>,
    /// The last commit's date, when a repository lookup asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_commit: Option<String>,
    /// GitHub stars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stars: Option<u64>,
    /// Registry downloads (crates, npm last week, `PyPI` last week).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) downloads: Option<u64>,
    /// True when the repository is archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) archived: Option<bool>,
    /// True when the repository is a fork.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fork: Option<bool>,
    /// True only when a live lookup confirmed the candidate exists.
    #[serde(default)]
    pub(crate) verified: bool,
    /// True when the caller named it (its fit is not measured by keywords).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) named: Option<bool>,
    /// Set when dropped: "does not exist", "archived", "license not allowed", ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) drop_reason: Option<String>,
    /// What the candidate's own pages say it does; absent until enriched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) facts: Option<CandidateFacts>,
}

impl Candidate {
    /// True when the caller named it.
    pub(crate) fn is_named(&self) -> bool {
        self.named == Some(true)
    }
}

/// A scored candidate: the candidate plus its measures and reasons (Node `ScoredCandidate`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScoredCandidate {
    /// The candidate fields, flattened into the same JSON object as Node.
    #[serde(flatten)]
    pub(crate) candidate: Candidate,
    /// 0..1, deterministic; 0 when unusable.
    #[serde(default)]
    pub(crate) score: f64,
    /// 0..1 fit of purpose, documentation and dependents to the part's role.
    #[serde(default)]
    pub(crate) fit: f64,
    /// 0..1 share of the role's concepts in the candidate's purpose text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) purpose: Option<f64>,
    /// Whether the purpose has the part's head concept; absent when the part has no head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) head_covered: Option<bool>,
    /// 0..1 how much it looks like a helper rather than a solution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) adjacency: Option<f64>,
    /// 0..1 mean role coverage of its sampled dependents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dependent_fit: Option<f64>,
    /// Last release or push within 365 days.
    #[serde(default)]
    pub(crate) maintained: bool,
    /// License allowed by the policy.
    #[serde(default)]
    pub(crate) license_ok: bool,
    /// Short human-readable reasons, in order.
    #[serde(default)]
    pub(crate) reasons: Vec<String>,
}

impl Deref for ScoredCandidate {
    type Target = Candidate;

    fn deref(&self) -> &Candidate {
        &self.candidate
    }
}

impl std::ops::DerefMut for ScoredCandidate {
    fn deref_mut(&mut self) -> &mut Candidate {
        &mut self.candidate
    }
}

/// The result of one part (Node `PartResult`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PartResult {
    /// The part it answers.
    pub(crate) part: PartSpec,
    /// The verdict.
    pub(crate) verdict: Verdict,
    /// Short reasons, in order.
    #[serde(default)]
    pub(crate) reasons: Vec<String>,
    /// At most 5, best first, usable candidates only.
    #[serde(default)]
    pub(crate) top: Vec<ScoredCandidate>,
}

/// A hit of the project-change search: an issue, a pull request, a doc or a release note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectHit {
    /// `pull`, `issue`, `doc` or `release`.
    pub(crate) kind: String,
    /// `#33248`, `docs/moe-cache.md` or a release tag.
    pub(crate) id: String,
    /// Title or first line.
    pub(crate) title: String,
    /// URL.
    pub(crate) url: String,
    /// `merged`, `open`, `closed`, `in main`, `released`.
    pub(crate) status: String,
    /// Release tag that first has it, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    /// One line on why it matched.
    pub(crate) why: String,
    /// Match score for ordering.
    #[serde(default)]
    pub(crate) score: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_strings_match_cache_ids() {
        assert_eq!(Source::Crates.as_str(), "crates");
        assert_eq!(Source::Npm.as_str(), "npm");
        assert_eq!(Source::Pypi.as_str(), "pypi");
        assert_eq!(Source::Github.as_str(), "github");
        assert_eq!(Source::Gemini.as_str(), "gemini");
    }
}
