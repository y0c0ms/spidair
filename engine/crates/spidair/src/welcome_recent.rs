//! The welcome's background reads: the newest earlier sessions of this folder (the Resume list), the extension and
//! context-file counts, the connected providers with the usage cache, and the use of each day. They run on a thread of their own and go to
//! the UI as [`UiRequest::SetRecent`]. The TUI reads none of these (it does not depend on `spidair-session`,
//! `spidair-extmgr` or `spidair-usage`); this is the caller's side, as Node's `readRecentSessions`, `welcomeInfo` and
//! `readWelcomeUsage` are for its welcome.
//!
//! Per session file, as Node reads it (`extensions/status-line/welcome-data.ts`): the first [`HEAD_BYTES`] for the
//! header title, the first user message, any `session_info` name, and `model_change` seen there; then, when
//! the file is longer, a backward scan of at most [`TAIL_BUDGET`] bytes for the newest name and model. Entry
//! bodies are never kept, and a line is decoded only when it is a candidate. Session contents are never printed or
//! logged.
//!
//! Sessions of other folders are left out: the folder is the session's header `cwd`, the same key the session
//! directory is derived from (`Config::sessions_dir`, Pi's `default_session_dir`).

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use spidair_config::Config;
use spidair_extmgr::{ExtConfig, ExtState, builtin_manifests, discover_user, resolve};
use spidair_session::{Session, SessionInfo};
use spidair_tui::app::UiRequest;
use spidair_tui::boot::welcome_data::{
    self, Access, Activity, DayUse, RESUME_SLOTS, Recent, UsageSlot, WelcomeInfo, WelcomeProvider, WelcomeSession,
    WelcomeUsage,
};
use spidair_tui::overlay::login_list::BASE;
use spidair_types::Model;
use spidair_types::ids::parse_iso_timestamp;
use spidair_types::settings_file;
use spidair_usage::activity::{self, Day, Roots};
use spidair_usage::{ProviderUsage, connected, load_auth, read_cache};
use tokio::sync::mpsc::UnboundedSender;

use crate::ext_cli::{extensions_dir, host_version, scanned_id};
use crate::prompt::load_context_files;

/// Bytes read from the head of a session file (Node's `HEAD_BYTES`).
pub const HEAD_BYTES: u64 = 64 * 1024;
/// Most bytes read backwards from the end of a session file (Node's `TAIL_BUDGET`, 8 MB).
pub const TAIL_BUDGET: u64 = 8 * 1024 * 1024;
/// Bytes per backward read.
const CHUNK: u64 = 256 * 1024;

/// The welcome header's facts: this binary's version (`spidair --version`) and the model id (Node's `ctx.model.id`).
/// The extension and context-file counts come from the background read ([`read_all`]).
pub(crate) fn welcome_info(model: &Model) -> WelcomeInfo {
    WelcomeInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        model: Some(model.id.clone()),
        extensions: 0,
        context_files: 0,
    }
}

/// What the background reads look at: this folder's sessions, and the agent dir (settings, auth, usage cache, context
/// files).
#[derive(Debug, Clone)]
pub struct Reads {
    /// The session directory of `cwd` (`Config::sessions_dir`).
    pub dir: PathBuf,
    /// The folder the session runs in: only sessions started here are listed.
    pub cwd: PathBuf,
    /// The session this run writes: left out of the list.
    pub current: Option<PathBuf>,
    /// The agent dir: `settings.json`, `auth.json`, `usage-cache.json` and the global `AGENTS.md`.
    pub agent_dir: PathBuf,
    /// `--no-context-files`: the project context files are not in the prompt.
    pub no_context_files: bool,
    /// The providers with credentials: id and how each is reached (see [`reached`]).
    pub providers: Vec<(String, Access)>,
    /// `--append-system-prompt` was given. Node counts that launcher file as a context file too.
    pub append_system_prompt: bool,
}

/// How long after the start the days are counted anew: the start itself has the disk and the processor by then.
const COUNT_AFTER: Duration = Duration::from_secs(2);

impl Reads {
    /// These reads with `current` as the session this run writes (it changes with a session switch).
    pub(crate) fn with_current(mut self, current: Option<PathBuf>) -> Self {
        self.current = current;
        self
    }
}

/// Reads everything of [`Reads`] on a thread of its own and sends it to `ui` as [`UiRequest::SetRecent`]. Nothing
/// waits for the reads: the UI draws its placeholder until the values arrive. Then the same thread counts what the
/// sessions gained since the last start and sends the days as [`UiRequest::SetActivity`].
pub fn spawn(reads: Reads, ui: UnboundedSender<UiRequest>) {
    thread::Builder::new()
        .name("spidair-welcome".into())
        .spawn(move || {
            let recent = read_all(&reads);
            if ui.send(UiRequest::SetRecent(Box::new(recent))).is_err() {
                return;
            }
            thread::sleep(COUNT_AFTER);
            let days = match activity::update(&activity_file(&reads.agent_dir), &roots(&reads)) {
                Ok(days) => days,
                Err(e) => {
                    spidair_types::log_line(&format!("the activity of the days was not counted: {e}"));
                    None
                }
            };
            if let Some(days) = days {
                ui.send(UiRequest::SetActivity(Box::new(filled(&days, false)))).ok();
            }
        })
        .ok();
}

fn activity_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join(activity::ACTIVITY_FILE)
}

/// The folders the days are counted from: those of all projects, or the one folder of a `sessionDir` setting, and the
/// subagents' runs.
fn roots(reads: &Reads) -> Roots {
    let all = reads.agent_dir.join("sessions");
    let runs = spidair_subagents::runner::runs_dir(&reads.agent_dir);
    if reads.dir.parent() == Some(all.as_path()) {
        Roots {
            sessions: all,
            own_depth: 2,
            runs,
        }
    } else {
        Roots {
            sessions: reads.dir.clone(),
            own_depth: 1,
            runs,
        }
    }
}

/// `days` with the days between them, up to today.
fn filled(days: &[Day], counting: bool) -> Activity {
    let today = activity::local_day(welcome_data::unix_ms_now()).unwrap_or(0);
    let first_day = days.first().map_or(today, |day| day.day.min(today));
    let mut all = Vec::new();
    if !days.is_empty() {
        let by_day: BTreeMap<i32, &Day> = days.iter().map(|day| (day.day, day)).collect();
        all.extend((first_day..=today).map(|day| by_day.get(&day).map_or_else(DayUse::default, |d| used(d))));
    }
    Activity {
        first_day,
        today,
        days: all,
        counting,
    }
}

#[expect(clippy::cast_precision_loss, reason = "a price for display")]
fn used(day: &Day) -> DayUse {
    DayUse {
        answers: day.answers,
        sessions: day.sessions,
        runs: day.runs,
        cost_usd: day.cost as f64 / 1e6,
    }
}

/// The providers of `config` with credentials, in the order of the login list, and how each is reached.
pub(crate) fn reached(config: &Config) -> Vec<(String, Access)> {
    let now_ms = i64::try_from(welcome_data::unix_ms_now()).unwrap_or(i64::MAX);
    let mut ids: Vec<&str> = BASE.iter().filter_map(|entry| entry.pi_provider).collect();
    ids.extend(config.models().iter().map(|model| model.provider.as_str()));
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(*id));
    ids.into_iter()
        .filter_map(|id| {
            let access = match config.access(id, now_ms)? {
                spidair_config::Access::Login => Access::SignedIn,
                spidair_config::Access::ExpiredLogin => Access::Expired,
                spidair_config::Access::Key => Access::Key,
                spidair_config::Access::Open => Access::Open,
            };
            Some((id.to_owned(), access))
        })
        .collect()
}

/// Everything the welcome shows from the disk and the environment, read now on the calling thread.
pub fn read_all(reads: &Reads) -> Recent {
    let mut recent = read_recent(&reads.dir, &reads.cwd, reads.current.as_deref());
    let ext_dir = extensions_dir().unwrap_or_default();
    recent.extensions = extension_count(&reads.agent_dir, &ext_dir);
    recent.context_files = context_count(
        &reads.cwd,
        &reads.agent_dir,
        reads.no_context_files,
        reads.append_system_prompt,
    );
    let env = spidair_types::utf8_env();
    recent.usage = usage(&reads.agent_dir, &env, &reads.providers);
    let days = activity::read_days(&activity_file(&reads.agent_dir));
    recent.activity = Some(filled(days.as_deref().unwrap_or_default(), days.is_none()));
    recent
}

/// The newest [`RESUME_SLOTS`] sessions of `dir` started in `cwd` that have a conversation or a name, newest first,
/// without `current`. The counts, the usage and the days are left empty here.
pub fn read_recent(dir: &Path, cwd: &Path, current: Option<&Path>) -> Recent {
    let current = current.map(canonical);
    let folder = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut found: Vec<WelcomeSession> = Vec::new();
    for info in Session::list(dir).unwrap_or_default() {
        if found.len() == RESUME_SLOTS {
            break;
        }
        if Path::new(&info.header.cwd) != folder {
            continue;
        }
        let path = canonical(&info.path);
        if current.as_deref() == Some(path.as_path()) {
            continue;
        }
        if let Ok(Some(session)) = summarize(&info) {
            found.push(session);
        }
    }
    Recent {
        sessions: found,
        activity: None,
        extensions: 0,
        context_files: 0,
        usage: WelcomeUsage::empty(),
    }
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The extensions enabled and valid under `agent_dir/settings.json`: the built-ins and the user extensions of
/// `ext_dir`, resolved as `spidair ext list` resolves them (active or validated; disabled and refused ones are not
/// counted). Node counts the extensions the launcher loads with `-e`.
pub fn extension_count(agent_dir: &Path, ext_dir: &Path) -> usize {
    let root = settings_file::read_object(&agent_dir.join("settings.json")).unwrap_or_default();
    let config = ExtConfig::from_settings_value(&Value::Object(root)).unwrap_or_default();
    let builtin = builtin_manifests();
    let user = discover_user(ext_dir).unwrap_or_default();
    let compiled: Vec<&str> = builtin.iter().map(scanned_id).collect();
    resolve(&builtin, &user, &config, &host_version(), &compiled)
        .iter()
        .filter(|e| matches!(e.state, ExtState::Active | ExtState::Validated))
        .count()
}

/// The context files of the prompt: the global one and those of `cwd` and its ancestors (Pi's rules, as the system
/// prompt loads them), none with `no_context_files`; plus the `--append-system-prompt` file when it was given.
pub fn context_count(cwd: &Path, agent_dir: &Path, no_context_files: bool, append_system_prompt: bool) -> usize {
    let files = if no_context_files {
        0
    } else {
        load_context_files(cwd, agent_dir).len()
    };
    files + usize::from(append_system_prompt)
}

/// The connected providers (`reached`, see [`reached`]) and, for those that have a quota, the windows as `/usage` last
/// cached them. No network. A provider that `/usage` knows by another id (`anthropic-api`) is one of its own.
pub fn usage(agent_dir: &Path, env: &BTreeMap<String, String>, reached: &[(String, Access)]) -> WelcomeUsage {
    let cache = read_cache(&agent_dir.join("usage-cache.json"));
    let with_quota = connected(&load_auth(&agent_dir.join("auth.json")), env);
    let mut fetched_at_ms: Option<u64> = None;
    let mut providers = Vec::new();
    for quota in &with_quota {
        let id = quota.id.as_str();
        let entry = cache.get(id);
        if let Some(e) = entry {
            fetched_at_ms = Some(fetched_at_ms.map_or(e.fetched_at, |t| t.max(e.fetched_at)));
        }
        providers.push(WelcomeProvider {
            label: quota.id.label().trim_start_matches("Google ").to_owned(),
            access: reached
                .iter()
                .find(|(of, _)| of == id)
                .map_or(Access::Key, |(_, access)| *access),
            slots: entry.map_or([None, None, None], |e| slots_of(&e.result)),
            note: entry.and_then(|e| note_of(&e.result)),
        });
    }
    let others = reached
        .iter()
        .filter(|(id, _)| with_quota.iter().all(|quota| quota.id.as_str() != id));
    providers.extend(others.map(|(id, access)| WelcomeProvider {
        label: label_of(id),
        access: *access,
        slots: [None, None, None],
        note: None,
    }));
    WelcomeUsage {
        fetched_at_ms,
        providers,
    }
}

/// The name of provider `id`: the login list's, without what it explains in brackets, else the id.
fn label_of(id: &str) -> String {
    let entry = BASE.iter().find(|entry| entry.pi_provider == Some(id));
    entry
        .map_or(id, |entry| entry.label.split(" (").next().unwrap_or(id))
        .to_owned()
}

/// The 5h, week and month windows of a provider (matched by label, the first one of each kind).
fn slots_of(result: &ProviderUsage) -> [Option<UsageSlot>; 3] {
    let pick = |wanted: fn(&str) -> bool| {
        result
            .windows
            .iter()
            .find(|w| wanted(&w.label.to_lowercase()))
            .map(|w| UsageSlot {
                pct: f64::from(w.utilization_pct),
                resets_at_ms: w.resets_at.as_deref().and_then(parse_iso_timestamp),
                limited: w.detail.as_deref().is_some_and(rate_limited),
            })
    };
    [
        pick(|l| l.starts_with("5h")),
        pick(|l| l.contains("7d") || l.contains("week")),
        pick(|l| l.contains("month") || l.contains("30d")),
    ]
}

/// Node's `/rate.?limit/i`: "rate limit", "ratelimit", "rate-limited" and the like.
fn rate_limited(detail: &str) -> bool {
    let d = detail.to_lowercase();
    d.match_indices("rate").any(|(i, _)| {
        let rest = &d[i + 4..];
        rest.starts_with("limit")
            || rest
                .char_indices()
                .nth(1)
                .is_some_and(|(j, _)| rest[j..].starts_with("limit"))
    })
}

/// What stands for a provider without one of the table's windows: its balance, else its window percentages. The
/// hints of `/usage` (`note`) are not repeated here.
fn note_of(result: &ProviderUsage) -> Option<String> {
    let note = result.balance.clone().unwrap_or_else(|| {
        let windows = result.windows.iter();
        windows
            .map(|w| format!("{} {}% used", w.label.replacen("Other", "other", 1), w.utilization_pct))
            .collect::<Vec<_>>()
            .join(", ")
    });
    (!note.is_empty()).then_some(note)
}

/// What the head and the tail of one session file say. Newer wins for the name and the model.
#[derive(Default)]
struct Facts {
    name: Option<String>,
    model: Option<String>,
    first_user: Option<String>,
}

impl Facts {
    /// Takes one head line: the last name and model win, the first user message is kept.
    fn head_line(&mut self, line: &[u8]) {
        let Some(value) = parse_object(line) else { return };
        if let Some(name) = session_name(&value) {
            self.name = Some(name);
        }
        if let Some(model) = model_id(&value) {
            self.model = Some(model);
        }
        if self.first_user.is_none() && is_user_message(&value) {
            self.first_user = message_text(&value).filter(|t| !t.is_empty());
        }
    }
}

/// The summary of one session file for the list; `Ok(None)` when it has neither a name nor a user message.
fn summarize(info: &SessionInfo) -> io::Result<Option<WelcomeSession>> {
    let mut file = File::open(&info.path)?;
    let size = file.metadata()?.len();
    let head_len = size.min(HEAD_BYTES);
    let mut head = vec![0; usize::try_from(head_len).unwrap_or(0)];
    file.read_exact(&mut head)?;
    let whole = head_len == size;
    // A cut last line of a partial head is left to the tail scan.
    let head_end = if whole {
        head.len()
    } else {
        head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
    };
    let mut facts = Facts::default();
    for line in head[..head_end].split(|&b| b == b'\n') {
        facts.head_line(line);
    }
    if !whole {
        let from = u64::try_from(head_end).unwrap_or(0);
        let (mut name, mut model) = (None, None);
        scan_back(&mut file, size, from, |line| {
            if name.is_none() && contains(line, b"\"session_info\"") {
                name = parse_object(line).and_then(|v| session_name(&v));
            }
            if model.is_none() && contains(line, b"\"model_change\"") {
                model = parse_object(line).and_then(|v| model_id(&v));
            }
            name.is_some() && model.is_some()
        })?;
        facts.name = name.or(facts.name);
        facts.model = model.or(facts.model);
    }
    let header_title = info
        .header
        .extra
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let name = facts.name.or(header_title);
    let Some(title) = name.clone().or(facts.first_user) else {
        return Ok(None);
    };
    Ok(Some(WelcomeSession {
        id: info.header.id.clone(),
        title,
        named: name.is_some(),
        model: facts.model,
        mtime_ms: millis(info),
    }))
}

/// Calls `visit` on the complete lines of `file[from..size]`, newest first, reading backwards in [`CHUNK`]s and at
/// most [`TAIL_BUDGET`] bytes, until `visit` returns true. Only lines that are not cut at either end are passed.
pub(crate) fn scan_back(file: &mut File, size: u64, from: u64, mut visit: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    let mut pos = size;
    let mut read = 0;
    // The bytes of the previous (later) chunk up to its first newline: the end of a line that starts earlier.
    let mut carry: Vec<u8> = Vec::new();
    while pos > from && read < TAIL_BUDGET {
        let len = (pos - from).min(CHUNK).min(TAIL_BUDGET - read);
        pos -= len;
        read += len;
        let mut all = vec![0; usize::try_from(len).unwrap_or(0)];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut all)?;
        all.extend_from_slice(&carry);
        let first_nl = if pos > from {
            let Some(i) = all.iter().position(|&b| b == b'\n') else {
                carry = all;
                continue;
            };
            Some(i)
        } else {
            None
        };
        let body = first_nl.map_or(0, |i| i + 1);
        for line in all[body..].rsplit(|&b| b == b'\n') {
            if visit(line) {
                return Ok(());
            }
        }
        carry = first_nl.map_or_else(Vec::new, |i| all[..=i].to_vec());
    }
    Ok(())
}

pub(crate) fn contains(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|w| w == needle)
}

fn parse_object(line: &[u8]) -> Option<Value> {
    let value: Value = serde_json::from_slice(line).ok()?;
    value.is_object().then_some(value)
}

fn entry_type(v: &Value) -> Option<&str> {
    v.get("type")?.as_str()
}

/// The trimmed name of a `session_info` entry, if it has a non-empty one.
fn session_name(v: &Value) -> Option<String> {
    if entry_type(v)? != "session_info" {
        return None;
    }
    let name = v.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The model id of a `model_change` entry.
fn model_id(v: &Value) -> Option<String> {
    if entry_type(v)? != "model_change" {
        return None;
    }
    v.get("modelId")?.as_str().map(str::to_owned)
}

fn is_user_message(v: &Value) -> bool {
    entry_type(v) == Some("message") && v.pointer("/message/role").and_then(Value::as_str) == Some("user")
}

/// The text of a user message: a string, or the text blocks joined by spaces; whitespace runs collapsed.
fn message_text(v: &Value) -> Option<String> {
    let content = v.pointer("/message/content")?;
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let shown = spidair_types::without_voice_note(&raw);
    Some(shown.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn millis(info: &SessionInfo) -> u64 {
    info.modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod reached_tests {
    use super::*;
    use spidair_config::{AgentDir, Env};

    #[test]
    fn the_connected_providers_are_listed_in_the_login_order_with_their_access() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            r#"{
                "anthropic": {"type":"oauth","access":"a","refresh":"r","expires":1},
                "google-antigravity": {"type":"oauth","access":"a","refresh":"","expires":1},
                "opencode-go": {"type":"api_key","key":"sk-test"}
            }"#,
        )
        .unwrap();
        let config = Config::load(
            AgentDir::new(dir.path()),
            Env::fixed([("SPIDAIR_MODELS_DEV_URL", "off")]),
        )
        .unwrap();
        let got = reached(&config);
        assert_eq!(
            got,
            [
                ("anthropic".to_owned(), Access::SignedIn),
                ("opencode-go".to_owned(), Access::Key),
                ("google-antigravity".to_owned(), Access::Expired),
                ("opencode".to_owned(), Access::Key),
            ]
        );
    }
}

#[cfg(test)]
mod note_tests {
    use super::*;
    use spidair_usage::{Status, UsageWindow};

    fn result(windows: Vec<UsageWindow>, balance: Option<&str>) -> ProviderUsage {
        ProviderUsage {
            id: "google-antigravity".to_owned(),
            label: "Google Antigravity".to_owned(),
            status: Status::Ok,
            windows,
            balance: balance.map(str::to_owned),
            note: None,
            error: None,
            cached_at_ms: None,
        }
    }

    fn window(label: &str, pct: u8) -> UsageWindow {
        UsageWindow {
            label: label.to_owned(),
            utilization_pct: pct,
            resets_at: None,
            detail: None,
        }
    }

    #[test]
    fn a_provider_with_neither_windows_nor_balance_has_no_note() {
        assert_eq!(note_of(&result(Vec::new(), None)), None);
    }

    #[test]
    fn a_provider_with_windows_says_each_share_used_with_other_in_lower_case() {
        let windows = vec![window("Gemini", 0), window("Other models", 0)];
        assert_eq!(
            note_of(&result(windows, None)),
            Some("Gemini 0% used, other models 0% used".to_owned())
        );
    }

    #[test]
    fn a_balance_is_the_note() {
        assert_eq!(
            note_of(&result(Vec::new(), Some("Extra usage: $1.20 / $10.00"))),
            Some("Extra usage: $1.20 / $10.00".to_owned())
        );
    }
}
