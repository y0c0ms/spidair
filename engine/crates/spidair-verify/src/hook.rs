//! The verify hook of one agent: auto-verify after edits, shaped bash output of test runners, the effort ladder's
//! thinking override, and the first prompt's verify command. It is a tool hook (`after_batch`) and a lifecycle hook
//! (`prompt_submit`, `request_thinking`). The process is behind [`Exec`], so tests run it with a fake.
//!
//! Node's session entries are kept in the session through [`SessionLog`]: the first prompt's command
//! (`auto-verify-prompt`), the saved on/off (`auto-verify-enabled`, read only) and the ladder's switch
//! (`effort-ladder-switch`). Entries are appended on the agent's thread; a failed append is dropped, so a session that
//! cannot take entries loses only the resume of the first prompt's command.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_agent::{LifecycleHook, ToolHook, gate_then_before};
use spidair_types::{BoxFuture, CancelToken, ContentBlock, ThinkingLevel, ToolCall, ToolOutput};

use crate::detect::{Runner, parse_runner, pick_runner, runner_from_prompt};
use crate::ladder::{Ladder, ladder_enabled};
use crate::process::Exec;
use crate::report::{RunResult, RunStatus, TIMEOUT_SECS, report, shape_bash_output};
use crate::settings::VerifySettings;
use crate::{starts_verify, verify_enabled};

/// Session entry: the first prompt's verify command (`command` is null when it names none).
pub const PROMPT_ENTRY: &str = "auto-verify-prompt";
/// Session entry: the saved auto-verify on/off, read at start (Node writes it from the settings row).
pub const ENABLED_ENTRY: &str = "auto-verify-enabled";
/// Session entry: the ladder's switch, written when a failed verify moves the level.
pub const LADDER_ENTRY: &str = "effort-ladder-switch";

/// The session's custom entries, as the hook needs them.
pub trait SessionLog: Send + Sync {
    /// The custom entries of the session's active path, as `(type, data)`, in order.
    fn custom_entries(&self) -> Vec<(String, Option<Value>)>;
    /// Whether the active path already holds a user message: its first prompt was read in an earlier run.
    fn user_prompted(&self) -> bool {
        false
    }
    /// Appends a custom entry the model never sees.
    fn append_custom(&self, custom_type: &str, data: Value);
}

/// What the hook is built from. `headless` is the headless profile; `has_ui` is false for print and json modes.
pub struct VerifyInputs {
    /// The headless profile.
    pub headless: bool,
    /// A run with a UI (interactive and rpc; not print or json).
    pub has_ui: bool,
    /// The `autoVerify` and `effortLadder` blocks.
    pub settings: VerifySettings,
    /// `SPIDAIR_VERIFY_CMD`, when set.
    pub env_command: Option<String>,
    /// `SPIDAIR_EFFORT_LADDER`, when set.
    pub env_ladder: Option<String>,
    /// The working directory: the verify command runs there.
    pub cwd: PathBuf,
    /// The checks a bash call of this agent goes through before it runs (plan mode, the role, the command guard and the
    /// approvals): the verify command runs only when they let it run as a bash call.
    pub bash_gate: Arc<dyn ToolHook>,
    /// Secret redaction of the verify output, called with the text to redact.
    pub redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// The session's entries (`None` for a run without a session).
    pub log: Option<Arc<dyn SessionLog>>,
    /// The process runner ([`Process`](crate::Process) in a real run).
    pub exec: Arc<dyn Exec>,
}

#[derive(Default)]
struct Prompt {
    scanned: bool,
    runner: Option<Runner>,
}

/// The verify and ladder state of one agent. See the module docs.
pub struct Verify {
    enabled: bool,
    command: Option<String>,
    env_command: Option<String>,
    cwd: Mutex<PathBuf>,
    bash_gate: Arc<dyn ToolHook>,
    /// Whether the agent has the bash tool (see [`Verify::offer_bash`]); until it is told, it has not.
    bash_offered: AtomicBool,
    /// Gives each verify a call id of its own in the gate.
    runs: AtomicU64,
    redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
    log: Option<Arc<dyn SessionLog>>,
    exec: Arc<dyn Exec>,
    ladder: Mutex<Ladder>,
    prompt: Mutex<Prompt>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The command of an edit call: its `path` argument, when it has one.
fn edit_path(call: &ToolCall) -> Option<&str> {
    call.arguments.get("path").and_then(Value::as_str)
}

/// What the session's entries say: the command its first prompt named, and whether verify was switched on or off.
fn saved(log: Option<&dyn SessionLog>) -> (Prompt, Option<bool>) {
    let entries = log.map(SessionLog::custom_entries).unwrap_or_default();
    let mut prompt = Prompt {
        scanned: log.is_some_and(SessionLog::user_prompted),
        runner: None,
    };
    let mut enabled = None;
    for (kind, data) in &entries {
        match kind.as_str() {
            PROMPT_ENTRY => {
                prompt.scanned = true;
                prompt.runner = data
                    .as_ref()
                    .and_then(|d| d.get("command"))
                    .and_then(Value::as_str)
                    .and_then(parse_runner);
            }
            ENABLED_ENTRY => {
                let on = data.as_ref().and_then(|d| d.get("enabled")).and_then(Value::as_bool);
                enabled = on.or(enabled);
            }
            _ => {}
        }
    }
    (prompt, enabled)
}

impl Verify {
    /// The hook for one run. The saved settings and the session's entries decide, then the profile default (see the
    /// crate's `verify_enabled` and `ladder_enabled`).
    #[must_use]
    pub fn new(inputs: VerifyInputs) -> Self {
        let (prompt, saved_enabled) = saved(inputs.log.as_deref());
        let enabled = verify_enabled(inputs.settings.auto_verify, saved_enabled);
        let ladder_on = ladder_enabled(
            inputs.settings.ladder,
            inputs.headless,
            inputs.has_ui,
            inputs.env_ladder.as_deref(),
            inputs.settings.ladder_headless_default,
        );
        Self {
            enabled,
            command: inputs.settings.command,
            env_command: inputs.env_command,
            cwd: Mutex::new(inputs.cwd),
            bash_gate: inputs.bash_gate,
            bash_offered: AtomicBool::new(false),
            runs: AtomicU64::new(0),
            redact: inputs.redact,
            log: inputs.log,
            exec: inputs.exec,
            ladder: Mutex::new(Ladder::new(ladder_on)),
            prompt: Mutex::new(prompt),
        }
    }

    /// Another session is in place (the log reads it now): its first prompt names the command, not the one of the
    /// session before. Whether verify is on stays as the process started it.
    pub fn session_changed(&self) {
        *lock(&self.prompt) = saved(self.log.as_deref()).0;
    }

    /// Whether auto-verify runs for this agent.
    #[must_use]
    pub fn verify_on(&self) -> bool {
        self.enabled
    }

    /// Tells the hook whether the agent has the bash tool. An agent that may edit but not run commands gets no verify run
    /// (and no ladder, which only a verify moves).
    pub fn offer_bash(&self, offered: bool) {
        self.bash_offered.store(offered, Ordering::Relaxed);
    }

    /// Whether verify can run at all: it is on, the agent has bash, and a command applies.
    fn can_run(&self) -> bool {
        self.enabled && self.bash_offered.load(Ordering::Relaxed) && self.runner().is_some()
    }

    /// The refusal of the bash gate for `command`, or `None` when it may run: the checks a bash call of the model goes
    /// through, as the agent runs them (`gate`, then `before_call`), under a call id of its own.
    async fn refused(&self, command: &str, cancel: &CancelToken) -> Option<String> {
        let id = format!("auto-verify-{}", self.runs.fetch_add(1, Ordering::Relaxed));
        let call = ToolCall::new(id, "bash", json!({ "command": command }));
        gate_then_before(self.bash_gate.as_ref(), &call, cancel).await
    }

    /// Whether the effort ladder is on for this agent.
    #[must_use]
    pub fn ladder_on(&self) -> bool {
        lock(&self.ladder).enabled()
    }

    /// The verify output redacted with this hook's secrets (the command guard's own set).
    #[must_use]
    pub fn redact(&self, text: &str) -> String {
        (self.redact)(text)
    }

    /// The command that verifies now: the setting, the environment, then the first prompt (see `pick_runner`).
    /// Moves the hook to `cwd`: the verify command runs there from the next edit on.
    pub fn set_cwd(&self, cwd: impl Into<PathBuf>) {
        *lock(&self.cwd) = cwd.into();
    }

    fn cwd(&self) -> PathBuf {
        lock(&self.cwd).clone()
    }

    fn runner(&self) -> Option<Runner> {
        let prompt = lock(&self.prompt).runner.clone();
        pick_runner(self.command.as_deref(), self.env_command.as_deref(), prompt)
    }

    /// Runs the verify command after an edit and returns the block to append to the edit's result, or `None` when no
    /// command applies or the bash gate refuses it (then nothing is appended, as in Node, and the ladder does not move:
    /// a run that did not happen is no failure).
    async fn verify(&self, cancel: &CancelToken) -> Option<String> {
        let runner = self.runner()?;
        if self.refused(&runner.command, cancel).await.is_some() {
            return None;
        }
        let cwd = self.cwd();
        let raw = self
            .exec
            .run(
                &runner.program,
                &runner.args,
                &cwd,
                Duration::from_secs(TIMEOUT_SECS),
                cancel,
            )
            .await;
        // Redacted before anything reads it, so the failing test names are masked too.
        let result = RunResult {
            status: raw.status,
            output: (self.redact)(&raw.output),
        };
        let report = report(&runner, &result, &|text: &str| text.to_owned());
        // Only a failed run moves the ladder: a run of zero tests is no pass, but no failure either.
        let switched = lock(&self.ladder).verify(result.status == RunStatus::Exit(Some(0)));
        if switched && let Some(log) = &self.log {
            log.append_custom(
                LADDER_ENTRY,
                json!({"from": "low", "to": "medium", "reason": "verify-failed"}),
            );
        }
        Some(report.text)
    }

    /// Shapes the output of each bash call whose command is a known test runner (only text results are shaped).
    fn shape_bash(calls: &[ToolCall], outs: &mut [ToolOutput]) {
        for (call, out) in calls.iter().zip(outs.iter_mut()) {
            if call.name != "bash" {
                continue;
            }
            let Some(command) = call.arguments.get("command").and_then(Value::as_str) else {
                continue;
            };
            let texts: Option<Vec<&str>> = out.content.iter().map(ContentBlock::as_text).collect();
            let Some(texts) = texts else {
                continue;
            };
            if let Some(shaped) = shape_bash_output(command, &texts.join("\n")) {
                out.content = vec![ContentBlock::text(shaped)];
            }
        }
    }

    async fn batch(&self, calls: &[ToolCall], outs: &mut [ToolOutput], cancel: &CancelToken) {
        if !self.enabled {
            return;
        }
        Self::shape_bash(calls, outs);
        if !self.bash_offered.load(Ordering::Relaxed) {
            return;
        }
        let edits: Vec<usize> = calls
            .iter()
            .enumerate()
            .filter(|(_, call)| edit_path(call).is_some_and(|path| starts_verify(&call.name, path)))
            .map(|(i, _)| i)
            .collect();
        let Some(&last) = edits.last() else {
            return;
        };
        // One verify per batch, and only when an edit of it succeeded. Its block goes on the batch's last edit.
        if !edits.iter().any(|&i| !outs[i].is_error) {
            return;
        }
        if let Some(text) = self.verify(cancel).await {
            outs[last].content.push(ContentBlock::text(text));
        }
    }
}

impl ToolHook for Verify {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }

    fn after_batch<'a>(
        &'a self,
        calls: &'a [ToolCall],
        outs: &'a mut [ToolOutput],
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, ()> {
        Box::pin(self.batch(calls, outs, cancel))
    }
}

impl LifecycleHook for Verify {
    /// The first prompt of the session names the command (`auto-verify-prompt` when it does); later prompts are not
    /// read.
    fn prompt_submit(&self, prompt: &str) -> Result<(), String> {
        let runner = {
            let mut state = lock(&self.prompt);
            if state.scanned {
                return Ok(());
            }
            state.scanned = true;
            state.runner = runner_from_prompt(prompt);
            state.runner.clone()
        };
        // Recorded only when a command is named: a session with none keeps no entry (Node writes `command: null`
        // too; the resumed state is the same, since a session with a user message counts as read).
        if let (Some(log), Some(runner)) = (&self.log, runner) {
            log.append_custom(PROMPT_ENTRY, json!({ "command": runner.command }));
        }
        Ok(())
    }

    fn request_thinking(&self, base: ThinkingLevel) -> ThinkingLevel {
        if !self.can_run() {
            return base;
        }
        lock(&self.ladder).thinking(base).min(base)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use spidair_agent::HookChain;

    use super::*;
    use crate::report::PASS_LINE;
    use spidair_types::ToolCall;

    /// Returns `result` for every run and records each (program, args, timeout).
    struct Fake {
        result: RunResult,
        runs: Mutex<Vec<(String, Vec<String>, Duration)>>,
    }

    impl Fake {
        fn new(status: RunStatus, output: &str) -> Arc<Self> {
            Arc::new(Self {
                result: RunResult {
                    status,
                    output: output.to_owned(),
                },
                runs: Mutex::new(Vec::new()),
            })
        }

        fn count(&self) -> usize {
            self.runs.lock().unwrap().len()
        }
    }

    impl Exec for Fake {
        fn run<'a>(
            &'a self,
            program: &'a str,
            args: &'a [String],
            _cwd: &'a Path,
            timeout: Duration,
            _cancel: &'a CancelToken,
        ) -> BoxFuture<'a, RunResult> {
            self.runs
                .lock()
                .unwrap()
                .push((program.to_owned(), args.to_vec(), timeout));
            let result = self.result.clone();
            Box::pin(async move { result })
        }
    }

    /// A session log: the entries it starts with, and what was appended.
    #[derive(Default)]
    struct MemLog {
        start: Vec<(String, Option<Value>)>,
        appended: Mutex<Vec<(String, Value)>>,
    }

    impl SessionLog for MemLog {
        fn custom_entries(&self) -> Vec<(String, Option<Value>)> {
            self.start.clone()
        }

        fn append_custom(&self, custom_type: &str, data: Value) {
            self.appended.lock().unwrap().push((custom_type.to_owned(), data));
        }
    }

    fn settings(auto: Option<bool>, command: Option<&str>, ladder: Option<bool>) -> VerifySettings {
        VerifySettings {
            auto_verify: auto,
            command: command.map(str::to_owned),
            ladder,
            ladder_headless_default: false,
        }
    }

    /// Inputs of a headless run in `/w` with the given settings and fake process.
    fn inputs(exec: &Arc<Fake>, settings: VerifySettings) -> VerifyInputs {
        VerifyInputs {
            headless: true,
            has_ui: true,
            settings,
            env_command: None,
            env_ladder: None,
            cwd: PathBuf::from("/w"),
            bash_gate: Arc::new(HookChain::default()),
            redact: Arc::new(|text: &str| text.to_owned()),
            log: None,
            exec: Arc::clone(exec) as Arc<dyn Exec>,
        }
    }

    /// The hook of `inputs` in an agent that has the bash tool.
    fn offered(inputs: VerifyInputs) -> Verify {
        let hook = Verify::new(inputs);
        hook.offer_bash(true);
        hook
    }

    fn edit(id: &str, path: &str) -> ToolCall {
        ToolCall::new(id, "edit", json!({"path": path, "edits": []}))
    }

    fn bash(id: &str, command: &str) -> ToolCall {
        ToolCall::new(id, "bash", json!({ "command": command }))
    }

    fn ok() -> ToolOutput {
        ToolOutput::text("edited")
    }

    fn failed() -> ToolOutput {
        ToolOutput::error("no match")
    }

    fn text_of(out: &ToolOutput) -> String {
        out.content
            .iter()
            .filter_map(|b| b.as_text())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The last text block: where the verify block is appended.
    fn last_block(out: &ToolOutput) -> String {
        out.content
            .last()
            .and_then(|b| b.as_text())
            .unwrap_or_default()
            .to_owned()
    }

    /// One batch through the hook, as the agent calls it.
    async fn batch(hook: &Verify, calls: &[ToolCall], outs: &mut [ToolOutput]) {
        let cancel = CancelToken::new();
        hook.after_batch(calls, outs, &cancel).await;
    }

    #[tokio::test]
    async fn a_successful_edit_runs_the_command_once_and_the_block_goes_on_the_last_edit() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "2 passed in 0.01s");
        let hook = offered(inputs(&exec, settings(Some(true), Some("pytest -q"), None)));
        assert!(hook.verify_on());
        let calls = [edit("c1", "robot.py"), edit("c2", "util.py")];
        let mut outs = [ok(), ok()];
        batch(&hook, &calls, &mut outs).await;
        assert_eq!(exec.count(), 1);
        let runs = exec.runs.lock().unwrap().clone();
        assert_eq!(runs[0].0, "pytest");
        assert_eq!(runs[0].1, ["-q"]);
        assert_eq!(runs[0].2, Duration::from_mins(1));
        assert_eq!(text_of(&outs[0]), "edited", "only the last edit gets the block");
        assert_eq!(outs[1].content.len(), 2);
        let block = last_block(&outs[1]);
        assert!(
            block.starts_with("The harness ran the tests automatically after this edit (you did not): 2 pass, 0 fail."),
            "{block}"
        );
        assert!(block.contains("[auto-verify] pytest -q -> exit 0"), "{block}");
        assert!(block.ends_with(PASS_LINE), "{block}");
    }

    #[tokio::test]
    async fn a_test_file_or_a_failed_edit_or_no_edit_starts_no_run() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), Some("pytest -q"), None)));
        let mut outs = [ok()];
        batch(&hook, &[edit("c1", "tests/test_robot.py")], &mut outs).await;
        assert_eq!(text_of(&outs[0]), "edited");
        let mut outs = [failed()];
        batch(&hook, &[edit("c2", "robot.py")], &mut outs).await;
        assert_eq!(text_of(&outs[0]), "no match");
        let mut outs = [ok()];
        batch(&hook, &[bash("c3", "ls")], &mut outs).await;
        assert_eq!(text_of(&outs[0]), "edited");
        assert_eq!(exec.count(), 0);
    }

    #[tokio::test]
    async fn a_failed_edit_after_a_successful_sibling_still_verifies() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), Some("pytest -q"), None)));
        let calls = [edit("c1", "a.py"), edit("c2", "b.py")];
        let mut outs = [ok(), failed()];
        batch(&hook, &calls, &mut outs).await;
        assert_eq!(exec.count(), 1);
        assert!(last_block(&outs[1]).contains("[auto-verify] pytest -q -> exit 0"));
    }

    #[tokio::test]
    async fn verify_is_off_in_every_mode_unless_the_settings_turn_it_on() {
        let cases = [
            // (headless, has_ui, saved, expected): print and the headless profile no longer turn it on by themselves.
            (true, true, None, false),
            (false, true, None, false),
            (false, false, None, false),
            (true, true, Some(false), false),
            (false, false, Some(false), false),
            (false, true, Some(true), true),
            (true, false, Some(true), true),
        ];
        for (headless, has_ui, saved, want) in cases {
            let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
            let mut inp = inputs(&exec, settings(saved, Some("pytest -q"), None));
            inp.headless = headless;
            inp.has_ui = has_ui;
            let hook = offered(inp);
            assert_eq!(
                hook.verify_on(),
                want,
                "headless {headless}, ui {has_ui}, saved {saved:?}"
            );
            let mut outs = [ok()];
            batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
            assert_eq!(exec.count(), usize::from(want));
        }
    }

    #[tokio::test]
    async fn a_configured_command_that_does_not_parse_runs_nothing_even_with_a_prompt_runner() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), Some("rm -rf ."), None)));
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.count(), 0);
        assert_eq!(text_of(&outs[0]), "edited");
    }

    #[tokio::test]
    async fn the_setting_beats_the_environment_and_the_environment_beats_the_prompt() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), Some("go test ./..."), None));
        inp.env_command = Some("npm test".into());
        let hook = offered(inp);
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.runs.lock().unwrap()[0].0, "go");

        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.env_command = Some("npm test".into());
        let hook = offered(inp);
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.runs.lock().unwrap()[0].0, "npm");
    }

    #[tokio::test]
    async fn the_first_prompt_names_the_command_and_is_recorded_once() {
        let log = Arc::new(MemLog::default());
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.log = Some(Arc::clone(&log) as Arc<dyn SessionLog>);
        let hook = offered(inp);
        hook.prompt_submit("Fix it. Check with `cargo test -p x`.").unwrap();
        hook.prompt_submit("Also run `pytest`").unwrap();
        let appended = log.appended.lock().unwrap().clone();
        assert_eq!(
            appended,
            [(PROMPT_ENTRY.to_owned(), json!({"command": "cargo test -p x"}))]
        );

        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.runs.lock().unwrap()[0].0, "cargo");
    }

    #[tokio::test]
    async fn a_resumed_session_keeps_the_first_prompts_command_and_is_not_rescanned() {
        let log = Arc::new(MemLog {
            start: vec![(PROMPT_ENTRY.to_owned(), Some(json!({"command": null})))],
            ..MemLog::default()
        });
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.log = Some(Arc::clone(&log) as Arc<dyn SessionLog>);
        let hook = offered(inp);
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        assert!(log.appended.lock().unwrap().is_empty(), "nothing is recorded again");
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.count(), 0, "the resumed session named no command");
    }

    /// Another session takes the place of the one the hook read at its start: its first prompt names the command.
    #[tokio::test]
    async fn after_a_session_switch_the_command_is_the_new_sessions() {
        let log = Arc::new(MemLog::default());
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.log = Some(Arc::clone(&log) as Arc<dyn SessionLog>);
        let hook = offered(inp);
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        hook.session_changed();
        hook.prompt_submit("Check with `cargo test`").unwrap();
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        let ran: Vec<_> = exec
            .runs
            .lock()
            .unwrap()
            .iter()
            .map(|(program, args, _)| format!("{program} {}", args.join(" ")))
            .collect();
        assert_eq!(ran, ["cargo test"]);
    }

    /// A session that has a user message and no entries (a first prompt that named no command).
    struct Prompted {
        appended: Mutex<usize>,
    }

    impl SessionLog for Prompted {
        fn custom_entries(&self) -> Vec<(String, Option<Value>)> {
            Vec::new()
        }

        fn user_prompted(&self) -> bool {
            true
        }

        fn append_custom(&self, _: &str, _: Value) {
            *self.appended.lock().unwrap() += 1;
        }
    }

    #[tokio::test]
    async fn a_session_with_a_user_message_is_not_rescanned_and_an_unnamed_prompt_writes_no_entry() {
        let log = Arc::new(Prompted {
            appended: Mutex::new(0),
        });
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.log = Some(Arc::clone(&log) as Arc<dyn SessionLog>);
        let hook = offered(inp);
        hook.prompt_submit("Check with `pytest -q`").unwrap();
        assert_eq!(*log.appended.lock().unwrap(), 0, "the prompt was read before: no entry");
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(exec.count(), 0);
    }

    #[tokio::test]
    async fn a_saved_entry_overrides_the_settings_on_resume() {
        let log = Arc::new(MemLog {
            start: vec![(ENABLED_ENTRY.to_owned(), Some(json!({"enabled": false})))],
            ..MemLog::default()
        });
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), Some("pytest -q"), None));
        inp.log = Some(log as Arc<dyn SessionLog>);
        let hook = offered(inp);
        assert!(!hook.verify_on());
    }

    #[tokio::test]
    async fn a_failed_verify_moves_the_ladder_once_and_records_the_switch() {
        let log = Arc::new(MemLog::default());
        let exec = Fake::new(
            RunStatus::Exit(Some(1)),
            "FAILED tests/test_a.py::test_x - boom\n=== 1 failed in 0.1s ===",
        );
        let mut inp = inputs(&exec, settings(Some(true), Some("pytest -q"), None));
        inp.log = Some(Arc::clone(&log) as Arc<dyn SessionLog>);
        let hook = offered(inp);
        assert!(hook.ladder_on(), "headless profile: the ladder is on");
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        let block = last_block(&outs[0]);
        assert!(
            block.contains("Failing: tests/test_a.py::test_x. Fix the failing tests"),
            "{block}"
        );
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Medium);
        assert_eq!(hook.request_thinking(ThinkingLevel::Off), ThinkingLevel::Off);
        let mut outs = [ok()];
        batch(&hook, &[edit("c2", "robot.py")], &mut outs).await;
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Medium);
        let appended = log.appended.lock().unwrap().clone();
        assert_eq!(
            appended,
            [(
                LADDER_ENTRY.to_owned(),
                json!({"from": "low", "to": "medium", "reason": "verify-failed"})
            )]
        );
    }

    #[tokio::test]
    async fn a_passing_verify_keeps_the_ladder_at_low_and_an_off_ladder_never_changes() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), Some("pytest -q"), None)));
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);

        // Interactive, nothing saved: the ladder is off, and so is verify.
        let exec = Fake::new(RunStatus::Exit(Some(1)), "boom");
        let mut inp = inputs(&exec, settings(Some(true), Some("pytest -q"), None));
        inp.headless = false;
        let hook = offered(inp);
        assert!(!hook.ladder_on());
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::High);
    }

    #[tokio::test]
    async fn the_ladder_env_and_the_saved_value_follow_the_rule() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, Some(true)));
        inp.headless = false;
        inp.env_ladder = Some("1".into());
        assert!(offered(inp).ladder_on());
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.env_ladder = Some("0".into());
        assert!(!offered(inp).ladder_on());
    }

    #[tokio::test]
    async fn a_timeout_is_a_failed_verify_that_did_not_finish() {
        let exec = Fake::new(RunStatus::Timeout, "");
        let hook = offered(inputs(&exec, settings(Some(true), Some("npm test"), None)));
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.js")], &mut outs).await;
        assert!(last_block(&outs[0]).starts_with("Tests did not finish after this edit (killed after 60 s)."));
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Medium);
    }

    #[tokio::test]
    async fn the_verify_output_is_redacted_before_it_reaches_the_model() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "token=hunter2-secret 2 passed");
        let mut inp = inputs(&exec, settings(Some(true), Some("pytest -q"), None));
        inp.redact = Arc::new(|text: &str| text.replace("hunter2-secret", "[REDACTED:API_TOKEN]"));
        let hook = offered(inp);
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.py")], &mut outs).await;
        let block = last_block(&outs[0]);
        assert!(!block.contains("hunter2-secret"), "{block}");
        assert!(block.contains("REDACTED"), "{block}");
    }

    #[test]
    fn redact_masks_with_the_hooks_secrets_and_keeps_the_rest() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let mut inp = inputs(&exec, settings(Some(true), None, None));
        inp.redact = Arc::new(|text: &str| text.replace("hunter2-secret", "[REDACTED]"));
        assert_eq!(offered(inp).redact("key hunter2-secret end"), "key [REDACTED] end");
    }

    #[tokio::test]
    async fn a_known_runner_bash_result_is_shaped_and_other_bash_is_not() {
        let long = format!(
            "{}=== 1 failed in 0.1s ===",
            "=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)
        );
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), None, None)));
        let calls = [bash("b1", "pytest -q"), bash("b2", "make test")];
        let mut outs = [ToolOutput::text(long.clone()), ToolOutput::text(long.clone())];
        batch(&hook, &calls, &mut outs).await;
        assert!(text_of(&outs[0]).chars().count() < long.chars().count());
        assert!(text_of(&outs[0]).contains("=== 1 failed in 0.1s ==="));
        assert!(text_of(&outs[0]).ends_with("[auto-verify: output shortened]"));
        assert_eq!(text_of(&outs[1]), long);
        assert_eq!(exec.count(), 0, "bash results never start a run");
    }

    #[tokio::test]
    async fn a_run_with_verify_off_shapes_nothing() {
        let long = "x\n".repeat(5000);
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let inp = inputs(&exec, settings(None, None, None));
        let hook = offered(inp);
        let mut outs = [ToolOutput::text(long.clone())];
        batch(&hook, &[bash("b", "pytest -q")], &mut outs).await;
        assert_eq!(text_of(&outs[0]), long);
    }

    #[tokio::test]
    async fn the_ladder_only_applies_when_verify_can_run_and_never_raises_the_level() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), None, None)));
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::High);
        assert_eq!(hook.request_thinking(ThinkingLevel::Minimal), ThinkingLevel::Minimal);

        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), Some("pytest -q"), None)));
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);
        assert_eq!(hook.request_thinking(ThinkingLevel::Minimal), ThinkingLevel::Minimal);
    }

    #[tokio::test]
    async fn a_run_of_zero_tests_does_not_move_the_ladder() {
        let exec = Fake::new(
            RunStatus::Exit(Some(0)),
            "test result: ok. 0 passed; 0 failed; 0 ignored",
        );
        let hook = offered(inputs(&exec, settings(Some(true), Some("cargo test"), None)));
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "robot.rs")], &mut outs).await;
        assert!(text_of(&outs[0]).contains("no tests ran"));
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);
    }

    #[tokio::test]
    async fn a_timed_out_or_aborted_bash_result_is_left_whole() {
        let long = format!(
            "{}=== 1 failed in 0.1s ===",
            "=== FAILURES ===\n___ test_case ___\nE       assert 1 == 2\n".repeat(40)
        );
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = offered(inputs(&exec, settings(Some(true), None, None)));
        for status in ["Command timed out after 100 seconds", "Command aborted"] {
            let original = format!("{long}\n\n{status}");
            let mut outs = [ToolOutput::text(original.clone())];
            batch(&hook, &[bash("b1", "pytest -q")], &mut outs).await;
            assert_eq!(text_of(&outs[0]), original);
        }
    }

    /// A bash gate that records the commands it is asked about, and refuses them in `gate` (`refuse_gate`, as plan
    /// mode, the role or a declined approval do) or in `before_call` (`refuse_before`, as the command guard does).
    #[derive(Default)]
    struct BashGate {
        refuse_gate: bool,
        refuse_before: bool,
        asked: Mutex<Vec<(String, String)>>,
    }

    impl ToolHook for BashGate {
        fn gate(&self, _id: &str, tool: &str, args: &Value) -> BoxFuture<'_, Result<(), String>> {
            let command = args["command"].as_str().unwrap_or_default().to_owned();
            self.asked.lock().unwrap().push((tool.to_owned(), command));
            let verdict = if self.refuse_gate {
                Err("declined".to_owned())
            } else {
                Ok(())
            };
            Box::pin(async move { verdict })
        }

        fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
            if self.refuse_before {
                Err("blocked".to_owned())
            } else {
                Ok(())
            }
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    /// A hook with verify on, a failing test command and `gate` as the agent's bash gate.
    fn gated(exec: &Arc<Fake>, gate: &Arc<BashGate>) -> Verify {
        let mut inp = inputs(exec, settings(Some(true), Some("npm test"), None));
        inp.bash_gate = Arc::clone(gate) as Arc<dyn ToolHook>;
        offered(inp)
    }

    #[tokio::test]
    async fn the_verify_command_asks_the_bash_gate_as_a_bash_call_and_runs_when_it_passes() {
        let exec = Fake::new(RunStatus::Exit(Some(1)), "1 failing");
        let gate = Arc::new(BashGate::default());
        let hook = gated(&exec, &gate);
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "package.json")], &mut outs).await;
        assert_eq!(
            *gate.asked.lock().unwrap(),
            [("bash".to_owned(), "npm test".to_owned())]
        );
        assert_eq!(exec.count(), 1);
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Medium);
    }

    #[tokio::test]
    async fn a_refused_or_declined_verify_runs_nothing_and_does_not_move_the_ladder() {
        for (refuse_gate, refuse_before) in [(true, false), (false, true)] {
            let exec = Fake::new(RunStatus::Exit(Some(1)), "1 failing");
            let gate = Arc::new(BashGate {
                refuse_gate,
                refuse_before,
                ..BashGate::default()
            });
            let hook = gated(&exec, &gate);
            let mut outs = [ok()];
            batch(&hook, &[edit("c", "package.json")], &mut outs).await;
            assert_eq!(exec.count(), 0, "gate {refuse_gate}, before {refuse_before}");
            assert_eq!(text_of(&outs[0]), "edited");
            assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);
        }
    }

    #[tokio::test]
    async fn an_agent_without_bash_gets_no_verify_and_no_ladder() {
        let exec = Fake::new(RunStatus::Exit(Some(1)), "1 failing");
        let gate = Arc::new(BashGate::default());
        let mut inp = inputs(&exec, settings(Some(true), Some("npm test"), None));
        inp.bash_gate = Arc::clone(&gate) as Arc<dyn ToolHook>;
        let hook = Verify::new(inp);
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::High);
        let mut outs = [ok()];
        batch(&hook, &[edit("c", "package.json")], &mut outs).await;
        assert_eq!(exec.count(), 0);
        assert!(gate.asked.lock().unwrap().is_empty());
        hook.offer_bash(true);
        assert_eq!(hook.request_thinking(ThinkingLevel::High), ThinkingLevel::Low);
    }

    #[tokio::test]
    async fn an_abort_while_the_gate_waits_runs_nothing() {
        let exec = Fake::new(RunStatus::Exit(Some(0)), "ok");
        let hook = gated(&exec, &Arc::new(BashGate::default()));
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut outs = [ok()];
        hook.after_batch(&[edit("c", "robot.py")], &mut outs, &cancel).await;
        assert_eq!(exec.count(), 0);
    }
}
