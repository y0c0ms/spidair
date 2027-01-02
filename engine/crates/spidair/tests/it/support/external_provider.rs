//! A reusable end-to-end harness for external provider programs, driven through the real `spidair` binary.
//!
//! [`Provider`] is the declaration (name, command, args, env, optional declared models) plus [`Expect`], the
//! provider-specific words of the scenarios (the prompts that make the program fail or crash, the texts it answers
//! with, the model ids it lists). [`Provider::fake`] is one preset (`node` running
//! `engine/tools/fake-external-provider.mjs`); another adapter builds its own [`Provider`] and runs the same
//! scenarios. [`Env`] is one test's temp home (with `.config/spidair/providers.d/<name>.json`), agent dir (with the
//! `trust.json` approval) and cwd; it runs print and rpc mode, and [`Rpc`] drives the rpc one.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use super::{IsolateState, plain_canonical};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::fmt::Write as _;

/// How long a test waits for one thing (a slow machine under load must not fail it).
pub(crate) const WAIT: Duration = Duration::from_mins(1);

/// What the scenarios expect of one provider program: data, so an adapter brings its own.
#[derive(Clone)]
pub(crate) struct Expect {
    /// The model the scenarios run on (`provider/id`).
    pub(crate) model: String,
    /// The model ids the program lists (or declares), all of api `external`.
    pub(crate) model_ids: Vec<String>,
    /// What the program answers a prompt with, before the prompt itself.
    pub(crate) echo_prefix: String,
    /// Prompt that makes the program fail, and the text of its error.
    pub(crate) fail_prompt: String,
    pub(crate) fail_text: String,
    /// Prompt that streams slowly (for the cancel).
    pub(crate) slow_prompt: String,
    /// Prompt that makes the program crash.
    pub(crate) crash_prompt: String,
    /// Prompt that makes the program call the `bash` tool on the working directory (`ls`), and what its answer
    /// starts with. `ls`, `grep` and `find` are folded into `bash` -- they are no longer tools of their own -- so a
    /// one-tool round trip goes through `bash`.
    pub(crate) tool_prompt: String,
    pub(crate) tool_answer_prefix: String,
    /// The reasoning the program streams for the prompt `hi` at high thinking.
    pub(crate) reasoning_for_hi: String,
    /// The variable that takes the path of the program's request log (`None`: no log).
    pub(crate) log_var: Option<String>,
    /// Prefix of the log line of each request, and of each cancel.
    pub(crate) stream_log_prefix: String,
    pub(crate) cancel_log_prefix: String,
    /// What the engine log (`spidair.log`) says before the program's pid.
    pub(crate) pid_log_marker: String,
}

/// One external provider declaration and its scenario expectations.
#[derive(Clone)]
pub(crate) struct Provider {
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) vars: BTreeMap<String, String>,
    /// Models declared in the file; `None` asks the program.
    pub(crate) models: Option<Vec<Value>>,
    pub(crate) expect: Expect,
}

impl Provider {
    /// A provider named `name` running `command` with `args`.
    pub(crate) fn new(name: &str, command: &str, args: &[&str], expect: Expect) -> Self {
        Self {
            name: name.to_owned(),
            command: command.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            vars: BTreeMap::new(),
            models: None,
            expect,
        }
    }

    /// The fake provider: `node` running `engine/tools/fake-external-provider.mjs`.
    pub(crate) fn fake() -> Self {
        let script = plain_canonical(
            &Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
                .join("../../tools/fake-external-provider.mjs"),
        );
        Self::new(
            "fake",
            "node",
            &[script.to_str().unwrap()],
            Expect {
                model: "fake/echo".into(),
                model_ids: vec!["echo".into(), "echo-vision".into()],
                echo_prefix: "echo: ".into(),
                fail_prompt: "fail".into(),
                fail_text: "fake failure".into(),
                slow_prompt: "slow".into(),
                crash_prompt: "crash".into(),
                tool_prompt: r#"call bash {"command":"ls"}"#.into(),
                tool_answer_prefix: "tool result:".into(),
                reasoning_for_hi: "thinking about: hi".into(),
                log_var: Some("FAKE_PROVIDER_LOG".into()),
                stream_log_prefix: "stream ".into(),
                cancel_log_prefix: "cancel ".into(),
                pid_log_marker: "fake provider started pid ".into(),
            },
        )
    }

    /// Adds an environment variable of the program.
    pub(crate) fn with_var(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_owned(), value.to_owned());
        self
    }

    /// Declares `models` in the file instead of asking the program.
    #[expect(
        dead_code,
        reason = "for adapters that declare their models; the fake lists them itself"
    )]
    pub(crate) fn with_models(mut self, models: Vec<Value>) -> Self {
        self.models = Some(models);
        self
    }

    /// Whether the program's command is missing; a test skips itself with a message when it is.
    pub(crate) fn command_missing(&self) -> bool {
        let missing = Command::new(&self.command)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err();
        if missing {
            eprintln!("skipped: {} is not on PATH", self.command);
        }
        missing
    }

    /// The variables of the declaration; `log` is the path the program's request log goes to.
    fn declared_vars(&self, log: Option<&Path>) -> BTreeMap<String, String> {
        let mut vars = self.vars.clone();
        if let (Some(var), Some(log)) = (&self.expect.log_var, log) {
            vars.insert(var.clone(), log.to_str().unwrap().to_owned());
        }
        vars
    }

    /// The `trust.json` key of the approval, as `external_trust::key_of` names it: a declaration with variables has a
    /// hash of them after the command line.
    pub(crate) fn trust_key(&self, log: Option<&Path>) -> String {
        let mut line = vec![self.command.clone()];
        line.extend(self.args.iter().cloned());
        let key = format!("external-provider:{}:{}", self.name, json!(line));
        let vars = self.declared_vars(log);
        if vars.is_empty() {
            return key;
        }
        let rest = serde_json::to_string(&(None::<String>, vars)).unwrap();
        let hash = Sha256::digest(rest).iter().fold(String::new(), |mut hex, b| {
            write!(hex, "{b:02x}").unwrap();
            hex
        });
        format!("{key}:{hash}")
    }

    /// Writes `<name>.json` into `dir`; `log` is the path the program's request log goes to.
    pub(crate) fn declare(&self, dir: &Path, log: Option<&Path>) {
        std::fs::create_dir_all(dir).unwrap();
        let vars = self.declared_vars(log);
        let mut body = json!({"name": self.name, "command": self.command, "args": self.args, "env": vars});
        if let Some(models) = &self.models {
            body["models"] = json!(models);
        }
        std::fs::write(dir.join(format!("{}.json", self.name)), body.to_string()).unwrap();
    }

    /// Writes the approval of the program into `agent_dir/trust.json`.
    pub(crate) fn approve(&self, agent_dir: &Path, log: Option<&Path>) {
        std::fs::write(
            agent_dir.join("trust.json"),
            json!({self.trust_key(log): true}).to_string(),
        )
        .unwrap();
    }
}

/// One test's temp dirs and the declaration of the provider.
pub(crate) struct Env {
    root: tempfile::TempDir,
    pub(crate) provider: Provider,
}

impl Env {
    pub(crate) fn new(provider: Provider) -> Self {
        let root = tempfile::Builder::new().prefix("ext-provider").tempdir().unwrap();
        for dir in ["home", "agent", "cwd"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let env = Self { root, provider };
        env.declare(&env.home().join(".config/spidair/providers.d"));
        env
    }

    /// The test environment of the fake provider.
    pub(crate) fn fake() -> Self {
        Self::new(Provider::fake())
    }

    /// The scenario expectations of the provider.
    pub(crate) fn expect(&self) -> &Expect {
        &self.provider.expect
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    pub(crate) fn agent(&self) -> PathBuf {
        self.root.path().join("agent")
    }

    pub(crate) fn cwd(&self) -> PathBuf {
        self.root.path().join("cwd")
    }

    pub(crate) fn provider_log(&self) -> PathBuf {
        self.root.path().join("provider.log")
    }

    /// Writes the provider's declaration into `dir`.
    pub(crate) fn declare(&self, dir: &Path) {
        self.provider.declare(dir, Some(&self.provider_log()));
    }

    /// Approves the declared program.
    pub(crate) fn approve(&self) {
        self.provider.approve(&self.agent(), Some(&self.provider_log()));
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(
            std::env::var_os("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|| env!("CARGO_BIN_EXE_spidair").into()),
        );
        cmd.args(args)
            .current_dir(self.cwd())
            .env("HOME", self.home())
            .isolate_state(&self.home())
            .env("USERPROFILE", self.home())
            .env("SPIDAIR_AGENT_DIR", self.agent())
            .env("SPIDAIR_CONFIG", self.root.path().join("no-config.json"))
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("SPIDAIR_PROFILE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Print mode on the provider's model; returns (success, stdout, stderr).
    pub(crate) fn print(&self, prompt: &str) -> (bool, String, String) {
        let mut child = self
            .command(&[
                "-p",
                "--no-session",
                "--no-context-files",
                "--no-skills",
                "--model",
                &self.expect().model,
                prompt,
            ])
            .spawn()
            .unwrap();
        // Drain both pipes on threads so a full pipe cannot block the child.
        let mut err = child.stderr.take().unwrap();
        let err = std::thread::spawn(move || {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut err, &mut s).ok();
            s
        });
        let mut out = child.stdout.take().unwrap();
        let out = std::thread::spawn(move || {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut out, &mut s).ok();
            s
        });
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > WAIT {
                child.kill().ok();
                panic!("print mode did not end within {WAIT:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        (status.success(), out.join().unwrap(), err.join().unwrap())
    }

    /// Starts rpc mode on the provider's model.
    pub(crate) fn rpc(&self, extra: &[&str]) -> Rpc {
        let mut args = vec![
            "--mode",
            "rpc",
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--model",
            &self.expect().model,
        ];
        args.extend_from_slice(extra);
        let mut cmd = self.command(&args);
        cmd.stdin(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let lines = BufReader::new(stdout).lines().map_while(Result::ok);
            let values = lines.filter_map(|l| serde_json::from_str::<Value>(&l).ok());
            values.take_while(|v| tx.send(v.clone()).is_ok()).for_each(drop);
        });
        let mut stderr = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            std::io::copy(&mut stderr, &mut std::io::sink()).ok();
        });
        Rpc {
            child,
            stdin: Some(stdin),
            rx,
            seen: Vec::new(),
        }
    }
}

/// A running `spidair --mode rpc`.
pub(crate) struct Rpc {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    rx: Receiver<Value>,
    /// Every line read so far.
    pub(crate) seen: Vec<Value>,
}

impl Rpc {
    pub(crate) fn send(&mut self, v: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }

    /// Reads lines until one satisfies `pred` (it is returned); panics after [`WAIT`] or when stdout ends.
    pub(crate) fn until(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let v = match self.rx.recv_timeout(left) {
                Ok(v) => v,
                Err(RecvTimeoutError::Timeout) => panic!("timed out waiting for {what}; seen: {:#?}", self.seen),
                Err(RecvTimeoutError::Disconnected) => panic!("stdout ended before {what}; seen: {:#?}", self.seen),
            };
            self.seen.push(v.clone());
            if pred(&v) {
                return v;
            }
        }
    }

    pub(crate) fn settled(&mut self) -> Value {
        self.until("agent_settled", |v| v["type"] == "agent_settled")
    }

    /// Sends a prompt and waits for the run to settle.
    pub(crate) fn run(&mut self, message: &str) -> Value {
        self.send(&json!({"type": "prompt", "message": message}));
        self.settled()
    }

    /// The assistant text of the lines seen since index `from`.
    pub(crate) fn text_since(&self, from: usize) -> String {
        self.seen[from..]
            .iter()
            .filter(|v| v["type"] == "message_update" && v["assistantMessageEvent"]["type"] == "text_delta")
            .map(|v| v["assistantMessageEvent"]["delta"].as_str().unwrap_or(""))
            .collect()
    }

    /// Closes stdin and waits for the exit.
    pub(crate) fn finish(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            while self.rx.try_recv().is_ok() {}
            if let Some(s) = self.child.try_wait().unwrap() {
                return s;
            }
            assert!(start.elapsed() < WAIT, "spidair did not exit after stdin closed");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}
