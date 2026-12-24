//! Antigravity / Google Cloud reader: detection only. It finds what is on this machine (Antigravity, the gcloud
//! CLI and its configurations, application default credentials, a local external provider core) and never reads a
//! credential file. The providers built from it are made elsewhere.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{Found, Harness, HarnessId, ImportError, Offer, Paths};

/// How long the real runner waits for gcloud.
pub const GCLOUD_TIMEOUT: Duration = Duration::from_secs(10);

/// The constant arguments of the one gcloud call.
const GCLOUD_ARGS: [&str; 4] = ["config", "configurations", "list", "--format=json"];

/// A runner for an external program: `(program, args, timeout)` gives its stdout, or a short non-secret reason.
pub type Runner<'a> = &'a dyn Fn(&Path, &[&str], Duration) -> Result<String, String>;

/// One gcloud configuration that has a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcpProject {
    /// The configuration name.
    pub configuration: String,
    /// The project id.
    pub project: String,
    /// The account of the configuration.
    pub account: Option<String>,
    /// The compute region, when set.
    pub region: Option<String>,
    /// Whether this is the active configuration.
    pub active: bool,
}

impl GcpProject {
    /// The region, else "global".
    pub fn location(&self) -> &str {
        self.region.as_deref().unwrap_or("global")
    }
}

/// What the Google routes found. Nothing in it is secret.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleFound {
    /// `agy` on PATH, or a `~/.gemini/antigravity*` directory.
    pub antigravity: bool,
    /// The omp reader found a Google grant. Always false from [`read`]; the caller sets it from the omp reader.
    pub omp_grant: bool,
    /// The gcloud executable.
    pub gcloud: Option<PathBuf>,
    /// `application_default_credentials.json` exists in the gcloud config directory. Presence only: never read.
    pub adc: bool,
    /// The gcloud configurations that have a project.
    pub projects: Vec<GcpProject>,
    /// The directory of a local external provider core, when it exists.
    pub local_core: Option<PathBuf>,
    /// Non-secret notes: gcloud failed, timed out, or printed something unreadable.
    pub notes: Vec<String>,
}

/// Parses the output of `gcloud config configurations list --format=json`. Configurations without a project are
/// skipped.
pub fn parse_configurations(json: &str) -> Result<Vec<GcpProject>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| "not valid JSON".to_string())?;
    let list = v.as_array().ok_or_else(|| "not a list".to_string())?;
    let text = |v: &serde_json::Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    Ok(list
        .iter()
        .filter_map(|c| {
            let props = c.get("properties")?;
            let project = text(props.pointer("/core/project")?)?;
            Some(GcpProject {
                configuration: text(c.get("name")?)?,
                project,
                account: props.pointer("/core/account").and_then(text),
                region: props.pointer("/compute/region").and_then(text),
                active: c.get("is_active").and_then(serde_json::Value::as_bool).unwrap_or(false),
            })
        })
        .collect())
}

/// Runs `program args` without a shell, waits at most `timeout`, kills it after that. stderr is discarded.
///
/// On Windows, std runs a `.cmd` or `.bat` through `cmd.exe` itself (the arguments here are constants, so there is
/// nothing to escape); a `.ps1` cannot be run and is refused.
pub fn run_program(program: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    if program.extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1")) {
        return Err("gcloud is only a PowerShell script here".into());
    }
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "could not be started".to_string())?;
    let mut out = child.stdout.take().ok_or_else(|| "no output".to_string())?;
    let (tx, rx) = mpsc::channel();
    // Detached on timeout: a grandchild may keep the pipe open after the kill.
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return Err("could not be waited for".into()),
        }
    };
    if !status.success() {
        return Err(match status.code() {
            Some(c) => format!("exited with code {c}"),
            None => "was stopped by a signal".into(),
        });
    }
    let buf = rx
        .recv_timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(500)),
        )
        .map_err(|_| "output not read".to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn antigravity_dirs(paths: &Paths) -> Vec<PathBuf> {
    let Some(dir) = paths.gemini_dir() else { return vec![] };
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("antigravity") && e.path().is_dir())
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Looks for the Google routes, running gcloud through `runner`.
pub fn read_with(paths: &Paths, runner: Runner<'_>) -> Result<Found, ImportError> {
    let mut source = Vec::new();
    let agy = paths.on_path("agy");
    let ag_dirs = antigravity_dirs(paths);
    let gcloud = paths.on_path("gcloud");
    let gcloud_dir = paths.gcloud_config_dir().filter(|d| d.is_dir());
    let core = paths
        .gemini_direct_dir()
        .map(|d| paths.join(&d, &["core"]))
        .filter(|d| d.is_dir());

    if agy.is_none() && ag_dirs.is_empty() && gcloud.is_none() && gcloud_dir.is_none() && core.is_none() {
        return Ok(Found::NotInstalled);
    }
    source.extend(agy.iter().cloned());
    source.extend(ag_dirs.iter().cloned());
    source.extend(gcloud.iter().cloned());
    source.extend(gcloud_dir.iter().cloned());
    source.extend(core.iter().cloned());

    let adc = gcloud_dir
        .as_ref()
        .is_some_and(|d| paths.join(d, &["application_default_credentials.json"]).is_file());

    let mut notes = Vec::new();
    let mut projects = Vec::new();
    if let Some(g) = &gcloud {
        match runner(g, &GCLOUD_ARGS, GCLOUD_TIMEOUT) {
            Ok(out) => match parse_configurations(&out) {
                Ok(p) => projects = p,
                Err(why) => notes.push(format!("gcloud configurations list: {why}")),
            },
            Err(why) => notes.push(format!("gcloud configurations list: {why}")),
        }
    }

    let found = GoogleFound {
        antigravity: agy.is_some() || !ag_dirs.is_empty(),
        omp_grant: false,
        gcloud,
        adc,
        projects,
        local_core: core,
        notes,
    };
    Ok(Found::Installed(Harness {
        id: HarnessId::Google,
        rows: vec![],
        offers: vec![Offer::Google(found)],
        source,
    }))
}

pub(crate) fn read(paths: &Paths) -> Result<Found, ImportError> {
    read_with(paths, &run_program)
}
