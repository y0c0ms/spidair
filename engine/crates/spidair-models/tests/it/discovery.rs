//! Discovery against a mock gateway: mapping, scope, overrides, keys, errors, cache and refresh rules.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]
#![expect(
    clippy::unreadable_literal,
    reason = "the context window literal is written as the gateway sends it"
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_models::discovery::{Discovery, DiscoveryProvider, catalog_providers, parse_catalog};
use spidair_types::{InputModality, Model};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "sk-test-secret-123";

/// A catalog with one discovery provider at `base`, plus `extra` fields.
fn providers(base: &str, extra: &Value) -> Vec<DiscoveryProvider> {
    let mut entry = json!({ "baseUrl": base, "api": "openai-completions", "discovery": true });
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    parse_catalog(&json!({ "providers": { "omniroute": entry } }))
}

fn write_auth(agent: &Path, body: &Value) {
    std::fs::write(agent.join("auth.json"), body.to_string()).unwrap();
}

async fn gateway(status: u16, body: Value, expect: u64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .expect(expect)
        .mount(&server)
        .await;
    server
}

fn base(server: &MockServer) -> String {
    format!("{}/v1", server.uri())
}

fn ids(models: &[Model]) -> Vec<&str> {
    models.iter().map(|m| m.id.as_str()).collect()
}

fn find<'a>(models: &'a [Model], id: &str) -> &'a Model {
    models
        .iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("no model {id}"))
}

#[tokio::test]
async fn maps_the_gateway_fields_as_node_does() {
    let server = gateway(
        200,
        json!({ "data": [
            { "id": "m-vision", "name": "Vision", "capabilities": { "vision": true, "reasoning": true },
              "context_length": 131072.4, "max_output_tokens": 8192 },
            { "id": "m-img", "input_modalities": ["image"], "max_input_tokens": 64000 },
            { "id": "m-bare" },
            { "id": "m-thinking", "capabilities": { "thinking": true }, "context_length": 0 },
            { "id": "m-nosub", "capabilities": { "subagent": false } },
            { "id": "m-sub", "capabilities": { "subagent": true } },
            { "id": "m-frac", "context_length": 0.4, "max_output_tokens": -3 },
        ] }),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    let models = d.models("omniroute");
    let vision = find(&models, "m-vision");
    assert_eq!(vision.name, "Vision");
    assert!(vision.reasoning);
    assert_eq!(vision.input, vec![InputModality::Text, InputModality::Image]);
    assert_eq!(vision.context_window, 131_072);
    assert_eq!(vision.max_tokens, 8192);
    assert_eq!(vision.api, "openai-completions");
    assert_eq!(vision.provider, "omniroute");
    assert_eq!(vision.base_url, base(&server));
    let img = find(&models, "m-img");
    assert_eq!(img.name, "m-img", "no name: the id is the name");
    assert_eq!(img.input, vec![InputModality::Text, InputModality::Image]);
    assert_eq!(
        img.context_window, 64000,
        "max_input_tokens when there is no context_length"
    );
    assert_eq!(img.max_tokens, 16_384, "fallback output");
    let bare = find(&models, "m-bare");
    assert_eq!(bare.context_window, 128_000);
    assert_eq!(bare.input, vec![InputModality::Text]);
    assert!(!bare.reasoning);
    let thinking = find(&models, "m-thinking");
    assert!(thinking.reasoning, "capabilities.thinking counts as reasoning");
    assert_eq!(thinking.context_window, 128_000, "zero is not a window");
    let frac = find(&models, "m-frac");
    assert_eq!(frac.context_window, 128_000, "0.4 rounds to 0: not a window");
    assert_eq!(frac.max_tokens, 16_384);
    // The subagent flag travels with the model; a gateway that says nothing leaves it unset, which is not a mark.
    assert_eq!(find(&models, "m-nosub").subagent, Some(false));
    assert!(!find(&models, "m-nosub").subagent_capable());
    assert_eq!(find(&models, "m-sub").subagent, Some(true));
    assert_eq!(bare.subagent, None);
    assert!(!bare.subagent_capable());
}

#[tokio::test]
async fn keeps_the_first_entry_of_each_id_and_skips_invalid_ones() {
    let server = gateway(
        200,
        json!({ "data": [
            { "id": "a", "name": "first" },
            { "id": "a", "name": "second" },
            { "name": "no id" },
            "junk",
            { "id": "" },
        ] }),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    let models = d.models("omniroute");
    assert_eq!(ids(&models), ["a"]);
    assert_eq!(models[0].name, "first");
}

#[tokio::test]
async fn combos_scope_keeps_bare_ids_and_the_keep_list() {
    let server = gateway(
        200,
        json!({ "data": [{ "id": "opus-latest" }, { "id": "cc/claude-opus-5-5" }, { "id": "claude/claude-haiku-5-5" }] }),
        2,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let scoped = providers(
        &base(&server),
        &json!({ "discoveryScope": "combos", "discoveryKeep": ["claude/claude-haiku-5-5", 7] }),
    );
    let d = Arc::new(Discovery::new(dir.path(), scoped));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["opus-latest", "claude/claude-haiku-5-5"]);

    let other = tempfile::tempdir().unwrap();
    let all = Arc::new(Discovery::new(other.path(), providers(&base(&server), &json!({}))));
    all.start().await;
    assert_eq!(all.models("omniroute").len(), 3, "scope all keeps every listed model");
}

/// How many times the changing gateway below was asked (the test asserts a reused refresh asks nobody).
static CALLS: AtomicUsize = AtomicUsize::new(0);

/// A fake gateway whose model list changes after its first answer: the list the `/model` panel must show again.
struct Changing;

impl wiremock::Respond for Changing {
    fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
        let first = CALLS.fetch_add(1, Ordering::SeqCst) == 0;
        let ids = if first { ["old", "gone"] } else { ["old", "new"] };
        let data: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
        ResponseTemplate::new(200).set_body_json(json!({ "data": data }))
    }
}

/// `refresh_now` is what the `/model` panel's ctrl+r calls: it fetches again at once (no cache, no 60 s reuse), so a
/// provider that changed its list shows the new one.
#[tokio::test]
async fn refresh_now_bypasses_the_reuse_and_takes_the_new_list() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(Changing)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.mark_session_started();
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["old", "gone"]);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    // refresh_now asks again at once and takes the new list; a plain refresh then reuses that answer.
    let fresh = d.refresh_now("omniroute").await.unwrap();
    assert_eq!(ids(&fresh), ["old", "new"]);
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(ids(&d.models("omniroute")), ["old", "new"], "the answer is registered");
    assert_eq!(ids(&d.refresh("omniroute").await.unwrap()), ["old", "new"]);
    assert_eq!(
        CALLS.load(Ordering::SeqCst),
        2,
        "a refresh within the minute reuses the answer"
    );
    assert!(
        d.refresh_now("nope").await.is_err(),
        "an unknown provider is an error, not a panic"
    );
}

/// A gateway that refuses (`401`) is an error that names the status and the URL, never the key.
#[tokio::test]
async fn refresh_now_reports_a_failure_per_provider() {
    let server = gateway(401, json!({"error": "nope"}), 2).await;
    let dir = tempfile::tempdir().unwrap();
    write_auth(dir.path(), &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    let e = d.refresh_now("omniroute").await.unwrap_err();
    assert!(
        matches!(e, spidair_types::Error::Provider { status: Some(401), .. }),
        "{e}"
    );
    assert!(!e.to_string().contains(KEY), "{e}");
    assert!(d.models("omniroute").is_empty(), "a failed refresh keeps no models");
}

#[tokio::test]
async fn overrides_apply_per_field_and_skip_invalid_values() {
    let server = gateway(
        200,
        json!({ "data": [{ "id": "opus-latest", "name": "Opus" }, { "id": "x" }] }),
        1,
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let over = json!({
        "discoveryScope": "combos",
        "discoveryOverrides": {
            "opus-latest": {
                "reasoning": true, "input": ["text", "image"], "maxTokens": 128000, "name": "Opus 5",
                "subagent": true
            },
            "x": { "maxTokens": "lots", "reasoning": true },
            "not-listed": { "reasoning": true },
        },
    });
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &over)));
    d.start().await;
    let models = d.models("omniroute");
    let opus = find(&models, "opus-latest");
    assert!(opus.reasoning);
    assert_eq!(opus.input, vec![InputModality::Text, InputModality::Image]);
    assert_eq!(opus.max_tokens, 128_000);
    assert_eq!(opus.name, "Opus 5");
    assert_eq!(
        opus.subagent,
        Some(true),
        "a discovery override sets the capability too"
    );
    let x = find(&models, "x");
    assert!(x.reasoning, "a valid field applies");
    assert_eq!(x.max_tokens, 16_384, "an invalid field is skipped");
    assert_eq!(models.len(), 2);
}

#[tokio::test]
async fn sends_the_stored_api_key_as_a_bearer_token_only() {
    let with_key = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [{ "id": "k" }] })))
        .expect(1)
        .mount(&with_key)
        .await;
    let dir = tempfile::tempdir().unwrap();
    write_auth(dir.path(), &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&with_key), &json!({}))));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["k"], "the bearer header matched");

    let no_key = gateway(200, json!({ "data": [{ "id": "n" }] }), 1).await;
    let other = tempfile::tempdir().unwrap();
    write_auth(
        other.path(),
        &json!({ "omniroute": { "type": "oauth", "key": KEY }, "x": "junk" }),
    );
    let d = Arc::new(Discovery::new(other.path(), providers(&base(&no_key), &json!({}))));
    d.start().await;
    let requests = no_key.received_requests().await.unwrap();
    assert!(
        requests[0].headers.get("authorization").is_none(),
        "oauth entries send no key"
    );
}

#[tokio::test]
async fn a_malformed_auth_file_gives_no_key_without_failing() {
    let server = gateway(200, json!({ "data": [{ "id": "n" }] }), 1).await;
    let dir = tempfile::tempdir().unwrap();
    write_auth(dir.path(), &json!("not an object"));
    std::fs::write(dir.path().join("auth.json"), "{ broken").unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["n"]);
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests[0].headers.get("authorization").is_none(),
        "a malformed auth.json sends no key"
    );
}

#[tokio::test]
async fn errors_name_the_url_and_never_the_key() {
    let dir = tempfile::tempdir().unwrap();
    write_auth(dir.path(), &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    let rejected = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!("bad key {KEY}")))
        .mount(&rejected)
        .await;
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&rejected), &json!({}))));
    d.start().await;
    let err = d.refresh("omniroute").await.unwrap_err().to_string();
    assert!(err.contains("answered 401") && err.contains("/v1/models"), "{err}");
    assert!(!err.contains(KEY), "{err}");

    let down = Arc::new(Discovery::new(
        dir.path(),
        providers("http://127.0.0.1:1/v1", &json!({})),
    ));
    down.start().await;
    let err = down.refresh("omniroute").await.unwrap_err().to_string();
    assert!(err.contains("http://127.0.0.1:1/v1/models"), "{err}");
    assert!(!err.contains(KEY), "{err}");
}

#[tokio::test]
async fn a_non_json_or_dataless_answer_is_an_error_with_the_url() {
    let dir = tempfile::tempdir().unwrap();
    let html = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&html)
        .await;
    let d = Discovery::new(dir.path(), providers(&base(&html), &json!({})));
    let err = d.refresh("omniroute").await.unwrap_err().to_string();
    assert!(
        err.contains("did not return JSON") && err.contains("/v1/models"),
        "{err}"
    );

    let dataless = gateway(200, json!({ "models": [] }), 1).await;
    let d = Discovery::new(dir.path(), providers(&base(&dataless), &json!({})));
    let err = d.refresh("omniroute").await.unwrap_err().to_string();
    assert!(err.contains("no data array"), "{err}");
    assert!(
        !dir.path().join("cache").exists(),
        "nothing cached from a failed answer"
    );
}

#[tokio::test]
async fn cold_start_caches_the_models_and_a_later_start_reads_them_without_network() {
    let server = gateway(200, json!({ "data": [{ "id": "m1", "context_length": 4096 }] }), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["m1"]);

    let file = std::fs::read_to_string(dir.path().join("cache").join("discovery-omniroute.json")).unwrap();
    let record: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(record["baseUrl"], base(&server));
    let cached = &record["models"][0];
    assert_eq!(cached["id"], "m1");
    assert_eq!(cached["contextWindow"], 4096);
    assert_eq!(cached["maxTokens"], 16_384);
    assert_eq!(cached["cost"]["input"], 0);

    // The mock expects exactly one request: the second start answers from the cache.
    let again = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    again.start().await;
    assert_eq!(ids(&again.models("omniroute")), ["m1"]);
}

#[tokio::test]
async fn a_cache_for_another_base_url_is_not_used() {
    let server = gateway(200, json!({ "data": [{ "id": "m1" }] }), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    let moved = Arc::new(Discovery::new(
        dir.path(),
        providers("http://127.0.0.1:1/v1", &json!({})),
    ));
    moved.start().await;
    assert_eq!(
        moved.models("omniroute").len(),
        0,
        "the cold fetch failed; the old cache is not used"
    );
}

#[tokio::test]
async fn a_cold_start_that_fails_has_no_models_and_a_refresh_retries() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(2)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    assert_eq!(d.models("omniroute").len(), 0);
    assert!(d.refresh("omniroute").await.is_err());
    assert!(!dir.path().join("cache").exists());
}

#[tokio::test]
async fn before_the_session_starts_refresh_answers_from_the_cache() {
    let server = gateway(200, json!({ "data": [{ "id": "m1" }] }), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    let models = d.refresh("omniroute").await.unwrap();
    assert_eq!(ids(&models), ["m1"], "no second request: the mock expects one");
}

#[tokio::test]
async fn refresh_fetches_after_the_session_starts_and_reuses_within_a_minute() {
    let server = gateway(200, json!({ "data": [{ "id": "m1" }] }), 2).await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    d.mark_session_started();
    assert_eq!(ids(&d.refresh("omniroute").await.unwrap()), ["m1"]);
    assert_eq!(
        ids(&d.refresh("omniroute").await.unwrap()),
        ["m1"],
        "reused: the mock expects two requests in all"
    );
}

#[tokio::test]
async fn an_empty_refresh_answer_replaces_the_models_but_keeps_the_cache_file() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [{ "id": "old" }] })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [] })))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["old"]);
    d.mark_session_started();
    assert_eq!(d.refresh("omniroute").await.unwrap().len(), 0);
    assert_eq!(d.models("omniroute").len(), 0, "the empty answer is what is registered");
    assert_eq!(
        d.refresh("omniroute").await.unwrap().len(),
        0,
        "reused within a minute, no request"
    );
    let file = std::fs::read_to_string(dir.path().join("cache").join("discovery-omniroute.json")).unwrap();
    assert!(file.contains("\"old\""), "empty lists are not cached");
}

#[tokio::test]
async fn a_cached_start_with_a_key_refreshes_in_the_background() {
    let dir = tempfile::tempdir().unwrap();
    write_auth(dir.path(), &json!({ "omniroute": { "type": "api_key", "key": KEY } }));
    let server = gateway(200, json!({ "data": [{ "id": "fresh" }] }), 1).await;
    let cache = dir.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let stale = json!({ "baseUrl": base(&server), "models": [{ "id": "stale", "name": "stale", "reasoning": false,
        "input": ["text"], "contextWindow": 1, "maxTokens": 1, "cost": {} }] });
    std::fs::write(cache.join("discovery-omniroute.json"), stale.to_string()).unwrap();

    let d = Arc::new(Discovery::new(dir.path(), providers(&base(&server), &json!({}))));
    d.start().await;
    assert_eq!(ids(&d.models("omniroute")), ["stale"], "the cache answers at once");
    let mut ready = false;
    for _ in 0..100 {
        if ids(&d.models("omniroute")) == ["fresh"] {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ready, "the background fetch replaced the models");
    let file = std::fs::read_to_string(cache.join("discovery-omniroute.json")).unwrap();
    assert!(file.contains("\"fresh\""), "the background answer is cached");
}

#[tokio::test]
async fn unknown_providers_and_missing_catalogs_give_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let d = Discovery::new(dir.path(), providers("http://127.0.0.1:1/v1", &json!({})));
    assert_eq!(d.models("nope").len(), 0);
    let err = d.refresh("nope").await.unwrap_err().to_string();
    assert!(err.contains("nope is not a discovery provider"), "{err}");
    assert_eq!(catalog_providers(&dir.path().join("missing.json")).len(), 0);
}

#[test]
fn the_catalog_keeps_only_discovery_providers_and_reads_a_bom() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("model-profiles.json");
    let text = json!({ "providers": {
        "anthropic": { "builtin": true },
        "omniroute": { "baseUrl": "http://127.0.0.1:8000/v1", "discovery": true },
        "llama-swap": { "baseUrl": "http://x/v1" },
        "no-url": { "discovery": true },
        "not-object": 3,
    } })
    .to_string();
    std::fs::write(&file, format!("\u{feff}{text}")).unwrap();
    let found = catalog_providers(&file);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "omniroute");
    assert_eq!(found[0].base_url, "http://127.0.0.1:8000/v1");
    std::fs::write(&file, "{ not json").unwrap();
    assert_eq!(catalog_providers(&file).len(), 0);
}

/// Two discovery providers, `one` at `one` and `two` at `two`.
fn two_providers(one: &str, two: &str) -> Vec<DiscoveryProvider> {
    parse_catalog(&json!({ "providers": {
        "one": { "baseUrl": one, "api": "openai-completions", "discovery": true },
        "two": { "baseUrl": two, "api": "openai-completions", "discovery": true },
    }}))
}

/// A provider whose cold-start fetch fails is reported by the start (a wrong key or a gateway that is down is not
/// silent any more), and the other provider still has its models.
#[tokio::test]
async fn a_start_reports_a_provider_whose_cold_fetch_failed() {
    let bad = gateway(401, json!({ "error": "no" }), 1).await;
    let good = gateway(200, json!({ "data": [{ "id": "m" }] }), 1).await;
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), two_providers(&base(&bad), &base(&good))));
    let errors = d.start().await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("one") && errors[0].contains("401"), "{errors:?}");
    assert_eq!(ids(&d.models("two")), ["m"], "the other provider still has its models");
}

/// Two providers that do not answer are waited for together: one cold-fetch timeout, not one after the other.
#[tokio::test]
async fn two_hanging_cold_fetches_are_waited_for_together() {
    let (a, b) = (MockServer::start().await, MockServer::start().await);
    for server in [&a, &b] {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_mins(1)))
            .mount(server)
            .await;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = Arc::new(Discovery::new(dir.path(), two_providers(&base(&a), &base(&b))));
    let started = std::time::Instant::now();
    let errors = d.start().await;
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the two 5 s timeouts ran one after the other ({:?})",
        started.elapsed()
    );
}
