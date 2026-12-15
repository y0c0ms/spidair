//! Readers for the providers and credentials other harnesses keep, for `/import-providers`.
//!
//! Read-only: nothing is written to another harness's files. Every secret value is a [`Secret`] (its `Debug` is
//! redacted) and is handed straight to the writer; [`mask`] is the most any screen may show. A missing file or
//! directory is never an error: it means the harness is not installed.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod assemble;
pub mod google;
pub mod paths;
pub mod vertex;

mod claude;
mod omp;
mod opencode;
mod pi;
mod plan;

use std::fmt;
use std::path::PathBuf;

pub use omp::{OAuthGrant, oauth_grant};
pub use paths::Paths;
pub use plan::{Applied, Existing, Part, PlanRow, Resolution, Status, apply, grant_entry, grant_status, plan};
pub use spidair_types::Secret;
pub use vertex::{vertex_entry, vertex_id};

/// A harness whose providers can be imported, in detection order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub enum HarnessId {
    /// oh-my-pi.
    Omp,
    /// Pi.
    Pi,
    /// Claude Code.
    ClaudeCode,
    /// `OpenCode`.
    OpenCode,
    /// Antigravity / Google Cloud.
    Google,
}

impl HarnessId {
    /// Every harness, in detection order.
    pub const ALL: [HarnessId; 5] = [Self::Omp, Self::Pi, Self::ClaudeCode, Self::OpenCode, Self::Google];

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Omp => "oh-my-pi (omp)",
            Self::Pi => "Pi",
            Self::ClaudeCode => "Claude Code",
            Self::OpenCode => "OpenCode",
            Self::Google => "Antigravity / Google Cloud",
        }
    }

    /// The CLI `--harness` name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::ClaudeCode => "claude",
            Self::OpenCode => "opencode",
            Self::Google => "google",
        }
    }

    /// The harness for a CLI `--harness` name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|h| h.name() == name)
    }
}

/// A custom endpoint to recreate: the Pi `models.json` provider definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    /// The provider's base URL.
    pub base_url: String,
    /// The definition. An `$ENV` or `!cmd` apiKey reference stays in it; a literal key never does.
    pub definition: serde_json::Value,
}

/// One provider of the source harness.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportRow {
    /// Provider id.
    pub id: String,
    /// A literal key to copy.
    pub key: Option<Secret>,
    /// An OAuth sign-in to redo here.
    pub oauth: bool,
    /// A custom endpoint to recreate.
    pub endpoint: Option<Endpoint>,
    /// Harness-only fields that did not carry over (sorted).
    pub dropped: Vec<String>,
}

/// A harness-level action that is not a provider row.
#[derive(Debug, Clone, PartialEq)]
pub enum Offer {
    /// Sign in to a provider here (hands off to `/login <provider>`).
    SignIn {
        /// Provider id, such as "anthropic".
        provider: String,
        /// What the row says.
        label: String,
    },
    /// What the Google routes found.
    Google(google::GoogleFound),
}

/// What one installed harness holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Harness {
    /// Which harness.
    pub id: HarnessId,
    /// Provider rows, sorted by id.
    pub rows: Vec<ImportRow>,
    /// Harness-level actions.
    pub offers: Vec<Offer>,
    /// The files and directories that were read (or found), for the "from" line.
    pub source: Vec<PathBuf>,
}

/// The result of looking for one harness.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Nothing of it on this machine.
    NotInstalled,
    /// Found.
    Installed(Harness),
}

/// What a harness offers, counted (never values).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Literal keys to copy.
    pub keys: usize,
    /// Custom endpoints to recreate.
    pub endpoints: usize,
    /// Sign-ins to redo here (OAuth rows and sign-in offers).
    pub sign_ins: usize,
}

fn part(n: usize, singular: &str, plural: &str) -> Option<String> {
    match n {
        0 => None,
        1 => Some(format!("1 {singular}")),
        n => Some(format!("{n} {plural}")),
    }
}

impl Counts {
    /// "6 keys, 2 endpoints, 4 sign-ins"; "nothing to import" when all are zero.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = [
            part(self.keys, "key", "keys"),
            part(self.endpoints, "endpoint", "endpoints"),
            part(self.sign_ins, "sign-in", "sign-ins"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            "nothing to import".into()
        } else {
            parts.join(", ")
        }
    }
}

impl Harness {
    /// Counts of keys, endpoints and sign-ins. For the Google routes: 1 sign-in when Antigravity or an omp grant
    /// is found, 1 sign-in for a local core, and 1 endpoint per GCP project.
    pub fn counts(&self) -> Counts {
        let offers = self.offers.iter().filter(|o| matches!(o, Offer::SignIn { .. })).count();
        let mut c = Counts {
            keys: self.rows.iter().filter(|r| r.key.is_some()).count(),
            endpoints: self.rows.iter().filter(|r| r.endpoint.is_some()).count(),
            sign_ins: self.rows.iter().filter(|r| r.oauth).count() + offers,
        };
        for offer in &self.offers {
            if let Offer::Google(g) = offer {
                c.sign_ins += usize::from(g.antigravity || g.omp_grant) + usize::from(g.local_core.is_some());
                c.endpoints += g.projects.len();
            }
        }
        c
    }
}

impl Found {
    /// "not installed" or the counts.
    pub fn summary(&self) -> String {
        match self {
            Self::NotInstalled => "not installed".into(),
            Self::Installed(h) => h.counts().summary(),
        }
    }
}

/// A harness file that could not be read. Names the file and what is wrong, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportError {
    /// The file, as a short label ("omp agent.db") or a path.
    pub file: String,
    /// What is wrong ("not a database", "not valid JSON").
    pub problem: String,
}

impl ImportError {
    /// An error for `file` with `problem`. The text must not contain a value from the file.
    pub fn new(file: impl Into<String>, problem: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            problem: problem.into(),
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.problem)
    }
}

impl std::error::Error for ImportError {}

/// Masked display of a key, at most: the first 3 and last 4 characters around "…"; a short value shows only "…".
pub fn mask(secret: &Secret) -> String {
    let chars: Vec<char> = secret.0.chars().collect();
    if chars.len() < 12 {
        return "…".into();
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// Looks for one harness.
pub fn read(id: HarnessId, paths: &Paths) -> Result<Found, ImportError> {
    match id {
        HarnessId::Omp => omp::read(paths),
        HarnessId::Pi => pi::read(paths),
        HarnessId::ClaudeCode => claude::read(paths),
        HarnessId::OpenCode => opencode::read(paths),
        HarnessId::Google => google::read(paths).map(|found| with_omp_grant(found, paths)),
    }
}

/// Sets `GoogleFound.omp_grant` when omp holds a `google-antigravity` sign-in. An unreadable omp db counts as none.
fn with_omp_grant(mut found: Found, paths: &Paths) -> Found {
    let has_grant = || matches!(oauth_grant(paths, "google-antigravity"), Ok(Some(_)));
    if let Found::Installed(h) = &mut found {
        for offer in &mut h.offers {
            if let Offer::Google(g) = offer {
                g.omp_grant = has_grant();
            }
        }
    } else if has_grant() {
        // No Google tooling at all, but omp holds the grant: the subscription route is still importable.
        found = Found::Installed(Harness {
            id: HarnessId::Google,
            rows: vec![],
            offers: vec![Offer::Google(google::GoogleFound {
                omp_grant: true,
                ..Default::default()
            })],
            source: vec![],
        });
    }
    found
}

/// Looks for every harness, in [`HarnessId`] order. A reader error is that harness's result, not a failure of the rest.
pub fn detect(paths: &Paths) -> Vec<(HarnessId, Result<Found, ImportError>)> {
    HarnessId::ALL.into_iter().map(|id| (id, read(id, paths))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(s: &str) -> String {
        mask(&Secret(s.into()))
    }

    #[test]
    fn mask_long_value_shows_head_and_tail_only() {
        assert_eq!(m("FAKE-KEY-0123456789-abcdef"), "FAK…cdef");
        assert_eq!(m("abcdefghijkl"), "abc…ijkl");
    }

    #[test]
    fn mask_short_value_shows_nothing() {
        assert_eq!(m("abcdefghijk"), "…");
        assert_eq!(m(""), "…");
    }

    #[test]
    fn mask_counts_characters_not_bytes() {
        assert_eq!(m("ééééééééééééé"), "ééé…éééé");
    }

    #[test]
    fn counts_summary_pluralises_and_omits_zero() {
        let c = |keys, endpoints, sign_ins| {
            Counts {
                keys,
                endpoints,
                sign_ins,
            }
            .summary()
        };
        assert_eq!(c(6, 2, 4), "6 keys, 2 endpoints, 4 sign-ins");
        assert_eq!(c(1, 0, 1), "1 key, 1 sign-in");
        assert_eq!(c(0, 1, 0), "1 endpoint");
        assert_eq!(c(0, 0, 0), "nothing to import");
    }

    #[test]
    fn harness_names_round_trip() {
        for id in HarnessId::ALL {
            assert_eq!(HarnessId::from_name(id.name()), Some(id));
        }
        assert_eq!(HarnessId::from_name("nope"), None);
        assert_eq!(HarnessId::Google.label(), "Antigravity / Google Cloud");
    }
}
