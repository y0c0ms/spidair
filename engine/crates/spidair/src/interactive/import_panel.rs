//! The host side of the `/import-providers` panel: detect, plan and apply run on a thread of their own and answer the
//! open panel with `UiRequest::ImportProviders`. Everything is the code `spidair providers import` runs
//! (`cmd_providers::apply`): there is no second writer. A key goes from the reader into `auth.json` and nowhere else:
//! no update, line or error built here holds a value.

use std::path::Path;

use spidair_import::google::GoogleFound;
use spidair_import::{Found, Harness, HarnessId, Offer, Paths, Resolution, Status};
use spidair_tui::app::UiRequest;
use spidair_tui::overlay::import::{ApplyDone, HarnessEntry, ImportRequest, ImportUpdate, PickData, PickRow};

use super::Controls;
use crate::cmd_providers::apply::{
    self, CoreResult, GoogleApplied, GoogleChoice, Outcome, SUBSCRIPTION, SubscriptionResult,
};

/// The id of the subscription row in the Google pick list.
const SUB_ID: &str = "subscription";
/// The prefix of a GCP project row's id.
const PROJECT_ID: &str = "project:";
/// The id of the local core row.
const CORE_ID: &str = "core";
/// The label of the local core row: no company or tier name lives in Rust.
const CORE_LABEL: &str = "Local core provider (external)";

/// Runs one panel step off the UI thread.
pub(super) fn handle(controls: &Controls, request: ImportRequest) {
    let ui = controls.ui.clone();
    let agent = controls.agent_dir.clone();
    let on_login = controls.on_login();
    std::thread::spawn(move || {
        let paths = Paths::current();
        let update = match request {
            ImportRequest::Detect => ImportUpdate::Detected(detect(&paths)),
            ImportRequest::Plan(name) => {
                plan(&agent, &paths, &name).map_or_else(ImportUpdate::Failed, ImportUpdate::Picked)
            }
            ImportRequest::Apply { harness, ids, replace } => match run_apply(&agent, &paths, &harness, &ids, &replace)
            {
                Ok((done, changed)) => {
                    if changed {
                        // As a finished /login: re-read auth.json and switch to the current model again.
                        on_login("");
                    }
                    ImportUpdate::Applied(done)
                }
                Err(e) => ImportUpdate::Failed(e),
            },
        };
        ui.send(UiRequest::ImportProviders(update)).ok();
    });
}

fn detect(paths: &Paths) -> Vec<HarnessEntry> {
    spidair_import::detect(paths)
        .into_iter()
        .map(|(id, found)| {
            let (summary, available) = match found {
                Ok(f @ Found::Installed(_)) => (f.summary(), true),
                Ok(f) => (f.summary(), false),
                Err(e) => (e.to_string(), false),
            };
            HarnessEntry {
                id: id.name().to_owned(),
                label: id.label().to_owned(),
                summary,
                available,
            }
        })
        .collect()
}

fn installed(paths: &Paths, name: &str) -> Result<Harness, String> {
    let id = HarnessId::from_name(name).ok_or_else(|| format!("unknown harness {name}"))?;
    match spidair_import::read(id, paths) {
        Err(e) => Err(format!("{}: {e}", id.label())),
        Ok(Found::NotInstalled) => Err(format!("{}: not installed", id.label())),
        Ok(Found::Installed(h)) => Ok(h),
    }
}

fn google_of(h: &Harness) -> Option<&GoogleFound> {
    h.offers.iter().find_map(|o| match o {
        Offer::Google(g) => Some(g),
        Offer::SignIn { .. } => None,
    })
}

fn status_word(s: &Status) -> &'static str {
    match s {
        Status::New => "new",
        Status::AlreadyImported => "already imported",
        Status::Conflict => "conflict: keep or replace",
        Status::NotOffered(_) => "not offered",
    }
}

fn wants(s: &Status) -> bool {
    matches!(s, Status::New | Status::Conflict)
}

fn plan(agent: &Path, paths: &Paths, name: &str) -> Result<PickData, String> {
    let h = installed(paths, name)?;
    let mut data = PickData {
        harness: name.to_owned(),
        label: h.id.label().to_owned(),
        rows: Vec::new(),
        notes: Vec::new(),
    };
    for p in apply::plan_rows(agent, &h.rows)? {
        let sign_in = p.parts.iter().find_map(|(part, s)| match part {
            spidair_import::Part::SignIn { provider } if *s == Status::New => Some(provider.clone()),
            _ => None,
        });
        let tickable = p
            .parts
            .iter()
            .any(|(part, s)| !matches!(part, spidair_import::Part::SignIn { .. }) && wants(s));
        data.rows.push(PickRow {
            label: p.id.clone(),
            id: p.id,
            what: p.what,
            ticked: p.selected && tickable,
            tickable,
            conflict: p.parts.iter().any(|(_, s)| *s == Status::Conflict),
            sign_in,
        });
    }
    for offer in &h.offers {
        match offer {
            Offer::SignIn { provider, label } => data.rows.push(PickRow {
                id: format!("signin:{provider}"),
                label: label.clone(),
                what: format!("/login {provider}"),
                ticked: false,
                tickable: false,
                conflict: false,
                sign_in: Some(provider.clone()),
            }),
            Offer::Google(g) => google_rows(agent, paths, g, &mut data)?,
        }
    }
    Ok(data)
}

fn google_rows(agent: &Path, paths: &Paths, g: &GoogleFound, data: &mut PickData) -> Result<(), String> {
    let (sub, vertex) = apply::google_status(agent, paths, g)?;
    if g.omp_grant || g.antigravity {
        let label = "Google AI subscription (Antigravity)".to_owned();
        data.rows.push(match sub {
            Some(s) => PickRow {
                id: SUB_ID.into(),
                label,
                what: format!("import omp's sign-in ({})", status_word(&s)),
                ticked: s == Status::New,
                tickable: wants(&s),
                conflict: s == Status::Conflict,
                sign_in: None,
            },
            None => PickRow {
                id: SUB_ID.into(),
                label,
                what: format!("sign in in the browser: /login {SUBSCRIPTION}"),
                ticked: false,
                tickable: false,
                conflict: false,
                sign_in: Some(SUBSCRIPTION.into()),
            },
        });
    }
    for p in &g.projects {
        let id = spidair_import::vertex_id(&p.project);
        let st = vertex
            .iter()
            .find(|(i, _)| *i == id)
            .map_or(Status::New, |(_, s)| s.clone());
        let adc = if g.adc {
            "ADC present"
        } else {
            "run gcloud auth application-default login"
        };
        data.rows.push(PickRow {
            id: format!("{PROJECT_ID}{}", p.project),
            label: format!("GCP project {}  {}", p.project, p.location()),
            what: format!("{adc} · {}", status_word(&st)),
            ticked: st == Status::New,
            tickable: wants(&st),
            conflict: st == Status::Conflict,
            sign_in: None,
        });
    }
    if g.local_core.is_some() {
        data.rows.push(PickRow {
            id: CORE_ID.into(),
            label: CORE_LABEL.into(),
            what: "enable".into(),
            ticked: false,
            tickable: true,
            conflict: false,
            sign_in: None,
        });
    }
    data.notes.extend(g.notes.iter().cloned());
    Ok(())
}

fn resolution(replace: &[String], id: &str) -> Resolution {
    if replace.iter().any(|r| r == id) {
        Resolution::Replace
    } else {
        Resolution::Keep
    }
}

/// The result and whether `auth.json` or the models config changed.
fn run_apply(
    agent: &Path,
    paths: &Paths,
    name: &str,
    ids: &[String],
    replace: &[String],
) -> Result<(ApplyDone, bool), String> {
    let h = installed(paths, name)?;
    let mut done = ApplyDone {
        lines: Vec::new(),
        sign_in: Vec::new(),
    };
    let mut changed = false;
    let mut models_changed = false;
    if !h.rows.is_empty() {
        let mut plan = apply::plan_rows(agent, &h.rows)?;
        for p in &mut plan {
            p.selected = ids.contains(&p.id);
        }
        let applied = apply::apply_rows(agent, &h.rows, &plan, &|id| resolution(replace, id))?;
        changed |= applied.auth_changed || applied.providers_changed;
        models_changed |= applied.providers_changed;
        let lines = [
            (&applied.added, "added"),
            (&applied.replaced, "replaced"),
            (&applied.kept, "kept (a different one is stored)"),
            (&applied.already, "already imported"),
        ];
        for (list, word) in lines {
            done.lines.extend(list.iter().map(|id| format!("{id}  {word}")));
        }
        done.sign_in.extend(applied.sign_in);
        // OAuth rows are not copied: what is left to sign in to is listed after the rest.
        for p in apply::plan_rows(agent, &h.rows)? {
            let todo = p
                .parts
                .iter()
                .any(|(part, s)| matches!(part, spidair_import::Part::SignIn { .. }) && *s == Status::New);
            if todo && !done.sign_in.contains(&p.id) {
                done.sign_in.push(p.id);
            }
        }
    }
    for offer in &h.offers {
        if let Offer::SignIn { provider, .. } = offer {
            done.sign_in.push(provider.clone());
        }
    }
    if let Some(g) = google_of(&h) {
        let (google, c, m) = apply_google(agent, paths, g, ids, replace)?;
        done.lines.extend(google);
        done.lines.extend(g.notes.iter().map(|n| format!("note: {n}")));
        for id in ids.iter().filter_map(|i| i.strip_prefix(PROJECT_ID)) {
            if !g.projects.iter().any(|p| p.project == id) {
                done.lines.push(format!("note: project {id} was not found"));
            }
        }
        changed |= c;
        models_changed |= m;
    }
    for p in &done.sign_in.clone() {
        done.lines.push(format!("{p}  sign in: /login {p}"));
    }
    if models_changed {
        done.lines
            .push("endpoints are read at start: restart spidair to use the new ones".into());
    }
    Ok((done, changed))
}

fn outcome_word(o: Outcome) -> &'static str {
    match o {
        Outcome::Added => "added",
        Outcome::Replaced => "replaced",
        Outcome::Kept => "kept (a different one is stored)",
        Outcome::Already => "already imported",
    }
}

/// Applies the ticked Google rows. A row to replace goes through one call with `Replace`, the rest through one with
/// `Keep` (the apply takes one answer per call). Returns the lines, whether something was written and whether the
/// models config was.
fn apply_google(
    agent: &Path,
    paths: &Paths,
    g: &GoogleFound,
    ids: &[String],
    replace: &[String],
) -> Result<(Vec<String>, bool, bool), String> {
    let has = |id: &str| ids.iter().any(|i| i == id);
    let sub = has(SUB_ID);
    let (rep_p, keep_p): (Vec<String>, Vec<String>) = ids
        .iter()
        .filter_map(|i| i.strip_prefix(PROJECT_ID))
        .map(str::to_owned)
        .partition(|p| replace.iter().any(|r| r == &format!("{PROJECT_ID}{p}")));
    let rep_sub = sub && replace.iter().any(|r| r == SUB_ID);
    let mut results: Vec<GoogleApplied> = Vec::new();
    if rep_sub || !rep_p.is_empty() {
        results.push(apply::apply_google(
            agent,
            paths,
            g,
            &GoogleChoice {
                subscription: rep_sub,
                projects: rep_p,
                local_core: false,
                on_conflict: Resolution::Replace,
            },
        )?);
    }
    let keep_sub = sub && !rep_sub;
    let core = has(CORE_ID);
    if keep_sub || !keep_p.is_empty() || core {
        results.push(apply::apply_google(
            agent,
            paths,
            g,
            &GoogleChoice {
                subscription: keep_sub,
                projects: keep_p,
                local_core: core,
                on_conflict: Resolution::Keep,
            },
        )?);
    }
    let mut lines = Vec::new();
    let (mut changed, mut models) = (false, false);
    // Importing omp's grant needs no OAuth client, signing in and refreshing it do: say so when there is none.
    let missing = crate::google_oauth::missing_note(paths);
    for r in results {
        match r.subscription {
            Some(SubscriptionResult::Imported(o)) => {
                changed |= matches!(o, Outcome::Added | Outcome::Replaced);
                lines.push(format!("{SUBSCRIPTION}  {}", outcome_word(o)));
                lines.extend(missing.iter().map(crate::google_oauth::ClientMissing::for_import));
            }
            Some(SubscriptionResult::SignIn) => {
                lines.push(format!("{SUBSCRIPTION}  sign in: /login {SUBSCRIPTION}"));
                lines.extend(missing.iter().map(ToString::to_string));
            }
            None => {}
        }
        for (id, o) in r.vertex {
            let wrote = matches!(o, Outcome::Added | Outcome::Replaced);
            changed |= wrote;
            models |= wrote;
            lines.push(format!("{id}  {}", outcome_word(o)));
        }
        match r.core {
            Some(CoreResult::Installed(label)) => lines.push(format!("core  {label}: enabled")),
            Some(CoreResult::Different(label)) => {
                lines.push(format!("core  {label}: a different declaration already exists, kept"));
            }
            Some(CoreResult::Unavailable(why) | CoreResult::Failed(why)) => {
                lines.push(format!("core  local core provider: not enabled ({why})"));
            }
            None => {}
        }
    }
    Ok((lines, changed, models))
}

#[cfg(all(test, unix))]
mod tests {
    //! The panel's steps, driven directly against temp agent dirs: the harness list, the pick list of each harness
    //! (what is ticked, what is tickable, what a conflict says, where a sign-in leads) and what an apply writes and
    //! reports. The panel's own thread and its UI channel are `handle`, which needs a live `Controls`.

    use serde_json::json;

    use super::{
        CORE_ID, CORE_LABEL, PROJECT_ID, SUB_ID, SUBSCRIPTION, apply_google, detect, installed, plan, run_apply,
    };
    use crate::cmd_providers::fixtures::{Machine, assert_no_secret};

    /// The row ids of a pick list, in order.
    fn ids_of(data: &spidair_tui::overlay::import::PickData) -> Vec<&str> {
        data.rows.iter().map(|r| r.id.as_str()).collect()
    }

    /// The ids an apply is given.
    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|i| (*i).to_owned()).collect()
    }

    #[test]
    fn detect_names_each_harness_and_marks_what_can_be_picked() {
        let h = Machine::new();
        h.pi();
        h.broken_omp();
        let entries = detect(&h.paths);
        let names: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(names, ["omp", "pi", "claude", "opencode", "google"], "detection order");
        assert_eq!(entries[0].label, "oh-my-pi (omp)");
        assert!(!entries[0].available, "an unreadable file cannot be picked");
        assert_eq!(entries[0].summary, "omp agent.db: not a database");
        assert!(entries[1].available);
        assert_eq!(entries[1].summary, "2 keys, 1 endpoint, 1 sign-in");
        assert_eq!(entries[2].summary, "not installed");
        assert!(!entries[2].available);
    }

    #[test]
    fn installed_refuses_an_unknown_or_absent_harness() {
        let h = Machine::new();
        let Err(err) = installed(&h.paths, "nope") else {
            panic!("an unknown name must be refused");
        };
        assert_eq!(err, "unknown harness nope");
        let Err(err) = installed(&h.paths, "claude") else {
            panic!("an absent harness must be refused");
        };
        assert_eq!(err, "Claude Code: not installed");
        h.pi();
        h.write("home/.pi/agent/models.json", "{ not json");
        let Err(err) = installed(&h.paths, "pi") else {
            panic!("an unreadable harness must be refused");
        };
        assert_eq!(err, "Pi: Pi models.json: not valid JSON");
    }

    #[test]
    fn the_pick_list_of_pi_says_what_each_row_becomes() {
        let h = Machine::new();
        h.pi();
        let data = plan(&h.agent, &h.paths, "pi").expect("a plan");
        assert_eq!(data.harness, "pi");
        assert_eq!(data.label, "Pi");
        assert_eq!(ids_of(&data), ["acme", "anthropic", "openai"]);
        let acme = &data.rows[0];
        assert_eq!(acme.label, "acme");
        assert_eq!(acme.what, "key copied · endpoint recreated (llm.acme.test)");
        assert!(acme.ticked && acme.tickable && !acme.conflict);
        assert_eq!(acme.sign_in, None);
        let anthropic = &data.rows[1];
        assert_eq!(anthropic.what, "sign in again");
        assert!(!anthropic.ticked && !anthropic.tickable, "a sign-in is not applied");
        assert_eq!(anthropic.sign_in.as_deref(), Some("anthropic"));
        assert_eq!(data.rows[2].id, "openai");
        assert!(data.rows[2].ticked, "a new key is ticked");
        assert_eq!(data.notes, Vec::<String>::new(), "no gcloud note here");
    }

    #[test]
    fn the_pick_list_marks_a_conflict_and_never_ticks_what_is_already_there() {
        let h = Machine::new();
        h.pi();
        h.agent_file(
            "auth.json",
            &json!({
                "openai": {"type": "api_key", "key": "sk-FAKE-OLD-0009"},
                "anthropic": {"type": "oauth", "refresh": "R"},
            })
            .to_string(),
        );
        let data = plan(&h.agent, &h.paths, "pi").expect("a plan");
        let openai = &data.rows[2];
        assert_eq!(openai.what, "conflict: keep or replace");
        assert!(openai.conflict && openai.tickable);
        assert!(
            openai.ticked,
            "a conflicting provider row comes ticked: the apply then asks keep or replace"
        );
        let anthropic = &data.rows[1];
        assert!(!anthropic.tickable, "that sign-in is already stored");
        assert_eq!(anthropic.sign_in, None, "nothing left to do for it");
        h.agent_file(
            "auth.json",
            &json!({"openai": {"type": "api_key", "key": "sk-FAKE-PI-KEY-0001"}}).to_string(),
        );
        let data = plan(&h.agent, &h.paths, "pi").expect("a plan");
        assert_eq!(data.rows[2].what, "already imported");
        assert!(!data.rows[2].ticked && !data.rows[2].tickable);
    }

    #[test]
    fn the_pick_list_of_google_has_the_subscription_the_projects_and_the_core() {
        let h = Machine::new();
        h.omp(true);
        h.gcloud();
        h.local_core();
        h.write("home/.config/gcloud/application_default_credentials.json", "{}");
        let data = plan(&h.agent, &h.paths, "google").expect("a plan");
        assert_eq!(
            ids_of(&data),
            [
                SUB_ID,
                &format!("{PROJECT_ID}proj-a"),
                &format!("{PROJECT_ID}proj-b"),
                CORE_ID,
            ]
        );
        let sub = &data.rows[0];
        assert_eq!(sub.label, "Google AI subscription (Antigravity)");
        assert_eq!(sub.what, "import omp's sign-in (new)");
        assert!(sub.ticked && sub.tickable && !sub.conflict && sub.sign_in.is_none());
        let a = &data.rows[1];
        assert_eq!(a.label, "GCP project proj-a  europe-west4");
        assert_eq!(a.what, "ADC present · new");
        assert!(a.ticked);
        assert_eq!(data.rows[2].what, "ADC present · new", "the ADC is the machine's");
        let core = &data.rows[3];
        assert_eq!(core.label, CORE_LABEL);
        assert_eq!(core.what, "enable");
        assert!(core.tickable && !core.ticked, "the core is opt-in");
    }

    #[test]
    fn a_project_row_asks_for_the_adc_when_the_machine_has_none() {
        let h = Machine::new();
        h.omp(true);
        h.gcloud();
        let data = plan(&h.agent, &h.paths, "google").expect("a plan");
        assert_eq!(data.rows[1].what, "run gcloud auth application-default login · new");
    }

    #[test]
    fn the_pick_list_of_google_without_a_grant_offers_the_browser_sign_in() {
        let h = Machine::new();
        h.antigravity();
        let data = plan(&h.agent, &h.paths, "google").expect("a plan");
        let sub = &data.rows[0];
        assert_eq!(sub.what, "sign in in the browser: /login google-antigravity");
        assert!(!sub.ticked && !sub.tickable && !sub.conflict);
        assert_eq!(sub.sign_in.as_deref(), Some(SUBSCRIPTION));
    }

    #[test]
    fn the_pick_list_of_google_shows_a_conflict_and_the_words_of_each_status() {
        let h = Machine::new();
        h.omp(true);
        h.gcloud();
        h.agent_file(
            "auth.json",
            &json!({SUBSCRIPTION: {"type": "oauth", "refresh": "FAKE-OTHER-0008"}}).to_string(),
        );
        // proj-b is imported as an apply writes it; proj-a then holds another endpoint.
        run_apply(&h.agent, &h.paths, "google", &ids(&["project:proj-b"]), &[]).expect("applied");
        let mut models = h.models();
        models["providers"]["google-vertex:proj-a"] = json!({"baseUrl": "https://other.test/v1"});
        h.agent_file("models.json", &models.to_string());
        let data = plan(&h.agent, &h.paths, "google").expect("a plan");
        assert_eq!(data.rows[0].what, "import omp's sign-in (conflict: keep or replace)");
        assert!(data.rows[0].conflict && data.rows[0].tickable && !data.rows[0].ticked);
        assert_eq!(
            data.rows[1].what,
            "run gcloud auth application-default login · conflict: keep or replace"
        );
        assert!(data.rows[1].conflict);
        let b = &data.rows[2];
        assert_eq!(b.what, "run gcloud auth application-default login · already imported");
        assert!(!b.ticked && !b.tickable && !b.conflict);
    }

    #[test]
    fn the_pick_list_of_google_carries_the_gcloud_notes() {
        let h = Machine::new();
        h.omp(true);
        h.failing_gcloud();
        let data = plan(&h.agent, &h.paths, "google").expect("a plan");
        assert_eq!(data.notes.len(), 1);
        assert!(
            data.notes[0].contains("gcloud configurations list: exited with code 3"),
            "{:?}",
            data.notes
        );
        assert_eq!(ids_of(&data), [SUB_ID], "no project row was found");
    }

    #[test]
    fn the_pick_list_of_claude_code_is_one_sign_in_row() {
        let h = Machine::new();
        h.write("home/.claude/settings.json", "{}");
        let data = plan(&h.agent, &h.paths, "claude").expect("a plan");
        assert_eq!(ids_of(&data), ["signin:anthropic"]);
        let row = &data.rows[0];
        assert_eq!(row.label, "Sign in to Anthropic (Claude Pro/Max) in the browser");
        assert_eq!(row.what, "/login anthropic");
        assert!(!row.ticked && !row.tickable && !row.conflict);
        assert_eq!(row.sign_in.as_deref(), Some("anthropic"));
    }

    #[test]
    fn a_plan_of_a_harness_that_cannot_be_planned_is_the_readers_line() {
        let h = Machine::new();
        let Err(err) = plan(&h.agent, &h.paths, "nope") else {
            panic!("an unknown name must be refused");
        };
        assert_eq!(err, "unknown harness nope");
        let Err(err) = plan(&h.agent, &h.paths, "claude") else {
            panic!("an absent harness must be refused");
        };
        assert_eq!(err, "Claude Code: not installed");
    }

    #[test]
    fn an_apply_writes_the_ticked_rows_and_hands_the_rest_to_login() {
        let h = Machine::new();
        h.pi();
        let (done, changed) = run_apply(&h.agent, &h.paths, "pi", &ids(&["openai"]), &[]).expect("applied");
        assert!(changed, "auth.json changed");
        assert_eq!(done.lines, ["openai  added", "anthropic  sign in: /login anthropic"]);
        assert_eq!(done.sign_in, ["anthropic"], "the OAuth row is not copied");
        assert_eq!(h.auth()["openai"]["key"], "sk-FAKE-PI-KEY-0001");
        assert!(!h.agent.join("models.json").exists(), "the endpoint was not ticked");
        assert_no_secret(&done.lines.join("\n"));
        let (done, changed) = run_apply(&h.agent, &h.paths, "pi", &ids(&["openai"]), &[]).expect("applied again");
        assert!(!changed, "nothing was written a second time");
        assert_eq!(
            done.lines,
            ["openai  already imported", "anthropic  sign in: /login anthropic"]
        );
    }

    #[test]
    fn an_apply_of_nothing_writes_nothing_and_still_lists_the_sign_ins() {
        let h = Machine::new();
        h.pi();
        let (done, changed) = run_apply(&h.agent, &h.paths, "pi", &[], &[]).expect("applied");
        assert!(!changed);
        assert!(
            done.lines == ["anthropic  sign in: /login anthropic"],
            "{:?}",
            done.lines
        );
        assert!(!h.agent.join("models.json").exists());
    }

    #[test]
    fn an_apply_keeps_a_different_value_unless_that_row_is_to_be_replaced() {
        let h = Machine::new();
        h.pi();
        h.agent_file(
            "auth.json",
            &json!({"openai": {"type": "api_key", "key": "sk-FAKE-OLD-0009"}}).to_string(),
        );
        let (done, changed) = run_apply(&h.agent, &h.paths, "pi", &ids(&["openai"]), &[]).expect("kept");
        assert!(!changed);
        assert_eq!(done.lines[0], "openai  kept (a different one is stored)");
        assert_eq!(h.auth()["openai"]["key"], "sk-FAKE-OLD-0009");
        let (done, changed) =
            run_apply(&h.agent, &h.paths, "pi", &ids(&["openai"]), &ids(&["openai"])).expect("replaced");
        assert!(changed);
        assert_eq!(done.lines[0], "openai  replaced");
        assert_eq!(h.auth()["openai"]["key"], "sk-FAKE-PI-KEY-0001");
    }

    #[test]
    fn an_apply_of_the_google_harness_imports_the_chosen_routes_and_asks_for_a_restart() {
        let h = Machine::new();
        h.omp(true);
        h.gcloud();
        let (done, changed) =
            run_apply(&h.agent, &h.paths, "google", &ids(&[SUB_ID, "project:proj-a"]), &[]).expect("applied");
        assert!(changed);
        assert_eq!(done.lines.len(), 4, "{:?}", done.lines);
        assert_eq!(done.lines[0], format!("{SUBSCRIPTION}  added"));
        let note = &done.lines[1];
        assert!(
            note.starts_with("Google AI subscription sign-in needs the Antigravity OAuth client."),
            "{note}"
        );
        assert!(
            note.ends_with("An imported sign-in works until it expires; refreshing it needs the client."),
            "importing needs no client, refreshing does: {note}"
        );
        assert_eq!(done.lines[2], "google-vertex:proj-a  added");
        assert_eq!(
            done.lines[3],
            "endpoints are read at start: restart spidair to use the new ones"
        );
        assert_no_secret(&done.lines.join("\n"));
        assert_eq!(done.sign_in, Vec::<String>::new(), "the grant needed no sign-in");
        assert_eq!(h.auth()[SUBSCRIPTION]["type"], "oauth");
        assert!(
            h.models()["providers"]["google-vertex:proj-a"]["baseUrl"]
                .as_str()
                .expect("a URL")
                .contains("proj-a")
        );
        assert!(
            !done.lines.iter().any(|l| l.contains("was not found")),
            "{:?}",
            done.lines
        );
        let (done, _) = run_apply(&h.agent, &h.paths, "google", &ids(&["project:proj-z"]), &[]).expect("applied");
        assert!(
            done.lines.iter().any(|l| l == "note: project proj-z was not found"),
            "{:?}",
            done.lines
        );
    }

    #[test]
    fn an_apply_of_the_subscription_alone_asks_for_no_restart() {
        let h = Machine::new();
        h.omp(true);
        let (done, changed) = run_apply(&h.agent, &h.paths, "google", &ids(&[SUB_ID]), &[]).expect("applied");
        assert!(changed, "auth.json changed");
        assert_eq!(
            done.lines.first(),
            Some(&format!("{SUBSCRIPTION}  added")),
            "{:?}",
            done.lines
        );
        assert_eq!(h.auth()[SUBSCRIPTION]["type"], "oauth");
        assert!(
            done.lines.iter().all(|l| !l.contains("restart")),
            "no endpoint changed: {:?}",
            done.lines
        );
        assert!(!h.agent.join("models.json").exists());
    }

    #[test]
    fn an_apply_replaces_only_the_project_rows_it_is_told_to() {
        let h = Machine::new();
        h.omp(true);
        h.gcloud();
        h.agent_file(
            "models.json",
            &json!({"providers": {
                "google-vertex:proj-a": {"baseUrl": "https://other.test/a"},
                "google-vertex:proj-b": {"baseUrl": "https://other.test/b"},
            }})
            .to_string(),
        );
        let (done, _) = run_apply(
            &h.agent,
            &h.paths,
            "google",
            &ids(&["project:proj-a", "project:proj-b"]),
            &ids(&["project:proj-a"]),
        )
        .expect("applied");
        assert_eq!(
            done.lines,
            [
                "google-vertex:proj-a  replaced",
                "google-vertex:proj-b  kept (a different one is stored)",
                "endpoints are read at start: restart spidair to use the new ones",
            ]
        );
        let providers = &h.models()["providers"];
        assert_eq!(
            providers["google-vertex:proj-b"]["baseUrl"], "https://other.test/b",
            "the kept one is not touched"
        );
    }

    #[test]
    fn an_apply_says_why_the_local_core_could_not_run() {
        let h = Machine::new();
        h.antigravity();
        h.local_core();
        let (done, changed) = run_apply(&h.agent, &h.paths, "google", &ids(&[CORE_ID]), &[]).expect("applied");
        assert!(!changed, "nothing was written");
        assert_eq!(
            done.lines,
            [
                "core  local core provider: not enabled (the local core adapter was not found; set SPIDAIR_GEMINI_DIRECT_ADAPTER to its engine-adapter.mjs)"
            ]
        );
    }

    #[test]
    fn with_no_adapter_the_core_route_reports_unavailable_directly() {
        let h = Machine::new();
        let mut found = spidair_import::google::GoogleFound {
            local_core: Some(h.home.clone()),
            ..spidair_import::google::GoogleFound::default()
        };
        let (lines, changed, models) =
            apply_google(&h.agent, &h.paths, &found, &ids(&[CORE_ID]), &[]).expect("applied");
        assert_eq!(
            lines,
            [
                "core  local core provider: not enabled (the local core adapter was not found; set SPIDAIR_GEMINI_DIRECT_ADAPTER to its engine-adapter.mjs)"
            ]
        );
        assert!(!changed && !models);
        found.local_core = None;
        let (lines, changed, models) =
            apply_google(&h.agent, &h.paths, &found, &ids(&[CORE_ID]), &[]).expect("applied");
        assert_eq!(lines, Vec::<String>::new(), "no core, no row");
        assert!(!changed && !models, "nothing was written");
    }
}
