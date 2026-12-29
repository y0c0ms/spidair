//! Shared by the swarm tests: a temp home with models and agents, a git repo as the working directory, the `spidair`
//! binary run as the top-level process, and readers for what a swarm leaves behind (run output files, the run tree in
//! the JSON event stream, leftover processes).

pub(crate) mod external_provider;
pub(crate) mod mock;
pub(crate) mod pi;
pub(crate) mod resume;
pub(crate) mod session;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use mock::{Mock, Reply};
use spidair_subagents::RunNode;

/// Cuts a spawned `spidair` off from the environment the test process may have inherited. The tests run inside a spidair
/// session on a developer's machine (a worker runs them from its own bash tool), so the process carries `SPIDAIR_*`
/// (a subagent's depth, run and budget, the approval mode, the profile) and `PI_*` (Pi's cache retention) that CI never
/// has. Every test spawn goes through this: `HERDR_*` (the pane the test may run in), `SPIDAIR_*` and `PI_*` of the test
/// process are removed (but not the glyph pin, see [`inherited_among`]), and `XDG_STATE_HOME` and `XDG_RUNTIME_DIR` point
/// into `scratch`. A test that needs one of them sets it after the call (the fake-herdr tests, a profile, a depth).
pub(crate) trait IsolateState {
    fn isolate_state(&mut self, scratch: &Path) -> &mut Self;
}

/// The state dir and runtime dir under `scratch`, created so a child can write into them.
fn scratch_state_dirs(scratch: &Path) -> (PathBuf, PathBuf) {
    let state = scratch.join("state");
    let runtime = scratch.join("runtime");
    let _ = std::fs::create_dir_all(&state);
    let _ = std::fs::create_dir_all(&runtime);
    (state, runtime)
}

/// The variables of the test process that a spawned child must not inherit: `HERDR_*` (inside herdr, a `spidair` that sees
/// them writes the pane file of that pane under the real state dir: the operator's live pane file was replaced that way),
/// `SPIDAIR_*` and `PI_*` (see [`IsolateState`]).
fn inherited_var_names() -> Vec<std::ffi::OsString> {
    inherited_among(std::env::vars_os().map(|(key, _)| key))
}

/// The keys among `keys` that [`inherited_var_names`] takes (a prefix match: `SPIDAIR_` but not `SPIDAIRX`). The one
/// `SPIDAIR_*` kept is `SPIDAIR_GLYPHS`: `.config/nextest.toml` pins it for every test (`pin-glyphs`), so a child keeps the
/// glyph set the logo tests expect, not the one its terminal would pick.
fn inherited_among(keys: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    keys.filter(|key| {
        let key = key.to_string_lossy();
        key != "SPIDAIR_GLYPHS" && (key.starts_with("HERDR_") || key.starts_with("SPIDAIR_") || key.starts_with("PI_"))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::process::Command;

    use super::{IsolateState, MODELS_DEV, cut, inherited_among, portable_own};

    fn set<'a>(command: &'a Command, name: &str) -> Option<&'a std::ffi::OsStr> {
        command
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
    }

    #[test]
    fn a_child_asks_no_real_models_dev_and_keeps_the_address_the_test_set() {
        let scratch = tempfile::tempdir().unwrap();
        let mut plain = Command::new("true");
        plain.isolate_state(scratch.path());
        assert_eq!(set(&plain, MODELS_DEV), Some("off".as_ref()));
        let mut own = Command::new("true");
        own.env(MODELS_DEV, "http://127.0.0.1:1").isolate_state(scratch.path());
        assert_eq!(set(&own, MODELS_DEV), Some("http://127.0.0.1:1".as_ref()));
    }

    #[test]
    fn a_variable_the_test_set_itself_is_not_cut_off() {
        let inherited = ["SPIDAIR_AGENT_DIR", "PI_X"].map(OsString::from).to_vec();
        assert_eq!(
            cut(inherited, |key| key == "SPIDAIR_AGENT_DIR"),
            [OsString::from("PI_X")]
        );
    }

    /// A portable-pty builder starts with the process's environment: a value the test set is known by the builder's
    /// own extra variables, even when it equals the process's value.
    #[test]
    fn a_portable_pty_variable_the_test_set_itself_is_not_cut_off() {
        let mut builder = portable_pty::CommandBuilder::new("true");
        let inherited = ["SPIDAIR_AGENT_DIR"].map(OsString::from).to_vec();
        builder.env("SPIDAIR_AGENT_DIR", "same-as-inherited");
        let own = |key: &std::ffi::OsStr| portable_own(&builder, key);
        assert_eq!(cut(inherited, own), Vec::<OsString>::new());
    }

    #[test]
    fn a_child_is_cut_off_from_the_engine_and_herdr_variables_of_the_test_process() {
        let keys = [
            "PATH",
            "HOME",
            "SPIDAIR_SUBAGENT_DEPTH",
            "PI_CACHE_RETENTION",
            "HERDR_PANE_ID",
            "SPIDAIRX",
            "SPIDAIR_GLYPHS",
        ];
        let cut = inherited_among(keys.map(OsString::from).into_iter());
        assert_eq!(
            cut,
            ["SPIDAIR_SUBAGENT_DEPTH", "PI_CACHE_RETENTION", "HERDR_PANE_ID"].map(OsString::from)
        );
    }
}

/// Where the engine asks for the model list. Unset it is the real models.dev, so a child of a test gets `off`.
const MODELS_DEV: &str = "SPIDAIR_MODELS_DEV_URL";

/// The inherited variables a child does not get: all of [`inherited_var_names`], but not one the test set on the command
/// itself (`own`), which a removal would take away again.
fn cut(inherited: Vec<std::ffi::OsString>, own: impl Fn(&std::ffi::OsStr) -> bool) -> Vec<std::ffi::OsString> {
    inherited.into_iter().filter(|key| !own(key)).collect()
}

impl IsolateState for Command {
    fn isolate_state(&mut self, scratch: &Path) -> &mut Self {
        let own = |command: &Self, key: &std::ffi::OsStr| command.get_envs().any(|(k, v)| k == key && v.is_some());
        for key in cut(inherited_var_names(), |key| own(self, key)) {
            self.env_remove(key);
        }
        if !own(self, MODELS_DEV.as_ref()) {
            self.env(MODELS_DEV, "off");
        }
        let (state, runtime) = scratch_state_dirs(scratch);
        self.env("XDG_STATE_HOME", state).env("XDG_RUNTIME_DIR", runtime)
    }
}

impl IsolateState for tokio::process::Command {
    fn isolate_state(&mut self, scratch: &Path) -> &mut Self {
        self.as_std_mut().isolate_state(scratch);
        self
    }
}

/// Whether `key` is one the test set on a portable-pty builder itself (not one of the process environment it started
/// with). The builder keeps the caller's variables apart from the base environment; a value that equals the process's
/// spelling is still the test's own.
fn portable_own(command: &portable_pty::CommandBuilder, key: &std::ffi::OsStr) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };
    command.iter_extra_env_as_str().any(|(name, _)| name == key)
}

impl IsolateState for portable_pty::CommandBuilder {
    fn isolate_state(&mut self, scratch: &Path) -> &mut Self {
        for key in cut(inherited_var_names(), |key| portable_own(self, key)) {
            self.env_remove(key);
        }
        if !portable_own(self, MODELS_DEV.as_ref()) {
            self.env(MODELS_DEV, "off");
        }
        let (state, runtime) = scratch_state_dirs(scratch);
        self.env("XDG_STATE_HOME", state);
        self.env("XDG_RUNTIME_DIR", runtime);
        self
    }
}

/// How long one `spidair` process may run before the test kills it and fails.
pub(crate) const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// The model the fixture agents (`spidair-lead`, `-manager`, `-worker`) pin in their front matter.
const AGENT_MODEL: &str = "claude-haiku-5-5";

/// The real agent definitions the engine ships with (the fixtures of the spidair-subagents crate).
const AGENT_FIXTURES: [&str; 3] = ["spidair-lead.md", "spidair-manager.md", "spidair-worker.md"];

/// The test environment of one swarm: `root` holds `home` (the agent dir is `home/.config/spidair/agent`), `config`
/// (the `SPIDAIR_CONFIG` file with the `subagents` namespace) and `work` (the git repo the top-level process runs in).
/// Removed on drop.
pub(crate) struct Env {
    pub(crate) root: tempfile::TempDir,
    pub(crate) home: PathBuf,
    pub(crate) agent_dir: PathBuf,
    pub(crate) config: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) mock: Mock,
}

/// What a `spidair` process printed and how it ended.
pub(crate) struct Finished {
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Env {
    /// Starts the mock with `route` and writes the environment: models.json pointing at the mock, settings.json, the
    /// config file (`{"subagents": subagents}`, read through `SPIDAIR_CONFIG`), and the engine's agent files in the
    /// agent dir's `agents` folder.
    #[expect(clippy::unwrap_used, reason = "test setup: a failure should fail the test loudly")]
    pub(crate) async fn new(route: impl Fn(&Value) -> Reply + Send + Sync + 'static, subagents: &Value) -> Self {
        let root = tempfile::Builder::new().prefix("swarm-e2e").tempdir().unwrap();
        let home = root.path().join("home");
        let agent_dir = home.join(".config/spidair/agent");
        std::fs::create_dir_all(agent_dir.join("agents")).unwrap();
        let mock = Mock::start(route).await;
        // The session's model and the one the fixture agents pin are marked `[sub]`: only a marked model may run a
        // subagent, and these tests spawn them.
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {MODEL: {"subagent": true}, AGENT_MODEL: {"subagent": true}}}}});
        std::fs::write(agent_dir.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent_dir.join("settings.json"), settings.to_string()).unwrap();
        let config = root.path().join("spidair.config.json");
        std::fs::write(&config, json!({"subagents": subagents}).to_string()).unwrap();
        let fixtures =
            Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
                .join("../spidair-subagents/tests/fixtures/agents");
        for file in AGENT_FIXTURES {
            std::fs::copy(fixtures.join(file), agent_dir.join("agents").join(file)).unwrap();
        }
        let repo = root.path().join("work/repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("README.md"), "swarm test repo\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=swarm-test",
                "-c",
                "user.email=swarm-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "init",
            ],
        );
        Self {
            root,
            home,
            agent_dir,
            config,
            repo,
            mock,
        }
    }

    /// Writes (or overwrites) the agent file `name` in the agent dir with `tools` and a one-line prompt.
    #[expect(clippy::unwrap_used, reason = "test setup: a failure should fail the test loudly")]
    pub(crate) fn write_agent(&self, name: &str, tools: &str) {
        let md = format!(
            "---\nname: {name}\ndescription: test agent {name}\ntools: {tools}\n---\nYou are {name}. Do the task you are given.\n"
        );
        std::fs::write(self.agent_dir.join("agents").join(format!("{name}.md")), md).unwrap();
    }

    /// The command of a `spidair` run with `args` and `vars` in the test home (not spawned).
    fn command(&self, args: &[&str], vars: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(
            &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
        );
        cmd.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .isolate_state(&self.home)
            .env("SPIDAIR_AGENT_DIR", &self.agent_dir)
            .env("SPIDAIR_CONFIG", &self.config)
            .env_remove("SPIDAIR_PROFILE")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        for (k, v) in vars {
            cmd.env(k, v);
        }
        cmd
    }

    /// Runs the `spidair` binary in the repo with `args` and the test home, and waits for it (at most [`TIMEOUT`]).
    /// The Anthropic key variables are removed so only the mock is reachable.
    pub(crate) fn spidair(&self, args: &[&str]) -> Finished {
        self.spidair_with(args, &[])
    }

    /// [`Env::spidair`] with extra environment variables (`SPIDAIR_PROFILE` for a test that names its profile). The
    /// profile variable is removed first, so a run never inherits the profile of the test runner's shell.
    #[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
    pub(crate) fn spidair_with(&self, args: &[&str], vars: &[(&str, &str)]) -> Finished {
        let mut cmd = self.command(args, vars);
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let out_reader = thread::spawn(move || read_all(&mut out));
        let err_reader = thread::spawn(move || read_all(&mut err));
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("spidair {args:?} did not finish within {TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(20));
        };
        Finished {
            success: status.success(),
            stdout: out_reader.join().unwrap(),
            stderr: err_reader.join().unwrap(),
        }
    }

    /// Runs the `spidair` binary in rpc mode with `args` and `vars`: sends `prompt` as one prompt on stdin, waits for the
    /// run to settle (`agent_settled` on stdout), closes stdin and waits for the exit (at most [`TIMEOUT`]). `stdout` is
    /// every protocol line the process wrote.
    #[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
    pub(crate) fn spidair_rpc(&self, args: &[&str], vars: &[(&str, &str)], prompt: &str) -> Finished {
        let mut cmd = self.command(args, vars);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{}", json!({"type": "prompt", "message": prompt})).unwrap();
        stdin.flush().unwrap();
        let out = child.stdout.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let settled = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&settled);
        let out_reader = thread::spawn(move || collect_protocol_lines(out, &seen));
        let err_reader = thread::spawn(move || read_all(&mut err));
        let deadline = Instant::now() + TIMEOUT;
        while !settled.load(Ordering::SeqCst) {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("spidair {args:?} did not settle within {TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(20));
        }
        drop(stdin);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("spidair {args:?} did not exit within {TIMEOUT:?}");
            }
            thread::sleep(Duration::from_millis(20));
        };
        Finished {
            success: status.success(),
            stdout: out_reader.join().unwrap(),
            stderr: err_reader.join().unwrap(),
        }
    }

    /// Processes still carrying this test's home in their environment (its children, if they were not reaped or
    /// stopped). Waits up to three seconds for them to go away. Linux only; other systems return nothing.
    pub(crate) fn leftover_processes(&self) -> Vec<u32> {
        let marker = self.root.path().as_os_str().as_encoded_bytes().to_vec();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let left = processes_with_env(&marker);
            if left.is_empty() || Instant::now() > deadline {
                return left;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The text of every line `out` writes (read to its end), each followed by a newline. `seen` is set when a line is the
/// `agent_settled` event of an rpc run.
fn collect_protocol_lines(out: impl Read, seen: &AtomicBool) -> String {
    let mut lines = String::new();
    // A settle with a job still open (a `subagent` call returns at once) is not the end: its result starts another run.
    let mut open_jobs = 0_u32;
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        match serde_json::from_str::<Value>(&line)
            .ok()
            .as_ref()
            .and_then(|v| v["type"].as_str())
        {
            Some("job_started") => open_jobs += 1,
            Some("job_finished") => open_jobs = open_jobs.saturating_sub(1),
            Some("agent_settled") if open_jobs == 0 => seen.store(true, Ordering::SeqCst),
            _ => {}
        }
        lines.push_str(&line);
        lines.push('\n');
    }
    lines
}

fn read_all(r: &mut impl Read) -> String {
    let mut s = String::new();
    let _ = r.read_to_string(&mut s);
    s
}

/// Sets a browser for `gemini_answer` in `agent_dir`. A gemini build offers that tool only when the browser it drives is there, so a
/// test declares one and does not depend on Chrome being on the machine (a box without it, node00win, failed the web bundle
/// test on 2026-12-08).
#[expect(clippy::unwrap_used, reason = "test setup: a failure should fail the test loudly")]
pub(crate) fn declare_browser(agent_dir: &Path) {
    let browser = agent_dir.join("chromium-for-tests");
    std::fs::write(&browser, "").unwrap();
    std::fs::write(
        agent_dir.join("spidair-local.json"),
        json!({"browser": browser}).to_string(),
    )
    .unwrap();
}

/// The canonical absolute form of `path`, as Node reads a script path. On Windows `canonicalize` returns a verbatim
/// path (`\\?\D:\...`), which node resolves as a drive named `D:`: the fake provider and the adapter never started
/// (CI run 48673459816). The verbatim prefix is removed; a UNC share keeps its `\\server\share` form.
#[expect(
    clippy::unwrap_used,
    reason = "test helper: a missing file should fail the test loudly"
)]
pub(crate) fn plain_canonical(path: &Path) -> PathBuf {
    let canonical = path.canonicalize().unwrap();
    let Some(text) = canonical.to_str() else {
        return canonical;
    };
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else {
        PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
    }
}

/// Runs `git` in `dir`; its trimmed stdout. Panics on failure.
#[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    // A hook's GIT_DIR must not send these commands to the live repo.
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(target_os = "linux")]
fn processes_with_env(marker: &[u8]) -> Vec<u32> {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()))
        .filter(|pid| *pid != me)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|env| env.windows(marker.len()).any(|w| w == marker))
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn processes_with_env(_marker: &[u8]) -> Vec<u32> {
    vec![]
}

/// One run's output file (`runs/<id>/output.md`): its id, the status of each segment in order, and the whole text.
#[derive(Debug, Clone)]
pub(crate) struct RunOutput {
    pub(crate) id: String,
    pub(crate) statuses: Vec<String>,
    pub(crate) text: String,
}

/// Every `output.md` under `dir`, one per run. A section starts with `## <status> <time>`.
#[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
pub(crate) fn run_outputs(dir: &Path) -> Vec<RunOutput> {
    let mut files = vec![];
    collect_named(dir, "output.md", &mut files);
    files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap();
            let statuses = text
                .lines()
                .filter_map(|l| l.strip_prefix("## "))
                .filter_map(|l| l.split_whitespace().next())
                .map(str::to_owned)
                .collect();
            let id = path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            RunOutput { id, statuses, text }
        })
        .collect()
}

fn collect_named(dir: &Path, name: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_named(&path, name, found);
        } else if path.file_name().is_some_and(|n| n == name) {
            found.push(path);
        }
    }
}

/// The run nodes of the run tree of a `--mode json` stream: from the `details.runs` of the last `subagent` tool result
/// the top-level process printed, children included (each node is the JSON `RunNode`).
fn tree_nodes(json_stream: &str) -> BTreeMap<String, Value> {
    let mut nodes = BTreeMap::new();
    collect_nodes(&last_tree(json_stream), &mut nodes);
    nodes
}

/// The run tree of the last subagent result in a `--mode json` stream: a spawn's receipt has none, its job's result
/// carries it (`job_finished`), and an action (stop, budget) carries it in its tool result.
fn last_tree(json_stream: &str) -> Value {
    let mut last = Value::Null;
    for line in json_stream.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let call_ended = event["type"] == "tool_execution_end" && event["toolName"] == "subagent";
        if (call_ended || event["type"] == "job_finished") && !event["result"]["details"]["runs"].is_null() {
            last = event["result"]["details"]["runs"].clone();
        }
    }
    last
}

fn collect_nodes(runs: &Value, nodes: &mut BTreeMap<String, Value>) {
    for run in runs.as_array().map_or(&[][..], Vec::as_slice) {
        if let Some(id) = run["id"].as_str() {
            nodes.insert(id.to_owned(), run.clone());
        }
        collect_nodes(&run["children"], nodes);
    }
}

/// The depth of every run in the run tree of a `--mode json` stream (see [`tree_nodes`]).
pub(crate) fn depths(json_stream: &str) -> BTreeMap<String, u64> {
    tree_nodes(json_stream)
        .into_iter()
        .filter_map(|(id, run)| Some((id, run["depth"].as_u64()?)))
        .collect()
}

/// The status of every run in the run tree of a `--mode json` stream (see [`tree_nodes`]).
pub(crate) fn statuses(json_stream: &str) -> BTreeMap<String, String> {
    tree_nodes(json_stream)
        .into_iter()
        .filter_map(|(id, run)| Some((id, run["status"].as_str()?.to_owned())))
        .collect()
}

/// The run tree of a `--mode json` stream as `RunNode`s: the `details.runs` of the last `subagent` tool result.
#[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
pub(crate) fn run_tree(json_stream: &str) -> Vec<RunNode> {
    let last = last_tree(json_stream);
    serde_json::from_value(if last.is_null() { json!([]) } else { last }).unwrap()
}

/// The run tree as text, one line per run, children indented two spaces per level: id, agent, status, depth, the
/// worktree branch if any, and the task.
pub(crate) fn describe_tree(nodes: &[RunNode]) -> String {
    fn go(out: &mut String, nodes: &[RunNode], level: usize) {
        for n in nodes {
            let worktree = n
                .worktree
                .as_ref()
                .map_or(String::new(), |w| format!(" worktree={}", w.branch));
            let status = format!("{:?}", n.status).to_lowercase();
            let _ = writeln!(
                out,
                "{:indent$}{} {} {} depth={}{} task={:?}",
                "",
                n.id,
                n.agent,
                status,
                n.depth,
                worktree,
                n.task,
                indent = level * 2
            );
            go(out, &n.children, level + 1);
        }
    }
    let mut out = String::new();
    go(&mut out, nodes, 0);
    out
}
