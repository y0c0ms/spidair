//! The usage service in the bin: the usage windows that usage-wait reads when a run ends on a limit (the agent's
//! [`UsageSource`]) and the `usage` RPC command. Both read the agent dir's `auth.json` and cache `usage-cache.json`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use spidair_agent::{UsageSource, UsageWindow};
use spidair_types::BoxFuture;
use spidair_usage::{AntigravityCredential, AntigravityLogin, Status, UsageService};

use crate::google_oauth as g;

/// The usage service of an agent dir. `Err` when the HTTP client cannot be built.
pub(crate) fn service(agent_dir: &Path) -> Result<Arc<UsageService>, reqwest::Error> {
    let auth = agent_dir.join("auth.json");
    let client = spidair_http::client()?;
    let login = StoredLogin {
        client: client.clone(),
        endpoints: g::Endpoints::default(),
        store: auth.clone(),
    };
    Ok(Arc::new(
        UsageService::new(client, auth, Some(agent_dir.join("usage-cache.json")))
            .with_antigravity_login(Arc::new(login)),
    ))
}

/// The stored Antigravity login, refreshed as the provider refreshes it ([`g::fresh_login`], under the store's lock).
/// Without the OAuth client, a login that is still valid is read as it is; one that needs a refresh names what to set.
#[derive(Debug)]
struct StoredLogin {
    client: reqwest::Client,
    endpoints: g::Endpoints,
    store: PathBuf,
}

impl AntigravityLogin for StoredLogin {
    fn credential(&self) -> BoxFuture<'_, Result<AntigravityCredential, String>> {
        Box::pin(async move {
            let unusable = || format!("{} login is missing or could not be refreshed; run /login", g::PROVIDER);
            let login = match self.endpoints.client() {
                Ok(google) => g::fresh_login(&self.client, &self.endpoints, &google, &self.store)
                    .await
                    .map_err(|_| unusable())?,
                Err(missing) => match g::stored(&self.store) {
                    Ok(Some(login)) if !login.expires_soon() => login,
                    Ok(Some(_)) => return Err(missing.to_string()),
                    _ => return Err(unusable()),
                },
            };
            Ok(AntigravityCredential {
                token: login.tokens.access,
                project_id: login.project_id,
            })
        })
    }
}

/// Answers usage-wait with the windows of the provider's usage report (none when its live fetch failed).
pub(crate) struct Windows(pub(crate) Arc<UsageService>);

impl UsageSource for Windows {
    fn windows(&self, provider: &str) -> BoxFuture<'_, Vec<UsageWindow>> {
        let service = self.0.clone();
        let provider = provider.to_owned();
        Box::pin(async move {
            service
                .report()
                .await
                .into_iter()
                .filter(|r| r.id == provider && r.status == Status::Ok)
                .flat_map(|r| r.windows)
                .map(|w| UsageWindow {
                    label: w.label,
                    utilization_pct: f64::from(w.utilization_pct),
                    resets_at: w.resets_at,
                    detail: w.detail,
                })
                .collect()
        })
    }
}
