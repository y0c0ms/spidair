//! models.dev as the catalog source, against a recorded sample of `https://models.dev/api.json` (never the network).
//!
//! The fixture `tests/fixtures/models-dev-api.json` is one real answer, trimmed: the two opencode providers with each
//! model's id, name, reasoning/attachment flags, limits, prices and its own `provider` (`npm`, `api`) — descriptions,
//! release notes and the other 322 providers dropped. The live answer it came from listed **45 models for
//! opencode-go** and **146 for opencode**, 324 providers in all, and is why the operator could not find `big-pickle`
//! ("Big Pickle") or `glm-5.2`/`grok-4.7` in the engine's 25 + 40 model snapshot.
//!
//! The counts below are the acceptance for the merge: opencode-go ends with 47 rows (45 the remote lists, plus the two
//! the catalog has and the remote dropped, MARKED stale), opencode with 147 (146 + one stale), and a `models.json`
//! override always wins.

use std::collections::BTreeMap;

use serde_json::json;
use spidair_config::{Config, MODELS_DEV_URL};
use spidair_types::Model;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::{Dir, KEY};

/// The recorded answer (one real `api.json`, trimmed; see the module doc).
const FIXTURE: &str = include_str!("../fixtures/models-dev-api.json");
/// The URL the fixture is served at and the cache is written for: the real source, never contacted.
const URL: &str = "https://models.dev/api.json";

/// A dir whose two opencode providers have a key (a model with no credentials never reaches the panel), and a config
/// reading models.dev from `models_dev_url`.
fn dir_with_keys() -> Dir {
    let dir = Dir::new();
    dir.write(
        "auth.json",
        &json!({
            "opencode": { "type": "api_key", "key": KEY },
            "opencode-go": { "type": "api_key", "key": KEY }
        }),
    );
    dir
}

fn config_for(dir: &Dir, models_dev_url: &str) -> Config {
    dir.config(&[(MODELS_DEV_URL, models_dev_url)])
}

/// A server that answers `/api.json` with `body` (status 200 unless `status` says otherwise).
async fn serving(status: u16, body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    server
}

fn of_provider<'a>(models: &'a [Model], provider: &str) -> Vec<&'a Model> {
    models.iter().filter(|m| m.provider == provider).collect()
}

fn row<'a>(models: &'a [Model], provider: &str, id: &str) -> &'a Model {
    models
        .iter()
        .find(|m| m.provider == provider && m.id == id)
        .unwrap_or_else(|| panic!("{provider}/{id} is in the catalog"))
}

/// The acceptance: after a refresh the Go list is the remote's 45 models plus the two the catalog keeps and marks
/// stale, glm-5.2 and grok-4.7 are there, the opencode list is the remote's 146 plus one stale and big-pickle is
/// there, and hy4-flash-free and kimi-k2.7-code carry the stale mark.
#[tokio::test]
async fn a_refresh_reads_models_dev_and_marks_what_it_dropped() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(of_provider(&before, "opencode-go").len(), 25, "the built-in snapshot");

    let (models, errors) = config.refresh_models(&before).await;
    assert!(errors.is_empty(), "{errors:?}");

    // opencode-go: 45 rows models.dev lists, plus the two the catalog has and models.dev dropped (kept, marked).
    let go = of_provider(&models, "opencode-go");
    assert_eq!(go.len(), 47, "45 remote + 2 kept");
    assert_eq!(go.iter().filter(|m| !m.stale).count(), 45);
    let glm = row(&models, "opencode-go", "glm-5.2");
    assert_eq!(glm.name, "GLM-5.2");
    assert_eq!((glm.context_window, glm.max_tokens), (1_000_000, 131_072));
    assert_eq!(glm.api, "openai-completions");
    assert_eq!(glm.base_url, "https://opencode.ai/inference/go/openai/v1");
    assert!(row(&models, "opencode-go", "grok-4.7").reasoning, "grok-4.7 is there");
    for stale in ["hy4-flash-free", "kimi-k2.7-code"] {
        let model = row(&models, "opencode-go", stale);
        assert!(model.stale, "{stale} is marked stale, not deleted");
        assert_eq!(
            model.base_url, "https://opencode.ai/inference/go/openai/v1",
            "{stale} keeps the api/base URL mapping the catalog gave it"
        );
    }

    // opencode: 146 rows models.dev lists plus the one dropped and kept; big-pickle is the model he could not find.
    let plain = of_provider(&models, "opencode");
    assert_eq!(plain.len(), 147, "146 remote + 1 kept");
    assert_eq!(plain.iter().filter(|m| !m.stale).count(), 146);
    let pickle = row(&models, "opencode", "big-pickle");
    assert_eq!(pickle.name, "Big Pickle");
    assert_eq!(pickle.provider, "opencode", "an opencode model, not an opencode-go one");
    assert!(row(&models, "opencode", "kimi-k2.7-code").stale);
    assert!(!row(&models, "opencode", "glm-5.2").stale);

    // The two providers' api/base URL mapping is intact: 19 + 6 of the catalog's own rows keep theirs, and the remote's
    // new ones are routed the same way.
    let mut split: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for model in &go {
        *split.entry((model.api.as_str(), model.base_url.as_str())).or_default() += 1;
    }
    assert_eq!(
        split,
        BTreeMap::from([
            (("anthropic-messages", "https://opencode.ai/inference/go/anthropic"), 7),
            (
                ("google-generative-ai", "https://opencode.ai/inference/go/google/v1beta"),
                2
            ),
            (("openai-completions", "https://opencode.ai/inference/go/openai/v1"), 32),
            (("openai-responses", "https://opencode.ai/inference/go/openai/v1"), 6),
        ])
    );

    // The panel's source line says what answered, with the counts and the stale rows.
    let sources = config.model_sources(&models);
    assert_eq!(
        sources,
        ["models.dev: fetched now (opencode 146, opencode-go 45, anthropic 0, google 0) · 3 stale"]
    );
    // And it is cached for the next start, with its fetch timestamp.
    let cache: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("cache/models-dev.json")).unwrap()).unwrap();
    assert_eq!(cache["url"], json!(server.uri()));
    assert!(cache["fetchedAt"].as_i64().unwrap_or(0) > 0);
}

/// The wire split models.dev gives opencode-go is pinned: 30 chat-completions models and 6 Responses models on the openai
/// URL, 7 on the anthropic one and 2 on the Gemini one. A models.dev change that re-routes a model shows up here instead of quietly calling the wrong API.
#[tokio::test]
async fn the_opencode_go_wire_split_is_pinned() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    let config = config_for(&dir, &server.uri());
    let catalog: Vec<Model> = config.models().to_vec();
    let remote = spidair_models::models_dev::fetch(&server.uri(), std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(remote.count("opencode-go"), 45);
    assert_eq!(remote.count("opencode"), 146);
    assert_eq!(
        remote.api_split("opencode-go", &catalog),
        BTreeMap::from([
            ("anthropic-messages".to_owned(), 7),
            ("google-generative-ai".to_owned(), 2),
            ("openai-completions".to_owned(), 30),
            ("openai-responses".to_owned(), 6),
        ])
    );
    assert_eq!(remote.api_split("opencode", &catalog).values().sum::<usize>(), 146);
}

/// A cold start reads the cache: no network at all, the same merged catalog, and the source line says it is the cache.
#[tokio::test]
async fn a_cold_start_reads_the_cache_without_the_network() {
    let dir = dir_with_keys();
    let remote = spidair_models::models_dev::parse(
        URL,
        &serde_json::from_str(FIXTURE).unwrap(),
        spidair_models::models_dev::now_ms(),
    )
    .unwrap();
    spidair_models::models_dev::write_cache(&dir.0, &remote);

    // The real URL (never contacted: a cold start reads only the cache) and a cache on disk.
    let mut config = dir.config(&[(MODELS_DEV_URL, URL)]);
    config.discover_models().await;
    let models: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(of_provider(&models, "opencode-go").len(), 47);
    assert_eq!(of_provider(&models, "opencode").len(), 147);
    assert_eq!(row(&models, "opencode", "big-pickle").name, "Big Pickle");
    let sources = config.model_sources(&models);
    assert_eq!(sources.len(), 1);
    assert!(
        sources[0].starts_with("models.dev: cache from ") && sources[0].ends_with("· 3 stale"),
        "{sources:?}"
    );
}

/// With no cache and no network the built-in catalog still works: the source is one error line and the list is the
/// snapshot it always was.
#[tokio::test]
async fn with_no_cache_and_no_network_the_builtin_catalog_still_works() {
    let dir = dir_with_keys();
    // Port 1 on the loopback: refused at once, no route out.
    let mut config = config_for(&dir, "http://127.0.0.1:1/api.json");
    config.discover_models().await;
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(of_provider(&before, "opencode-go").len(), 25, "the cache is empty");

    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["models.dev: offline"]);
    assert_eq!(
        of_provider(&models, "opencode-go").len(),
        25,
        "the built-in catalog is used"
    );
    assert!(models.iter().all(|m| !m.stale), "nothing is known to be stale");
    assert_eq!(
        config.model_sources(&models),
        ["models.dev: catalog only (no cache)"],
        "the panel can tell nothing new from a failed fetch: the error line is there, and this line says catalog only"
    );
}

/// A source that answers with a bad status, and one that answers with something else, are each named: `models.dev: 503`
/// and `models.dev: parse`.
#[tokio::test]
async fn a_bad_status_and_a_parse_failure_are_each_named() {
    let server = serving(503, "{}".to_owned()).await;
    let dir = dir_with_keys();
    let config = config_for(&dir, &server.uri());
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["models.dev: 503"]);
    assert_eq!(of_provider(&models, "opencode-go").len(), 25);

    let server = serving(200, "<html>not the catalog</html>".to_owned()).await;
    let dir = dir_with_keys();
    let config = config_for(&dir, &server.uri());
    let (_, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["models.dev: parse"]);
}

/// A `SPIDAIR_MODELS_DEV_URL` that is not a URL is a wrong setting, not a dead endpoint: `models.dev: bad url` (never
/// `offline`, which would blame the network and hide the typo for as long as the setting kept it), and no request is
/// attempted for it. The built-in catalog is what the session shows.
#[tokio::test]
async fn a_malformed_url_is_a_bad_url_and_makes_no_request() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    // The right host and port, the scheme mistyped: what editing the setting by hand looks like.
    let typo = server.uri().replacen("http://", "http//", 1);
    let mut config = config_for(&dir, &typo);
    config.discover_models().await;
    assert!(
        config.wants_models_dev_fetch(),
        "nothing cached under that value: the start tries once"
    );
    assert_eq!(
        config.models_dev_url().as_deref(),
        Some(typo.as_str()),
        "returned as typed"
    );

    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["models.dev: bad url"]);
    assert_eq!(requests(&server).await, 0, "a value that is not a URL is not called");
    assert_eq!(
        of_provider(&models, "opencode-go").len(),
        25,
        "the built-in catalog is used"
    );
    // `off` is still the way to turn the source off, and says nothing.
    let off = config_for(&dir_with_keys(), "off");
    assert_eq!(off.models_dev_url(), None);
}

/// The requests the fake saw (`0` when it saw none).
async fn requests(server: &MockServer) -> usize {
    server.received_requests().await.unwrap_or_default().len()
}

/// (a) An agent dir with no cache asks the start for its own fetch, and once that fetch lands the catalogue holds the
/// remote's models and the cache file exists with its `fetchedAt`.
#[tokio::test]
async fn a_start_with_no_cache_fetches_once_and_the_catalogue_holds_the_remote_models() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    assert!(config.wants_models_dev_fetch(), "no cache at all: the start fetches");
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(of_provider(&before, "opencode-go").len(), 25, "the built-in snapshot");
    assert!(!spidair_models::models_dev::cache_file(&dir.0).exists());

    // What the start runs in the background is exactly what Ctrl+R runs (the interactive host calls it on a task).
    let (models, errors) = config.refresh_models(&before).await;
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(of_provider(&models, "opencode-go").len(), 47);
    assert_eq!(row(&models, "opencode", "big-pickle").name, "Big Pickle");
    assert_eq!(row(&models, "opencode-go", "glm-5.2").context_window, 1_000_000);
    assert_eq!(requests(&server).await, 1, "one attempt, and no more");

    // The fetch wrote the cache the next start reads, with the fetch timestamp.
    let cache: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(spidair_models::models_dev::cache_file(&dir.0)).unwrap())
            .unwrap();
    assert_eq!(cache["url"], json!(server.uri()));
    assert!(cache["fetchedAt"].as_i64().unwrap_or(0) > 0, "{cache}");
    assert!(
        !config.wants_models_dev_fetch(),
        "the next start has its cache and fetches nothing"
    );
}

/// (b) An agent dir with a cache that parses is used as it is: the fake sees not one request and the cached list is
/// what the session offers.
#[tokio::test]
async fn a_start_with_a_cache_fetches_nothing_and_the_session_offers_the_cached_list() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    let remote = spidair_models::models_dev::parse(
        &server.uri(),
        &serde_json::from_str(FIXTURE).unwrap(),
        spidair_models::models_dev::now_ms(),
    )
    .unwrap();
    spidair_models::models_dev::write_cache(&dir.0, &remote);

    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    assert!(
        !config.wants_models_dev_fetch(),
        "a cache that parses is read, never refetched"
    );
    let models: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(
        of_provider(&models, "opencode-go").len(),
        47,
        "the cached catalog, not the snapshot"
    );
    assert_eq!(row(&models, "opencode", "big-pickle").name, "Big Pickle");
    assert_eq!(requests(&server).await, 0, "no network at all");
    let sources = config.model_sources(&models);
    assert!(
        sources[0].starts_with("models.dev: cache from ") && sources[0].ends_with("· 3 stale"),
        "{sources:?}"
    );
}

/// (c) No cache and an endpoint that only fails: one request for one refresh, the built-in catalog, and the
/// `catalog only` line.
#[tokio::test]
async fn a_refresh_with_no_cache_and_a_failing_endpoint_asks_once_and_keeps_the_builtin_catalog() {
    let server = serving(503, "{}".to_owned()).await;
    let dir = dir_with_keys();
    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    assert!(config.wants_models_dev_fetch());
    let before: Vec<Model> = config.available().into_iter().cloned().collect();

    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(
        errors,
        ["models.dev: 503"],
        "the one error line, named as it always was"
    );
    assert_eq!(of_provider(&models, "opencode-go").len(), 25, "the built-in catalog");
    assert_eq!(requests(&server).await, 1, "one attempt");
    assert_eq!(
        config.model_sources(&models),
        ["models.dev: catalog only (no cache)"],
        "the panel's source line stays what it was"
    );
    assert!(
        !spidair_models::models_dev::cache_file(&dir.0).exists(),
        "a failed fetch writes no cache"
    );
}

/// (d) An empty catalogue at start — a cache file that parses but lists no model — is no better than none: exactly one
/// fetch, and the catalogue is the remote's afterwards.
#[tokio::test]
async fn an_empty_catalogue_at_start_fetches_exactly_once() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    let empty = spidair_models::models_dev::parse(&server.uri(), &json!({}), 1).unwrap();
    assert!(empty.is_empty());
    spidair_models::models_dev::write_cache(&dir.0, &empty);

    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    assert!(config.wants_models_dev_fetch(), "a cache with no model is no cache");
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(
        of_provider(&before, "opencode-go").len(),
        25,
        "nothing was merged from the empty cache"
    );

    let (models, errors) = config.refresh_models(&before).await;
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(requests(&server).await, 1, "exactly one fetch");
    assert_eq!(of_provider(&models, "opencode").len(), 147);
    assert_eq!(row(&models, "opencode", "big-pickle").name, "Big Pickle");
}

/// A refresh whose fetch fails keeps the cached catalogue and its stale marks: the providers keep their rows.
#[tokio::test]
async fn a_failed_refresh_keeps_the_cached_catalogue() {
    let server = serving(503, "{}".to_owned()).await;
    let dir = dir_with_keys();
    let remote = spidair_models::models_dev::parse(
        &server.uri(),
        &serde_json::from_str(FIXTURE).unwrap(),
        spidair_models::models_dev::now_ms(),
    )
    .unwrap();
    spidair_models::models_dev::write_cache(&dir.0, &remote);
    let mut config = config_for(&dir, &server.uri());
    config.discover_models().await;
    let before: Vec<Model> = config.available().into_iter().cloned().collect();
    assert_eq!(of_provider(&before, "opencode-go").len(), 47);

    let (models, errors) = config.refresh_models(&before).await;
    assert_eq!(errors, ["models.dev: 503"]);
    let go = of_provider(&models, "opencode-go");
    assert_eq!(go.len(), 47, "the cached catalogue is kept");
    assert_eq!(go.iter().filter(|m| m.stale).count(), 2, "the stale marks stay");
}

/// The source off (`SPIDAIR_MODELS_DEV_URL=off`) turns the automatic fetch off with it.
#[tokio::test]
async fn a_start_with_the_source_off_fetches_nothing() {
    let dir = dir_with_keys();
    let mut config = config_for(&dir, "off");
    config.discover_models().await;
    assert!(!config.wants_models_dev_fetch(), "the operator turned the source off");
    assert_eq!(config.model_sources(config.models()), [] as [String; 0]);
}

/// A `models.json` override always wins over the remote: it is never marked stale even when models.dev dropped the
/// model, its fields are the ones the operator set, and a model the remote lists keeps the local name and window.
#[tokio::test]
async fn a_models_json_override_wins_and_is_never_marked_stale() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let dir = dir_with_keys();
    dir.write(
        "models.json",
        &json!({"providers": {"opencode-go": {"modelOverrides": {
            "hy4-flash-free": {"contextWindow": 4242, "subagent": false},
            "glm-5.2": {"name": "My GLM", "contextWindow": 777}
        }}}}),
    );
    let config = config_for(&dir, &server.uri());
    let (models, errors) = config.refresh_models(&[]).await;
    assert!(errors.is_empty(), "{errors:?}");
    let kept = row(&models, "opencode-go", "hy4-flash-free");
    assert!(!kept.stale, "the operator's own model is never stale");
    assert_eq!(kept.context_window, 4242, "the override's window wins");
    assert_eq!(kept.subagent, Some(false), "and its capability");
    let mine = row(&models, "opencode-go", "glm-5.2");
    assert_eq!((mine.name.as_str(), mine.context_window), ("My GLM", 777));
    assert!(!mine.stale);
    assert!(
        row(&models, "opencode-go", "kimi-k2.7-code").stale,
        "a model with no override and no remote entry is still marked"
    );
    assert_eq!(of_provider(&models, "opencode-go").len(), 47);
}

/// A `models.json` `compat` override merges into the switches a model has, and it turns the models.dev GPT-6 default
/// off: the default is on for a GPT-6 row of `opencode-go` in the fixture (not for `opencode`) and off where the operator
/// says so.
#[tokio::test]
async fn a_compat_override_merges_into_the_switches_and_turns_the_effort_default_off() {
    let server = serving(200, FIXTURE.to_owned()).await;
    let go_luna = |compat: serde_json::Value| {
        json!({"providers": {
            "opencode-go": {"modelOverrides": {"gpt-6-luna": {"compat": compat}}},
            "opencode": {"modelOverrides": {"gpt-6-sol": {"compat": {"sessionAffinityFormat": "openai-nosession"}}}}
        }})
    };
    for (overrides, expected) in [
        (json!({"providers": {}}), json!({"supportsMidConvoEffort": true})),
        (
            go_luna(json!({"sessionAffinityFormat": "openai-nosession"})),
            json!({"supportsMidConvoEffort": true, "sessionAffinityFormat": "openai-nosession"}),
        ),
        (
            go_luna(json!({"supportsMidConvoEffort": false})),
            json!({"supportsMidConvoEffort": false}),
        ),
    ] {
        let dir = dir_with_keys();
        dir.write("models.json", &overrides);
        let config = config_for(&dir, &server.uri());
        let (models, errors) = config.refresh_models(&[]).await;
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            row(&models, "opencode-go", "gpt-6-luna").compat,
            Some(expected),
            "{overrides}"
        );
        let zen = row(&models, "opencode", "gpt-6-sol");
        assert_eq!(zen.api, "openai-responses");
        let zen_override = overrides["providers"]["opencode"]["modelOverrides"]["gpt-6-sol"]["compat"].clone();
        assert_eq!(
            zen.compat,
            (!zen_override.is_null()).then_some(zen_override),
            "OpenCode Zen gets no effort default"
        );
    }
}
