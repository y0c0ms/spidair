//! The apply step of `/import-providers` and `spidair providers import`: writes `auth.json` under Pi's lock (see
//! `oauth::update_store`) and the `providers` of `models.json` atomically. No key is ever put in a result or an error.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Map, Value};
use spidair_import::google::GoogleFound;
use spidair_import::{
    Applied, Existing, ImportRow, Paths, PlanRow, Resolution, Status, apply, grant_entry, grant_status, oauth_grant,
    plan, vertex_entry, vertex_id,
};

use crate::oauth;

#[cfg(all(test, unix))]
mod tests;

/// The omp provider id of the Google AI subscription.
pub(crate) const SUBSCRIPTION: &str = "google-antigravity";

fn auth_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("auth.json")
}

fn models_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("models.json")
}

/// `models.json` as a JSON object (missing: empty). A BOM is skipped; broken JSON is an error.
fn read_models(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err("models.json is not a JSON object; left untouched".into()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("models.json: {}", e.kind())),
    }
}

fn providers_of(models: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    match models.get("providers") {
        None => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err("models.json: providers is not an object; left untouched".into()),
    }
}

/// Writes `models` to `path`: a temp file in the same folder, then a rename; 0600 on unix.
fn write_models(path: &Path, models: &Map<String, Value>) -> Result<(), String> {
    let io = |e: std::io::Error| format!("models.json: {}", e.kind());
    let text = serde_json::to_string_pretty(models).map_err(|_| "models.json: could not be written".to_string())?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(io)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    tmp.write_all(text.as_bytes()).map_err(io)?;
    tmp.write_all(b"\n").map_err(io)?;
    tmp.as_file().sync_all().map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600)).map_err(io)?;
    }
    tmp.persist(path).map_err(|e| io(e.error))?;
    Ok(())
}

/// Changes the `providers` of `models.json`; the file is written only when `change` says it changed something.
/// Everything else in the file is kept.
fn update_providers<R>(
    agent_dir: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> (R, bool),
) -> Result<R, String> {
    let path = models_path(agent_dir);
    let mut models = read_models(&path)?;
    let mut providers = providers_of(&models)?;
    let (out, changed) = change(&mut providers);
    if changed {
        models.insert("providers".into(), Value::Object(providers));
        write_models(&path, &models)?;
    }
    Ok(out)
}

/// What spidair has now: the `auth.json` map and the models `providers`.
type Current = (Map<String, Value>, Map<String, Value>);

fn current(agent_dir: &Path) -> Result<Current, String> {
    let auth = oauth::read_store(&auth_path(agent_dir)).map_err(|e| e.to_string())?;
    let providers = providers_of(&read_models(&models_path(agent_dir))?)?;
    Ok((auth, providers))
}

/// The plan of `rows` next to what is in `agent_dir` now. Every row with something to import is ticked.
pub(crate) fn plan_rows(agent_dir: &Path, rows: &[ImportRow]) -> Result<Vec<PlanRow>, String> {
    let (auth, providers) = current(agent_dir)?;
    let builtin: BTreeSet<String> = spidair_config::builtin_providers().into_iter().collect();
    Ok(plan(
        rows,
        &Existing {
            auth: &auth,
            providers: &providers,
            builtin: &builtin,
        },
    ))
}

/// Applies the selected rows of `plan`: `auth.json` under the lock, then the models `providers`, both atomic. The
/// status is taken again under the lock, so a second call changes nothing. `resolve(id)` answers a conflict. When
/// `models.json` is broken nothing is written.
pub(crate) fn apply_rows(
    agent_dir: &Path,
    rows: &[ImportRow],
    plan: &[PlanRow],
    resolve: &dyn Fn(&str) -> Resolution,
) -> Result<Applied, String> {
    let models_file = models_path(agent_dir);
    let models = read_models(&models_file)?;
    let mut providers = providers_of(&models)?;
    let applied = oauth::update_store(&auth_path(agent_dir), |auth| {
        let applied = apply(rows, plan, resolve, auth, &mut providers);
        if applied.providers_changed {
            let mut models = models.clone();
            models.insert("providers".into(), Value::Object(providers.clone()));
            write_models(&models_file, &models).map_err(spidair_types::Error::Config)?;
        }
        Ok(applied)
    })
    .map_err(|e| e.to_string())?;
    Ok(applied)
}

/// Which Google routes to apply.
#[derive(Debug, Clone)]
pub(crate) struct GoogleChoice {
    /// The Google AI subscription (`google-antigravity`).
    pub(crate) subscription: bool,
    /// GCP project ids (of `GoogleFound.projects`) to add as Vertex providers.
    pub(crate) projects: Vec<String>,
    /// Enable the local core provider.
    pub(crate) local_core: bool,
    /// The answer to a conflict.
    pub(crate) on_conflict: Resolution,
}

/// What happened to one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Written.
    Added,
    /// A different one was replaced.
    Replaced,
    /// A different one was kept.
    Kept,
    /// Already the same.
    Already,
}

/// The subscription route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubscriptionResult {
    /// omp's sign-in was imported.
    Imported(Outcome),
    /// There is nothing to import: sign in here (`/login google-antigravity`).
    SignIn,
}

/// The local core route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CoreResult {
    /// The adapter declared the provider (exit 0). Carries what the adapter named it, or a generic label.
    Installed(String),
    /// A different declaration already exists (exit 2).
    Different(String),
    /// No node or no adapter.
    Unavailable(String),
    /// The adapter failed.
    Failed(String),
}

/// What [`apply_google`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GoogleApplied {
    /// The subscription route, when chosen.
    pub(crate) subscription: Option<SubscriptionResult>,
    /// Vertex providers by id (`google-vertex:<project>`).
    pub(crate) vertex: Vec<(String, Outcome)>,
    /// The local core route, when chosen and found.
    pub(crate) core: Option<CoreResult>,
}

fn settle(status: &Status, on_conflict: Resolution) -> (Outcome, bool) {
    match status {
        Status::AlreadyImported | Status::NotOffered(_) => (Outcome::Already, false),
        Status::New => (Outcome::Added, true),
        Status::Conflict if on_conflict == Resolution::Replace => (Outcome::Replaced, true),
        Status::Conflict => (Outcome::Kept, false),
    }
}

fn apply_subscription(agent_dir: &Path, paths: &Paths, on_conflict: Resolution) -> Result<SubscriptionResult, String> {
    let grant = oauth_grant(paths, SUBSCRIPTION).map_err(|e| e.to_string())?;
    let Some(grant) = grant else {
        return Ok(SubscriptionResult::SignIn);
    };
    let outcome = oauth::update_store(&auth_path(agent_dir), |auth| {
        let (outcome, write) = settle(&grant_status(auth, SUBSCRIPTION, &grant), on_conflict);
        if write {
            auth.insert(SUBSCRIPTION.into(), grant_entry(&grant));
        }
        Ok(outcome)
    })
    .map_err(|e| e.to_string())?;
    Ok(SubscriptionResult::Imported(outcome))
}

/// The Vertex providers for the chosen projects, deduplicated by project id.
fn vertex_wanted(found: &GoogleFound, projects: &[String]) -> Vec<(String, Value)> {
    let mut seen = BTreeSet::new();
    found
        .projects
        .iter()
        .filter(|p| projects.contains(&p.project) && seen.insert(p.project.clone()))
        .map(|p| (vertex_id(&p.project), vertex_entry(&p.project, p.location())))
        .collect()
}

fn apply_vertex(
    agent_dir: &Path,
    wanted: Vec<(String, Value)>,
    on_conflict: Resolution,
) -> Result<Vec<(String, Outcome)>, String> {
    update_providers(agent_dir, |providers| {
        let mut changed = false;
        let mut out = Vec::new();
        for (id, entry) in wanted {
            let status = match providers.get(&id) {
                None => Status::New,
                Some(v) if *v == entry => Status::AlreadyImported,
                Some(_) => Status::Conflict,
            };
            let (outcome, write) = settle(&status, on_conflict);
            if write {
                providers.insert(id.clone(), entry);
                changed = true;
            }
            out.push((id, outcome));
        }
        (out, changed)
    })
}

/// The local core adapter script: `SPIDAIR_GEMINI_DIRECT_ADAPTER`, else `<exe dir>/../../adapters/gemini-direct/engine-adapter.mjs`
/// (a binary in `engine/target/<profile>/`) when it exists.
fn adapter_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SPIDAIR_GEMINI_DIRECT_ADAPTER").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let p = dir
        .join("..")
        .join("..")
        .join("adapters")
        .join("gemini-direct")
        .join("engine-adapter.mjs");
    p.is_file().then_some(p)
}

/// The generic label of the local core route. No company or tier name lives here.
const CORE_LABEL: &str = "local core provider";

/// The first non-empty line the adapter printed, shortened; the generic label when it printed nothing.
fn core_label(stdout: &[u8]) -> String {
    let text = String::from_utf8_lossy(stdout);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.is_empty() {
        CORE_LABEL.into()
    } else {
        line.chars().take(120).collect()
    }
}

/// The node that runs the adapter: `SPIDAIR_NODE`, else `node` from the PATH.
fn node_command() -> std::ffi::OsString {
    std::env::var_os("SPIDAIR_NODE")
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "node".into())
}

fn apply_core() -> CoreResult {
    let Some(adapter) = adapter_path().filter(|p| p.is_file()) else {
        return CoreResult::Unavailable("the local core adapter was not found".into());
    };
    run_adapter(&node_command(), &adapter)
}

/// Runs `<node> <adapter> --install`: exit 0 declared the provider, 2 found a different one, anything else failed.
fn run_adapter(node: &std::ffi::OsStr, adapter: &Path) -> CoreResult {
    let out = Command::new(node)
        .arg(adapter)
        .arg("--install")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Err(_) => CoreResult::Unavailable("node was not found".into()),
        Ok(o) => match o.status.code() {
            Some(0) => CoreResult::Installed(core_label(&o.stdout)),
            Some(2) => CoreResult::Different(core_label(&o.stdout)),
            Some(c) => CoreResult::Failed(format!("the adapter exited with code {c}")),
            None => CoreResult::Failed("the adapter was stopped by a signal".into()),
        },
    }
}

/// Applies the chosen Google routes. `paths` finds omp's sign-in for the subscription route.
pub(crate) fn apply_google(
    agent_dir: &Path,
    paths: &Paths,
    found: &GoogleFound,
    choice: &GoogleChoice,
) -> Result<GoogleApplied, String> {
    let mut done = GoogleApplied::default();
    if choice.subscription {
        done.subscription = Some(apply_subscription(agent_dir, paths, choice.on_conflict)?);
    }
    let wanted = vertex_wanted(found, &choice.projects);
    if !wanted.is_empty() {
        done.vertex = apply_vertex(agent_dir, wanted, choice.on_conflict)?;
    }
    if choice.local_core && found.local_core.is_some() {
        done.core = Some(apply_core());
    }
    Ok(done)
}

/// The subscription's status and each Vertex provider's.
pub(crate) type RouteStatus = (Option<Status>, Vec<(String, Status)>);

/// The status of each route next to `agent_dir`, for the pick screen and `--harness google`.
pub(crate) fn google_status(agent_dir: &Path, paths: &Paths, found: &GoogleFound) -> Result<RouteStatus, String> {
    let (auth, providers) = current(agent_dir)?;
    let sub = if found.omp_grant {
        oauth_grant(paths, SUBSCRIPTION)
            .map_err(|e| e.to_string())?
            .map(|g| grant_status(&auth, SUBSCRIPTION, &g))
    } else {
        None
    };
    let all: Vec<String> = found.projects.iter().map(|p| p.project.clone()).collect();
    let vertex = vertex_wanted(found, &all)
        .into_iter()
        .map(|(id, entry)| {
            let status = match providers.get(&id) {
                None => Status::New,
                Some(v) if *v == entry => Status::AlreadyImported,
                Some(_) => Status::Conflict,
            };
            (id, status)
        })
        .collect();
    Ok((sub, vertex))
}
