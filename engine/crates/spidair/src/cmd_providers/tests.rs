//! `spidair providers import` in process: what each command prints, what lands in `auth.json` and in the models
//! `providers`, what is refused, and that no key is ever printed.

use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::fixtures::{Machine, OMP_KEY, PI_ACME, PI_KEY, assert_no_secret, opts};

/// A conflict answer of "keep": the default.
const KEEP: bool = false;
/// A conflict answer of "replace": `--replace`.
const REPLACE: bool = true;

#[test]
fn list_names_every_harness_and_a_broken_file_is_the_exit_code() {
    let h = Machine::new();
    h.pi();
    h.broken_omp();
    let (code, out) = h.run(&opts(None, false, &[], KEEP));
    assert_eq!(code, 1, "an unreadable harness is a failure: {out}");
    assert_eq!(out.lines().count(), 5, "one line per harness: {out}");
    assert!(out.contains("Pi: 2 keys, 1 endpoint, 1 sign-in"), "{out}");
    assert!(out.contains("oh-my-pi (omp): omp agent.db: not a database"), "{out}");
    assert!(out.contains("Claude Code: not installed"), "{out}");
    assert!(out.contains("OpenCode: not installed"), "{out}");
    assert!(out.contains("Antigravity / Google Cloud: not installed"), "{out}");
    assert_no_secret(&out);
}

#[test]
fn list_succeeds_when_every_reader_works() {
    let h = Machine::new();
    h.pi();
    let (code, out) = h.run(&opts(None, false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Pi: 2 keys, 1 endpoint, 1 sign-in"), "{out}");
    assert!(out.contains("oh-my-pi (omp): not installed"), "{out}");
}

#[test]
fn an_unknown_harness_is_refused_and_nothing_is_written() {
    let h = Machine::new();
    h.pi();
    let before = h.snapshot();
    let (code, out) = h.run(&opts(Some("nope"), true, &[], REPLACE));
    assert_eq!(code, 2, "a bad name is a usage error: {out}");
    assert_eq!(h.snapshot(), before);
}

#[test]
fn a_missing_harness_is_one_line_and_a_success() {
    let h = Machine::new();
    let (code, out) = h.run(&opts(Some("claude"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.trim(), "Claude Code: not installed");
    assert!(!h.agent.join("auth.json").exists());
}

#[test]
fn plan_lists_what_each_row_becomes_and_writes_nothing() {
    let h = Machine::new();
    h.pi();
    let before = h.snapshot();
    let (code, out) = h.run(&opts(Some("pi"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("openai  key copied"), "{out}");
    assert!(out.contains("anthropic  sign in again"), "{out}");
    assert!(
        out.contains("acme  key copied · endpoint recreated (llm.acme.test)"),
        "one line per row, its parts joined: {out}"
    );
    assert_eq!(h.snapshot(), before, "a plan writes nothing");
    assert_no_secret(&out);
}

#[test]
fn yes_writes_the_key_and_the_endpoint_under_the_agent_dir() {
    let h = Machine::new();
    h.pi();
    h.agent_file("models.json", &json!({"defaultModel": "x"}).to_string());
    let (code, out) = h.run(&opts(Some("pi"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("openai  added"), "{out}");
    assert!(out.contains("acme  added"), "{out}");
    assert!(out.contains("anthropic  sign in: /login anthropic"), "{out}");
    assert_eq!(h.auth()["openai"], json!({"type": "api_key", "key": PI_KEY}));
    assert_eq!(
        h.auth()["acme"]["key"],
        PI_ACME,
        "the endpoint's key is a key, in auth.json"
    );
    let models = h.models();
    assert_eq!(models["defaultModel"], "x", "the rest of models.json is kept");
    assert_eq!(models["providers"]["acme"]["baseUrl"], "https://llm.acme.test/v1");
    assert!(
        models["providers"]["acme"].get("apiKey").is_none(),
        "the key is not copied into models.json"
    );
    for name in ["auth.json", "models.json"] {
        assert_private(&h.agent.join(name));
    }
    assert_no_secret(&out);
}

/// Owner-only, as the credentials file must be.
#[expect(
    clippy::expect_used,
    reason = "a file the run did not write must fail the test loudly"
)]
fn assert_private(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = fs::metadata(path).expect("written").permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{} is readable by the owner only", path.display());
}

#[test]
fn a_rerun_rewrites_nothing_and_leaves_the_sources_alone() {
    let h = Machine::new();
    h.pi();
    let source = h.snapshot();
    let (code, out) = h.run(&opts(Some("pi"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    let (auth_bytes, models_bytes) = (h.auth_text(), h.models_text());
    let mine: Vec<PathBuf> = h
        .snapshot()
        .into_iter()
        .filter(|(path, _)| path.starts_with(&h.agent) && path.extension().is_some_and(|end| end == "json"))
        .map(|(path, _)| path)
        .collect();
    let (code, out) = h.run(&opts(Some("pi"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("openai  already imported"), "{out}");
    assert!(out.contains("acme  already imported"), "{out}");
    assert_eq!(h.auth_text(), auth_bytes, "a rerun rewrites no key");
    assert_eq!(h.models_text(), models_bytes, "a rerun rewrites no endpoint");
    let others: Vec<_> = h
        .snapshot()
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&h.agent))
        .collect();
    assert_eq!(others, source, "the other harnesses' files are untouched");
    assert_eq!(mine.len(), 2, "spidair wrote auth.json and models.json: {mine:?}");
    assert_no_secret(&out);
}

#[test]
fn only_limits_the_plan_and_the_apply() {
    let h = Machine::new();
    h.pi();
    let (code, out) = h.run(&opts(Some("pi"), false, &["openai"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert_eq!(out.trim(), "openai  key copied", "only the named row: {out}");
    let (code, out) = h.run(&opts(Some("pi"), true, &["openai"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert_eq!(h.auth()["openai"]["key"], PI_KEY);
    assert_eq!(h.auth().as_object().map(serde_json::Map::len), Some(1), "nothing else");
    assert!(!h.agent.join("models.json").exists(), "--only kept the acme row out");
}

#[test]
fn a_conflict_is_kept_unless_replace_is_given() {
    let h = Machine::new();
    h.pi();
    h.agent_file(
        "auth.json",
        &json!({"openai": {"type": "api_key", "key": "sk-FAKE-OLD-0009"}}).to_string(),
    );
    let (code, out) = h.run(&opts(Some("pi"), true, &["openai"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("openai  kept (different one exists; --replace to replace)"),
        "{out}"
    );
    assert_eq!(h.auth()["openai"]["key"], "sk-FAKE-OLD-0009");
    let (code, out) = h.run(&opts(Some("pi"), true, &["openai"], REPLACE));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("openai  replaced"), "{out}");
    assert_eq!(h.auth()["openai"]["key"], PI_KEY);
    assert_no_secret(&out);
}

#[test]
fn a_key_conflict_answers_keep_for_every_row_of_one_run() {
    let h = Machine::new();
    h.pi();
    h.agent_file(
        "models.json",
        &json!({"providers": {"acme": {"baseUrl": "https://other.test/v1"}}}).to_string(),
    );
    h.agent_file(
        "auth.json",
        &json!({"openai": {"type": "api_key", "key": "sk-FAKE-OLD-0009"}}).to_string(),
    );
    let (code, out) = h.run(&opts(Some("pi"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("openai  kept (different one exists; --replace to replace)"),
        "{out}"
    );
    assert_eq!(h.auth()["openai"]["key"], "sk-FAKE-OLD-0009");
    assert!(
        out.contains("acme  kept (different one exists; --replace to replace)"),
        "{out}"
    );
    assert_eq!(
        h.models()["providers"]["acme"]["baseUrl"],
        "https://other.test/v1",
        "the kept endpoint is not touched"
    );
    let (code, out) = h.run(&opts(Some("pi"), true, &[], REPLACE));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("acme  replaced"), "{out}");
    assert_eq!(h.models()["providers"]["acme"]["api"], "openai-completions");
}

#[test]
fn a_broken_models_json_is_refused_and_nothing_is_written() {
    let h = Machine::new();
    h.pi();
    h.agent_file("models.json", "{ not json");
    h.agent_file("auth.json", "{}");
    let (code, out) = h.run(&opts(Some("pi"), true, &[], REPLACE));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("models.json is not a JSON object (line 1); nothing was changed"),
        "{out}"
    );
    assert_eq!(h.models_text(), "{ not json");
    assert_eq!(h.auth_text(), "{}", "no key was written before the models error");
}

#[test]
fn a_providers_value_that_is_not_an_object_is_refused() {
    let h = Machine::new();
    h.pi();
    h.agent_file("models.json", &json!({"providers": []}).to_string());
    let (code, out) = h.run(&opts(Some("pi"), true, &[], REPLACE));
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("error: models.json: providers is not an object; left untouched"),
        "{out}"
    );
    assert_eq!(h.models()["providers"], json!([]));
}

#[test]
fn an_unreadable_harness_file_fails_the_run() {
    let h = Machine::new();
    h.pi();
    h.write("home/.pi/agent/models.json", "{ not json");
    let (code, out) = h.run(&opts(Some("pi"), false, &[], KEEP));
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("Pi: Pi models.json: not valid JSON"), "{out}");
}

#[test]
fn claude_code_only_offers_a_browser_sign_in() {
    let h = Machine::new();
    h.write("home/.claude/settings.json", "{}");
    let (code, out) = h.run(&opts(Some("claude"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        out.trim(),
        "anthropic  Sign in to Anthropic (Claude Pro/Max) in the browser: /login anthropic"
    );
    assert_eq!(h.auth(), json!({}), "a sign-in offer imports nothing");
    assert!(!h.agent.join("models.json").exists(), "no endpoint was offered");
}

#[test]
fn the_omp_harness_copies_its_keys_and_hands_the_google_grant_to_login() {
    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    let (code, out) = h.run(&opts(Some("omp"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("groq  added"), "{out}");
    assert_eq!(h.auth()["groq"]["key"], OMP_KEY);
    // omp holds the Google grant too, but the Google routes belong to the google harness: here it is a sign-in row.
    assert!(
        out.contains("google-antigravity  sign in: /login google-antigravity"),
        "{out}"
    );
    assert!(!h.agent.join("models.json").exists(), "no Vertex provider was imported");
    assert_no_secret(&out);
}

#[test]
fn google_plan_shows_each_route_and_the_note_of_a_missing_client() {
    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    h.local_core();
    let (code, out) = h.run(&opts(Some("google"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("subscription  import the omp sign-in (new)"), "{out}");
    assert!(
        out.contains("An imported sign-in works until it expires"),
        "importing needs no client, refreshing does: {out}"
    );
    assert!(out.contains("vertex  proj-a  europe-west4  new"), "{out}");
    assert!(out.contains("vertex  proj-b  global  new"), "{out}");
    assert!(out.contains("core  local core provider"), "{out}");
    assert_no_secret(&out);
}

#[test]
fn google_plan_without_a_grant_asks_for_the_browser_sign_in() {
    let h = Machine::new();
    h.antigravity();
    h.gcloud();
    let (code, out) = h.run(&opts(Some("google"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("subscription  sign in: /login google-antigravity"),
        "{out}"
    );
    assert!(
        out.contains("Google AI subscription sign-in needs the Antigravity OAuth client"),
        "signing in needs the client: {out}"
    );
    assert!(!out.contains("An imported sign-in"), "{out}");
}

#[test]
fn google_plan_repeats_gcloud_trouble_as_a_note() {
    let h = Machine::new();
    h.omp(true);
    h.failing_gcloud();
    let (code, out) = h.run(&opts(Some("google"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("note: gcloud configurations list: exited with code 3"),
        "{out}"
    );
    assert!(!out.contains("vertex"), "no project was read: {out}");
}

#[test]
fn google_plan_after_an_import_says_already_imported() {
    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    let (code, out) = h.run(&opts(Some("google"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    let (code, out) = h.run(&opts(Some("google"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("subscription  import the omp sign-in (already imported)"),
        "{out}"
    );
    assert!(out.contains("vertex  proj-a  europe-west4  already imported"), "{out}");
}

#[test]
fn google_plan_calls_a_different_grant_a_conflict() {
    let h = Machine::new();
    h.omp(true);
    h.agent_file(
        "auth.json",
        &json!({"google-antigravity": {"type": "oauth", "refresh": "FAKE-OTHER-0008"}}).to_string(),
    );
    let (code, out) = h.run(&opts(Some("google"), false, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("subscription  import the omp sign-in (conflict (kept unless --replace))"),
        "{out}"
    );
}

#[test]
fn google_keeps_a_different_grant_unless_replace_is_given() {
    let h = Machine::new();
    h.omp(true);
    h.agent_file(
        "auth.json",
        &json!({"google-antigravity": {"type": "oauth", "refresh": "FAKE-OTHER-0008"}}).to_string(),
    );
    let (code, out) = h.run(&opts(Some("google"), true, &["subscription"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("google-antigravity  kept (different one exists; --replace to replace)"),
        "{out}"
    );
    assert_eq!(h.auth()["google-antigravity"]["refresh"], "FAKE-OTHER-0008");
    let (code, out) = h.run(&opts(Some("google"), true, &["subscription"], REPLACE));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("google-antigravity  replaced"), "{out}");
    assert_eq!(h.auth()["google-antigravity"]["refresh"], "FAKE-OMP-REFRESH-0004");
    assert_no_secret(&out);
}

#[test]
fn google_yes_imports_the_grant_and_each_project_once() {
    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    let source = h.snapshot();
    let (code, out) = h.run(&opts(Some("google"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("google-antigravity  added"), "{out}");
    assert!(
        out.contains("An imported sign-in works until it expires"),
        "the import note follows the row: {out}"
    );
    assert!(out.contains("google-vertex:proj-a  added"), "{out}");
    assert!(out.contains("google-vertex:proj-b  added"), "{out}");
    assert!(!out.contains("core"), "no local core was found: {out}");
    let providers = assert_google_imported(&h);
    assert_transport_only(&providers);
    let (auth_bytes, models_bytes) = (h.auth_text(), h.models_text());
    let (code, out) = h.run(&opts(Some("google"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("google-antigravity  already imported"), "{out}");
    assert!(out.contains("google-vertex:proj-a  already imported"), "{out}");
    assert_eq!(h.auth_text(), auth_bytes, "a rerun rewrites nothing");
    assert_eq!(h.models_text(), models_bytes, "a rerun rewrites nothing");
    assert_no_secret(&out);
    let others: Vec<_> = h
        .snapshot()
        .into_iter()
        .filter(|(path, _)| !path.starts_with(&h.agent))
        .collect();
    assert_eq!(others, source, "the other harnesses' files are untouched");
}

/// The two files an import of the Google routes writes: the grant in `auth.json`, the projects in the models.
fn assert_google_imported(h: &Machine) -> Value {
    let auth = h.auth();
    assert_eq!(auth["google-antigravity"]["type"], "oauth");
    assert_eq!(auth["google-antigravity"]["refresh"], "FAKE-OMP-REFRESH-0004");
    let providers = h.models()["providers"].clone();
    assert_eq!(
        providers["google-vertex:proj-a"]["baseUrl"],
        "https://europe-west4-aiplatform.googleapis.com/v1/projects/proj-a/locations/europe-west4/publishers/google"
    );
    providers
}

/// The Vertex providers carry a base URL and no key: the machine's ADC is used at call time.
#[expect(
    clippy::expect_used,
    reason = "a fixture that is not an object must fail the test loudly"
)]
fn assert_transport_only(providers: &Value) {
    for (id, provider) in providers.as_object().expect("providers") {
        assert!(provider.get("apiKey").is_none(), "{id} carries no key");
        assert_eq!(provider["api"], "google-vertex", "{id}");
    }
}

#[test]
fn google_yes_with_a_local_core_but_no_adapter_says_why() {
    let h = Machine::new();
    h.antigravity();
    h.local_core();
    let (code, out) = h.run(&opts(Some("google"), true, &["core"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(
            "core  local core provider: not enabled (the local core adapter was not found; set \
             SPIDAIR_GEMINI_DIRECT_ADAPTER to its engine-adapter.mjs)"
        ),
        "{out}"
    );
    assert_eq!(out.lines().count(), 1, "only the core route was chosen: {out}");
}

#[test]
fn google_yes_without_a_grant_asks_for_the_sign_in_and_the_client() {
    let h = Machine::new();
    h.antigravity();
    let (code, out) = h.run(&opts(Some("google"), true, &["subscription"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("google-antigravity  sign in: /login google-antigravity"),
        "{out}"
    );
    assert!(
        out.contains("Google AI subscription sign-in needs the Antigravity OAuth client"),
        "the note is the sign-in one, not the import one: {out}"
    );
    assert!(!out.contains("An imported sign-in"), "{out}");
    assert!(
        !h.agent.join("auth.json").exists(),
        "a sign-in writes nothing: there is nothing to import"
    );
}

#[test]
fn google_only_limits_the_routes() {
    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    let (code, out) = h.run(&opts(Some("google"), true, &["proj-b"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("google-vertex:proj-b  added"), "{out}");
    assert!(!out.contains("proj-a"), "{out}");
    assert!(!h.agent.join("auth.json").exists(), "the grant was not chosen");
    assert!(!out.contains("was not found"), "{out}");
    let (code, out) = h.run(&opts(Some("google"), true, &["proj-z"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("note: project proj-z was not found"), "{out}");

    let h = Machine::new();
    h.omp(true);
    h.gcloud();
    let (code, out) = h.run(&opts(Some("google"), true, &["vertex"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("google-vertex:proj-a  added"), "{out}");
    assert!(out.contains("google-vertex:proj-b  added"), "{out}");
    assert!(!h.agent.join("auth.json").exists());

    let h = Machine::new();
    h.omp(true);
    let (code, out) = h.run(&opts(Some("google"), true, &["subscription"], KEEP));
    assert_eq!(code, 0, "{out}");
    assert_eq!(h.auth()["google-antigravity"]["type"], "oauth");
    assert!(!h.agent.join("models.json").exists(), "no project was chosen");
}

#[test]
fn google_yes_with_failing_gcloud_prints_the_note() {
    let h = Machine::new();
    h.omp(true);
    h.failing_gcloud();
    let (code, out) = h.run(&opts(Some("google"), true, &[], KEEP));
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("note: gcloud configurations list: exited with code 3"),
        "{out}"
    );
}
