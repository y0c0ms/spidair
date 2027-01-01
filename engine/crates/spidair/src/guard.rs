//! The tool hook of one agent, as [`spidair_agent::ToolHook`]. Per call, in order: the command guard (`spidair_guard::check`,
//! first in `gate` too). A destructive command the guard blocks is put to the operator (allow once or deny); a secret
//! rule refuses its first two identical attempts in a session and asks on the third (see `GuardHook::ask_operator`). Allowed
//! by the operator, the call skips the approval gate. Otherwise the approval gate (`spidair_approve`, which asks through
//! the bridge); the extra members, after the gate, in the order given (the checkpoint hook goes there). Results
//! are redacted (`spidair_guard::learned::LearnedSecrets`), then the extra members' `after` run in order. The redaction is
//! the one the model gets: the result is scrubbed before it enters the conversation. Before each result the credential
//! files of the working directory and home are read again, so a value written to a `.env` during the session is
//! scrubbed from that result on. A call also teaches the known values the credential files of the directories it names
//! and the secret files its rules look at, before it runs, so a secret file outside the working directory is scrubbed too.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use serde_json::Value;
use sha2::{Digest, Sha256};
use spidair_agent::ToolHook;
use spidair_approve::{Answer, Approver, AskBridge, AskRequest, Key, Mode};
use spidair_guard::learned::LearnedSecrets;
use spidair_guard::redact::{credential_files, home_dir, referenced_credential_files};
use spidair_guard::{
    Context, GuardSettings, Mode as SecretMode, RuleClass, Verdict, check_noting, referenced_dirs, rule_class,
    takes_everything,
};
use spidair_types::{BoxFuture, ContentBlock, ToolOutput};

/// A secret rule refuses the attempts of one call below this count, and asks from it on.
const SECRET_ASKS_FROM: u32 = 3;

/// Test-only: makes the next [`GuardHook::redact_run`] panic, to see that a user's command that panics does not leave
/// the shell busy.
#[cfg(test)]
static PANIC_ON_NEXT_REDACT_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the next `redact_run` panic (tests of `interactive::user_shell`).
#[cfg(test)]
pub(crate) fn panic_on_next_redact_run() {
    PANIC_ON_NEXT_REDACT_RUN.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Files a question nobody can answer (away mode) into the session's inbox (the Todo tab's Needs you). A failure to file is logged; the call is
/// refused either way.
pub type InboxSink = Arc<dyn Fn(String) -> spidair_types::Result<()> + Send + Sync>;

/// The members of one agent's hook (see the module docs).
pub struct GuardHook {
    cx: RwLock<Context>,
    /// The known secret values (environment, credential files), learned again before each result.
    secrets: RwLock<LearnedSecrets>,
    /// What the secret rules do (`secret-guard` in the config files): the defaults until the host gives the user's.
    settings: RwLock<GuardSettings>,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    inbox: Option<InboxSink>,
    /// The tool call ids the operator allowed in a question of the command guard. Such a call skips the approval gate
    /// and the guard's check in `before_call`: the operator's answer is the decision for that one call.
    allowed: Mutex<HashSet<String>>,
    extra: Vec<Arc<dyn ToolHook>>,
}

impl GuardHook {
    /// Moves the guard to the workspace `cwd`: its path checks are against the folder in place from the next call on.
    pub fn set_cwd(&self, cwd: &Path) {
        self.cx.write().unwrap_or_else(PoisonError::into_inner).cwd = cwd.to_path_buf();
    }

    /// Puts `settings` in force: from the next call on the secret rules block, and results are redacted, as they say.
    pub fn use_secret_settings(&self, settings: GuardSettings) {
        *self.settings.write().unwrap_or_else(PoisonError::into_inner) = settings;
    }

    fn settings(&self) -> std::sync::RwLockReadGuard<'_, GuardSettings> {
        self.settings.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The command guard's verdict for the call. The call first teaches the known values the secret files it names
    /// (blocked or not) and the credential files of the directories it names.
    fn verdict(&self, tool: &str, args: &Value) -> Verdict {
        let (verdict, files) = {
            let cx = self.cx.read().unwrap_or_else(PoisonError::into_inner);
            let (verdict, mut files) = check_noting(tool, args, &cx);
            files.extend(referenced_credential_files(&referenced_dirs(tool, args, &cx), &cx.home));
            (verdict, files)
        };
        self.secrets
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .learn_files(&files);
        self.settings().apply(verdict)
    }

    /// The refusal of a blocked call that is not put to the operator (`before_call`, and the refusals of `gate`).
    fn guard(&self, tool: &str, args: &Value) -> Result<(), String> {
        match self.verdict(tool, args) {
            Verdict::Allow => Ok(()),
            Verdict::Block { rule, reason, also, .. } => Err(refusal(rule, &reason, &also)),
        }
    }

    /// Puts a call the command guard blocked to the operator, when the rule's class allows it, and returns `Ok` when the
    /// operator allowed it. The refusal is the guard's own text, unless the dialog timed out. What the operator gets:
    /// - a destructive rule: the question at once, with the command, the rule and its reason (`allow once`, `allow for
    ///   this session` for the same rule and command, or `deny`);
    /// - a secret rule: a refusal for the first two identical attempts of the session, then the question;
    /// - nobody can answer (no question channel, or away mode): a refusal, and in away mode an Inbox question that names
    ///   the command and the rule.
    async fn ask_operator(&self, call: &BlockedCall<'_>) -> Result<(), String> {
        let BlockedCall {
            id,
            tool,
            args,
            rule,
            reason,
            also,
            ..
        } = *call;
        let rules = || std::iter::once(rule).chain(also.iter().map(|(rule, _)| *rule));
        let is = |class: RuleClass| rules().any(|rule| rule_class(rule) == class);
        let refused = refusal(rule, reason, also);
        let subject = subject(args);
        let attempt = format!("{tool} {}", normalised(&subject));
        // One answer is for the whole command, so the strictest of its rules decides how it is asked.
        let asks = if is(RuleClass::Refuse) {
            false
        } else if is(RuleClass::Secret) {
            self.approver.count_attempt(&attempt) >= SECRET_ASKS_FROM
        } else {
            true
        };
        if !asks {
            return Err(refused);
        }
        if self.approver.away() {
            self.file_question(rule, tool, &subject, reason);
            log_decision(rule, &attempt, "away: refused, filed in the Inbox");
            return Err(refused);
        }
        let Some(bridge) = self.bridge.clone() else {
            log_decision(rule, &attempt, "no question channel: refused");
            return Err(refused);
        };
        let home = self.cx.read().unwrap_or_else(PoisonError::into_inner).home.clone();
        let offers_session = !is(RuleClass::Secret) && !rules().any(takes_everything);
        let key = Key {
            tool: GRANT_TOOL.to_owned(),
            // The text as written: a line break where the granted command had a space (after a `#`, say) is another command.
            pattern: format!("{rule} {tool} {subject}"),
        };
        let req = AskRequest {
            tool: tool.to_owned(),
            pattern: key.pattern.clone(),
            summary: format!("{tool} `{subject}` ({rule})"),
            detail: question_detail(call, &subject, &home),
            offers_session,
            // Nothing is known about an unread command, and a whole home folder does not come back: Enter alone must not allow it.
            deny_focused: is(RuleClass::Unread) || rules().any(takes_everything),
            rule: Some(spoken_rule(rule, also).to_owned()),
        };
        let answer = self.approver.guard_ask(key, req, bridge.as_ref()).await;
        match answer {
            Answer::AllowOnce => {
                log_decision(rule, &attempt, "allow once");
                self.allowed_calls().insert(id.to_owned());
                Ok(())
            }
            Answer::AllowSession => {
                log_decision(rule, &attempt, "allow for this session");
                self.allowed_calls().insert(id.to_owned());
                Ok(())
            }
            Answer::Deny => {
                log_decision(rule, &attempt, "deny");
                Err(refused)
            }
            Answer::TimedOut(wait) => {
                log_decision(rule, &attempt, "no answer");
                Err(format!("no answer within {} s: {refused}", wait.as_secs()))
            }
        }
    }

    /// Files the refused question of a call nobody could answer in the session's Inbox (see [`InboxSink`]).
    fn file_question(&self, rule: &str, tool: &str, subject: &str, reason: &str) {
        let Some(inbox) = &self.inbox else { return };
        let text = format!(
            "The command guard blocked {tool} `{subject}` ({rule}: {reason}) and did not run it: away mode is on, so nobody \
             could answer. Ask the user when they are back, or ask them to run it."
        );
        if let Err(e) = inbox(text) {
            crate::ext_host::log_line(&format!("guard: the Inbox question for {rule} was not filed: {e}"));
        }
    }

    /// Files an Inbox question for a call that needed approval while away mode was on. Away mode off: nothing to file,
    /// the answer was the operator's own.
    fn file_unasked(&self, tool: &str, refused: &str) {
        let Some(inbox) = self.inbox.as_ref().filter(|_| self.approver.away()) else {
            return;
        };
        if let Err(e) = inbox(format!("A {tool} call did not run. {}", self.redact(refused))) {
            crate::ext_host::log_line(&format!("approval: the Inbox question for {tool} was not filed: {e}"));
        }
    }

    fn allowed_calls(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.allowed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Redacts the text and details of `out`, then runs the extra members' `after` in order.
    fn after_all(&self, tool: &str, mut out: ToolOutput) -> ToolOutput {
        self.learn_credentials();
        if self.settings().mode != SecretMode::Off {
            let secrets = self.secrets.read().unwrap_or_else(PoisonError::into_inner);
            out.content.iter_mut().for_each(|block| redact_block(&secrets, block));
            if let Some(details) = out.details.as_mut() {
                redact_value(&secrets, details);
            }
        }
        self.extra.iter().fold(out, |out, member| member.after(tool, out))
    }

    /// Redacts `text` with the known values as they are now, re-reading the working directory's and home's
    /// credential files first (so a `.env` written during the session is hidden).
    pub fn redact(&self, text: &str) -> String {
        if self.settings().mode == SecretMode::Off {
            return text.to_owned();
        }
        self.learn_credentials();
        self.secrets
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .redact(text)
            .into_owned()
    }

    /// Redacts `text`, the text or the output of a `command` the user runs themselves: as [`Self::redact`], with the values
    /// of the secret files the command names, as for a command of the agent. The guard's verdict is taken only to learn
    /// those files: the command is the user's own and is not refused.
    pub fn redact_run(&self, command: &str, text: &str) -> String {
        #[cfg(test)]
        assert!(
            !PANIC_ON_NEXT_REDACT_RUN.swap(false, std::sync::atomic::Ordering::SeqCst),
            "injected panic in redact_run"
        );
        self.verdict("bash", &serde_json::json!({ "command": command }));
        self.redact(text)
    }

    /// Redacts `text` with the secret values known now, without re-reading the credential files (see [`Self::redact`]).
    pub(crate) fn redact_known(&self, text: &str) -> String {
        if self.settings().mode == SecretMode::Off {
            return text.to_owned();
        }
        self.secrets
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .redact(text)
            .into_owned()
    }

    /// Learns the values of the credential files in the working directory and home as they are now.
    fn learn_credentials(&self) {
        let files = {
            let cx = self.cx.read().unwrap_or_else(PoisonError::into_inner);
            credential_files(&cx.cwd, &cx.home)
        };
        self.secrets
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .learn_files(&files);
    }
}

impl ToolHook for GuardHook {
    fn gate(&self, tool_call_id: &str, tool: &str, args: &Value) -> BoxFuture<'_, Result<(), String>> {
        let (id, tool, args) = (tool_call_id.to_owned(), tool.to_owned(), args.clone());
        Box::pin(async move {
            let asked = match self.verdict(&tool, &args) {
                Verdict::Allow => false,
                Verdict::Block {
                    rule,
                    reason,
                    target,
                    also,
                } => {
                    let call = BlockedCall {
                        id: &id,
                        tool: &tool,
                        args: &args,
                        rule,
                        reason: &reason,
                        target: target.as_deref(),
                        also: &also,
                    };
                    self.ask_operator(&call).await?;
                    true
                }
            };
            // A call the operator allowed in a guard question is the operator's answer: no second question for it. Only a
            // change of the agent's own files is a question of its own, which the guard's does not mention.
            if !asked || self.approver.changes_agent_file(&tool, &args) {
                let checked = self.approver.check(&tool, &args, self.bridge.as_deref()).await;
                checked.inspect_err(|refused| self.file_unasked(&tool, refused))?;
            }
            for member in &self.extra {
                member.gate(&id, &tool, &args).await?;
            }
            Ok(())
        })
    }

    fn before(&self, tool: &str, args: &Value) -> Result<(), String> {
        self.guard(tool, args)?;
        self.extra.iter().try_for_each(|member| member.before(tool, args))
    }

    /// The command guard, unless the operator allowed this call in a question (see `GuardHook::allowed`), then the
    /// extensions' members as before.
    fn before_call(&self, tool_call_id: &str, tool: &str, args: &Value) -> Result<(), String> {
        if !self.allowed_calls().remove(tool_call_id) {
            self.guard(tool, args)?;
        }
        self.extra.iter().try_for_each(|member| member.before(tool, args))
    }

    fn after(&self, tool: &str, out: ToolOutput) -> ToolOutput {
        self.after_all(tool, out)
    }
}

/// Redacts the text of one result block (text and other JSON blocks; images and calls carry no text to scrub).
fn redact_block(secrets: &LearnedSecrets, block: &mut ContentBlock) {
    match block {
        ContentBlock::Text(text) => redact_string(secrets, &mut text.text),
        ContentBlock::Other(value) => redact_value(secrets, value),
        ContentBlock::Thinking(_) | ContentBlock::Image(_) | ContentBlock::ToolCall(_) => {}
    }
}

/// Redacts every string in `value`, recursively (object keys are kept).
fn redact_value(secrets: &LearnedSecrets, value: &mut Value) {
    match value {
        Value::String(s) => redact_string(secrets, s),
        Value::Array(items) => items.iter_mut().for_each(|v| redact_value(secrets, v)),
        Value::Object(map) => map.values_mut().for_each(|v| redact_value(secrets, v)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Replaces `text` with its redacted form when a secret was found.
fn redact_string(secrets: &LearnedSecrets, text: &mut String) {
    let replaced = match secrets.redact(text) {
        Cow::Owned(new) => Some(new),
        Cow::Borrowed(_) => None,
    };
    if let Some(new) = replaced {
        *text = new;
    }
}

/// The guard for an agent working in `cwd`, in yolo mode with no bridge and no extra members: the command guard and
/// redaction only. The home directory is `$HOME` (empty when unset), and the secrets to redact are read from the
/// environment and the credential files once, here.
pub fn guard_hook(cwd: &Path) -> Arc<GuardHook> {
    composed_hook(
        cwd,
        false,
        Arc::new(Approver::new(cwd, Mode::Yolo)),
        None,
        None,
        Vec::new(),
    )
}

/// The guard for a child agent: as [`guard_hook`], and it also blocks a whole-suite test run (`test.unfiltered-suite`).
pub fn child_guard_hook(cwd: &Path) -> Arc<GuardHook> {
    composed_hook(
        cwd,
        true,
        Arc::new(Approver::new(cwd, Mode::Yolo)),
        None,
        None,
        Vec::new(),
    )
}

/// The hook of an agent working in `cwd`: the command guard (`child` also blocks a whole-suite test run), then the
/// approval gate of `approver` (an `ask` it cannot answer, with no `bridge`, is refused), then `extra` in order. The
/// guard's questions go to `bridge`; with none, or with `approver` away, a blocked call is refused, and in away mode it is
/// filed through `inbox`.
pub fn composed_hook(
    cwd: &Path,
    child: bool,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    inbox: Option<InboxSink>,
    extra: Vec<Arc<dyn ToolHook>>,
) -> Arc<GuardHook> {
    build_hook(cwd, &home_dir(), child, approver, bridge, inbox, extra)
}

/// [`composed_hook`] with the home directory given.
#[expect(
    clippy::too_many_arguments,
    reason = "the hook's parts: the working directory and home, the child flag, the approver, the question channel, the Inbox sink and the extra members"
)]
fn build_hook(
    cwd: &Path,
    home: &Path,
    child: bool,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    inbox: Option<InboxSink>,
    extra: Vec<Arc<dyn ToolHook>>,
) -> Arc<GuardHook> {
    Arc::new(GuardHook {
        cx: RwLock::new(Context {
            cwd: cwd.to_path_buf(),
            home: home.to_path_buf(),
            child,
        }),
        secrets: RwLock::new(LearnedSecrets::from_env_in(cwd, home)),
        settings: RwLock::default(),
        approver,
        bridge,
        inbox,
        allowed: Mutex::new(HashSet::new()),
        extra,
    })
}

/// A call the command guard blocked, as the question about it is made: its tool call id, its tool and arguments, and the
/// blocking rule with its reason and target (see [`Verdict::Block`]).
#[derive(Clone, Copy)]
struct BlockedCall<'a> {
    id: &'a str,
    tool: &'a str,
    args: &'a Value,
    rule: &'static str,
    reason: &'a str,
    target: Option<&'a Path>,
    /// The other rules the call breaks, with their messages.
    also: &'a [(&'static str, Cow<'static, str>)],
}

/// The grant namespace of the command guard's questions: a key `(GRANT_TOOL, "<rule> <tool> <text>")` in the approver's grants.
const GRANT_TOOL: &str = "guard";

/// The rule the question carries for voice (the dialog names them all): a secret rule must not hide another one, so the
/// first rule that is not about a secret is it, and voice asks for two accepts.
fn spoken_rule(rule: &'static str, also: &[(&'static str, Cow<'_, str>)]) -> &'static str {
    std::iter::once(rule)
        .chain(also.iter().map(|(rule, _)| *rule))
        .find(|rule| rule_class(rule) != RuleClass::Secret)
        .unwrap_or(rule)
}

/// The refusal the model gets for a blocked call.
fn refusal(rule: &str, reason: &str, also: &[(&str, Cow<'_, str>)]) -> String {
    let mut text = format!("Blocked by the command guard ({rule}): {reason}");
    for (rule, reason) in also {
        let _ = write!(text, " Also ({rule}): {reason}");
    }
    text
}

/// What the call acts on: its command, or its path.
fn subject(args: &Value) -> String {
    args.get("command")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// A command or path with its whitespace runs made one space: two attempts that differ only in spacing are the same.
fn normalised(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The dialog's detail: the command, each rule it breaks with its reason, and for a root-or-home delete what it removes.
fn question_detail(call: &BlockedCall<'_>, subject: &str, home: &Path) -> String {
    let mut lines = vec![subject.to_owned(), format!("Rule {}: {}", call.rule, call.reason)];
    if let Some(target) = call.target {
        let what = if target == Path::new("/") {
            "the filesystem root"
        } else if target == home {
            "your home folder"
        } else {
            "a folder that holds your home folder"
        };
        lines.push(format!("It deletes everything under {}: {what}.", target.display()));
    }
    let also = call.also.iter();
    lines.extend(also.map(|(rule, reason)| format!("Also in this command, rule {rule}: {reason}")));
    lines.join("\n")
}

/// One line in `spidair.log` for an operator decision on a guard question: the rule, a hash of the normalised call (the
/// command itself is not logged), what was decided, and the time.
fn log_decision(rule: &str, attempt: &str, outcome: &str) {
    let hash = Sha256::digest(attempt.as_bytes());
    let short = hash.iter().take(8).fold(String::with_capacity(16), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let at = spidair_types::ids::now_ms();
    crate::ext_host::log_line(&format!("guard {rule} call {short}: {outcome} (at {at} ms)"));
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use spidair_approve::{Answer, AskRequest};

    use super::*;

    /// Answers every question with `answer` and counts them.
    struct Counting {
        answer: Answer,
        asked: AtomicUsize,
    }

    impl AskBridge for Counting {
        fn ask(&self, _req: AskRequest) -> BoxFuture<'_, Answer> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let answer = self.answer;
            Box::pin(async move { answer })
        }
    }

    /// Records the members it is called on, as `<name>.<method>`.
    struct Recorder {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Recorder {
        fn note(&self, what: &str) {
            self.log.lock().unwrap().push(format!("{}.{what}", self.name));
        }
    }

    impl ToolHook for Recorder {
        fn gate(&self, _id: &str, _tool: &str, _args: &Value) -> BoxFuture<'_, Result<(), String>> {
            self.note("gate");
            Box::pin(async { Ok(()) })
        }

        fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
            self.note("before");
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            self.note("after");
            out
        }
    }

    fn counting(answer: Answer) -> Arc<Counting> {
        Arc::new(Counting {
            answer,
            asked: AtomicUsize::new(0),
        })
    }

    fn make_hook(mode: Mode, bridge: Option<&Arc<Counting>>, extra: Vec<Arc<dyn ToolHook>>) -> Arc<dyn ToolHook> {
        let bridge = bridge.map(|b| Arc::clone(b) as Arc<dyn AskBridge>);
        composed_hook(
            Path::new("/w"),
            false,
            Arc::new(Approver::new("/w", mode)),
            bridge,
            None,
            extra,
        )
    }

    async fn gate(hook: &dyn ToolHook, tool: &str, args: Value) -> Result<(), String> {
        hook.gate("call-1", tool, &args).await
    }

    /// Answers every question with `answer` and keeps the questions, to check what the operator is shown.
    struct Questions {
        answer: Answer,
        seen: Mutex<Vec<AskRequest>>,
    }

    impl Questions {
        fn asked(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        fn last(&self) -> AskRequest {
            self.seen.lock().unwrap().last().cloned().expect("a question was asked")
        }
    }

    impl AskBridge for Questions {
        fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
            self.seen.lock().unwrap().push(req);
            let answer = self.answer;
            Box::pin(async move { answer })
        }
    }

    /// A hook for a session in `/w` with home `/home/u`, whose questions go to a [`Questions`] bridge, and whose Inbox
    /// sink (when `inbox` is given) collects the texts it files.
    fn questioned(
        answer: Answer,
        mode: Mode,
        inbox: Option<&Arc<Mutex<Vec<String>>>>,
    ) -> (Arc<GuardHook>, Arc<Questions>) {
        let questions = Arc::new(Questions {
            answer,
            seen: Mutex::new(Vec::new()),
        });
        let sink = inbox.map(|filed| {
            let filed = Arc::clone(filed);
            Arc::new(move |text: String| {
                filed.lock().unwrap().push(text);
                Ok(())
            }) as InboxSink
        });
        let hook = build_hook(
            Path::new("/w"),
            Path::new("/home/u"),
            false,
            Arc::new(Approver::new("/w", mode)),
            Some(Arc::clone(&questions) as Arc<dyn AskBridge>),
            sink,
            Vec::new(),
        );
        (hook, questions)
    }

    /// One tool call as the agent runs it: `gate`, then `before_call` with the same call id.
    async fn run_call(hook: &dyn ToolHook, id: &str, tool: &str, args: &Value) -> Result<(), String> {
        hook.gate(id, tool, args).await?;
        hook.before_call(id, tool, args)
    }

    fn bash_call(command: &str) -> Value {
        json!({ "command": command })
    }

    /// A destructive command is put to the operator at once, with the command, the rule and its reason; allow runs it
    /// once, and the approval gate does not ask a second time for that call (Ask mode would).
    #[tokio::test]
    async fn a_destructive_command_asks_and_allow_once_runs_it_without_a_second_question() {
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Ask, None);
        run_call(hook.as_ref(), "call-1", "bash", &bash_call("git reset --hard"))
            .await
            .expect("the operator allowed it");
        assert_eq!(
            questions.asked(),
            1,
            "one question for the call, not one from the guard and one from the mode"
        );
        let shown = questions.last();
        assert_eq!(shown.tool, "bash");
        assert_eq!(shown.summary, "bash `git reset --hard` (git.reset-hard)");
        assert!(
            shown
                .detail
                .starts_with("git reset --hard\nRule git.reset-hard: git reset --hard destroys"),
            "{}",
            shown.detail
        );
        assert!(shown.offers_session && !shown.deny_focused, "{shown:?}");
        run_call(hook.as_ref(), "call-2", "bash", &bash_call("git reset --hard"))
            .await
            .expect("a second call is a second question, not the first call's answer");
        assert_eq!(questions.asked(), 2, "allow once is for one call");
    }

    /// One answer allows the whole command, so the question is about the worst of it and lists the rest.
    #[tokio::test]
    async fn a_question_about_several_rules_is_about_the_worst_and_names_all() {
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Ask, None);
        run_call(hook.as_ref(), "call-1", "bash", &bash_call("git stash drop; rm -rf ~"))
            .await
            .expect("allowed");
        let shown = questions.last();
        assert!(shown.deny_focused && !shown.offers_session, "{shown:?}");
        assert!(
            shown.summary.ends_with("(rm.recursive-force-root-or-home)"),
            "{}",
            shown.summary
        );
        for part in [": your home folder.", "Also in this command, rule git.stash-drop: "] {
            assert!(shown.detail.contains(part), "{}", shown.detail);
        }
        // A secret in it keeps its two refusals.
        let err = run_call(
            hook.as_ref(),
            "call-2",
            "bash",
            &bash_call("git reset --hard; cat .env"),
        )
        .await
        .expect_err("refused");
        assert!(
            err.contains("(secret.file)") && err.contains("Also (git.reset-hard)"),
            "{err}"
        );
        assert_eq!(questions.asked(), 1);
    }

    /// What does not come back on another computer is asked about like the home folder here: it says what goes, and one Enter does
    /// not allow it. A force push there offers the session, as one here does.
    #[tokio::test]
    async fn a_remote_delete_of_a_home_folder_is_asked_with_deny_first() {
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Yolo, None);
        let command = "ssh node 'rm -rf ~'";
        run_call(hook.as_ref(), "call-1", "bash", &bash_call(command))
            .await
            .expect("allowed");
        let shown = questions.last();
        assert!(shown.deny_focused && !shown.offers_session, "{shown:?}");
        assert!(shown.detail.starts_with(command), "{}", shown.detail);
        assert!(
            shown.detail.ends_with("It deletes the home folder there."),
            "{}",
            shown.detail
        );
        run_call(
            hook.as_ref(),
            "call-2",
            "bash",
            &bash_call("ssh node 'cd x && git push -f'"),
        )
        .await
        .expect("allowed");
        let shown = questions.last();
        assert!(!shown.deny_focused && shown.offers_session, "{shown:?}");
        run_call(hook.as_ref(), "call-3", "bash", &bash_call("ssh node 'rm -rf ~/build'"))
            .await
            .expect("runs");
        assert_eq!(questions.asked(), 2, "their own clean-up is not asked about");
    }

    /// Deny refuses the call with the guard's refusal text, as the refusal was before the question.
    #[tokio::test]
    async fn deny_returns_the_guards_refusal_as_today() {
        let (hook, questions) = questioned(Answer::Deny, Mode::Ask, None);
        let err = run_call(hook.as_ref(), "call-1", "bash", &bash_call("git reset --hard"))
            .await
            .expect_err("refused");
        assert_eq!(
            err,
            "Blocked by the command guard (git.reset-hard): git reset --hard destroys uncommitted changes. Use 'git stash' first."
        );
        assert_eq!(questions.asked(), 1);
    }

    /// A dialog nobody answers in time says so: the wait is named, and the refusal is not a denial by the user.
    #[tokio::test]
    async fn a_timed_out_question_says_no_answer_within_the_wait() {
        let (hook, _questions) = questioned(Answer::TimedOut(Duration::from_secs(30)), Mode::Ask, None);
        let err = run_call(hook.as_ref(), "call-1", "bash", &bash_call("git reset --hard"))
            .await
            .expect_err("refused");
        assert!(
            err.starts_with("no answer within 30 s: Blocked by the command guard (git.reset-hard): "),
            "{err}"
        );
        assert!(!err.contains("Denied by the user"), "{err}");
    }

    /// "Allow for this session" keeps the rule and the command as written: the same text runs without a question, any
    /// other text asks again, also one that differs only in a line break (which can end a comment).
    #[tokio::test]
    async fn allow_for_this_session_keeps_the_rule_and_the_command_as_written() {
        let (hook, questions) = questioned(Answer::AllowSession, Mode::Ask, None);
        let granted = bash_call("git reset --hard # then rm -rf ~/data");
        run_call(hook.as_ref(), "call-1", "bash", &granted)
            .await
            .expect("allowed");
        run_call(hook.as_ref(), "call-2", "bash", &granted)
            .await
            .expect("the same command runs under the session grant");
        assert_eq!(questions.asked(), 1);
        let broken = bash_call("git reset --hard #\nthen rm -rf ~/data");
        run_call(hook.as_ref(), "call-3", "bash", &broken)
            .await
            .expect("allowed again");
        assert_eq!(questions.asked(), 2, "the line break makes another command");
    }

    /// The home folder and the filesystem root are asked with what they delete, the question starts on Deny, and no
    /// session grant is offered.
    #[tokio::test]
    async fn deleting_the_home_folder_or_the_root_starts_on_deny_and_offers_no_session() {
        let (hook, questions) = questioned(Answer::Deny, Mode::Ask, None);
        run_call(hook.as_ref(), "call-1", "bash", &bash_call("rm -rf ~"))
            .await
            .expect_err("denied");
        let home = questions.last();
        assert!(home.deny_focused && !home.offers_session, "{home:?}");
        // The path is checked by its components in spidair-guard's tests: the text names it with the host's separators, so
        // here the question is checked by what it says it deletes.
        assert!(home.detail.contains("It deletes everything under "), "{}", home.detail);
        assert!(home.detail.contains(": your home folder."), "{}", home.detail);
        run_call(hook.as_ref(), "call-2", "bash", &bash_call("rm -rf /"))
            .await
            .expect_err("denied");
        let root = questions.last();
        assert!(root.detail.contains(": the filesystem root."), "{}", root.detail);
    }

    /// A secret is refused on its first two identical tries, asked on the third, and the answer is not remembered: the
    /// normalised call counts, and no session grant is offered.
    #[tokio::test]
    async fn a_secret_is_refused_twice_then_asked_on_the_third_identical_try() {
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Ask, None);
        for id in ["call-1", "call-2"] {
            let err = run_call(hook.as_ref(), id, "bash", &bash_call("cat .env"))
                .await
                .expect_err("refused");
            assert!(err.starts_with("Blocked by the command guard (secret.file)"), "{err}");
        }
        assert_eq!(
            questions.asked(),
            0,
            "the first two tries are refused without a question"
        );
        run_call(hook.as_ref(), "call-3", "bash", &bash_call("cat  .env"))
            .await
            .expect("the operator allowed the third try");
        assert_eq!(questions.asked(), 1);
        assert!(!questions.last().offers_session, "a secret offers no session grant");
        run_call(hook.as_ref(), "call-4", "bash", &bash_call("cat .env"))
            .await
            .expect("allowed once: the fourth try asks again and gets allowed again");
        assert_eq!(questions.asked(), 2, "the answer is not remembered");
    }

    /// The two refusals before a question are counted for each command: another command starts its own count.
    #[tokio::test]
    async fn another_secret_command_starts_its_own_count_of_tries() {
        let (hook, questions) = questioned(Answer::Deny, Mode::Ask, None);
        for (id, command) in [
            ("call-1", "cat .env"),
            ("call-2", "cat .env"),
            ("call-3", "cat .env.local"),
        ] {
            run_call(hook.as_ref(), id, "bash", &bash_call(command))
                .await
                .expect_err("refused");
        }
        assert_eq!(questions.asked(), 0, "the first try of the second command asks nothing");
    }

    /// What the operator decided about a question is one line in `spidair.log`, without the command.
    #[tokio::test]
    async fn a_decision_on_a_question_is_logged_without_the_command() {
        let log = crate::ext_host::tests::test_log();
        let (hook, _questions) = questioned(Answer::Deny, Mode::Ask, None);
        run_call(
            hook.as_ref(),
            "call-1",
            "bash",
            &bash_call("rm -rf /srv/only-in-this-log-test"),
        )
        .await
        .expect_err("denied");
        let written = std::fs::read_to_string(log).expect("the log");
        let lines: Vec<&str> = written
            .lines()
            .filter(|line| line.contains("spidair: guard "))
            .collect();
        assert!(lines.iter().any(|line| line.contains(": deny (at ")), "{written}");
        assert!(!written.contains("only-in-this-log-test"), "{written}");
    }

    /// A secret the operator denies on the third try is refused, and the question comes again on the next try.
    #[tokio::test]
    async fn a_denied_secret_question_is_refused_and_asked_again_on_the_next_try() {
        let (hook, questions) = questioned(Answer::Deny, Mode::Ask, None);
        for id in ["call-1", "call-2", "call-3", "call-4"] {
            run_call(hook.as_ref(), id, "bash", &bash_call("cat .env"))
                .await
                .expect_err("refused");
        }
        assert_eq!(questions.asked(), 2, "asked on the third and the fourth try");
    }

    /// Away mode: nobody can answer, so the call is refused without a question, and the Inbox gets a question that names
    /// the command and the rule. A secret's first two tries file nothing.
    #[tokio::test]
    async fn away_mode_refuses_and_files_an_inbox_question_naming_the_command_and_rule() {
        let filed = Arc::new(Mutex::new(Vec::new()));
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Ask, Some(&filed));
        hook.approver.away_latch().store(true, Ordering::SeqCst);
        run_call(hook.as_ref(), "call-1", "bash", &bash_call("git reset --hard"))
            .await
            .expect_err("refused");
        assert_eq!(questions.asked(), 0, "nobody is asked while away");
        let texts = filed.lock().unwrap().clone();
        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(
            texts[0].contains("`git reset --hard`") && texts[0].contains("git.reset-hard"),
            "{}",
            texts[0]
        );
        for id in ["call-2", "call-3"] {
            run_call(hook.as_ref(), id, "bash", &bash_call("cat .env"))
                .await
                .expect_err("refused");
        }
        assert_eq!(
            filed.lock().unwrap().len(),
            1,
            "a secret's first two tries file nothing"
        );
        run_call(hook.as_ref(), "call-4", "bash", &bash_call("cat .env"))
            .await
            .expect_err("refused on the third try too, while away");
        let texts = filed.lock().unwrap().clone();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts[1].contains("`cat .env`") && texts[1].contains("secret.file"),
            "{}",
            texts[1]
        );
    }

    /// Away mode: an approval (not only a guard question) is refused at once, and the Inbox names the call.
    #[tokio::test]
    async fn away_mode_files_an_inbox_question_for_an_approval_too() {
        let filed = Arc::new(Mutex::new(Vec::new()));
        let (hook, questions) = questioned(Answer::Deny, Mode::Ask, Some(&filed));
        run_call(hook.as_ref(), "call-1", "bash", &bash_call("rm x"))
            .await
            .expect_err("denied by the operator");
        assert_eq!(filed.lock().unwrap().len(), 0, "the operator answered: nothing to file");
        hook.approver.away_latch().store(true, Ordering::SeqCst);
        let refused = run_call(hook.as_ref(), "call-2", "bash", &bash_call("rm y"))
            .await
            .expect_err("refused");
        assert!(refused.starts_with("Away mode is on"), "{refused}");
        assert_eq!(questions.asked(), 1, "nobody is asked while away");
        let texts = filed.lock().unwrap().clone();
        assert!(texts.len() == 1 && texts[0].contains("`rm y`"), "{texts:?}");
    }

    /// Print and rpc have no question channel: a destructive call is refused as before, and nothing is filed (away mode
    /// is off).
    #[tokio::test]
    async fn without_a_question_channel_the_call_is_refused_and_nothing_is_filed() {
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&filed);
        let hook = build_hook(
            Path::new("/w"),
            Path::new("/home/u"),
            false,
            Arc::new(Approver::new("/w", Mode::Yolo)),
            None,
            Some(Arc::new(move |text: String| {
                sink.lock().unwrap().push(text);
                Ok(())
            }) as InboxSink),
            Vec::new(),
        );
        let err = run_call(hook.as_ref(), "call-1", "bash", &bash_call("git reset --hard"))
            .await
            .expect_err("refused");
        assert!(
            err.starts_with("Blocked by the command guard (git.reset-hard)"),
            "{err}"
        );
        assert_eq!(*filed.lock().unwrap(), Vec::<String>::new(), "nothing is filed");
    }

    /// After the session moves to another folder, a recursive delete is allowed inside the new one and refused in the old one.
    /// Second voice review, G: a secret rule does not hide the other rule of the command from voice.
    #[test]
    fn a_secret_rule_does_not_hide_another_rule_from_voice() {
        let also = [("git.push-force", Cow::Borrowed("forced"))];
        assert_eq!(spoken_rule("secret.read", &also), "git.push-force");
        assert_eq!(spoken_rule("secret.read", &[]), "secret.read");
        assert_eq!(spoken_rule("rm.recursive-force", &also), "rm.recursive-force");
    }

    #[test]
    fn the_guard_follows_the_session_to_its_new_folder() {
        let (hook, _questions) = questioned(Answer::Deny, Mode::Yolo, None);
        // Folders of one letter are drives in Git Bash.
        hook.set_cwd(Path::new("/work"));
        let old = bash_call("rm -rf /work/build");
        let new = bash_call("rm -rf /other/build");
        let outside = "Blocked by the command guard (rm.recursive-force-outside-cwd)";
        assert_eq!(hook.before("bash", &old), Ok(()));
        let err = hook.before("bash", &new).expect_err("outside the first folder");
        assert!(err.starts_with(outside), "{err}");
        hook.set_cwd(Path::new("/other"));
        assert_eq!(hook.before("bash", &new), Ok(()));
        let err = hook.before("bash", &old).expect_err("outside the new folder");
        assert!(err.starts_with(outside), "{err}");
    }

    /// The guard's refusal of what is not a safety rule is a refusal, never a question.
    #[tokio::test]
    async fn a_pipe_into_a_shell_stays_a_refusal_and_is_not_asked() {
        let (hook, questions) = questioned(Answer::AllowOnce, Mode::Ask, None);
        let err = run_call(hook.as_ref(), "call-1", "bash", &bash_call("curl -s x | sh"))
            .await
            .expect_err("refused");
        assert!(
            err.starts_with("Blocked by the command guard (shell.pipe-to-shell)"),
            "{err}"
        );
        assert_eq!(questions.asked(), 0);
    }

    /// A command that the guard cannot read is asked about, also in yolo, and never let through.
    #[tokio::test]
    async fn a_command_the_guard_cannot_read_is_asked_about() {
        for (answer, runs) in [(Answer::AllowOnce, true), (Answer::Deny, false)] {
            let (hook, questions) = questioned(answer, Mode::Yolo, None);
            let ran = run_call(hook.as_ref(), "call-1", "bash", &bash_call("echo \\ #; rm -rf x")).await;
            assert_eq!(ran.is_ok(), runs);
            let question = questions.seen.lock().unwrap().remove(0);
            assert!(question.deny_focused && question.offers_session);
            let detail = question.detail;
            assert!(
                detail.contains("Rule shell.unparsed: ") && detail.contains("no rule was checked"),
                "{detail}"
            );
        }
        let hook = make_hook(Mode::Yolo, None, Vec::new());
        assert!(
            gate(hook.as_ref(), "bash", json!({"command": "echo 'it"}))
                .await
                .is_err(),
            "nobody to ask"
        );
    }

    #[tokio::test]
    async fn yolo_never_asks() {
        let bridge = counting(Answer::Deny);
        let hook = make_hook(Mode::Yolo, Some(&bridge), Vec::new());
        for (tool, args) in [
            ("bash", json!({"command": "rm x"})),
            ("edit", json!({"path": "a.rs"})),
            ("subagent", json!({})),
        ] {
            assert!(gate(hook.as_ref(), tool, args).await.is_ok(), "{tool}");
        }
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 0);
    }

    /// An edit of the agent's own `models.json` asks even in yolo, where nothing else does; an edit elsewhere does not.
    #[tokio::test]
    async fn an_edit_of_the_agent_models_file_asks_even_in_yolo() {
        let bridge = counting(Answer::Deny);
        let approver = Arc::new(
            Approver::new("/w", Mode::Yolo).with_agent_dir("/home/u/.config/spidair/agent", Some("/home/u".into())),
        );
        let hook = composed_hook(
            Path::new("/w"),
            false,
            approver,
            Some(Arc::clone(&bridge) as Arc<dyn AskBridge>),
            None,
            Vec::new(),
        );
        let edit = json!({"path": "/home/u/.config/spidair/agent/models.json", "edits": []});
        let refused = gate(hook.as_ref(), "edit", edit).await.expect_err("refused");
        assert!(
            refused.starts_with("Denied by the user: edit `/home/u/.config/spidair/agent/models.json`"),
            "{refused}"
        );
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 1);
        assert!(
            gate(hook.as_ref(), "edit", json!({"path": "src/main.rs", "edits": []}))
                .await
                .is_ok()
        );
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 1, "an edit elsewhere runs in yolo");
    }

    #[tokio::test]
    async fn write_asks_for_mutating_bash_and_other_tools_only() {
        let bridge = counting(Answer::AllowOnce);
        let hook = make_hook(Mode::Write, Some(&bridge), Vec::new());
        assert!(gate(hook.as_ref(), "edit", json!({"path": "a.rs"})).await.is_ok());
        assert!(
            gate(hook.as_ref(), "bash", json!({"command": "git status"}))
                .await
                .is_ok()
        );
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 0, "edits and read-only shell run");
        assert!(gate(hook.as_ref(), "bash", json!({"command": "rm x"})).await.is_ok());
        assert!(gate(hook.as_ref(), "subagent", json!({})).await.is_ok());
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_refused_question_refuses_the_call() {
        let bridge = counting(Answer::Deny);
        let hook = make_hook(Mode::Ask, Some(&bridge), Vec::new());
        let err = gate(hook.as_ref(), "bash", json!({"command": "rm x"}))
            .await
            .expect_err("refused");
        assert!(err.starts_with("Denied by the user: bash `rm x`"), "{err}");
    }

    #[tokio::test]
    async fn an_ask_without_a_bridge_is_refused_with_the_reason() {
        let hook = make_hook(Mode::Ask, None, Vec::new());
        let err = gate(hook.as_ref(), "bash", json!({"command": "rm x"}))
            .await
            .expect_err("refused");
        assert!(err.starts_with("Blocked by approval mode ask"), "{err}");
    }

    #[tokio::test]
    async fn extra_members_run_after_the_gate_and_after_runs_them_in_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let first: Arc<dyn ToolHook> = Arc::new(Recorder {
            name: "first",
            log: Arc::clone(&log),
        });
        let second: Arc<dyn ToolHook> = Arc::new(Recorder {
            name: "second",
            log: Arc::clone(&log),
        });
        let bridge = counting(Answer::Deny);
        let hook = make_hook(Mode::Ask, Some(&bridge), vec![first, second]);
        assert!(gate(hook.as_ref(), "bash", json!({"command": "rm x"})).await.is_err());
        assert!(log.lock().unwrap().is_empty(), "a refused call reaches no member");
        let bridge = counting(Answer::AllowOnce);
        let hook = make_hook(Mode::Ask, Some(&bridge), hook_members(&log));
        assert!(gate(hook.as_ref(), "bash", json!({"command": "rm x"})).await.is_ok());
        assert_eq!(*log.lock().unwrap(), ["first.gate", "second.gate"]);
        hook.before("bash", &json!({"command": "rm x"})).expect("before");
        hook.after("bash", ToolOutput::text("out"));
        assert_eq!(
            *log.lock().unwrap(),
            [
                "first.gate",
                "second.gate",
                "first.before",
                "second.before",
                "first.after",
                "second.after"
            ]
        );
    }

    fn hook_members(log: &Arc<Mutex<Vec<String>>>) -> Vec<Arc<dyn ToolHook>> {
        ["first", "second"]
            .map(|name| {
                Arc::new(Recorder {
                    name,
                    log: Arc::clone(log),
                }) as Arc<dyn ToolHook>
            })
            .into()
    }

    #[test]
    fn yolo_guard_hooks_keep_the_guard_and_redaction() {
        let hook = guard_hook(Path::new("/w"));
        assert!(hook.before("bash", &json!({"command": "rm -rf /"})).is_err());
        assert!(hook.before("bash", &json!({"command": "rm x"})).is_ok());
        let child = child_guard_hook(Path::new("/w"));
        assert!(child.before("bash", &json!({"command": "rm x"})).is_ok());
        // A made-up token in GitLab's format: both hooks hide it from the model.
        let token = format!("glpat-{}", "a1B2c3D4e5F6g7H8i9J0");
        for hook in [hook, child] {
            let out = hook.after("read", ToolOutput::text(format!("found {token}")));
            let shown = out.content.iter().filter_map(ContentBlock::as_text).collect::<String>();
            assert!(!shown.contains(&token), "the model sees {shown}");
            assert!(shown.starts_with("found [REDACTED:"), "{shown}");
        }
    }
}

/// The hook end to end: what `after` returns is what the model receives, so a secret in a tool result is hidden there.
#[cfg(test)]
mod leak_tests {
    use super::*;
    use base64::Engine as _;
    use spidair_types::ContentBlock;
    use std::hash::{BuildHasher, Hasher, RandomState};

    const ALNUM: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz";
    const HEX: &str = "0123456789abcdef";

    /// `n` characters of `alphabet` after `prefix`, chosen afresh on each run (fake).
    fn fake(prefix: &str, n: usize, alphabet: &str) -> String {
        let set: Vec<char> = alphabet.chars().collect();
        let mut out = String::from(prefix);
        for i in 0..n {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(i);
            out.push(set[usize::try_from(h.finish() % set.len() as u64).unwrap_or(0)]);
        }
        out
    }

    fn text_of(out: &ToolOutput) -> String {
        out.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // A `.env` written during the session, and provider-format tokens in a tool result: the result the model gets holds
    // none of them, in clear, base64, or spread out.
    #[test]
    fn hook_scrubs_what_the_model_gets() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let hook = build_hook(
            &repo,
            &home,
            false,
            Arc::new(Approver::new(&repo, Mode::Yolo)),
            None,
            None,
            Vec::new(),
        );

        let db = fake("", 20, ALNUM);
        std::fs::write(repo.join(".env"), format!("DB_PASSWORD={db}\n")).unwrap();
        let gitlab = fake("glpat-", 20, ALNUM);
        let hf = fake("hf_", 34, LETTERS);
        let discord = format!("{}.{}.{}", fake("", 24, ALNUM), fake("", 6, ALNUM), fake("", 27, ALNUM));
        let spaced = db.chars().map(String::from).collect::<Vec<_>>().join(" ");
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("DB_PASSWORD={db}\n"));
        let text = format!("{gitlab}\nhf {hf}\nDISCORD_TOKEN={discord}\nDB {db}\nspaced {spaced}\nb64 {b64}");
        let mut result = ToolOutput::text(text.clone());
        result.details = Some(serde_json::json!({ "stdout": text }));

        let out = hook.after("bash", result);
        let shown = text_of(&out);
        let details = out.details.as_ref().map(Value::to_string).unwrap_or_default();
        for secret in [&gitlab, &hf, &discord, &db, &spaced, &b64] {
            assert!(!shown.contains(secret.as_str()), "the model sees {secret}");
            assert!(!details.contains(secret.as_str()), "details carry {secret}");
        }
        assert!(shown.contains("[REDACTED:"), "{shown}");
    }

    /// `redact_known` hides a known value with the secrets learned and returns the text as it is when the mode is off.
    #[test]
    fn redact_known_hides_known_values_unless_off() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let hook = build_hook(
            &repo,
            &home,
            false,
            Arc::new(Approver::new(&repo, Mode::Yolo)),
            None,
            None,
            Vec::new(),
        );
        let db = fake("", 20, ALNUM);
        std::fs::write(repo.join(".env"), format!("DB_PASSWORD={db}\n")).unwrap();
        let text = format!("found {db}");
        let _ = hook.redact("");
        let hidden = hook.redact_known(&text);
        assert!(!hidden.contains(&db), "{hidden}");
        assert!(hidden.contains("[REDACTED:"), "{hidden}");
        hook.use_secret_settings(GuardSettings {
            mode: SecretMode::Off,
            ..GuardSettings::default()
        });
        assert_eq!(hook.redact_known(&text), text);
    }

    // A value in a `.env` that exists only after the hook was built is scrubbed from the next result on.
    #[test]
    fn a_value_written_mid_session_is_scrubbed_from_the_next_result() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let hook = build_hook(
            &repo,
            &home,
            false,
            Arc::new(Approver::new(&repo, Mode::Yolo)),
            None,
            None,
            Vec::new(),
        );
        let before = hook.after("read", ToolOutput::text("nothing secret"));
        assert_eq!(text_of(&before), "nothing secret");

        let token = fake("", 24, ALNUM);
        std::fs::write(repo.join(".env.local"), format!("API_TOKEN={token}\n")).unwrap();
        let out = hook.after("read", ToolOutput::text(format!("value {token}")));
        assert!(!text_of(&out).contains(&token), "{}", text_of(&out));
    }

    /// The forms a known value can take in a result: raw, base64, spaced out, and reversed.
    fn shown_forms(value: &str) -> Vec<String> {
        vec![
            value.to_owned(),
            base64::engine::general_purpose::STANDARD.encode(value),
            value.chars().map(String::from).collect::<Vec<_>>().join(" "),
            value.chars().rev().collect(),
        ]
    }

    /// A hook for a session in `dir/repo` (a repo, no secrets of its own) with `dir/home` as home.
    fn session_hook(dir: &Path) -> Arc<GuardHook> {
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        build_hook(
            &repo,
            &home,
            false,
            Arc::new(Approver::new(&repo, Mode::Yolo)),
            None,
            None,
            Vec::new(),
        )
    }

    /// Writes a fake `.env` into `outside` with an AWS secret key, a 32-hex token and an `sk-` key, and returns them.
    fn outside_env(outside: &Path) -> [String; 3] {
        let aws = fake("", 40, ALNUM);
        let twilio = fake("", 32, HEX);
        let openai = fake("sk-", 32, ALNUM);
        std::fs::create_dir_all(outside).unwrap();
        std::fs::write(
            outside.join(".env"),
            format!("AWS_SECRET_ACCESS_KEY={aws}\nTWILIO_AUTH_TOKEN={twilio}\nOPENAI_API_KEY={openai}\n"),
        )
        .unwrap();
        [aws, twilio, openai]
    }

    // A `.env` outside the session's working directory is learned from the call that reads it through a `cd` and a
    // run-time file name: the output holds no value in any form.
    #[test]
    fn a_secret_file_outside_the_cwd_is_learned_from_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let hook = session_hook(dir.path());
        let outside = dir.path().join("outside");
        let values = outside_env(&outside);
        let command = format!("cd {} && f=$(printf '.%s' env); cut -d= -f2- \"$f\"", outside.display());
        let args = serde_json::json!({ "command": command });
        hook.before("bash", &args).expect("the call runs");

        let printed: Vec<String> = values.iter().flat_map(|v| shown_forms(v)).collect();
        let mut result = ToolOutput::text(printed.join("\n"));
        result.details = Some(serde_json::json!({ "stdout": printed.join("\n") }));
        let out = hook.after("bash", result);
        let shown = text_of(&out);
        let details = out.details.as_ref().map(Value::to_string).unwrap_or_default();
        for form in &printed {
            assert!(!shown.contains(form.as_str()), "the model sees a known value in a form");
            assert!(
                !details.contains(form.as_str()),
                "details carry a known value in a form"
            );
        }
        assert!(shown.contains("[REDACTED:"), "{shown}");
    }

    // A call that only names `<dir>/notes.txt` learns the `.env` of that directory, which it does not read.
    #[test]
    fn a_call_that_names_a_file_learns_its_directory_env() {
        let dir = tempfile::tempdir().unwrap();
        let hook = session_hook(dir.path());
        let outside = dir.path().join("outside");
        let [aws, _, _] = outside_env(&outside);
        let args = serde_json::json!({ "command": format!("cat {}/notes.txt", outside.display()) });
        hook.before("bash", &args).expect("the call runs");
        let out = hook.after("bash", ToolOutput::text(format!("notes: {aws}")));
        assert!(!text_of(&out).contains(&aws), "{}", text_of(&out));
    }

    // A blocked read of a secret file still teaches its values: the next dynamic read of it is covered.
    #[test]
    fn a_blocked_read_of_a_secret_file_teaches_its_values() {
        let dir = tempfile::tempdir().unwrap();
        let hook = session_hook(dir.path());
        let outside = dir.path().join("outside");
        let [aws, _, _] = outside_env(&outside);
        let args = serde_json::json!({ "path": outside.join(".env").display().to_string() });
        assert!(hook.before("read", &args).is_err(), "the read is blocked");
        let out = hook.after("bash", ToolOutput::text(format!("leaked {aws}")));
        assert!(!text_of(&out).contains(&aws), "{}", text_of(&out));
    }
}
