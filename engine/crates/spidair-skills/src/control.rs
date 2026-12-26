//! The active skills of a session: the per-skill switches (session and default), the state file that keeps the defaults,
//! and the listing the system prompt last carried.
//!
//! Effective state: the session switch, else the default switch, else on. The defaults live in `skills-state.json` in
//! the agent dir, written atomically; a missing or invalid file is the empty state (the reason is kept for the panel).
//! The session switches live in memory and end with the session.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

/// The state file's name in the agent dir.
pub const STATE_FILE: &str = "skills-state.json";

/// The switches of one session. Built once per run and shared by the prompt, the injection and the host.
#[derive(Debug)]
pub struct Control {
    path: PathBuf,
    defaults: Mutex<BTreeMap<String, bool>>,
    session: Mutex<BTreeMap<String, bool>>,
    listed: Mutex<BTreeSet<String>>,
    refresh: AtomicBool,
    state_notice: Option<String>,
}

impl Control {
    /// The switches with the defaults read from `agent_dir/skills-state.json`.
    #[must_use]
    pub fn open(agent_dir: &Path) -> Self {
        let path = agent_dir.join(STATE_FILE);
        let (defaults, state_notice) = match read_defaults(&path) {
            Ok(defaults) => (defaults, None),
            Err(why) => (
                BTreeMap::new(),
                Some(format!("{}: {why}; the defaults are all on", path.display())),
            ),
        };
        Self {
            path,
            defaults: Mutex::new(defaults),
            session: Mutex::new(BTreeMap::new()),
            listed: Mutex::new(BTreeSet::new()),
            refresh: AtomicBool::new(false),
            state_notice,
        }
    }

    /// Why the state file could not be read, when it could not (shown once in the panel).
    #[must_use]
    pub fn state_notice(&self) -> Option<&str> {
        self.state_notice.as_deref()
    }

    /// The state file's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the skill is on: the session switch, else the default, else on.
    #[must_use]
    pub fn effective(&self, name: &str) -> bool {
        self.session_switch(name)
            .or_else(|| self.default_switch(name))
            .unwrap_or(true)
    }

    /// The session switch of a skill, when one was set this session.
    #[must_use]
    pub fn session_switch(&self, name: &str) -> Option<bool> {
        lock(&self.session).get(name).copied()
    }

    /// The default switch of a skill, when the state file has one.
    #[must_use]
    pub fn default_switch(&self, name: &str) -> Option<bool> {
        lock(&self.defaults).get(name).copied()
    }

    /// Sets the session switch of a skill (this session only).
    pub fn set_session(&self, name: &str, on: bool) {
        lock(&self.session).insert(name.to_owned(), on);
    }

    /// Sets the default switch of a skill and writes the state file. The in-memory value changes only when the write
    /// succeeds. An invalid state file is not written over: its other defaults would be lost, so the write is refused
    /// until the file is fixed or removed.
    ///
    /// # Errors
    /// The state file cannot be written, or it is invalid (the reason is the error).
    pub fn set_default(&self, name: &str, on: bool) -> io::Result<()> {
        if let Some(why) = &self.state_notice {
            return Err(io::Error::other(format!("{why}; fix or remove the file first")));
        }
        let mut defaults = lock(&self.defaults);
        let mut next = defaults.clone();
        next.insert(name.to_owned(), on);
        write_defaults(&self.path, &next)?;
        *defaults = next;
        Ok(())
    }

    /// Records the skills the system prompt lists now (the effective ones at the last prompt build).
    pub fn set_listed<I: IntoIterator<Item = String>>(&self, names: I) {
        *lock(&self.listed) = names.into_iter().collect();
    }

    /// Whether the system prompt lists the skill now.
    #[must_use]
    pub fn listed(&self, name: &str) -> bool {
        lock(&self.listed).contains(name)
    }

    /// Asks for the base prompt to be rebuilt at the next prompt start (a compaction did run).
    pub fn request_refresh(&self) {
        self.refresh.store(true, Ordering::SeqCst);
    }

    /// Takes the refresh request: true once per request.
    pub fn take_refresh(&self) -> bool {
        self.refresh.swap(false, Ordering::SeqCst)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `default` object of the state file. A missing file is empty; an invalid one is an error with its reason.
fn read_defaults(path: &Path) -> Result<BTreeMap<String, bool>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.to_string()),
    };
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let object = value
        .get("default")
        .and_then(Value::as_object)
        .ok_or("no \"default\" object")?;
    object
        .iter()
        .map(|(name, on)| {
            on.as_bool()
                .map(|on| (name.clone(), on))
                .ok_or_else(|| format!("\"{name}\" is not true or false"))
        })
        .collect()
}

/// Writes the state file atomically: a temp file in the same folder, then a rename over it.
fn write_defaults(path: &Path, defaults: &BTreeMap<String, bool>) -> io::Result<()> {
    let object: Map<String, Value> = defaults.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let text = serde_json::to_string_pretty(&json!({ "schema": 1, "default": object }))
        .map_err(|e| io::Error::other(e.to_string()))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = crate::temp_path(path);
    fs::write(&tmp, format!("{text}\n"))?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_is_the_session_switch_then_the_default_then_on() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let control = Control::open(dir.path());
        assert!(control.effective("pdf"), "no switch: on");
        control.set_default("pdf", false).expect("write");
        assert!(!control.effective("pdf"), "the default is off");
        control.set_session("pdf", true);
        assert!(control.effective("pdf"), "the session switch wins over the default");
        assert_eq!(control.default_switch("pdf"), Some(false), "the default is kept");
        assert!(
            !Control::open(dir.path()).effective("pdf"),
            "a new session has no session switch"
        );
    }

    #[test]
    fn the_defaults_are_written_to_the_state_file_and_read_back() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let control = Control::open(dir.path());
        control.set_default("docx", false).expect("write");
        let text = fs::read_to_string(dir.path().join(STATE_FILE)).expect("file");
        assert!(text.contains("\"docx\": false"), "{text}");
        assert!(
            !dir.path().join("skills-state.json.tmp").exists(),
            "the temp file is renamed away"
        );
        assert_eq!(Control::open(dir.path()).default_switch("docx"), Some(false));
        assert!(Control::open(dir.path()).state_notice().is_none());
    }

    #[test]
    fn an_invalid_state_file_is_the_empty_state_with_a_notice() {
        let dir = tempfile::TempDir::new().expect("tmp");
        fs::write(dir.path().join(STATE_FILE), "{\"default\": {\"pdf\": \"no\"}}").expect("write");
        let control = Control::open(dir.path());
        assert!(control.effective("pdf"), "an invalid file gives no switch");
        let notice = control.state_notice().expect("a notice");
        assert!(
            notice.contains("skills-state.json") && notice.contains("\"pdf\""),
            "{notice}"
        );
    }

    #[test]
    fn a_default_is_not_written_over_an_invalid_state_file() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let text = "{\"default\": {\"pdf\": \"no\", \"docx\": false}}";
        fs::write(dir.path().join(STATE_FILE), text).expect("write");
        let control = Control::open(dir.path());
        assert!(control.set_default("tdd", false).is_err(), "the write is refused");
        assert_eq!(
            fs::read_to_string(dir.path().join(STATE_FILE)).expect("file"),
            text,
            "the file keeps what it has"
        );
        assert!(control.effective("tdd"), "the in-memory default did not change");
    }

    #[test]
    fn the_refresh_request_is_taken_once_and_the_listing_is_recorded() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let control = Control::open(dir.path());
        assert!(!control.take_refresh());
        control.request_refresh();
        assert!(control.take_refresh());
        assert!(!control.take_refresh(), "taken once");
        control.set_listed(["pdf".to_owned()]);
        assert!(control.listed("pdf") && !control.listed("docx"));
    }
}
