//! `usage`: the provider usage report of the `spidair-usage` service, as JSON. A host-side command for a UI (the
//! footer, a `/usage` view), not one of Pi's. Request: `{"type":"usage","id"?}`.
//!
//! The response `data` is `{"providers": [...]}`, one entry per connected provider (unconnected ones are left out),
//! each the `ProviderUsage` JSON (camelCase): `id`, `label`, `status` (`"ok"` or `"error"`), `windows` (`label`,
//! `utilizationPct` 0..=100, `resetsAt`?, `detail`?), `balance`?, `note`?, `error`?, and `cachedAt`? (epoch ms, set
//! when the result is the cached one served after a failed live fetch). With no usage service in the host, the list
//! is empty.
//!
//! The report can take up to 6 s per provider, so it runs on its own task and the command loop keeps reading.

use serde_json::json;

use super::{Context, to_json};
use crate::protocol;

/// Starts the report; its response is queued when it is ready.
pub(crate) fn start(cx: &Context, id: Option<&str>) {
    let out = cx.out.clone();
    let usage = cx.usage.clone();
    let id = id.map(str::to_owned);
    tokio::spawn(async move {
        let providers = match usage {
            Some(service) => service.report().await,
            None => Vec::new(),
        };
        let data = json!({"providers": to_json(&providers)});
        let _ = out.send(protocol::success(id.as_deref(), "usage", Some(data)));
    });
}
