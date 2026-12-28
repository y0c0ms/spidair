//! `loadCodeAssist` / `onboardUser` (omp's `discoverProject`): the tier and `cloudaicompanionProject` of the account.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{Error, Result, Secret};

use super::{Endpoints, FREE_TIER, USER_AGENT};
// loadCodeAssist / onboardUser

/// The result of the onboarding: the Cloud Code Assist project and the tier of the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Onboarded {
    pub project_id: String,
    pub tier: String,
}

#[derive(Debug, Default, Deserialize)]
struct Tier {
    id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ineligible {
    tier_id: Option<String>,
    reason_message: Option<String>,
    validation_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadResponse {
    current_tier: Option<Tier>,
    paid_tier: Option<Tier>,
    allowed_tiers: Option<Vec<Tier>>,
    ineligible_tiers: Option<Vec<Ineligible>>,
    cloudaicompanion_project: Option<String>,
}

impl LoadResponse {
    fn project(&self) -> Option<String> {
        self.cloudaicompanion_project.clone().filter(|p| !p.is_empty())
    }

    /// Omp's `assertFreeTierEligible`: when the free tier is not allowed and Google gave a reason for it, that reason
    /// (and its validation URL on the next line) is the error, unchanged.
    fn check_free_tier(&self) -> Result<()> {
        let allowed = self
            .allowed_tiers
            .iter()
            .flatten()
            .any(|t| t.id.as_deref() == Some(FREE_TIER));
        if allowed {
            return Ok(());
        }
        let found = self
            .ineligible_tiers
            .iter()
            .flatten()
            .find(|t| t.tier_id.as_deref() == Some(FREE_TIER));
        let Some(Ineligible {
            reason_message: Some(reason),
            validation_url,
            ..
        }) = found
        else {
            return Ok(());
        };
        if reason.is_empty() {
            return Ok(());
        }
        match validation_url.as_deref().filter(|u| !u.is_empty()) {
            Some(url) => Err(Error::Config(format!("{reason}\n{url}"))),
            None => Err(Error::Config(reason.clone())),
        }
    }

    fn tier(&self) -> Option<String> {
        self.paid_tier
            .as_ref()
            .or(self.current_tier.as_ref())
            .and_then(|t| t.id.clone())
    }
}

#[derive(Debug, Default, Deserialize)]
struct Operation {
    name: Option<String>,
    done: Option<bool>,
    error: Option<Value>,
    response: Option<Value>,
}

/// One Cloud Code Assist call; a non-200 answer is an error with Google's text.
async fn call(
    client: &reqwest::Client,
    access: &Secret,
    label: &str,
    url: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Result<Value> {
    let request = match body {
        Some(b) => client.post(url).json(&b),
        None => client.get(url),
    };
    let response = request
        .bearer_auth(&access.0)
        .header("User-Agent", USER_AGENT)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| Error::Config(format!("{label} failed: {}", e.without_url())))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status.as_u16() != 200 {
        return Err(Error::Config(format!("{label} failed: {status}: {text}")));
    }
    serde_json::from_str(&text).map_err(|e| Error::Config(format!("{label}: answer is not JSON: {e}")))
}

fn metadata() -> Value {
    json!({"ideType": "ANTIGRAVITY"})
}

/// `loadCodeAssist`; without a paid tier but with a project, asked again with that project (as omp).
async fn load_code_assist(client: &reqwest::Client, ep: &Endpoints, access: &Secret) -> Result<LoadResponse> {
    let url = format!("{}/v1internal:loadCodeAssist", ep.code_assist);
    let parse = |v: Value| {
        serde_json::from_value::<LoadResponse>(v)
            .map_err(|e| Error::Config(format!("failed to unmarshal LoadCodeAssistResponse: {e}")))
    };
    let t = Duration::from_secs(30);
    let first = parse(
        call(
            client,
            access,
            "loadCodeAssist",
            &url,
            Some(json!({"metadata": metadata()})),
            t,
        )
        .await?,
    )?;
    match first.project() {
        Some(project) if first.paid_tier.is_none() => {
            let body = json!({"cloudaicompanionProject": project, "metadata": metadata()});
            parse(call(client, access, "loadCodeAssist", &url, Some(body), t).await?)
        }
        _ => Ok(first),
    }
}

/// `onboardUser` for the free tier and the polls of its long-running operation, within `ep.onboard_timeout`.
async fn onboard_user(client: &reqwest::Client, ep: &Endpoints, access: &Secret) -> Result<()> {
    let deadline = Instant::now() + ep.onboard_timeout;
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| {
                Error::Config(format!(
                    "onboardUser timed out after {}ms",
                    ep.onboard_timeout.as_millis()
                ))
            })
    };
    let parse = |v: Value| {
        serde_json::from_value::<Operation>(v)
            .map_err(|e| Error::Config(format!("failed to unmarshal OnboardUser operation: {e}")))
    };
    let url = format!("{}/v1internal:onboardUser", ep.code_assist);
    let body = json!({"tierId": FREE_TIER, "metadata": metadata()});
    let mut op = parse(call(client, access, "onboardUser", &url, Some(body), left()?).await?)?;
    loop {
        if op.done == Some(true) {
            if let Some(e) = op.error.filter(|e| !e.is_null()) {
                let text = match (
                    e.get("code").and_then(Value::as_i64),
                    e.get("message").and_then(Value::as_str),
                ) {
                    (Some(c), Some(m)) => format!("{c}: {m}"),
                    (None, Some(m)) => m.to_owned(),
                    _ => e.to_string(),
                };
                return Err(Error::Config(format!("OnboardUser operation failed: {text}")));
            }
            if op.response.as_ref().is_none_or(Value::is_null) {
                return Err(Error::Config("failed to unmarshal OnboardUserResponse".into()));
            }
            return Ok(());
        }
        tokio::time::sleep(ep.poll_interval.min(left()?)).await;
        let name = op
            .name
            .clone()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| Error::Config("onboardUser returned an operation without a name".into()))?;
        let url = format!("{}/v1internal/{name}", ep.code_assist);
        op = parse(call(client, access, "onboardUser operation", &url, None, left()?).await?)?;
    }
}

/// The account's tier and Cloud Code Assist project (omp's `discoverProject`): loads the account, refuses an
/// ineligible free tier with Google's own text, onboards a new account to the free tier, and loads the project.
pub(crate) async fn onboard(client: &reqwest::Client, ep: &Endpoints, access: &Secret) -> Result<Onboarded> {
    let mut state = load_code_assist(client, ep, access).await?;
    state.check_free_tier()?;
    if state.current_tier.is_none() {
        onboard_user(client, ep, access).await?;
        state = load_code_assist(client, ep, access).await?;
    }
    let project_id = state
        .project()
        .ok_or_else(|| Error::Config("loadCodeAssist did not return a cloudaicompanionProject".into()))?;
    Ok(Onboarded {
        project_id,
        tier: state.tier().unwrap_or_else(|| FREE_TIER.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{ACCESS, access, bodies, endpoints, json_ok};
    use super::*;
    use wiremock::matchers::{method, path as url_path};
    use wiremock::{Mock, MockServer};

    #[tokio::test]
    async fn load_code_assist_with_a_project_gives_project_and_tier() {
        let server = MockServer::start().await;
        let answer = json!({"currentTier": {"id": "standard-tier"}, "cloudaicompanionProject": "proj-9"});
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(json_ok(&answer))
            .mount(&server)
            .await;
        let got = onboard(&reqwest::Client::new(), &endpoints(&server), &access())
            .await
            .unwrap();
        assert_eq!(
            got,
            Onboarded {
                project_id: "proj-9".into(),
                tier: "standard-tier".into()
            }
        );
        // No paid tier and a project: the second call carries the project. No onboarding for a known account.
        let calls = bodies(&server, "/v1internal:loadCodeAssist").await;
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].contains("\"ideType\":\"ANTIGRAVITY\"") && !calls[0].contains("cloudaicompanionProject"));
        assert!(calls[1].contains("\"cloudaicompanionProject\":\"proj-9\""));
        assert_eq!(bodies(&server, "/v1internal:onboardUser").await.len(), 0);
        let req = &server.received_requests().await.unwrap()[0];
        assert_eq!(req.headers.get("authorization").unwrap(), &format!("Bearer {ACCESS}"));
    }

    #[tokio::test]
    async fn onboard_user_polls_the_operation_and_loads_the_project() {
        let server = MockServer::start().await;
        let load = "/v1internal:loadCodeAssist";
        Mock::given(method("POST"))
            .and(url_path(load))
            .respond_with(json_ok(
                &json!({"allowedTiers": [{"id": "free-tier", "isDefault": true}]}),
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(url_path(load))
            .respond_with(json_ok(&json!({
                "currentTier": {"id": "free-tier"}, "paidTier": {"id": "g1-pro-tier"}, "cloudaicompanionProject": "proj-new"
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:onboardUser"))
            .respond_with(json_ok(&json!({"name": "operations/op1", "done": false})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(url_path("/v1internal/operations/op1"))
            .respond_with(json_ok(&json!({"name": "operations/op1", "done": false})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(url_path("/v1internal/operations/op1"))
            .respond_with(json_ok(
                &json!({"done": true, "response": {"@type": "x", "cloudaicompanionProject": "proj-new"}}),
            ))
            .mount(&server)
            .await;
        let got = onboard(&reqwest::Client::new(), &endpoints(&server), &access())
            .await
            .unwrap();
        assert_eq!(
            got,
            Onboarded {
                project_id: "proj-new".into(),
                tier: "g1-pro-tier".into()
            }
        );
        let onboarding = bodies(&server, "/v1internal:onboardUser").await;
        assert_eq!(onboarding.len(), 1);
        assert!(onboarding[0].contains("\"tierId\":\"free-tier\""));
        assert_eq!(
            bodies(&server, "/v1internal/operations/op1").await.len(),
            2,
            "polled until done"
        );
    }

    #[tokio::test]
    async fn a_failed_onboarding_operation_names_googles_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(json_ok(&json!({})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(url_path("/v1internal:onboardUser"))
            .respond_with(json_ok(
                &json!({"done": true, "error": {"code": 7, "message": "no quota"}}),
            ))
            .mount(&server)
            .await;
        let err = onboard(&reqwest::Client::new(), &endpoints(&server), &access())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Config(m) if m == "OnboardUser operation failed: 7: no quota"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn an_ineligible_free_tier_shows_googles_text_and_url_as_is() {
        let server = MockServer::start().await;
        let reason = "Your account is not eligible: verify it, then retry.";
        let url = "https://accounts.google.com/validate?id=AbC&x=1";
        Mock::given(method("POST"))
            .and(url_path("/v1internal:loadCodeAssist"))
            .respond_with(json_ok(&json!({
                "allowedTiers": [],
                "ineligibleTiers": [{"tierId": "free-tier", "reasonMessage": reason, "validationUrl": url}]
            })))
            .mount(&server)
            .await;
        let err = onboard(&reqwest::Client::new(), &endpoints(&server), &access())
            .await
            .unwrap_err();
        // The Config message is Google's text and URL, unchanged (callers show it without the "config: " prefix).
        assert!(
            matches!(&err, Error::Config(m) if *m == format!("{reason}\n{url}")),
            "{err}"
        );
        assert!(
            bodies(&server, "/v1internal:onboardUser").await.is_empty(),
            "nothing is provisioned"
        );
    }
}
