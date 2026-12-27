#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]

//! Connected providers: detection, omission, env indirection, fallbacks, and that secrets stay out of Debug output.

use std::collections::BTreeMap;
use std::path::Path;

use spidair_usage::{AuthStore, ProviderId, connected, load_auth};

#[test]
fn only_configured_providers_are_connected() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"anthropic": {"type": "oauth", "access": "tok-ant", "refresh": "r"}}"#,
    );
    let found = connected(&auth, &env(&[]));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, ProviderId::Anthropic);
    assert_eq!(found[0].credential.0, "tok-ant");
    assert!(found[0].admin_key.is_none());
}

#[test]
fn env_name_values_are_looked_up_and_unset_names_mean_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"anthropic-api": {"key": "MY_LIVE_KEY"}, "opencode-go": {"key": "OC_KEY_MISSING"}}"#,
    );
    // The name resolves from the env; an unset name does not fall back to OPENCODE_API_KEY.
    let found = connected(
        &auth,
        &env(&[("MY_LIVE_KEY", "  sk-live  "), ("OPENCODE_API_KEY", "oc-fallback")]),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, ProviderId::AnthropicApi);
    assert_eq!(found[0].credential.0, "sk-live");
}

#[test]
fn fallback_env_vars_connect_providers_without_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(dir.path(), "{}");
    let found = connected(
        &auth,
        &env(&[
            ("ANTHROPIC_OAUTH_TOKEN", "oauth-tok"),
            ("OPENCODE_API_KEY", "oc-key"),
            ("ANTHROPIC_API_KEY", "  "),
        ]),
    );
    let ids: Vec<_> = found.iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![ProviderId::Anthropic, ProviderId::OpencodeGo]);
    assert_eq!(found[1].credential.0, "oc-key");
}

#[test]
fn empty_access_falls_back_to_key() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(dir.path(), r#"{"opencode-go": {"access": "", "key": "oc-literal"}}"#);
    let found = connected(&auth, &env(&[]));
    assert_eq!(found[0].credential.0, "oc-literal");
}

#[test]
fn admin_key_is_carried_by_the_api_provider_only() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"anthropic": {"access": "tok"}, "anthropic-api": {"key": "sk-ant-api03-x"}}"#,
    );
    let found = connected(&auth, &env(&[("ANTHROPIC_ADMIN_KEY", "sk-ant-admin-y")]));
    let api = found.iter().find(|p| p.id == ProviderId::AnthropicApi).unwrap();
    assert_eq!(api.admin_key.as_ref().unwrap().0, "sk-ant-admin-y");
    let oauth = found.iter().find(|p| p.id == ProviderId::Anthropic).unwrap();
    assert!(oauth.admin_key.is_none());
}

#[test]
fn missing_or_broken_auth_file_connects_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(connected(&load_auth(&dir.path().join("auth.json")), &env(&[])).is_empty());
    std::fs::write(dir.path().join("auth.json"), "[not json").unwrap();
    assert!(connected(&load_auth(&dir.path().join("auth.json")), &env(&[])).is_empty());
}

#[test]
fn debug_output_never_shows_the_credential() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(dir.path(), r#"{"anthropic": {"access": "tok-very-secret"}}"#);
    let found = connected(&auth, &env(&[("ANTHROPIC_ADMIN_KEY", "adm-very-secret")]));
    let debug = format!("{found:?}");
    assert!(!debug.contains("tok-very-secret"), "{debug}");
    assert!(!format!("{auth:?}").contains("tok-very-secret"));
}

#[test]
fn keys_that_only_almost_look_like_env_names_stay_literal() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"anthropic-api": {"key": "aKEY"}, "opencode-go": {"key": "AB"}}"#,
    );
    let found = connected(&auth, &env(&[("aKEY", "from-env"), ("AB", "from-env")]));
    let credentials: Vec<&str> = found.iter().map(|p| p.credential.0.as_str()).collect();
    assert_eq!(credentials, vec!["aKEY", "AB"]);
}

#[test]
fn debug_output_shows_a_placeholder_for_each_stored_entry() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"anthropic": {"access": "tok-x"}, "opencode-go": {"key": "oc-y"}}"#,
    );
    assert_eq!(format!("{auth:?}").matches("AuthEntry(***)").count(), 2);
}

#[test]
fn provider_ids_parse_from_their_text_and_nothing_else() {
    assert_eq!(ProviderId::parse("anthropic"), Some(ProviderId::Anthropic));
    assert_eq!(ProviderId::parse("anthropic-api"), Some(ProviderId::AnthropicApi));
    assert_eq!(ProviderId::parse("opencode-go"), Some(ProviderId::OpencodeGo));
    assert_eq!(ProviderId::parse("openai"), None);
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

/// Writes `auth.json` into `dir` and loads it.
fn auth_in(dir: &Path, json: &str) -> AuthStore {
    std::fs::write(dir.join("auth.json"), json).unwrap();
    load_auth(&dir.join("auth.json"))
}

#[test]
fn a_google_antigravity_login_is_connected_by_its_stored_access_token() {
    let dir = tempfile::tempdir().unwrap();
    let auth = auth_in(
        dir.path(),
        r#"{"google-antigravity": {"type": "oauth", "access": "tok-google", "refresh": "r", "expires": 1, "projectId": "p"}}"#,
    );
    let found = connected(&auth, &env(&[]));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, ProviderId::GoogleAntigravity);
    assert_eq!(found[0].credential.0, "tok-google");
    // No env fallback: an unset entry is not connected, whatever the environment says.
    let none = auth_in(dir.path(), "{}");
    assert!(
        connected(&none, &env(&[("ANTHROPIC_OAUTH_TOKEN", "x")]))
            .iter()
            .all(|c| c.id != ProviderId::GoogleAntigravity)
    );
}
