//! `spidair ext list|enable|disable|settings|doctor`: shows what `spidair-extmgr` resolves for the built-in and user
//! extensions, and edits the `nativeExtensions` key of the agent's `settings.json`. `ext port` is routed to `ext_port`,
//! `ext install` to `ext_install` and `ext build` to `ext_build`.
//!
//! Paths: the agent dir from `$SPIDAIR_AGENT_DIR` (see `AgentDir`), the user extensions from
//! `$SPIDAIR_EXTENSIONS_DIR`, else `~/.config/spidair/extensions`. Settings values are not secret, but file contents
//! are never printed: errors name the file only.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs, io};

use semver::Version;
use serde_json::{Map, Value};
use spidair::config::AgentDir;
use spidair_extmgr::{
    Entry, ExtConfig, ExtState, Finding, Level, Loaded, Manifest, Origin, Scanned, builtin_manifests, diagnose,
    discover_user, resolve, validate_settings,
};

use crate::args::ExtCommand;
use crate::{ext_build, ext_install, ext_port};

/// The spidair API version the engine provides (`spidair_ext::API_VERSION`).
const HOST_API: &str = spidair_ext::API_VERSION;

/// Runs one `spidair ext` subcommand and returns the process exit code. Errors go to stderr with exit 1.
/// `user_manifests` are the extension.toml texts compiled into this binary (see `run_cli_with`).
pub(crate) fn run(cmd: &ExtCommand, user_manifests: &[&'static str]) -> ExitCode {
    let result = match cmd {
        ExtCommand::Port(port) => return ext_port::run_cli(port),
        ExtCommand::Install { target, finish } => return ext_install::run_cli(target, *finish),
        ExtCommand::Build => return ext_build::run_cli(),
        ExtCommand::List => list(user_manifests),
        ExtCommand::Enable { id } => switch(id, true, user_manifests),
        ExtCommand::Disable { id } => switch(id, false, user_manifests),
        ExtCommand::Settings { id, key, value } => match (key, value) {
            (Some(key), Some(value)) => set_setting(id, key, value, user_manifests),
            _ => show_settings(id, user_manifests),
        },
        ExtCommand::Doctor => doctor(user_manifests),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("spidair ext: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Everything the subcommands read: the agent's settings file, the user extensions and the built-ins.
pub(crate) struct Setup {
    settings_path: PathBuf,
    builtin: Vec<Scanned>,
    /// The user extensions on disk, then the ones compiled in that have no directory.
    user: Vec<Scanned>,
    /// The ids of the user extensions compiled into this binary.
    compiled: Vec<String>,
}

impl Setup {
    /// Reads the agent dir, the user extensions dir and the compiled-in `user_manifests`. A compiled-in manifest
    /// whose id has a directory on disk is listed once, as the directory.
    pub(crate) fn load(user_manifests: &[&'static str]) -> Result<Self, String> {
        let agent = AgentDir::locate().map_err(|e| e.to_string())?;
        let user_dir = extensions_dir()?;
        let mut user = discover_user(&user_dir).map_err(|e| format!("cannot read {}: {e}", user_dir.display()))?;
        let mut compiled = Vec::new();
        for (n, text) in user_manifests.iter().enumerate() {
            let file = format!("compiled-in:{n}/extension.toml");
            let scanned = compiled_scanned(n, text, &file);
            compiled.push(scanned_id(&scanned).to_string());
            if !user.iter().any(|s| scanned_id(s) == scanned_id(&scanned)) {
                user.push(scanned);
            }
        }
        Ok(Self {
            settings_path: agent.path().join("settings.json"),
            builtin: builtin_manifests(),
            user,
            compiled,
        })
    }

    /// Every extension, built-in first then user, as `(origin, scanned)`.
    pub(crate) fn all(&self) -> impl Iterator<Item = (Origin, &Scanned)> {
        let builtin = self.builtin.iter().map(|s| (Origin::Builtin, s));
        builtin.chain(self.user.iter().map(|s| (Origin::User, s)))
    }

    /// The scanned extension with `id`, if any directory or built-in has it.
    pub(crate) fn find(&self, id: &str) -> Option<&Scanned> {
        self.all().map(|(_, s)| s).find(|s| scanned_id(s) == id)
    }

    /// Fails with the list of known ids unless `id` names an extension.
    fn known(&self, id: &str) -> Result<&Scanned, String> {
        self.find(id).ok_or_else(|| {
            let mut ids: Vec<&str> = self.all().map(|(_, s)| scanned_id(s)).collect();
            ids.sort_unstable();
            format!("unknown extension {id}; known: {}", ids.join(", "))
        })
    }

    /// The states of every extension under `config`. The built-ins and the compiled-in user extensions are compiled in.
    pub(crate) fn entries(&self, config: &ExtConfig) -> Vec<Entry> {
        let compiled: Vec<&str> = self
            .builtin
            .iter()
            .map(scanned_id)
            .chain(self.compiled.iter().map(String::as_str))
            .collect();
        resolve(&self.builtin, &self.user, config, &host_version(), &compiled)
    }

    /// The settings root object and the `nativeExtensions` config read from it.
    pub(crate) fn config(&self) -> Result<(Map<String, Value>, ExtConfig), String> {
        let root = read_root(&self.settings_path)?;
        let config = ExtConfig::from_settings_value(&Value::Object(root.clone()))
            .map_err(|e| format!("{}: nativeExtensions: {e}", self.settings_path.display()))?;
        Ok((root, config))
    }

    /// Writes `config` into the `nativeExtensions` key of `root`, keeping the other keys (atomic: temp file, then rename).
    pub(crate) fn save(&self, root: Map<String, Value>, config: &ExtConfig) -> Result<(), String> {
        let value = config.into_settings_value(Value::Object(root));
        write_atomic(&self.settings_path, &value)
    }
}

/// A compiled-in user extension as a scanned entry. A manifest that does not parse is kept as an error entry.
fn compiled_scanned(n: usize, text: &str, file: &str) -> Scanned {
    let loaded = Manifest::parse(text, file).map(|manifest| Loaded { manifest, schema: None });
    let dir = match &loaded {
        Ok(loaded) => loaded.manifest.id.clone(),
        Err(_) => format!("compiled-in-{n}"),
    };
    Scanned {
        dir,
        file: file.to_string(),
        loaded,
    }
}

pub(crate) fn host_version() -> Version {
    // HOST_API is a literal "x.y.z" (the spidair-ext constant); a bad value is a build defect.
    Version::parse(HOST_API).unwrap_or(Version::new(1, 0, 0))
}

/// The id of an extension: its manifest's id, else its directory name (for a manifest that did not parse).
pub(crate) fn scanned_id(s: &Scanned) -> &str {
    match &s.loaded {
        Ok(loaded) => &loaded.manifest.id,
        Err(_) => &s.dir,
    }
}

/// `$SPIDAIR_EXTENSIONS_DIR`, else `~/.config/spidair/extensions`.
pub(crate) fn extensions_dir() -> Result<PathBuf, String> {
    if let Some(dir) = env::var_os("SPIDAIR_EXTENSIONS_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(windows)]
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = env::var_os("HOME");
    let home = home
        .filter(|h| !h.is_empty())
        .ok_or("no home directory (HOME is not set)")?;
    Ok(PathBuf::from(home).join(".config").join("spidair").join("extensions"))
}

/// The root object of `settings.json`; a missing file is an empty object. A file that is not an object is an error.
pub(crate) fn read_root(path: &Path) -> Result<Map<String, Value>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!("{} is not a JSON object", path.display())),
        Err(e) => Err(format!("{} is not valid JSON: {e}", path.display())),
    }
}

/// Writes `value` to `path` through a temp file in the same directory, then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tmp = spidair_types::temp_beside(path);
    let mut text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    text.push('\n');
    let written = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })
}

fn list(user_manifests: &[&'static str]) -> Result<ExitCode, String> {
    let setup = Setup::load(user_manifests)?;
    let (_, config) = setup.config()?;
    let mut rows = vec![["ID", "VERSION", "STATE", "SOURCE", "DEFAULT-ON"].map(str::to_string)];
    for entry in setup.entries(&config) {
        let manifest = setup
            .find(&entry.id)
            .and_then(|s| s.loaded.as_ref().ok())
            .map(|loaded| &loaded.manifest);
        let version = manifest.map_or("-".to_string(), |m| m.version.to_string());
        let default_on = manifest.map_or("-", |m| if m.default_on { "yes" } else { "no" });
        let source = match entry.origin {
            Origin::Builtin => "builtin",
            Origin::User => "user",
        };
        rows.push([
            entry.id,
            version,
            entry.state.as_str().to_string(),
            source.to_string(),
            default_on.to_string(),
        ]);
    }
    print_table(&rows);
    Ok(ExitCode::SUCCESS)
}

/// Prints rows as columns aligned to the widest cell of each column.
fn print_table(rows: &[[String; 5]]) {
    let mut widths = [0usize; 5];
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    for row in rows {
        let line: Vec<String> = row.iter().zip(widths).map(|(cell, w)| format!("{cell:<w$}")).collect();
        println!("{}", line.join("  ").trim_end());
    }
}

/// Enables (`on`) or disables an extension in the config, writes it when that changes something, and prints the
/// state the extension has now.
fn switch(id: &str, on: bool, user_manifests: &[&'static str]) -> Result<ExitCode, String> {
    if crate::packs::KNOWN.contains(&id) {
        println!("{}", crate::packs::switch(id, on)?);
        return Ok(ExitCode::SUCCESS);
    }
    let setup = Setup::load(user_manifests)?;
    setup.known(id)?;
    let (root, mut config) = setup.config()?;
    let before = config.clone();
    if on {
        config.disabled.retain(|d| d != id);
    } else if !config.disabled.iter().any(|d| d == id) {
        config.disabled.push(id.to_string());
    }
    if config != before {
        setup.save(root, &config)?;
    }
    let state = setup
        .entries(&config)
        .into_iter()
        .find(|e| e.id == id)
        .map_or(ExtState::Discovered, |e| e.state);
    println!("{id}: {}", state.as_str());
    Ok(ExitCode::SUCCESS)
}

/// The settings object of an extension, validated against its schema. Invalid settings are printed, then reported.
fn show_settings(id: &str, user_manifests: &[&'static str]) -> Result<ExitCode, String> {
    let setup = Setup::load(user_manifests)?;
    let scanned = setup.known(id)?;
    let (_, config) = setup.config()?;
    let settings = config.settings.get(id).cloned().unwrap_or_default();
    let object = Value::Object(settings.clone());
    println!("{}", serde_json::to_string_pretty(&object).map_err(|e| e.to_string())?);
    check(scanned, &settings)?;
    Ok(ExitCode::SUCCESS)
}

/// Sets one top-level key of an extension's settings. The value is JSON when it parses, else a string. The whole
/// object is checked first; nothing is written when it fails.
fn set_setting(id: &str, key: &str, raw: &str, user_manifests: &[&'static str]) -> Result<ExitCode, String> {
    let setup = Setup::load(user_manifests)?;
    let scanned = setup.known(id)?;
    let (root, mut config) = setup.config()?;
    let value: Value = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()));
    let mut settings = config.settings.get(id).cloned().unwrap_or_default();
    settings.insert(key.to_string(), value);
    check(scanned, &settings)?;
    config.settings.insert(id.to_string(), settings.clone());
    setup.save(root, &config)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&Value::Object(settings)).map_err(|e| e.to_string())?
    );
    Ok(ExitCode::SUCCESS)
}

/// Checks `settings` against the extension's schema; the error lists every key path that fails.
fn check(scanned: &Scanned, settings: &Map<String, Value>) -> Result<(), String> {
    let schema = scanned.loaded.as_ref().ok().and_then(|l| l.schema.as_ref());
    validate_settings(schema, settings)
        .map_err(|errors| format!("{} settings rejected: {}", scanned_id(scanned), errors.join("; ")))
}

/// Prints every finding as `error|warning: <extension>: <message>`. Exit 1 when there is an error; `ok` when none.
///
/// The row before the last is the `glyphs` row (see [`glyphs_row`](crate::interactive::icon_mode::glyphs_row)); the last is the
/// `browser (gemini_answer)` row (see [`browser_row`]). A missing browser is a warning, not a failure.
fn doctor(user_manifests: &[&'static str]) -> Result<ExitCode, String> {
    let setup = Setup::load(user_manifests)?;
    let (_, config) = setup.config()?;
    let findings = diagnose(&setup.builtin, &setup.user, &config, &host_version());
    let failed = findings.iter().any(|f| f.level == Level::Error);
    if findings.is_empty() {
        println!("ok");
    }
    for finding in &findings {
        println!("{}", finding_line(finding));
    }
    let exe = env::current_exe().ok();
    println!(
        "{}",
        crate::interactive::icon_mode::glyphs_row(&crate::config::Env::process(), exe.as_deref())
    );
    println!("{}", browser_row()?);
    Ok(if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// The `browser (gemini_answer)` row: the browser the Gemini pool would drive (`SPIDAIR_BROWSER` or the config's
/// `browser`, else the lookup), or a warning that says how to set one.
#[cfg(feature = "gemini")]
fn browser_row() -> Result<String, String> {
    let agent = AgentDir::locate().map_err(|e| e.to_string())?;
    let cfg = crate::tools::search_config(agent.path(), |key| env::var(key).ok());
    Ok(
        match spidair_search::gemini::GeminiPool::browser_path(cfg.browser.as_deref()) {
            Some(path) => format!("ok: browser (gemini_answer): {}", path.display()),
            None => cfg.browser.as_deref().map_or_else(
                || "warning: browser (gemini_answer): not found: set SPIDAIR_BROWSER".to_owned(),
                |browser| format!("warning: browser (gemini_answer): {} is not there", browser.display()),
            ),
        },
    )
}

/// Without the `gemini` feature `gemini_answer` is not built, so there is no browser to look for.
#[cfg(not(feature = "gemini"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the gemini build's browser_row can fail; both builds share one signature"
)]
fn browser_row() -> Result<String, String> {
    Ok("ok: browser (gemini_answer): not built (the gemini feature is off)".to_owned())
}

fn finding_line(finding: &Finding) -> String {
    let level = match finding.level {
        Level::Error => "error",
        Level::Warning => "warning",
    };
    let extension = finding.extension.as_deref().unwrap_or("-");
    format!("{level}: {extension}: {}", finding.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One of the writers of `racing_writes`: 200 rounds, each after the barrier. Returns its failed writes.
    fn racing_writer(
        write: fn(&Path, &Value, &std::sync::Barrier) -> Result<(), String>,
        path: &Path,
        i: usize,
        barrier: &std::sync::Barrier,
        seam: &std::sync::Barrier,
    ) -> Vec<String> {
        (0..200)
            .filter_map(|round| {
                barrier.wait();
                write(path, &json!({"writer": i, "round": round}), seam).err()
            })
            .collect()
    }

    /// Four threads write one settings file, 200 rounds each, all four in step (a barrier per round). The writes share a `seam`
    /// barrier, which a write may wait on between its temp write and its rename. Returns the errors of the writes that failed.
    fn racing_writes(write: fn(&Path, &Value, &std::sync::Barrier) -> Result<(), String>) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let seam = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut writers = Vec::new();
        for i in 0..4 {
            let (path, barrier, seam) = (path.clone(), barrier.clone(), seam.clone());
            writers.push(std::thread::spawn(move || {
                racing_writer(write, &path, i, &barrier, &seam)
            }));
        }
        writers.into_iter().flat_map(|w| w.join().expect("writer")).collect()
    }

    /// `write_atomic` for `racing_writes`: the real code has no pause, so the seam is not waited on.
    fn write_atomic_without_seam(path: &Path, value: &Value, _seam: &std::sync::Barrier) -> Result<(), String> {
        write_atomic(path, value)
    }

    /// The settings write of several threads at once: every write succeeds.
    #[test]
    fn concurrent_settings_writes_all_succeed() {
        let errors = racing_writes(write_atomic_without_seam);
        assert!(errors.is_empty(), "settings writes failed: {errors:?}");
    }

    /// The fixed-per-process temp name (`.<name>.<pid>.tmp`, one name for every thread of the process) is found by the
    /// same race: a write fails when another thread renamed the temp file it was about to rename. The write pauses at the
    /// seam between its temp write and its rename, so all four write before any renames.
    // The naive shape fails by ENOENT on the second rename, a Unix behaviour; Windows renames differently, so the proof runs on Unix only (the real-code race test runs everywhere).
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "the race found the fixed temp name")]
    fn the_per_process_temp_name_of_settings_is_found_by_the_race() {
        fn per_process_write(path: &Path, value: &Value, seam: &std::sync::Barrier) -> Result<(), String> {
            let dir = path.parent().unwrap_or(Path::new("."));
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
            let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
            let written = fs::write(&tmp, text).map_err(|e| e.to_string());
            seam.wait();
            written?;
            fs::rename(&tmp, path).map_err(|e| e.to_string())
        }
        let errors = racing_writes(per_process_write);
        assert!(errors.is_empty(), "the race found the fixed temp name: {errors:?}");
    }
}
