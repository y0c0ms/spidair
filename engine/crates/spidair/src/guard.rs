//! The tool hook of one agent, as [`spidair_agent::ToolHook`]. Per call, in order: the command guard (`spidair_guard::check`,
//! first in `gate` too, so a blocked command never reaches the user); the approval gate (`spidair_approve`, which asks
//! through the bridge); the extra members, after the gate, in the order given (the checkpoint hook goes there). Results
//! are redacted (`spidair_guard::learned::LearnedSecrets`), then the extra members' `after` run in order. The redaction is
//! the one the model gets: the result is scrubbed before it enters the conversation. Before each result the credential
//! files of the working directory and home are read again, so a value written to a `.env` during the session is
//! scrubbed from that result on. A call also teaches the known values the credential files of the directories it names
//! and the secret files its rules look at, before it runs, so a secret file outside the working directory is scrubbed too.

use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_approve::{Approver, AskBridge, Mode};
use spidair_guard::learned::LearnedSecrets;
use spidair_guard::redact::{credential_files, home_dir, referenced_credential_files};
use spidair_guard::{Context, Verdict, check_noting, referenced_dirs};
use spidair_types::{BoxFuture, ContentBlock, ToolOutput};

/// The members of one agent's hook (see the module docs).
pub struct GuardHook {
    cx: RwLock<Context>,
    /// The known secret values (environment, credential files), learned again before each result.
    secrets: RwLock<LearnedSecrets>,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    extra: Vec<Arc<dyn ToolHook>>,
}

impl GuardHook {
    /// Moves the guard to the workspace `cwd`: its path checks are against the folder in place from the next call on.
    pub fn set_cwd(&self, cwd: &Path) {
        self.cx.write().unwrap_or_else(PoisonError::into_inner).cwd = cwd.to_path_buf();
    }

    /// The command guard's refusal for the call, if it has one. The call first teaches the known values the secret files
    /// it names (blocked or not) and the credential files of the directories it names.
    fn guard(&self, tool: &str, args: &Value) -> Result<(), String> {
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
        match verdict {
            Verdict::Allow => Ok(()),
            Verdict::Block { rule, reason } => Err(format!("Blocked by the command guard ({rule}): {reason}")),
        }
    }

    /// Redacts the text and details of `out`, then runs the extra members' `after` in order.
    fn after_all(&self, tool: &str, mut out: ToolOutput) -> ToolOutput {
        self.learn_credentials();
        {
            let secrets = self.secrets.read().unwrap_or_else(PoisonError::into_inner);
            out.content.iter_mut().for_each(|block| redact_block(&secrets, block));
            if let Some(details) = out.details.as_mut() {
                redact_value(&secrets, details);
            }
        }
        self.extra.iter().fold(out, |out, member| member.after(tool, out))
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
            self.guard(&tool, &args)?;
            self.approver.check(&tool, &args, self.bridge.as_deref()).await?;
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
    composed_hook(cwd, false, Arc::new(Approver::new(cwd, Mode::Yolo)), None, Vec::new())
}

/// The guard for a child agent: as [`guard_hook`], and it also blocks a whole-suite test run (`test.unfiltered-suite`).
pub fn child_guard_hook(cwd: &Path) -> Arc<GuardHook> {
    composed_hook(cwd, true, Arc::new(Approver::new(cwd, Mode::Yolo)), None, Vec::new())
}

/// The hook of an agent working in `cwd`: the command guard (`child` also blocks a whole-suite test run), then the
/// approval gate of `approver` (an `ask` it cannot answer, with no `bridge`, is refused), then `extra` in order.
pub fn composed_hook(
    cwd: &Path,
    child: bool,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    extra: Vec<Arc<dyn ToolHook>>,
) -> Arc<GuardHook> {
    build_hook(cwd, &home_dir(), child, approver, bridge, extra)
}

/// [`composed_hook`] with the home directory given.
fn build_hook(
    cwd: &Path,
    home: &Path,
    child: bool,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    extra: Vec<Arc<dyn ToolHook>>,
) -> Arc<GuardHook> {
    Arc::new(GuardHook {
        cx: RwLock::new(Context {
            cwd: cwd.to_path_buf(),
            home: home.to_path_buf(),
            child,
        }),
        secrets: RwLock::new(LearnedSecrets::from_env_in(cwd, home)),
        approver,
        bridge,
        extra,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
            extra,
        )
    }

    async fn gate(hook: &dyn ToolHook, tool: &str, args: Value) -> Result<(), String> {
        hook.gate("call-1", tool, &args).await
    }

    #[tokio::test]
    async fn a_blocked_command_never_reaches_the_bridge() {
        let bridge = counting(Answer::AllowOnce);
        let hook = make_hook(Mode::Ask, Some(&bridge), Vec::new());
        let err = gate(hook.as_ref(), "bash", json!({"command": "rm -rf /"}))
            .await
            .expect_err("the guard blocks it");
        assert!(err.starts_with("Blocked by the command guard"), "{err}");
        assert!(hook.before("bash", &json!({"command": "rm -rf /"})).is_err());
        assert_eq!(bridge.asked.load(Ordering::SeqCst), 0, "the user is not asked");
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
        let out = hook.after("read", ToolOutput::text("plain"));
        assert_eq!(out.content.len(), 1);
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
