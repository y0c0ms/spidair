//! `usage`: the provider usage report over the RPC wire (a spidair host command, not one of Pi's). The service is a
//! real `UsageService` over a mock API and a temp auth file; no network.

use std::sync::Arc;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_rpc::Host;
use spidair_types::{Model, Provider};
use spidair_usage::{Endpoints, UsageService};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::harness::{Hang, start_model, start_with_host};

/// A host whose only job here is to offer the usage service (no models, no providers).
struct UsageHost(Option<Arc<UsageService>>);

impl Host for UsageHost {
    fn available_models(&self) -> Vec<Model> {
        Vec::new()
    }

    fn provider_for(&self, _model: &Model) -> Result<Arc<dyn Provider>, String> {
        Err("no providers in this test".to_owned())
    }

    fn usage(&self) -> Option<Arc<UsageService>> {
        self.0.clone()
    }
}

fn idle_agent() -> Agent {
    let model = start_model("http://unused.invalid");
    Agent::new(AgentConfig::new(Arc::new(Hang), model))
}

#[tokio::test]
async fn without_a_usage_service_the_list_is_empty() {
    let mut rig = start_with_host(idle_agent(), Arc::new(UsageHost(None)), None);
    let reply = rig.client.call(r#"{"id":"u","type":"usage"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "u", "type": "response", "command": "usage", "success": true, "data": {"providers": []}})
    );
}

#[tokio::test]
async fn the_report_lists_connected_providers_as_json() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/zen/go/v1/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "usage": {"rolling": {"percent": 30, "resetsAt": "2026-11-25T03:00:00Z"}}
        })))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("auth.json"), r#"{"opencode-go":{"key":"oc_sk_1"}}"#).expect("auth.json");
    let service = UsageService::with_endpoints(
        reqwest::Client::new(),
        dir.path().join("auth.json"),
        None,
        Endpoints {
            anthropic: server.uri(),
            opencode: server.uri(),
            antigravity: server.uri(),
        },
    )
    .with_env(std::collections::BTreeMap::new());
    let mut rig = start_with_host(idle_agent(), Arc::new(UsageHost(Some(Arc::new(service)))), None);

    let reply = rig.client.call(r#"{"id":"u","type":"usage"}"#).await;
    assert_eq!(reply["success"], true);
    assert_eq!(reply["command"], "usage");
    let providers = &reply["data"]["providers"];
    assert_eq!(providers.as_array().map(Vec::len), Some(1));
    assert_eq!(providers[0]["id"], "opencode-go");
    assert_eq!(providers[0]["label"], "OpenCode Go");
    assert_eq!(providers[0]["status"], "ok");
    assert_eq!(providers[0]["windows"][0]["label"], "5h quota");
    assert_eq!(providers[0]["windows"][0]["utilizationPct"], 30);
    assert_eq!(providers[0]["windows"][0]["resetsAt"], "2026-11-25T03:00:00Z");
    assert!(providers[0].get("cachedAt").is_none(), "a live result has no cachedAt");
}
