//! What `sesync` publishes about the sessions it mirrors: `state.json` (its source index), `titles.json` (the titles it
//! has read) and `machines.json` (its peers). A [`Source`] answers with one [`Row`] per session; the `/resume` panel
//! never reads these files itself — the host does, and sends plain rows.
//!
//! `state.json` holds one entry per source file sesync has seen, keyed by the file's path (an `OpenCode` session id for
//! `OpenCode`, which keeps its sessions in a database). `fmt` is the tool (`spidair`, `pi`, `omp`, `claude`, `opencode`),
//! `conv` the id sesync knows the conversation by, `last_seen_change` the unix time it last changed and `title` what
//! sesync read from the file. `mirrors` lists the files sesync wrote to other tools, `shares` the conversations shared
//! with a team.
//!
//! sesync records the tool of a mirror, not the machine a session came from. A row therefore shows this machine when
//! its file is here, and a peer's name (from `machines.json`) when sesync only knows it through a team share. That is
//! the most the published state says, and the panel shows it as it is.
//!
//! Only the sessions spidair can open are listed: a file here of a tool [`crate::convert::TOOLS`] reads, or a share
//! from a peer. sesync keeps every source it ever saw, so its state also holds files deleted since, `OpenCode`
//! database sessions and `.db` files; those rows are left out (on 2026-12-03 they were 314 of 422 on the work PC).

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Bytes read from a session file for its folder and its first user message.
const HEAD_BYTES: u64 = 64 * 1024;

/// The UTF-8 byte order mark, as a character.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// One session sesync knows about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The id sesync knows the conversation by (`conv`).
    pub id: String,
    /// The tool that owns the session (`spidair`, `omp`, `claude`, `opencode`).
    pub tool: String,
    /// The machine the session belongs to: this one, or a peer's name for a shared session.
    pub machine: String,
    /// The session's title: sesync's, or the first user message read from the file.
    pub title: String,
    /// The folder the session ran in; empty when sesync's copy does not say.
    pub folder: String,
    /// Seconds since sesync last saw the session change.
    pub age_secs: u64,
    /// The session file, when this machine has one to import. `None` for `OpenCode` (a database) and for a copy
    /// sesync lists but no longer has.
    pub path: Option<PathBuf>,
}

/// Where the rows come from. The panel depends on the rows, not on this trait: the host asks a source and sends the
/// rows to the UI (see `overlay::resume`).
pub trait Source: Send {
    /// Every session the source knows about, newest first.
    fn rows(&self) -> Result<Vec<Row>, String>;
}

/// sesync's state directory and its published files.
#[derive(Debug, Clone)]
pub struct StateDir {
    /// `~/.local/share/sesync`: `state.json` and `titles.json`.
    pub dir: PathBuf,
    /// `~/.config/sesync`: `machines.json`.
    pub config: PathBuf,
    /// This machine's name (`hostname`), shown for the sessions kept here.
    pub local: String,
    /// Unix seconds "now", so ages are computed once and a test can pin the clock.
    pub now: u64,
}

/// `state.json`: the sources, and the conversations shared with a team.
#[derive(Debug, Deserialize)]
struct State {
    #[serde(default)]
    sources: BTreeMap<String, SourceEntry>,
    #[serde(default)]
    shares: BTreeMap<String, Vec<String>>,
}

/// One source file of `state.json`.
#[derive(Debug, Deserialize)]
struct SourceEntry {
    #[serde(default)]
    fmt: String,
    #[serde(default)]
    conv: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    last_seen_change: f64,
}

/// `titles.json` (version 1).
#[derive(Debug, Default, Deserialize)]
struct Titles {
    #[serde(default)]
    titles: BTreeMap<String, TitleEntry>,
}

/// One title of `titles.json`.
#[derive(Debug, Default, Deserialize)]
struct TitleEntry {
    #[serde(default)]
    title: String,
}

/// `machines.json`: the peers sesync mirrors to and from.
#[derive(Debug, Default, Deserialize)]
struct Machines {
    #[serde(default)]
    machines: Vec<Machine>,
}

/// One peer of `machines.json`.
#[derive(Debug, Default, Deserialize)]
struct Machine {
    #[serde(default)]
    name: String,
}

impl StateDir {
    /// This machine's name as sesync's peers see it: `COMPUTERNAME` on Windows, `HOSTNAME` elsewhere, then
    /// `/etc/hostname`.
    pub fn hostname() -> String {
        if let Some(name) = std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty()) {
            return name;
        }
        if let Some(name) = std::env::var("HOSTNAME").ok().filter(|n| !n.is_empty()) {
            return name;
        }
        #[cfg(unix)]
        if let Ok(name) = fs::read_to_string("/etc/hostname") {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_owned();
            }
        }
        "this machine".to_owned()
    }

    /// The state directory and the config directory, from the environment: `SPIDAIR_SESYNC_STATE` overrides both, so a
    /// test (or an operator with a hand-made tree) points at its own. Otherwise they are sesync's own (`SESYNC_DIR` and
    /// `SESYNC_CONFIG_DIR`, else under the home).
    pub fn detect(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>, now: u64) -> Option<Self> {
        if let Some(dir) = get("SPIDAIR_SESYNC_STATE").filter(|d| !d.is_empty()) {
            let dir = PathBuf::from(dir);
            if !dir.join("state.json").is_file() {
                return None;
            }
            return Some(Self {
                config: get("SPIDAIR_SESYNC_CONFIG").map_or_else(|| dir.clone(), PathBuf::from),
                dir,
                local: Self::hostname(),
                now,
            });
        }
        let data = data_dir(get, home)?;
        if !data.join("state.json").is_file() {
            return None;
        }
        Some(Self {
            config: config_dir(get, home).unwrap_or_else(|| data.clone()),
            dir: data,
            local: Self::hostname(),
            now,
        })
    }

    /// The peers in `machines.json`, without this machine.
    fn peers(&self) -> Vec<String> {
        let Ok(text) = read_text(&self.config.join("machines.json")) else {
            return Vec::new();
        };
        let Ok(machines) = serde_json::from_str::<Machines>(&text) else {
            return Vec::new();
        };
        machines
            .machines
            .into_iter()
            .map(|m| m.name)
            .filter(|n| !n.is_empty() && *n != self.local)
            .collect()
    }

    /// The shared conversations (`shares`), which sesync knows without holding the file.
    fn shared(state: &State) -> Vec<String> {
        state.shares.keys().cloned().collect()
    }
}

/// One entry of the state, in reading order, with the facts the row needs.
struct Entry {
    key: String,
    id: String,
    tool: String,
    title: String,
    seen: f64,
    shared: bool,
}

impl Source for StateDir {
    fn rows(&self) -> Result<Vec<Row>, String> {
        let text = read_text(&self.dir.join("state.json")).map_err(|e| format!("sesync state.json: {e}"))?;
        let state: State = serde_json::from_str(&text).map_err(|e| format!("sesync state.json: {e}"))?;
        let titles = read_titles(&self.dir);
        let shared = Self::shared(&state);
        let peers = self.peers();
        let mut entries: Vec<Entry> = state
            .sources
            .into_iter()
            .map(|(key, source)| {
                let id = id_of(&key, &source.conv);
                Entry {
                    shared: shared.contains(&id),
                    id,
                    tool: if source.fmt.is_empty() {
                        "sesync".to_owned()
                    } else {
                        source.fmt
                    },
                    title: source.title,
                    seen: source.last_seen_change,
                    key,
                }
            })
            .collect();
        entries.sort_by(|a, b| b.seen.total_cmp(&a.seen));
        Ok(entries
            .iter()
            .map(|e| self.row(e, &titles, &peers))
            .filter(|row| row.path.is_some() || row.machine != self.local)
            .collect())
    }
}

impl StateDir {
    /// One row: its file (when this machine has it), its folder and title read from it when sesync has neither, and the
    /// machine it belongs to.
    fn row(&self, entry: &Entry, titles: &BTreeMap<String, String>, peers: &[String]) -> Row {
        let file = Path::new(&entry.key);
        let here = crate::convert::TOOLS.contains(&entry.tool.as_str()) && file.is_file();
        let head = here.then(|| head_of(file)).flatten();
        let title = if entry.title.is_empty() {
            titles
                .get(&entry.key)
                .cloned()
                .or_else(|| head.as_deref().and_then(first_user_text))
                .unwrap_or_default()
        } else {
            entry.title.clone()
        };
        Row {
            id: entry.id.clone(),
            tool: entry.tool.clone(),
            machine: machine_of(here, entry.shared, peers, &self.local),
            title,
            folder: head.as_deref().and_then(header_cwd).unwrap_or_default(),
            age_secs: age(self.now, entry.seen),
            path: here.then(|| file.to_path_buf()),
        }
    }
}

/// The id of an entry: sesync's `conv`, else the file's stem, else the key.
fn id_of(key: &str, conv: &str) -> String {
    if !conv.is_empty() {
        return conv.to_owned();
    }
    Path::new(key)
        .file_stem()
        .and_then(|s| s.to_str())
        .map_or_else(|| key.to_owned(), str::to_owned)
}

/// The machine a row belongs to: this one when its file is here, a peer's name for a shared session sesync has no copy
/// of.
fn machine_of(here: bool, shared: bool, peers: &[String], local: &str) -> String {
    if here || !shared {
        return local.to_owned();
    }
    peers.first().cloned().unwrap_or_else(|| "peer".to_owned())
}

/// Unix seconds since `seen` (a float in the state file), never below zero.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "unix seconds of the state file fit u64; a negative value is handled above"
)]
fn age(now: u64, seen: f64) -> u64 {
    if seen <= 0.0 {
        return 0;
    }
    now.saturating_sub(seen as u64)
}

/// The titles sesync read, by source key. A broken or missing file has no titles (the rows read them themselves).
fn read_titles(dir: &Path) -> BTreeMap<String, String> {
    let Ok(text) = read_text(&dir.join("titles.json")) else {
        return BTreeMap::new();
    };
    let Ok(titles) = serde_json::from_str::<Titles>(&text) else {
        return BTreeMap::new();
    };
    titles
        .titles
        .into_iter()
        .filter(|(_, t)| !t.title.is_empty())
        .map(|(key, t)| (key, t.title))
        .collect()
}

/// A text file sesync or a session keeps, read as UTF-8 with a byte order mark (what Windows editors and PowerShell
/// write) dropped: a BOM is not JSON, so the file would not parse.
fn read_text(path: &Path) -> std::io::Result<String> {
    let mut text = fs::read_to_string(path)?;
    if text.starts_with(BYTE_ORDER_MARK) {
        text.drain(..BYTE_ORDER_MARK.len_utf8());
    }
    Ok(text)
}

/// The first [`HEAD_BYTES`] of a session file, lossily decoded, without a byte order mark.
fn head_of(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(
        String::from_utf8_lossy(&bytes)
            .trim_start_matches(BYTE_ORDER_MARK)
            .to_owned(),
    )
}

/// The `cwd` of the session header in `head`.
fn header_cwd(head: &str) -> Option<String> {
    for line in head.lines() {
        // Parsed, not matched byte for byte: `{"type": "session"}` (a space after the colon) is the same header.
        if !line.contains("session") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("session") {
            continue;
        }
        if let Some(cwd) = value
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .filter(|c| !c.is_empty())
        {
            return Some(cwd.to_owned());
        }
    }
    None
}

/// The text of the first user message in `head`: the first `text` block of the first line with a user role.
fn first_user_text(head: &str) -> Option<String> {
    for line in head.lines() {
        if !line.contains("\"role\":\"user\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(text) = user_text(&value) {
            return Some(spidair_types::without_voice_note(&text).to_owned());
        }
    }
    None
}

/// The text of one line's user message: `content` as a string, or its first text block.
fn user_text(value: &serde_json::Value) -> Option<String> {
    let content = value
        .get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| value.get("content"))?;
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    content
        .as_array()?
        .iter()
        .find_map(|block| block.get("text").and_then(serde_json::Value::as_str).map(str::to_owned))
}

// sesync keeps the same home-relative folders on every OS, Windows included. Its home is `HOME`, else `USERPROFILE`
// (see `home`), and the state and config directories are sesync's own (`SESYNC_DIR`, `SESYNC_CONFIG_DIR`).

/// sesync's state directory: `SESYNC_DIR`, else `~/.local/share/sesync`. sesync does not read `XDG_DATA_HOME`.
fn data_dir(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = get("SESYNC_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.map(|h| h.join(".local").join("share").join("sesync"))
}

/// sesync's config directory: `SESYNC_CONFIG_DIR`, else `~/.config/sesync`. sesync does not read `XDG_CONFIG_HOME`.
fn config_dir(get: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = get("SESYNC_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.map(|h| h.join(".config").join("sesync"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Pi-shaped session file: a header with `cwd`, then one user message.
    const PI: &str = concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"s-pi\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/home/me/proj\"}\n",
        "{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
        "\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"fix the parser please\"}],\"timestamp\":1}}\n"
    );

    /// The state directory of a machine with one file of each kind.
    struct Tree {
        data: tempfile::TempDir,
        pi: PathBuf,
        omp: PathBuf,
        gone: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let data = tempfile::tempdir().expect("tempdir");
            let sessions = data.path().join("sessions");
            fs::create_dir_all(&sessions).expect("sessions");
            let pi = sessions.join("2026-11-20T10-00-00-000Z_s-pi.jsonl");
            let omp = sessions.join("2026-11-20T09-00-00-000Z_s-omp.jsonl");
            fs::write(&pi, PI).expect("pi file");
            fs::write(&omp, PI).expect("omp file");
            let gone = sessions.join("2026-11-19T09-00-00-000Z_s-gone.jsonl");
            Self { data, pi, omp, gone }
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.data.path().join(name), text).expect("fixture file");
        }

        fn state_dir(&self) -> StateDir {
            StateDir {
                dir: self.data.path().to_path_buf(),
                config: self.data.path().to_path_buf(),
                local: "me".to_owned(),
                now: 1_800_000_000,
            }
        }

        /// `state.json`: two files here, an `OpenCode` session and a shared one with no copy left.
        fn state(&self) -> String {
            let entry = |fmt: &str, conv: &str, title: &str, seen: f64| serde_json::json!({"fmt": fmt, "conv": conv, "title": title, "last_seen_change": seen});
            let mut sources = serde_json::Map::new();
            sources.insert(self.pi.display().to_string(), entry("pi", "c-pi", "", 1_799_999_820.0));
            sources.insert(
                self.omp.display().to_string(),
                entry("omp", "c-omp", "From omp", 1_799_992_800.0),
            );
            sources.insert(
                "ses_abc".to_owned(),
                entry("opencode", "c-oc", "probe", 1_799_654_400.0),
            );
            sources.insert(
                self.gone.display().to_string(),
                entry("claude", "c-gone", "", 1_799_999_940.0),
            );
            serde_json::json!({"sources": sources, "shares": {"c-gone": ["TeamAlpha"]}}).to_string()
        }
    }

    #[test]
    fn rows_are_newest_first_with_the_tool_machine_folder_and_age() {
        let tree = Tree::new();
        tree.write("state.json", &tree.state());
        tree.write(
            "titles.json",
            &format!(
                "{{\"version\":1,\"titles\":{{{}:{{\"len\":10,\"ns\":\"1\",\"title\":\"Fix the parser\"}}}}}}",
                // JSON-escaped: a Windows path's backslashes made the file invalid JSON, and the title was not found.
                serde_json::to_string(&tree.pi.display().to_string()).expect("json")
            ),
        );
        tree.write(
            "machines.json",
            "{\"machines\":[{\"name\":\"me\"},{\"name\":\"PTJM\"}]}",
        );
        let rows = tree.state_dir().rows().expect("rows");
        assert_eq!(rows.len(), 3, "{rows:#?}");
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["c-gone", "c-pi", "c-omp"],
            "the OpenCode database row is left out"
        );

        let pi = &rows[1];
        assert_eq!(pi.tool, "pi");
        assert_eq!(pi.title, "Fix the parser");
        assert_eq!(pi.folder, "/home/me/proj");
        assert_eq!((pi.machine.as_str(), pi.age_secs), ("me", 180));
        assert_eq!(pi.path.as_deref(), Some(tree.pi.as_path()));

        let omp = &rows[2];
        assert_eq!(omp.title, "From omp");
        assert_eq!((omp.machine.as_str(), omp.age_secs), ("me", 7200));
    }

    #[test]
    fn only_sessions_spidair_can_open_are_listed() {
        let tree = Tree::new();
        let db = tree.data.path().join("conversation.db");
        fs::write(&db, "binary").expect("db file");
        let deleted = tree
            .data
            .path()
            .join("sessions")
            .join("2026-11-01T00-00-00-000Z_s-deleted.jsonl");
        let entry =
            |fmt: &str, conv: &str| serde_json::json!({"fmt": fmt, "conv": conv, "last_seen_change": 1_799_999_000.0});
        let state = serde_json::json!({"sources": {
            tree.pi.display().to_string(): entry("pi", "c-pi"),
            deleted.display().to_string(): entry("omp", "c-deleted"),
            db.display().to_string(): entry("antigravity", "c-db"),
            "ses_abc": entry("opencode", "c-oc"),
        }});
        tree.write("state.json", &state.to_string());
        let rows = tree.state_dir().rows().expect("rows");
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["c-pi"],
            "a deleted file, a .db file and an OpenCode session are not listed"
        );
    }

    #[test]
    fn a_shared_session_without_a_copy_shows_a_peer_and_cannot_be_imported() {
        let tree = Tree::new();
        tree.write("state.json", &tree.state());
        tree.write(
            "machines.json",
            "{\"machines\":[{\"name\":\"PTJM\"},{\"name\":\"me\"}]}",
        );
        let rows = tree.state_dir().rows().expect("rows");
        let gone = &rows[0];
        assert_eq!(gone.id, "c-gone");
        assert_eq!(gone.machine, "PTJM");
        assert_eq!(gone.path, None, "the file is not here");
        assert_eq!(gone.title, "", "nothing published its title");
    }

    #[test]
    fn a_title_nothing_published_comes_from_the_first_user_message() {
        let tree = Tree::new();
        tree.write("state.json", &tree.state());
        let rows = tree.state_dir().rows().expect("rows");
        let pi = rows.iter().find(|r| r.id == "c-pi").expect("the pi row");
        assert_eq!(pi.title, "fix the parser please");
    }

    #[test]
    fn a_byte_order_mark_on_sesyncs_files_and_a_session_header_is_ignored() {
        let tree = Tree::new();
        tree.write("state.json", &format!("\u{feff}{}", tree.state()));
        tree.write(
            "titles.json",
            &format!(
                "\u{feff}{{\"version\":1,\"titles\":{{{}:{{\"title\":\"Fix the parser\"}}}}}}",
                serde_json::to_string(&tree.pi.display().to_string()).expect("json")
            ),
        );
        fs::write(&tree.pi, format!("\u{feff}{PI}")).expect("pi file");
        let rows = tree.state_dir().rows().expect("rows");
        let pi = rows.iter().find(|r| r.id == "c-pi").expect("the pi row");
        assert_eq!(pi.title, "Fix the parser", "titles.json without its BOM is read");
        assert_eq!(pi.folder, "/home/me/proj", "the header line after a BOM is read");
    }

    #[test]
    fn a_broken_state_file_says_so_instead_of_panicking() {
        let tree = Tree::new();
        tree.write("state.json", "{not json");
        let error = tree.state_dir().rows().expect_err("a broken state");
        assert!(error.starts_with("sesync state.json: "), "{error}");
    }

    #[test]
    fn detect_needs_a_state_file() {
        let tree = Tree::new();
        let get = |k: &str| (k == "SPIDAIR_SESYNC_STATE").then(|| tree.data.path().display().to_string());
        assert!(StateDir::detect(&get, None, 0).is_none(), "no state.json yet");
        tree.write("state.json", &tree.state());
        let found = StateDir::detect(&get, None, 0).expect("detected");
        assert_eq!(found.dir, tree.data.path());
    }

    #[test]
    fn detect_finds_sesync_under_the_home_even_with_appdata_set() {
        let home = tempfile::tempdir().expect("home");
        let data = home.path().join(".local").join("share").join("sesync");
        fs::create_dir_all(&data).expect("data dir");
        fs::write(data.join("state.json"), "{}").expect("state");
        let elsewhere = home.path().join("AppData");
        let get = |k: &str| matches!(k, "LOCALAPPDATA" | "APPDATA").then(|| elsewhere.display().to_string());
        let found = StateDir::detect(&get, Some(home.path()), 0).expect("detected");
        assert_eq!(found.dir, data);
        assert_eq!(found.config, home.path().join(".config").join("sesync"));
    }

    /// Runs on the Windows CI job: a real profile folder with a non-ASCII name, as `USERPROFILE` gives it.
    #[cfg(windows)]
    #[test]
    fn a_windows_profile_with_a_non_ascii_name_finds_sesync_in_it() {
        let profile = tempfile::tempdir().expect("profile");
        let user = profile.path().join("João Ç");
        let data = user.join(".local").join("share").join("sesync");
        fs::create_dir_all(&data).expect("data dir");
        fs::write(data.join("state.json"), "{}").expect("state");
        let get = |k: &str| (k == "USERPROFILE").then(|| user.display().to_string());
        let found = StateDir::detect(&get, spidair_types::home::home_from(&get, true).as_deref(), 0).expect("detected");
        assert_eq!(found.dir, data);
    }

    #[test]
    fn detect_reads_sesyncs_own_directories_and_ignores_xdg() {
        let home = tempfile::tempdir().expect("home");
        let data = home.path().join(".local").join("share").join("sesync");
        fs::create_dir_all(&data).expect("data dir");
        fs::write(data.join("state.json"), "{}").expect("state");
        let xdg = home.path().join("xdg");
        fs::create_dir_all(xdg.join("sesync")).expect("xdg dir");
        fs::write(xdg.join("sesync").join("state.json"), "{}").expect("xdg state");
        let get = |k: &str| (k == "XDG_DATA_HOME").then(|| xdg.display().to_string());
        let found = StateDir::detect(&get, Some(home.path()), 0).expect("detected");
        assert_eq!(
            found.dir, data,
            "sesync does not read XDG_DATA_HOME, so neither does this"
        );
    }

    #[test]
    fn sesync_dir_and_config_dir_override_the_home_folders() {
        let tree = Tree::new();
        let config = tempfile::tempdir().expect("config");
        let get = |k: &str| match k {
            "SESYNC_DIR" => Some(tree.data.path().display().to_string()),
            "SESYNC_CONFIG_DIR" => Some(config.path().display().to_string()),
            _ => None,
        };
        tree.write("state.json", &tree.state());
        let home = tempfile::tempdir().expect("home");
        let found = StateDir::detect(&get, Some(home.path()), 0).expect("detected");
        assert_eq!(found.dir, tree.data.path());
        assert_eq!(found.config, config.path());
    }

    #[test]
    fn ages_never_go_negative_and_zero_stays_zero() {
        assert_eq!(age(100, 0.0), 0);
        assert_eq!(age(100, 250.0), 0);
        assert_eq!(age(1_000, 10.5), 990);
    }

    #[test]
    fn a_header_written_with_spaces_after_the_colons_names_its_folder() {
        // As Python's `json.dumps` writes it; a line that only says `session` and one that is not JSON are passed over.
        let head = concat!(
            "{\"note\": \"session\"}\n",
            "session, cut short\n",
            "{\"type\": \"session\", \"id\": \"s\", \"cwd\": \"/home/me/proj\"}\n",
        );
        assert_eq!(header_cwd(head).as_deref(), Some("/home/me/proj"));
        assert_eq!(
            header_cwd("{\"type\": \"message\", \"cwd\": \"/x\", \"about\": \"session\"}\n"),
            None
        );
    }
}
