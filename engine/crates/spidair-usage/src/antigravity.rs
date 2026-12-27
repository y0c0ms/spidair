//! The Google Antigravity quota: Cloud Code Assist's `v1internal:fetchAvailableModels`, where each model's `quotaInfo`
//! gives its `remainingFraction` and `resetTime`. The models group by family, from their ids (Gemini, Claude, other):
//! a family shows its lowest remaining fraction as used percent, with that model's reset time, and a row per model when
//! the models of the family differ. A port of omp's `usage/google-antigravity.ts` (its `fetchAvailableModels` fallback).

use serde_json::{Value, json};
use spidair_types::{BoxFuture, Secret};

use crate::fetch::{Failed, Fetched, post_json};
use crate::time::parse_ms;
use crate::types::UsageWindow;
use crate::util::{clamp_pct, number, text};

/// Antigravity's Cloud Code Assist API. The sandbox is tried after it, as the provider does.
pub(crate) const DAILY: &str = "https://daily-cloudcode-pa.googleapis.com";
const SANDBOX: &str = "https://daily-cloudcode-pa.sandbox.googleapis.com";
const PATH: &str = "/v1internal:fetchAvailableModels";
/// The Antigravity client version the provider sends (`spidair-provider`'s Code Assist transport).
const VERSION: &str = "1.104.0";

/// The bearer token and Code Assist project of the quota read. `Debug` shows no token.
#[derive(Debug)]
pub struct AntigravityCredential {
    /// The access token, valid now.
    pub token: Secret,
    /// The Code Assist project of the login.
    pub project_id: String,
}

/// The Antigravity login the quota read is sent with. The host refreshes its stored login (as the provider does) and
/// returns a token valid now. An error text is shown as the provider's `/usage` error, so it names no token.
pub trait AntigravityLogin: Send + Sync + std::fmt::Debug {
    /// The credential to send now.
    fn credential(&self) -> BoxFuture<'_, Result<AntigravityCredential, String>>;
}

/// The model families whose quotas Antigravity meters separately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Gemini,
    Claude,
    Other,
}

impl Family {
    /// The family of a model id: `gemini…`, `claude…`, else other.
    fn of(id: &str) -> Self {
        let id = id.to_ascii_lowercase();
        if id.contains("gemini") {
            Self::Gemini
        } else if id.contains("claude") {
            Self::Claude
        } else {
            Self::Other
        }
    }

    /// The row label of the family.
    fn label(self) -> &'static str {
        match self {
            Self::Gemini => "Gemini",
            Self::Claude => "Claude",
            Self::Other => "Other models",
        }
    }
}

/// One model's quota: what is left of it, and when it resets.
struct Quota {
    id: String,
    family: Family,
    /// Remaining share, 0..=1.
    remaining: f64,
    /// The reset time as the provider sent it.
    resets_at: Option<String>,
}

impl Quota {
    /// The reset as epoch ms; a model with no parseable reset sorts last.
    fn soonest(&self) -> i64 {
        self.resets_at.as_deref().and_then(parse_ms).unwrap_or(i64::MAX)
    }

    /// The row of this model under `label`.
    fn row(&self, label: &str) -> UsageWindow {
        UsageWindow {
            label: label.to_owned(),
            utilization_pct: clamp_pct((1.0 - self.remaining) * 100.0),
            resets_at: self.resets_at.clone(),
            detail: None,
        }
    }
}

/// The Antigravity quota windows of the login's project. Sandbox fallback as the provider's: the daily endpoint, then
/// the sandbox, on a 404, 429, 5xx or a transport failure.
pub(crate) async fn fetch(
    client: &reqwest::Client,
    base: &str,
    login: &dyn AntigravityLogin,
) -> Result<Fetched, String> {
    let credential = login.credential().await?;
    let auth = format!("Bearer {}", credential.token.0);
    let agent = user_agent();
    let headers = [
        ("Authorization", auth.as_str()),
        ("Content-Type", "application/json"),
        ("User-Agent", agent.as_str()),
    ];
    let body = json!({"project": credential.project_id});
    let mut failure = "no response".to_owned();
    for url in endpoints(base) {
        match post_json(client, &format!("{url}{PATH}"), &headers, &body, &credential.token).await {
            Ok(reply) => return parse(&reply.body),
            Err(Failed { status, text }) => {
                let retry = status.is_none_or(|s| s == 404 || s == 429 || s >= 500);
                failure = text;
                if !retry {
                    break;
                }
            }
        }
    }
    Err(failure)
}

/// The URLs to try in order: the base, and for the daily endpoint the sandbox after it (as `code_assist::endpoints`).
fn endpoints(base: &str) -> Vec<String> {
    let base = base.trim().trim_end_matches('/');
    if base == DAILY {
        vec![DAILY.to_owned(), SANDBOX.to_owned()]
    } else {
        vec![base.to_owned()]
    }
}

/// Antigravity's user agent: `antigravity/{version} {os}/{arch}` with Go-style names, as the provider sends it.
fn user_agent() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "x86" => "386",
        "aarch64" => "arm64",
        other => other,
    };
    format!("antigravity/{VERSION} {os}/{arch}")
}

/// The windows of one `fetchAvailableModels` reply. A model with a reset time but no `remainingFraction` counts as
/// exhausted (omp's rule); one with neither is left out.
fn parse(body: &str) -> Result<Fetched, String> {
    let root: Value = serde_json::from_str(body).map_err(|_| "invalid JSON response".to_owned())?;
    let models: Vec<Quota> = root
        .get("models")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, model)| quota(id, model.get("quotaInfo")))
        .collect();
    let windows = windows(&models);
    let note = windows
        .is_empty()
        .then(|| "connected (no quota data returned)".to_owned());
    Ok(Fetched {
        windows,
        balance: None,
        note,
    })
}

fn quota(id: &str, info: Option<&Value>) -> Option<Quota> {
    let info = info?;
    let resets_at = text(info.get("resetTime")).filter(|t| !t.is_empty());
    let remaining = match number(info.get("remainingFraction")).filter(|r| r.is_finite()) {
        Some(remaining) => remaining.clamp(0.0, 1.0),
        None if resets_at.is_some() => 0.0,
        None => return None,
    };
    Some(Quota {
        id: id.to_owned(),
        family: Family::of(id),
        remaining,
        resets_at,
    })
}

/// Per family, in Gemini, Claude, other order: its row (the model with the lowest remaining share, under the family
/// label), then a row per model when the models differ in percent or reset.
fn windows(models: &[Quota]) -> Vec<UsageWindow> {
    let mut out = Vec::new();
    for family in [Family::Gemini, Family::Claude, Family::Other] {
        let mut members: Vec<&Quota> = models.iter().filter(|m| m.family == family).collect();
        members.sort_by(|a, b| a.id.cmp(&b.id));
        let Some(lowest) = members
            .iter()
            .min_by(|a, b| a.remaining.total_cmp(&b.remaining).then(a.soonest().cmp(&b.soonest())))
        else {
            continue;
        };
        let family_row = lowest.row(family.label());
        let rows: Vec<UsageWindow> = members.iter().map(|m| m.row(&m.id)).collect();
        let differ = rows
            .iter()
            .any(|r| r.utilization_pct != family_row.utilization_pct || r.resets_at != family_row.resets_at);
        out.push(family_row);
        if differ {
            out.extend(rows);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_come_from_the_model_ids() {
        assert_eq!(Family::of("gemini-fake-pro-high"), Family::Gemini);
        assert_eq!(Family::of("Claude-Fake-Sonnet"), Family::Claude);
        assert_eq!(Family::of("gpt-fake-oss"), Family::Other);
    }

    #[test]
    fn the_daily_endpoint_keeps_the_sandbox_fallback() {
        assert_eq!(endpoints(DAILY), vec![DAILY.to_owned(), SANDBOX.to_owned()]);
        assert_eq!(
            endpoints(&format!(" {DAILY}/ ")),
            vec![DAILY.to_owned(), SANDBOX.to_owned()]
        );
        assert_eq!(endpoints("http://127.0.0.1:9/"), vec!["http://127.0.0.1:9".to_owned()]);
    }
}
