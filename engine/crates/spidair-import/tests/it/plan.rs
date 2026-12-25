//! The import plan on rows built directly.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use spidair_import::{
    Applied, Endpoint, Existing, ImportRow, OAuthGrant, Part, Resolution, Secret, Status, apply, grant_entry,
    grant_status, plan,
};

const KEY: &str = "FAKE-KEY-PLAN-0001";
const OTHER: &str = "FAKE-KEY-PLAN-0002";

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

fn key_row(id: &str, key: &str) -> ImportRow {
    ImportRow {
        id: id.into(),
        key: Some(Secret(key.into())),
        oauth: false,
        endpoint: None,
        dropped: vec![],
    }
}

fn ep_row(id: &str, url: &str) -> ImportRow {
    ImportRow {
        id: id.into(),
        key: None,
        oauth: false,
        endpoint: Some(Endpoint {
            base_url: url.into(),
            definition: json!({"baseUrl": url, "api": "openai-completions"}),
        }),
        dropped: vec![],
    }
}

fn builtin() -> BTreeSet<String> {
    ["openai".to_string()].into()
}

fn run(rows: &[ImportRow], auth: &Map<String, Value>, providers: &Map<String, Value>) -> Vec<spidair_import::PlanRow> {
    let b = builtin();
    plan(
        rows,
        &Existing {
            auth,
            providers,
            builtin: &b,
        },
    )
}

fn st(p: &spidair_import::PlanRow) -> Vec<Status> {
    p.parts.iter().map(|(_, s)| s.clone()).collect()
}

#[test]
fn new_key_is_selected_and_copied() {
    let rows = [key_row("acme", KEY)];
    let p = run(&rows, &Map::new(), &Map::new());
    assert_eq!(st(&p[0]), vec![Status::New]);
    assert!(p[0].selected);
    assert_eq!(p[0].what, "key copied");
    let (mut a, mut pr) = (Map::new(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    assert_eq!(a["acme"], json!({"type": "api_key", "key": KEY}));
    assert_eq!(r.added, vec!["acme"]);
    assert!(r.auth_changed && !r.providers_changed);
}

#[test]
fn same_key_is_already_imported_and_unselected() {
    let rows = [key_row("acme", KEY)];
    let auth = obj(json!({"acme": {"type": "api_key", "key": KEY}}));
    let p = run(&rows, &auth, &Map::new());
    assert_eq!(st(&p[0]), vec![Status::AlreadyImported]);
    assert!(!p[0].selected);
    assert_eq!(p[0].what, "already imported");
}

#[test]
fn different_key_conflicts_keep_and_replace() {
    let rows = [key_row("acme", KEY)];
    let auth0 = obj(json!({"acme": {"type": "api_key", "key": OTHER}}));
    let p = run(&rows, &auth0, &Map::new());
    assert_eq!(st(&p[0]), vec![Status::Conflict]);
    assert!(p[0].selected);
    assert_eq!(p[0].what, "conflict: keep or replace");

    let (mut a, mut pr) = (auth0.clone(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    assert_eq!(a, auth0);
    assert_eq!(r.kept, vec!["acme"]);
    assert!(!r.auth_changed);

    let r = apply(&rows, &p, &|_| Resolution::Replace, &mut a, &mut pr);
    assert_eq!(a["acme"]["key"], KEY);
    assert_eq!(r.replaced, vec!["acme"]);
    assert!(r.auth_changed);
}

#[test]
fn oauth_login_conflicts_with_a_key() {
    let rows = [key_row("acme", KEY)];
    let auth = obj(json!({"acme": {"type": "oauth", "refresh": "r", "access": "a", "expires": 1}}));
    assert_eq!(st(&run(&rows, &auth, &Map::new())[0]), vec![Status::Conflict]);
}

#[test]
fn oauth_only_row_hands_off_to_sign_in() {
    let rows = [ImportRow {
        id: "anthropic".into(),
        key: None,
        oauth: true,
        endpoint: None,
        dropped: vec![],
    }];
    let p = run(&rows, &Map::new(), &Map::new());
    assert_eq!(
        p[0].parts,
        vec![(
            Part::SignIn {
                provider: "anthropic".into()
            },
            Status::New
        )]
    );
    assert_eq!(p[0].what, "sign in again");
    let (mut a, mut pr) = (Map::new(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    assert_eq!(r.sign_in, vec!["anthropic"]);
    assert!(a.is_empty() && !r.auth_changed);
    // Already signed in here.
    let auth = obj(json!({"anthropic": {"type": "oauth"}}));
    let p = run(&rows, &auth, &Map::new());
    assert!(!p[0].selected);
}

#[test]
fn endpoint_new_same_different() {
    let rows = [ep_row("local", "http://user:pw@localhost:8080/v1/x?q=1")];
    let p = run(&rows, &Map::new(), &Map::new());
    assert_eq!(st(&p[0]), vec![Status::New]);
    assert_eq!(p[0].what, "endpoint recreated (localhost:8080)");
    let (mut a, mut pr) = (Map::new(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    assert_eq!(pr["local"]["api"], "openai-completions");
    assert!(r.providers_changed && !r.auth_changed);

    let p = run(&rows, &a, &pr);
    assert_eq!(st(&p[0]), vec![Status::AlreadyImported]);
    assert!(!p[0].selected);

    let other = obj(json!({"local": {"baseUrl": "http://elsewhere"}}));
    let p = run(&rows, &a, &other);
    assert_eq!(st(&p[0]), vec![Status::Conflict]);
    let mut pr2 = other;
    let r = apply(&rows, &p, &|_| Resolution::Replace, &mut a, &mut pr2);
    assert_eq!(pr2["local"], pr["local"]);
    assert_eq!(r.replaced, vec!["local"]);
}

#[test]
fn builtin_id_takes_the_key_but_not_the_endpoint() {
    let mut row = key_row("openai", KEY);
    row.endpoint = ep_row("openai", "https://proxy.example/v1").endpoint;
    let rows = [row];
    let p = run(&rows, &Map::new(), &Map::new());
    assert_eq!(
        p[0].parts,
        vec![
            (Part::Key, Status::New),
            (Part::Endpoint, Status::NotOffered("built in here".into()))
        ]
    );
    assert!(p[0].selected);
    let (mut a, mut pr) = (Map::new(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    assert!(a.contains_key("openai") && pr.is_empty());
    assert!(r.auth_changed && !r.providers_changed);
}

#[test]
fn dropped_fields_are_listed() {
    let mut row = key_row("acme", KEY);
    row.dropped = vec!["compat".into(), "headers".into()];
    let p = run(&[row], &Map::new(), &Map::new());
    assert_eq!(p[0].what, "key copied · not carried over: compat, headers");
}

#[test]
fn unselected_rows_are_untouched() {
    let rows = [key_row("acme", KEY), ep_row("local", "http://h/v1")];
    let mut p = run(&rows, &Map::new(), &Map::new());
    p[0].selected = false;
    let (mut a, mut pr) = (Map::new(), Map::new());
    let r = apply(&rows, &p, &|_| Resolution::Replace, &mut a, &mut pr);
    assert!(a.is_empty());
    assert!(pr.contains_key("local"));
    assert_eq!(r.added, vec!["local"]);
}

#[test]
fn apply_is_idempotent_even_with_a_stale_plan() {
    let rows = [key_row("acme", KEY), ep_row("local", "http://h/v1")];
    let p = run(&rows, &Map::new(), &Map::new());
    let (mut a, mut pr) = (Map::new(), Map::new());
    apply(&rows, &p, &|_| Resolution::Keep, &mut a, &mut pr);
    let (a1, p1) = (a.clone(), pr.clone());
    let r = apply(&rows, &p, &|_| Resolution::Replace, &mut a, &mut pr);
    assert_eq!((&a, &pr), (&a1, &p1));
    assert!(!r.auth_changed && !r.providers_changed);
    assert!(r.added.is_empty() && r.replaced.is_empty());
    assert_eq!(r.already, vec!["acme", "local"]);
}

fn grant() -> OAuthGrant {
    OAuthGrant {
        provider: "google-antigravity".into(),
        refresh: Secret("FAKE-KEY-PLAN-REFRESH".into()),
        access: Secret("FAKE-KEY-PLAN-ACCESS".into()),
        expires_ms: 1_700_000_000_000,
        extra: obj(json!({"projectId": "p1", "email": "a@b.c"})),
    }
}

#[test]
fn grant_entry_and_status() {
    let g = grant();
    assert_eq!(
        grant_entry(&g),
        json!({"type": "oauth", "refresh": "FAKE-KEY-PLAN-REFRESH", "access": "FAKE-KEY-PLAN-ACCESS",
               "expires": 1_700_000_000_000_i64, "projectId": "p1", "email": "a@b.c"})
    );
    let mut auth = Map::new();
    assert_eq!(grant_status(&auth, "google-antigravity", &g), Status::New);
    auth.insert("google-antigravity".into(), grant_entry(&g));
    assert_eq!(grant_status(&auth, "google-antigravity", &g), Status::AlreadyImported);
    auth.insert(
        "google-antigravity".into(),
        json!({"type": "oauth", "refresh": "other"}),
    );
    assert_eq!(grant_status(&auth, "google-antigravity", &g), Status::Conflict);
    auth.insert("google-antigravity".into(), json!({"type": "api_key", "key": "k"}));
    assert_eq!(grant_status(&auth, "google-antigravity", &g), Status::Conflict);
}

#[test]
fn no_key_in_what_or_debug() {
    let mut rows = vec![
        key_row("acme", KEY),
        key_row("b", OTHER),
        ep_row("local", "http://h/v1"),
    ];
    rows[0].dropped = vec!["x".into()];
    let auth = obj(json!({"b": {"type": "api_key", "key": "FAKE-KEY-PLAN-0003"}}));
    let p = run(&rows, &auth, &Map::new());
    let (mut a, mut pr) = (auth, Map::new());
    let r: Applied = apply(&rows, &p, &|_| Resolution::Replace, &mut a, &mut pr);
    let mut text = format!("{p:?} {r:?}");
    for row in &p {
        text.push_str(&row.what);
    }
    assert!(!text.contains("FAKE-KEY"), "{text}");
}
