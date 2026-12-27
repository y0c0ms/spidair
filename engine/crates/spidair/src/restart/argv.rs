//! The new engine's command line and environment: the arguments a resume keeps ([`launch_args`]), the session, model
//! and thinking level the running engine has now ([`resume_args`]), and the variables the hand-over sets
//! ([`restart_env`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use spidair_approve::Approver;
use spidair_types::ThinkingLevel;

use super::{Meta, Who};
use crate::args::Args;

/// Whether plan mode was on in the engine that restarted: `on` or `off`.
const PLAN_ENV: &str = "SPIDAIR_RESTART_PLAN";

/// Whether plan mode was on in the engine this one came from; `None` for an ordinary start. `env` reads a restart variable.
pub(crate) fn plan_at_start(env: impl Fn(&str) -> Option<String>) -> Option<bool> {
    match env(PLAN_ENV)?.as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// The folder the engine that restarted worked in.
const FOLDER_ENV: &str = "SPIDAIR_RESTART_FOLDER";

/// The folder the engine this one came from worked in; `None` for an ordinary start. `env` reads a restart variable.
pub(crate) fn folder_at_start(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env(FOLDER_ENV).map(PathBuf::from)
}

/// The new engine's command line: the launch arguments ([`launch_args`]), then the session, model and thinking level the
/// running engine has now. They override the launch values: a session switched in-process, or a model `/model` changed,
/// is what the operator is in, not what the process was started with.
pub(crate) fn resume_args(
    launch: &[OsString],
    session: &Path,
    provider: &str,
    model: &str,
    thinking: ThinkingLevel,
) -> Vec<OsString> {
    let mut out = launch.to_vec();
    for (name, value) in [
        // One flag: a model id can hold a `/` of its own (a gateway's `anthropic/...`), and next to `--provider` such an id
        // was read as another provider's model.
        ("--model", OsString::from(format!("{provider}/{model}"))),
        ("--thinking", OsString::from(thinking.as_str())),
        ("--session", session.as_os_str().to_owned()),
    ] {
        out.push(OsString::from(name));
        out.push(value);
    }
    out
}

/// The arguments of this run a resume keeps (see [`resume_args`]; the session, model and thinking level are the live
/// engine's, not these). Deliberately not the process's argv: the original prompt and the flags a resume cannot combine
/// with `--session` (`-c`/`--continue`, `--no-session`) stay behind, and so does `-p`/`--mode` (the hand-over always
/// starts the interactive engine). `--tools`, the budgets, the child flags and the profile are kept, so the new engine
/// behaves as this one did. `--approve` is not here: the mode travels in `SPIDAIR_APPROVAL_MODE` (see [`restart_env`]),
/// because what this engine has now is `/approve`'s doing and may differ from the flag it started with.
pub(crate) fn launch_args(args: &Args) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    // A flag with a value, or a bare switch when `value` is `None`.
    let mut add = |name: &str, value: Option<&str>| {
        out.push(OsString::from(name));
        if let Some(value) = value {
            out.push(OsString::from(value));
        }
    };
    if let Some(prompt) = &args.system_prompt {
        add("--system-prompt", Some(prompt));
    }
    if let Some(prompt) = &args.append_system_prompt {
        add("--append-system-prompt", Some(prompt));
    }
    if let Some(tools) = &args.tools {
        add("--tools", Some(&tools.join(",")));
    }
    if args.child.no_skills {
        add("--no-skills", None);
    }
    if args.child.no_context_files {
        add("--no-context-files", None);
    }
    if args.plan {
        add("--plan", None);
    }
    if let Some(profile) = args.profile.as_deref().or(args.profile_flag.as_deref()) {
        add("--profile", Some(profile));
    }
    let budget = &args.budget;
    for (name, value) in [
        ("--max-turns", budget.max_turns.map(|v| v.to_string())),
        ("--max-tokens", budget.max_tokens.map(|v| v.to_string())),
        ("--max-cost", budget.max_cost.map(|v| format!("{v}"))),
        ("--session-max-turns", budget.session_max_turns.map(|v| v.to_string())),
        ("--session-max-tokens", budget.session_max_tokens.map(|v| v.to_string())),
        ("--session-max-cost", budget.session_max_cost.map(|v| format!("{v}"))),
    ] {
        if let Some(value) = value {
            add(name, Some(&value));
        }
    }
    out
}

/// The variables the hand-over sets (or removes, `None`) in the candidate's environment. Everything else is
/// inherited, the `MALLOC_*` tuning `malloc_tuning::reexec` set included.
///
/// The approval state travels here rather than in the command line: `--approve` is the flag the operator started this
/// engine with, while `/approve` (and the "always this session" grants) change while it runs, and the new engine must
/// be the engine this one is now. `SPIDAIR_APPROVAL_MODE` is the variable a subagent child already reads, and the
/// grants go in one more. Plan mode changes while the engine runs too, so `plan` (on or off) wins over `--plan` and the
/// setting in the new engine (see [`plan_at_start`]). `folder` is where this engine works: the operator may have kept the run
/// out of the folder the session records, and a Windows launcher starts the new engine in the folder it was itself started in.
pub(super) fn restart_env(
    meta: &Meta,
    approver: Option<&Approver>,
    plan: Option<bool>,
    folder: Option<&Path>,
) -> Vec<(OsString, Option<OsString>)> {
    let set = |value: String| Some(OsString::from(value));
    let mut env = vec![
        (OsString::from("SPIDAIR_RESTARTED"), set(meta.from.clone())),
        (OsString::from("SPIDAIR_RESTART_TO"), set(meta.to.clone())),
        (
            OsString::from("SPIDAIR_RESTART_FROM_VERSION"),
            set(meta.from_version.clone()),
        ),
        (
            OsString::from("SPIDAIR_RESTART_PREFLIGHT"),
            set(format!("{:.1}", meta.preflight.as_secs_f64())),
        ),
        (
            OsString::from("SPIDAIR_RESTART_REASON"),
            meta.reason.clone().map(OsString::from),
        ),
        (
            OsString::from("SPIDAIR_RESTART_AGENT"),
            (meta.who == Who::Agent).then(|| OsString::from("1")),
        ),
        (
            OsString::from(PLAN_ENV),
            plan.map(|on| OsString::from(if on { "on" } else { "off" })),
        ),
        // A name that is not Unicode cannot go through the launcher's file: the new engine then goes by the session.
        (
            OsString::from(FOLDER_ENV),
            folder.and_then(Path::to_str).map(OsString::from),
        ),
    ];
    if let Some(approver) = approver {
        env.push((
            OsString::from(crate::approve::INHERITED_MODE_ENV),
            set(approver.mode().as_str().to_owned()),
        ));
        env.push((
            OsString::from(crate::approve::GRANTS_ENV),
            set(crate::approve::grants_env_value(&approver.grants())),
        ));
    }
    env
}
