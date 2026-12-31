//! The apply step of the import: what `auth.json` and the models `providers` hold afterwards, what is left alone, and
//! what the local core adapter's exit code means. Driven directly, with temp agent dirs.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use serde_json::{Value, json};
use spidair_import::google::{GcpProject, GoogleFound};
use spidair_import::{Endpoint, ImportRow, Resolution, Secret, Status};

use super::{
    CORE_LABEL, CoreResult, GoogleChoice, Outcome, SUBSCRIPTION, SubscriptionResult, apply_google, apply_rows,
    core_label, google_status, plan_rows, run_adapter,
};
use crate::cmd_providers::fixtures::{Machine, OMP_REFRESH};

/// A row that copies a literal key into `auth.json`.
fn key_row(id: &str, key: &str) -> ImportRow {
    ImportRow {
        id: id.to_owned(),
        key: Some(Secret(key.to_owned())),
        oauth: false,
        endpoint: None,
        dropped: Vec::new(),
    }
}

/// A row that recreates a custom endpoint in the models `providers`.
fn endpoint_row(id: &str, base_url: &str) -> ImportRow {
    ImportRow {
        id: id.to_owned(),
        key: None,
        oauth: false,
        endpoint: Some(Endpoint {
            base_url: base_url.to_owned(),
            definition: json!({"baseUrl": base_url, "api": "openai-completions"}),
        }),
        dropped: Vec::new(),
    }
}

/// The Google routes a machine with an omp grant, two projects and no local core would offer.
fn google_found() -> GoogleFound {
    GoogleFound {
        omp_grant: true,
        projects: vec![
            GcpProject {
                configuration: "work".into(),
                project: "proj-a".into(),
                account: None,
                region: Some("europe-west4".into()),
                active: true,
            },
            GcpProject {
                configuration: "side".into(),
                project: "proj-b".into(),
                account: None,
                region: None,
                active: false,
            },
        ],
        ..GoogleFound::default()
    }
}

/// The statuses of a plan, by row id.
fn statuses(plan: &[spidair_import::PlanRow]) -> Vec<(String, Vec<Status>)> {
    plan.iter()
        .map(|p| (p.id.clone(), p.parts.iter().map(|(_, s)| s.clone()).collect()))
        .collect()
}

#[test]
fn plan_rows_ticks_the_rows_with_something_to_import() {
    let h = Machine::new();
    let rows = vec![
        key_row("k1", "FAKE-KEY-0001"),
        endpoint_row("acme", "https://a.test/v1"),
    ];
    let plan = plan_rows(&h.agent, &rows).expect("plan");
    assert_eq!(plan.len(), 2);
    assert!(plan.iter().all(|p| p.selected), "nothing is there yet: {plan:?}");
    assert_eq!(
        statuses(&plan),
        [
            ("k1".to_owned(), vec![Status::New]),
            ("acme".to_owned(), vec![Status::New]),
        ]
    );
}

#[test]
fn plan_rows_does_not_tick_a_row_that_is_already_imported() {
    let h = Machine::new();
    h.agent_file(
        "auth.json",
        &json!({"k1": {"type": "api_key", "key": "FAKE-KEY-0001"}}).to_string(),
    );
    h.agent_file(
        "models.json",
        &json!({"providers": {"acme": {"baseUrl": "https://a.test/v1", "api": "openai-completions"}}}).to_string(),
    );
    let rows = vec![
        key_row("k1", "FAKE-KEY-0001"),
        endpoint_row("acme", "https://a.test/v1"),
    ];
    let plan = plan_rows(&h.agent, &rows).expect("plan");
    assert_eq!(
        statuses(&plan),
        [
            ("k1".to_owned(), vec![Status::AlreadyImported]),
            ("acme".to_owned(), vec![Status::AlreadyImported]),
        ]
    );
    assert!(plan.iter().all(|p| !p.selected), "nothing left to do: {plan:?}");
}

#[test]
fn apply_rows_writes_the_key_and_the_endpoint_and_a_second_call_changes_nothing() {
    let h = Machine::new();
    h.agent_file("models.json", &json!({"defaultModel": "x"}).to_string());
    let rows = vec![
        key_row("k1", "FAKE-KEY-0001"),
        endpoint_row("acme", "https://a.test/v1"),
    ];
    let mut plan = plan_rows(&h.agent, &rows).expect("plan");
    for row in &mut plan {
        row.selected = true;
    }
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("applied");
    assert_eq!(applied.added, ["acme", "k1"]);
    assert!(applied.auth_changed && applied.providers_changed);
    let auth: Value = serde_json::from_str(&h.auth_text()).expect("auth.json");
    assert_eq!(auth["k1"], json!({"type": "api_key", "key": "FAKE-KEY-0001"}));
    let models = h.models();
    assert_eq!(models["defaultModel"], "x", "the rest of models.json is kept");
    assert_eq!(models["providers"]["acme"]["baseUrl"], "https://a.test/v1");
    for name in ["auth.json", "models.json"] {
        let mode = fs::metadata(h.agent.join(name)).expect("written").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name} is the owner's only");
    }
    let (auth_bytes, models_bytes) = (h.auth_text(), h.models_text());
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("applied again");
    assert_eq!(applied.already, ["acme", "k1"]);
    assert_eq!(h.auth_text(), auth_bytes);
    assert_eq!(h.models_text(), models_bytes);
}

#[test]
fn apply_rows_writes_no_models_file_when_no_endpoint_is_chosen() {
    let h = Machine::new();
    let rows = vec![endpoint_row("acme", "https://a.test/v1")];
    let mut plan = plan_rows(&h.agent, &rows).expect("plan");
    plan[0].selected = false;
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("applied");
    assert!(applied.added.is_empty() && !applied.providers_changed);
    assert!(!h.agent.join("models.json").exists(), "nothing was chosen");
}

#[test]
fn an_endpoint_that_is_already_there_is_not_rewritten() {
    let h = Machine::new();
    let compact = r#"{"providers":{"acme":{"baseUrl":"https://a.test/v1","api":"openai-completions"}}}"#;
    h.agent_file("models.json", compact);
    let rows = vec![endpoint_row("acme", "https://a.test/v1")];
    let mut plan = plan_rows(&h.agent, &rows).expect("plan");
    plan[0].selected = true;
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("applied");
    assert_eq!(applied.already, ["acme"]);
    assert!(!applied.providers_changed);
    assert_eq!(h.models_text(), compact, "an unchanged file is not reformatted");
}

#[test]
fn a_different_endpoint_is_kept_or_replaced() {
    let h = Machine::new();
    h.agent_file(
        "models.json",
        &json!({"providers": {"acme": {"baseUrl": "https://other.test/v1"}}}).to_string(),
    );
    let rows = vec![endpoint_row("acme", "https://a.test/v1")];
    let mut plan = plan_rows(&h.agent, &rows).expect("plan");
    plan[0].selected = true;
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("kept");
    assert_eq!(applied.kept, ["acme"]);
    assert_eq!(h.models()["providers"]["acme"]["baseUrl"], "https://other.test/v1");
    let applied = apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Replace).expect("replaced");
    assert_eq!(applied.replaced, ["acme"]);
    assert_eq!(h.models()["providers"]["acme"]["baseUrl"], "https://a.test/v1");
}

#[test]
fn a_broken_auth_json_is_an_error_and_stops_the_plan() {
    let h = Machine::new();
    h.agent_file("auth.json", "{ not json");
    let Err(err) = plan_rows(&h.agent, &[key_row("k1", "FAKE-KEY-0001")]) else {
        panic!("an auth.json that is not JSON must be an error");
    };
    assert_eq!(err, "config: auth.json is not a JSON object");
}

#[test]
fn a_models_file_that_cannot_be_read_names_the_file_not_a_value() {
    let h = Machine::new();
    fs::create_dir_all(h.agent.join("models.json")).expect("a directory in the way");
    let Err(err) = plan_rows(&h.agent, &[key_row("k1", "FAKE-KEY-0001")]) else {
        panic!("a models.json that cannot be read must be an error");
    };
    assert!(
        err.starts_with("cannot read ") && err.contains("models.json: "),
        "{err}"
    );
    assert!(!err.contains("FAKE-KEY"), "{err}");
}

#[test]
fn a_models_file_with_a_bom_is_changed_and_keeps_it() {
    let h = Machine::new();
    h.agent_file("models.json", "\u{feff}{ \"defaultModel\": \"x\" }");
    let rows = vec![endpoint_row("acme", "https://a.test/v1")];
    let mut plan = plan_rows(&h.agent, &rows).expect("plan");
    plan[0].selected = true;
    apply_rows(&h.agent, &rows, &plan, &|_| Resolution::Keep).expect("applied");
    let text = h.models_text();
    let models: Value = serde_json::from_str(text.strip_prefix('\u{feff}').expect("the BOM stays")).expect("JSON");
    assert_eq!(models["defaultModel"], "x");
    assert!(models["providers"].get("acme").is_some(), "{text}");
}

#[test]
fn apply_google_imports_the_grant_and_each_project_once() {
    let h = Machine::new();
    h.omp(true);
    let found = google_found();
    let choice = GoogleChoice {
        subscription: true,
        projects: vec!["proj-a".into(), "proj-b".into()],
        local_core: false,
        on_conflict: Resolution::Keep,
    };
    let done = apply_google(&h.agent, &h.paths, &found, &choice).expect("applied");
    assert_eq!(done.subscription, Some(SubscriptionResult::Imported(Outcome::Added)));
    assert_eq!(
        done.vertex,
        [
            ("google-vertex:proj-a".to_owned(), Outcome::Added),
            ("google-vertex:proj-b".to_owned(), Outcome::Added),
        ]
    );
    assert_eq!(done.core, None, "no core was found or chosen");
    let auth = h.auth();
    assert_eq!(auth[SUBSCRIPTION]["refresh"], OMP_REFRESH, "the grant's refresh token");
    let (auth_bytes, models_bytes) = (h.auth_text(), h.models_text());
    let done = apply_google(&h.agent, &h.paths, &found, &choice).expect("applied again");
    assert_eq!(done.subscription, Some(SubscriptionResult::Imported(Outcome::Already)));
    assert!(done.vertex.iter().all(|(_, o)| *o == Outcome::Already));
    assert_eq!(h.auth_text(), auth_bytes, "a second run rewrites no sign-in");
    assert_eq!(h.models_text(), models_bytes, "a second run rewrites no endpoint");
}

#[test]
fn apply_google_signs_in_when_there_is_no_grant_to_import() {
    let h = Machine::new();
    let choice = GoogleChoice {
        subscription: true,
        projects: Vec::new(),
        local_core: false,
        on_conflict: Resolution::Keep,
    };
    let done = apply_google(&h.agent, &h.paths, &google_found(), &choice).expect("applied");
    assert_eq!(done.subscription, Some(SubscriptionResult::SignIn));
    assert!(
        !h.agent.join("auth.json").exists(),
        "nothing to import, nothing written"
    );
}

#[test]
fn apply_google_keeps_or_replaces_a_different_grant_and_a_different_project() {
    let h = Machine::new();
    h.omp(true);
    h.agent_file(
        "auth.json",
        &json!({SUBSCRIPTION: {"type": "oauth", "refresh": "FAKE-OTHER-0008"}}).to_string(),
    );
    h.agent_file(
        "models.json",
        &json!({"providers": {"google-vertex:proj-a": {"baseUrl": "https://other.test/v1"}}}).to_string(),
    );
    let found = google_found();
    let keep = GoogleChoice {
        subscription: true,
        projects: vec!["proj-a".into()],
        local_core: false,
        on_conflict: Resolution::Keep,
    };
    let done = apply_google(&h.agent, &h.paths, &found, &keep).expect("kept");
    assert_eq!(done.subscription, Some(SubscriptionResult::Imported(Outcome::Kept)));
    assert_eq!(done.vertex, [("google-vertex:proj-a".to_owned(), Outcome::Kept)]);
    assert_eq!(h.auth()[SUBSCRIPTION]["refresh"], "FAKE-OTHER-0008");
    assert_eq!(
        h.models()["providers"]["google-vertex:proj-a"]["baseUrl"],
        "https://other.test/v1"
    );
    let replace = GoogleChoice {
        on_conflict: Resolution::Replace,
        ..keep
    };
    let done = apply_google(&h.agent, &h.paths, &found, &replace).expect("replaced");
    assert_eq!(done.subscription, Some(SubscriptionResult::Imported(Outcome::Replaced)));
    assert_eq!(done.vertex, [("google-vertex:proj-a".to_owned(), Outcome::Replaced)]);
    assert_eq!(h.auth()[SUBSCRIPTION]["refresh"], OMP_REFRESH);
    assert_eq!(
        h.models()["providers"]["google-vertex:proj-a"]["baseUrl"],
        "https://europe-west4-aiplatform.googleapis.com/v1/projects/proj-a/locations/europe-west4/publishers/google"
    );
}

#[test]
fn apply_google_makes_one_provider_per_project_even_from_two_configurations() {
    let h = Machine::new();
    let mut found = google_found();
    found.projects.push(GcpProject {
        configuration: "again".into(),
        project: "proj-a".into(),
        account: None,
        region: Some("europe-west4".into()),
        active: false,
    });
    let choice = GoogleChoice {
        subscription: false,
        projects: vec!["proj-a".into()],
        local_core: false,
        on_conflict: Resolution::Keep,
    };
    let done = apply_google(&h.agent, &h.paths, &found, &choice).expect("applied");
    assert_eq!(done.vertex, [("google-vertex:proj-a".to_owned(), Outcome::Added)]);
    assert_eq!(
        h.models()["providers"].as_object().map(serde_json::Map::len),
        Some(1),
        "one provider for the project"
    );
}

#[test]
fn apply_google_runs_the_core_only_when_it_was_found_and_chosen() {
    let h = Machine::new();
    let choice = GoogleChoice {
        subscription: false,
        projects: Vec::new(),
        local_core: true,
        on_conflict: Resolution::Keep,
    };
    let done = apply_google(&h.agent, &h.paths, &google_found(), &choice).expect("applied");
    assert_eq!(done.core, None, "no core on this machine");
    let mut found = google_found();
    found.local_core = Some(h.home.join(".gemini-direct").join("core"));
    let done = apply_google(&h.agent, &h.paths, &found, &choice).expect("applied");
    assert_eq!(
        done.core,
        Some(CoreResult::Unavailable(
            "the local core adapter was not found; set SPIDAIR_GEMINI_DIRECT_ADAPTER to its engine-adapter.mjs".into()
        )),
        "the core is there but no adapter is installed"
    );
    let unchosen = GoogleChoice {
        local_core: false,
        ..choice
    };
    let done = apply_google(&h.agent, &h.paths, &found, &unchosen).expect("applied");
    assert_eq!(done.core, None, "the core was found but not chosen");
}

#[test]
fn google_status_reads_each_route_next_to_the_agent_dir() {
    let h = Machine::new();
    h.omp(true);
    let (sub, vertex) = google_status(&h.agent, &h.paths, &google_found()).expect("status");
    assert_eq!(sub, Some(Status::New));
    assert_eq!(
        vertex,
        [
            ("google-vertex:proj-a".to_owned(), Status::New),
            ("google-vertex:proj-b".to_owned(), Status::New),
        ]
    );
    let choice = GoogleChoice {
        subscription: true,
        projects: vec!["proj-a".into()],
        local_core: false,
        on_conflict: Resolution::Keep,
    };
    apply_google(&h.agent, &h.paths, &google_found(), &choice).expect("applied");
    let (sub, vertex) = google_status(&h.agent, &h.paths, &google_found()).expect("status");
    assert_eq!(sub, Some(Status::AlreadyImported));
    assert_eq!(vertex[0].1, Status::AlreadyImported);
    assert_eq!(vertex[1].1, Status::New, "proj-b was not chosen");
    h.agent_file(
        "models.json",
        &json!({"providers": {"google-vertex:proj-a": {"baseUrl": "https://other.test/v1"}}}).to_string(),
    );
    let (_, vertex) = google_status(&h.agent, &h.paths, &google_found()).expect("status");
    assert_eq!(vertex[0].1, Status::Conflict, "a different declaration");
}

#[test]
fn google_status_without_an_omp_grant_offers_no_subscription_row() {
    let h = Machine::new();
    h.omp(true);
    let mut found = google_found();
    found.omp_grant = false;
    let (sub, _) = google_status(&h.agent, &h.paths, &found).expect("status");
    assert_eq!(sub, None, "the reader decides whether the route is offered");
}

#[test]
fn google_status_reports_an_unreadable_omp_database() {
    let h = Machine::new();
    h.broken_omp();
    let Err(err) = google_status(&h.agent, &h.paths, &google_found()) else {
        panic!("an omp database that is not SQLite must be an error");
    };
    assert_eq!(err, "omp agent.db: not a database");
}

/// Writes an executable script that is the `node` of a test.
#[expect(
    clippy::expect_used,
    reason = "a fixture that cannot be written must fail the test loudly"
)]
fn node_script(h: &Machine, name: &str, body: &str) -> std::path::PathBuf {
    let path = h.bin.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("mode");
    path
}

#[test]
fn the_core_adapter_reports_what_it_declared() {
    let h = Machine::new();
    let adapter = h.write("adapter.mjs", "// fake\n");
    let node = node_script(&h, "node-ok", "echo \"Fake Core provider (--install)\"; exit 0");
    assert_eq!(
        run_adapter(node.as_os_str(), &adapter),
        CoreResult::Installed("Fake Core provider (--install)".into())
    );
    let node = node_script(&h, "node-different", "echo 'Another provider'; exit 2");
    assert_eq!(
        run_adapter(node.as_os_str(), &adapter),
        CoreResult::Different("Another provider".into())
    );
    let node = node_script(&h, "node-fail", "exit 7");
    assert_eq!(
        run_adapter(node.as_os_str(), &adapter),
        CoreResult::Failed("the adapter exited with code 7".into())
    );
}

#[test]
fn the_core_adapter_says_so_when_node_is_missing() {
    let h = Machine::new();
    let adapter = h.write("adapter.mjs", "// fake\n");
    let missing = h.bin.join("no-such-node");
    assert_eq!(
        run_adapter(missing.as_os_str(), &adapter),
        CoreResult::Unavailable("node was not found".into())
    );
}

#[test]
fn a_core_adapter_killed_by_a_signal_is_a_failure() {
    let h = Machine::new();
    let adapter = h.write("adapter.mjs", "// fake\n");
    let node = node_script(&h, "node-killed", "kill -9 $$");
    assert_eq!(
        run_adapter(node.as_os_str(), &adapter),
        CoreResult::Failed("the adapter was stopped by a signal".into())
    );
}

#[test]
fn the_core_label_is_the_first_non_empty_line_shortened() {
    assert_eq!(core_label(b"Fake Core\nmore\n"), "Fake Core");
    assert_eq!(core_label(b"\n\n  Fake Core  \n"), "Fake Core", "trimmed");
    assert_eq!(core_label(b""), CORE_LABEL, "nothing printed");
    assert_eq!(core_label(b"   \n\t\n"), CORE_LABEL, "only blank lines");
    let long = "x".repeat(200);
    assert_eq!(core_label(long.as_bytes()).chars().count(), 120, "shortened");
    let wide = "é".repeat(200);
    assert_eq!(
        core_label(wide.as_bytes()).chars().count(),
        120,
        "120 characters, not bytes"
    );
}
