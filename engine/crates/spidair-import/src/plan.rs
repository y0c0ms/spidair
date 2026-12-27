//! The import plan: what each row becomes next to spidair's `auth.json` and models config, and the in-memory apply.
//!
//! Pure: no file IO. The caller reads `auth.json` (under its lock) and the models `providers`, calls [`plan`], lets
//! the user pick, calls [`apply`] on its copies and writes the maps back when [`Applied`] says they changed. No key
//! is ever put in a [`PlanRow`], an [`Applied`] or a text; the types hold ids and statuses only.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use spidair_types::ProviderConfig;

use crate::{Endpoint, ImportRow, OAuthGrant};

/// What spidair already has.
#[derive(Debug, Clone, Copy)]
pub struct Existing<'a> {
    /// spidair's `auth.json` object (provider id → entry). Holds secrets: the `Debug` of the maps is the caller's.
    pub auth: &'a Map<String, Value>,
    /// The models config `providers` object.
    pub providers: &'a Map<String, Value>,
    /// Provider ids of the built-in catalog.
    pub builtin: &'a BTreeSet<String>,
}

/// One thing a row can become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// The literal key is copied into `auth.json`.
    Key,
    /// The endpoint is recreated in the models config.
    Endpoint,
    /// The user signs in again here (`/login <provider>`).
    SignIn {
        /// Provider id.
        provider: String,
    },
}

/// How a part compares with what spidair has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Nothing there yet.
    New,
    /// Already the same.
    AlreadyImported,
    /// There is something different: keep or replace.
    Conflict,
    /// Not offered, with the reason.
    NotOffered(String),
}

/// One row of the pick screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    /// Provider id.
    pub id: String,
    /// Parts with their status.
    pub parts: Vec<(Part, Status)>,
    /// Ticked.
    pub selected: bool,
    /// What the row becomes, for the screen. Never a key or a full URL.
    pub what: String,
}

/// The answer to a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Keep what spidair has.
    Keep,
    /// Replace it with the imported value.
    Replace,
}

/// What [`apply`] did, as sorted provider ids.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Newly written.
    pub added: Vec<String>,
    /// Conflicts that were replaced.
    pub replaced: Vec<String>,
    /// Conflicts that were kept.
    pub kept: Vec<String>,
    /// Already the same, untouched.
    pub already: Vec<String>,
    /// Providers to hand off to `/login`.
    pub sign_in: Vec<String>,
    /// `auth` was modified.
    pub auth_changed: bool,
    /// `providers` was modified.
    pub providers_changed: bool,
}

fn key_status(auth: &Map<String, Value>, id: &str, key: &str) -> Status {
    match auth.get(id) {
        None => Status::New,
        Some(e)
            if e.get("type").and_then(Value::as_str) == Some("api_key")
                && e.get("key").and_then(Value::as_str) == Some(key) =>
        {
            Status::AlreadyImported
        }
        Some(_) => Status::Conflict,
    }
}

fn endpoint_status(providers: &Map<String, Value>, id: &str, ep: &Endpoint) -> Status {
    match providers.get(id) {
        None => Status::New,
        Some(v) if *v == ep.definition => Status::AlreadyImported,
        Some(_) => Status::Conflict,
    }
}

fn sign_in_status(auth: &Map<String, Value>, id: &str) -> Status {
    match auth.get(id) {
        Some(e) if e.get("type").and_then(Value::as_str) == Some("oauth") => Status::AlreadyImported,
        _ => Status::New,
    }
}

/// Status of importing omp's OAuth grant for `provider` into `auth`.
pub fn grant_status(auth: &Map<String, Value>, provider: &str, grant: &OAuthGrant) -> Status {
    match auth.get(provider) {
        None => Status::New,
        Some(e)
            if e.get("type").and_then(Value::as_str) == Some("oauth")
                && e.get("refresh").and_then(Value::as_str) == Some(grant.refresh.0.as_str()) =>
        {
            Status::AlreadyImported
        }
        Some(_) => Status::Conflict,
    }
}

/// The `auth.json` oauth entry for a grant: `{type:"oauth", refresh, access, expires, ...extra}`.
pub fn grant_entry(grant: &OAuthGrant) -> Value {
    let mut m = grant.extra.clone();
    m.insert("type".into(), json!("oauth"));
    m.insert("refresh".into(), json!(grant.refresh.0));
    m.insert("access".into(), json!(grant.access.0));
    m.insert("expires".into(), json!(grant.expires_ms));
    Value::Object(m)
}

/// The host (and port) of a URL: no scheme, no credentials, no path or query.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    auth.rsplit('@').next().unwrap_or("").to_string()
}

/// Why an endpoint definition would stop spidair loading `models.json`, or `None` when it loads.
fn endpoint_problem(id: &str, ep: &Endpoint) -> Option<String> {
    let config: ProviderConfig = match serde_json::from_value(ep.definition.clone()) {
        Ok(config) => config,
        Err(_) => return Some("malformed definition".into()),
    };
    for model in config.models.iter().flatten() {
        if let Err(e) = config.resolve(id, model) {
            return Some(e.to_string());
        }
    }
    None
}

fn row_parts(row: &ImportRow, ex: &Existing<'_>) -> Vec<(Part, Status)> {
    let mut parts = Vec::new();
    // A built-in id that the source sends to another server, also one whose URL was a template and was left out: its key is
    // that server's, and here it would go to the provider's own host.
    let elsewhere = ex.builtin.contains(&row.id)
        && (row.endpoint.is_some() || row.dropped.iter().any(|f| f == "baseUrl" || f == "options.baseURL"));
    if let Some(key) = &row.key {
        let status = if elsewhere {
            Status::NotOffered("built in here".into())
        } else {
            key_status(ex.auth, &row.id, &key.0)
        };
        parts.push((Part::Key, status));
    } else if row.oauth {
        parts.push((
            Part::SignIn {
                provider: row.id.clone(),
            },
            sign_in_status(ex.auth, &row.id),
        ));
    }
    if let Some(ep) = &row.endpoint {
        let status = if ex.builtin.contains(&row.id) {
            Status::NotOffered("built in here".into())
        } else if let Some(why) = endpoint_problem(&row.id, ep) {
            Status::NotOffered(why)
        } else {
            endpoint_status(ex.providers, &row.id, ep)
        };
        parts.push((Part::Endpoint, status));
    }
    parts
}

fn describe(row: &ImportRow, parts: &[(Part, Status)]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for (part, status) in parts {
        match status {
            Status::New => push(match part {
                Part::Key => "key copied".into(),
                Part::Endpoint => {
                    let h = row.endpoint.as_ref().map(|e| host(&e.base_url)).unwrap_or_default();
                    format!("endpoint recreated ({h})")
                }
                Part::SignIn { .. } => "sign in again".into(),
            }),
            Status::AlreadyImported => push("already imported".into()),
            Status::Conflict => push("conflict: keep or replace".into()),
            Status::NotOffered(why) => push(match part {
                Part::Key => format!("key: {why}"),
                _ => format!("endpoint: {why}"),
            }),
        }
    }
    if parts.is_empty() {
        push("nothing to import".into());
    }
    if !row.dropped.is_empty() {
        push(format!("not carried over: {}", row.dropped.join(", ")));
    }
    out.join(" · ")
}

/// The plan for `rows` next to `existing`, one [`PlanRow`] per row.
pub fn plan(rows: &[ImportRow], existing: &Existing<'_>) -> Vec<PlanRow> {
    rows.iter()
        .map(|row| {
            let parts = row_parts(row, existing);
            let selected = parts.iter().any(|(_, s)| matches!(s, Status::New | Status::Conflict));
            let what = describe(row, &parts);
            PlanRow {
                id: row.id.clone(),
                parts,
                selected,
                what,
            }
        })
        .collect()
}

#[derive(Default)]
struct Tally {
    added: BTreeSet<String>,
    replaced: BTreeSet<String>,
    kept: BTreeSet<String>,
    already: BTreeSet<String>,
    sign_in: BTreeSet<String>,
    answer: Option<Resolution>,
    auth_changed: bool,
    providers_changed: bool,
}

impl Tally {
    /// Records `status` for `id`; true when the value is to be written.
    fn settle(&mut self, id: &str, status: &Status, resolve: &dyn Fn(&str) -> Resolution) -> bool {
        match status {
            Status::AlreadyImported => {
                self.already.insert(id.to_string());
                false
            }
            Status::New => {
                self.added.insert(id.to_string());
                true
            }
            Status::Conflict => {
                let r = *self.answer.get_or_insert_with(|| resolve(id));
                let (set, write) = if r == Resolution::Replace {
                    (&mut self.replaced, true)
                } else {
                    (&mut self.kept, false)
                };
                set.insert(id.to_string());
                write
            }
            Status::NotOffered(_) => false,
        }
    }
}

impl Tally {
    fn part(
        &mut self,
        part: &Part,
        row: &ImportRow,
        resolve: &dyn Fn(&str) -> Resolution,
        auth: &mut Map<String, Value>,
        providers: &mut Map<String, Value>,
    ) {
        match (part, &row.key, &row.endpoint) {
            (Part::Key, Some(k), _) => {
                let status = key_status(auth, &row.id, &k.0);
                if self.settle(&row.id, &status, resolve) {
                    auth.insert(row.id.clone(), json!({"type": "api_key", "key": k.0}));
                    self.auth_changed = true;
                }
            }
            (Part::Endpoint, _, Some(e)) => {
                let status = endpoint_status(providers, &row.id, e);
                if self.settle(&row.id, &status, resolve) {
                    providers.insert(row.id.clone(), e.definition.clone());
                    self.providers_changed = true;
                }
            }
            (Part::SignIn { provider }, _, _) => {
                if sign_in_status(auth, provider) == Status::New {
                    self.sign_in.insert(provider.clone());
                } else {
                    self.already.insert(row.id.clone());
                }
            }
            _ => {}
        }
    }
}

/// Applies the selected rows of `plan` to the in-memory maps. The status is taken again from the maps, so a second
/// call changes nothing. `resolve(id)` answers a conflict (once per row).
pub fn apply(
    rows: &[ImportRow],
    plan: &[PlanRow],
    resolve: &dyn Fn(&str) -> Resolution,
    auth: &mut Map<String, Value>,
    providers: &mut Map<String, Value>,
) -> Applied {
    let mut t = Tally::default();
    for p in plan.iter().filter(|p| p.selected) {
        let Some(row) = rows.iter().find(|r| r.id == p.id) else {
            continue;
        };
        t.answer = None;
        let conflict = p.parts.iter().any(|(_, status)| *status == Status::Conflict);
        if conflict {
            let answer = *t.answer.get_or_insert_with(|| resolve(&row.id));
            if answer == Resolution::Keep {
                t.kept.insert(row.id.clone());
                continue;
            }
        }
        for (part, listed) in &p.parts {
            if matches!(listed, Status::NotOffered(_)) {
                continue;
            }
            t.part(part, row, resolve, auth, providers);
        }
    }
    let v = |s: BTreeSet<String>| s.into_iter().collect::<Vec<_>>();
    Applied {
        added: v(t.added),
        replaced: v(t.replaced),
        kept: v(t.kept),
        already: v(t.already),
        sign_in: v(t.sign_in),
        auth_changed: t.auth_changed,
        providers_changed: t.providers_changed,
    }
}
