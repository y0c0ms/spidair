//! `spidair providers import`: detect the other harnesses, show what each would bring, and with `--yes` apply it to
//! the agent dir (see [`apply`]). Never prints a key.

pub(crate) mod apply;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use spidair_import::google::GoogleFound;
use spidair_import::{Found, Harness, HarnessId, ImportRow, Offer, Paths, PlanRow, Resolution, Status};

use crate::args::ProvidersCommand;
use apply::{CoreResult, GoogleApplied, GoogleChoice, Outcome, SubscriptionResult};
use spidair::config::AgentDir;

#[cfg(all(test, unix))]
pub(crate) mod fixtures;
#[cfg(all(test, unix))]
mod tests;

/// The options of `providers import`.
pub(crate) struct ImportOptions {
    pub(crate) harness: Option<String>,
    pub(crate) yes: bool,
    pub(crate) only: Vec<String>,
    pub(crate) replace: bool,
}

/// Entry point: runs the subcommand against the process environment.
pub(crate) fn run(cmd: &ProvidersCommand) -> ExitCode {
    let ProvidersCommand::Import {
        harness,
        yes,
        only,
        replace,
    } = cmd;
    let agent = match AgentDir::locate() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("spidair providers import: {e}");
            return ExitCode::from(1);
        }
    };
    let opts = ImportOptions {
        harness: harness.clone(),
        yes: *yes,
        only: only.clone(),
        replace: *replace,
    };
    let mut out = std::io::stdout().lock();
    ExitCode::from(import(&opts, &Paths::current(), agent.path(), &mut out))
}

fn import(opts: &ImportOptions, paths: &Paths, agent: &Path, out: &mut dyn Write) -> u8 {
    let Some(name) = &opts.harness else {
        return list(paths, out);
    };
    let Some(id) = HarnessId::from_name(name) else {
        let names: Vec<&str> = HarnessId::ALL.iter().map(|h| h.name()).collect();
        eprintln!("unknown harness `{name}` (one of: {})", names.join(", "));
        return 2;
    };
    match spidair_import::read(id, paths) {
        Err(e) => {
            let _ = writeln!(out, "{}: {e}", id.label());
            1
        }
        Ok(Found::NotInstalled) => {
            let _ = writeln!(out, "{}: not installed", id.label());
            0
        }
        Ok(Found::Installed(h)) => match one(opts, paths, agent, &h, out) {
            Ok(()) => 0,
            Err(e) => {
                let _ = writeln!(out, "error: {e}");
                1
            }
        },
    }
}

/// One line per harness.
fn list(paths: &Paths, out: &mut dyn Write) -> u8 {
    let mut code = 0;
    for (id, found) in spidair_import::detect(paths) {
        match found {
            Ok(f) => {
                let _ = writeln!(out, "{}: {}", id.label(), f.summary());
            }
            Err(e) => {
                code = 1;
                let _ = writeln!(out, "{}: {e}", id.label());
            }
        }
    }
    code
}

fn status_text(s: &Status) -> &'static str {
    match s {
        Status::New => "new",
        Status::AlreadyImported => "already imported",
        Status::Conflict => "conflict (kept unless --replace)",
        Status::NotOffered(_) => "not offered",
    }
}

fn outcome_text(o: Outcome) -> &'static str {
    match o {
        Outcome::Added => "added",
        Outcome::Replaced => "replaced",
        Outcome::Kept => "kept (different one exists; --replace to replace)",
        Outcome::Already => "already imported",
    }
}

fn on_only(only: &[String], id: &str) -> bool {
    only.is_empty() || only.iter().any(|o| o == id)
}

fn one(opts: &ImportOptions, paths: &Paths, agent: &Path, h: &Harness, out: &mut dyn Write) -> Result<(), String> {
    if !h.rows.is_empty() || h.offers.iter().all(|o| !matches!(o, Offer::Google(_))) {
        rows(opts, agent, &h.rows, out)?;
    }
    for offer in &h.offers {
        match offer {
            Offer::SignIn { provider, label } => {
                let _ = writeln!(out, "{provider}  {label}: /login {provider}");
            }
            Offer::Google(g) => google(opts, paths, agent, g, out)?,
        }
    }
    Ok(())
}

fn rows(opts: &ImportOptions, agent: &Path, rows: &[ImportRow], out: &mut dyn Write) -> Result<(), String> {
    let mut plan: Vec<PlanRow> = apply::plan_rows(agent, rows)?;
    plan.retain(|p| on_only(&opts.only, &p.id));
    if !opts.yes {
        for p in &plan {
            let _ = writeln!(out, "{}  {}", p.id, p.what);
        }
        return Ok(());
    }
    for p in &mut plan {
        p.selected = p.parts.iter().any(|(_, s)| !matches!(s, Status::NotOffered(_)));
    }
    let on_conflict = if opts.replace {
        Resolution::Replace
    } else {
        Resolution::Keep
    };
    let applied = apply::apply_rows(agent, rows, &plan, &|_| on_conflict)?;
    let lines = [
        (&applied.added, "added"),
        (&applied.replaced, "replaced"),
        (&applied.kept, "kept (different one exists; --replace to replace)"),
        (&applied.already, "already imported"),
    ];
    for (ids, what) in lines {
        for id in ids {
            let _ = writeln!(out, "{id}  {what}");
        }
    }
    for id in &applied.sign_in {
        let _ = writeln!(out, "{id}  sign in: /login {id}");
    }
    for p in &plan {
        if p.selected && p.parts.iter().all(|(_, s)| matches!(s, Status::NotOffered(_))) {
            let _ = writeln!(out, "{}  {}", p.id, p.what);
        }
    }
    Ok(())
}

fn google(
    opts: &ImportOptions,
    paths: &Paths,
    agent: &Path,
    found: &GoogleFound,
    out: &mut dyn Write,
) -> Result<(), String> {
    let wants = |route: &str| opts.only.is_empty() || opts.only.iter().any(|o| o == route);
    let subscription = (found.omp_grant || found.antigravity) && wants("subscription");
    let local_core = found.local_core.is_some() && wants("core");
    let projects: Vec<String> = found
        .projects
        .iter()
        .filter(|p| opts.only.is_empty() || opts.only.iter().any(|o| o == "vertex" || *o == p.project))
        .map(|p| p.project.clone())
        .collect();
    if !opts.yes {
        let (sub, vertex) = apply::google_status(agent, paths, found)?;
        if subscription {
            let sub_is_import = sub.is_some();
            let what = match sub {
                Some(s) => format!("import the omp sign-in ({})", status_text(&s)),
                None => format!("sign in: /login {}", apply::SUBSCRIPTION),
            };
            let _ = writeln!(out, "subscription  {what}");
            if let Some(line) = client_note(paths, sub_is_import) {
                let _ = writeln!(out, "note: {line}");
            }
        }
        for p in found.projects.iter().filter(|p| projects.contains(&p.project)) {
            let id = spidair_import::vertex_id(&p.project);
            let st = vertex
                .iter()
                .find(|(i, _)| *i == id)
                .map_or("new", |(_, s)| status_text(s));
            let _ = writeln!(out, "vertex  {}  {}  {st}", p.project, p.location());
        }
        if local_core {
            let _ = writeln!(out, "core  local core provider");
        }
        for n in &found.notes {
            let _ = writeln!(out, "note: {n}");
        }
        return Ok(());
    }
    let choice = GoogleChoice {
        subscription,
        projects,
        local_core,
        on_conflict: if opts.replace {
            Resolution::Replace
        } else {
            Resolution::Keep
        },
    };
    let done = apply::apply_google(agent, paths, found, &choice)?;
    print_google(&done, crate::google_oauth::missing_note(paths).as_ref(), out);
    for n in &found.notes {
        let _ = writeln!(out, "note: {n}");
    }
    for only in &opts.only {
        if matches!(only.as_str(), "subscription" | "core" | "vertex") {
            continue;
        }
        if !found.projects.iter().any(|p| p.project == *only) {
            let _ = writeln!(out, "note: project {only} was not found");
        }
    }
    Ok(())
}

/// The line about the missing OAuth client, when there is none to find: `import` is for an omp grant that is imported.
fn client_note(paths: &Paths, import: bool) -> Option<String> {
    let missing = crate::google_oauth::missing_note(paths)?;
    Some(if import {
        missing.for_import()
    } else {
        missing.to_string()
    })
}

fn print_google(done: &GoogleApplied, missing: Option<&crate::google_oauth::ClientMissing>, out: &mut dyn Write) {
    match &done.subscription {
        Some(SubscriptionResult::Imported(o)) => {
            let _ = writeln!(out, "{}  {}", apply::SUBSCRIPTION, outcome_text(*o));
            if let Some(m) = missing {
                let _ = writeln!(out, "note: {}", m.for_import());
            }
        }
        Some(SubscriptionResult::SignIn) => {
            let _ = writeln!(out, "{}  sign in: /login {}", apply::SUBSCRIPTION, apply::SUBSCRIPTION);
            if let Some(m) = missing {
                let _ = writeln!(out, "note: {m}");
            }
        }
        None => {}
    }
    for (id, o) in &done.vertex {
        let _ = writeln!(out, "{id}  {}", outcome_text(*o));
    }
    match &done.core {
        Some(CoreResult::Installed(label)) => {
            let _ = writeln!(out, "core  {label}: enabled");
        }
        Some(CoreResult::Different(label)) => {
            let _ = writeln!(out, "core  {label}: a different declaration already exists, kept");
        }
        Some(CoreResult::Unavailable(why) | CoreResult::Failed(why)) => {
            let _ = writeln!(out, "core  local core provider: not enabled ({why})");
        }
        None => {}
    }
}
