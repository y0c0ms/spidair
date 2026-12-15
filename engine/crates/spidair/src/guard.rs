//! The tool hook of one agent, as [`spidair_agent::ToolHook`]. Per call, in order: the command guard (`spidair_guard::check`,
//! first in `gate` too, so a blocked command never reaches the user); the approval gate (`spidair_approve`, which asks
//! through the bridge); the extra members, after the gate, in the order given (the checkpoint hook goes there). Results
//! are redacted (`spidair_guard::Redactor`), then the extra members' `after` run in order.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_approve::{Approver, AskBridge, Mode};
use spidair_guard::{Context, Redactor, Verdict, check};
use spidair_types::{BoxFuture, ContentBlock, ToolOutput};

/// The members of one agent's hook (see the module docs).
pub struct GuardHook {
    cx: RwLock<Context>,
    redactor: Redactor,
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
    extra: Vec<Arc<dyn ToolHook>>,
}

impl GuardHook {
    /// Moves the guard to the workspace `cwd`: its path checks are against the folder in place from the next call on.
    pub fn set_cwd(&self, cwd: &Path) {
        self.cx.write().unwrap_or_else(PoisonError::into_inner).cwd = cwd.to_path_buf();
    }

    /// The command guard's refusal for the call, if it has one.
    fn guard(&self, tool: &str, args: &Value) -> Result<(), String> {
        let cx = self.cx.read().unwrap_or_else(PoisonError::into_inner);
        match check(tool, args, &cx) {
            Verdict::Allow => Ok(()),
            Verdict::Block { rule, reason } => Err(format!("Blocked by the command guard ({rule}): {reason}")),
        }
    }

    /// Redacts the text and details of `out`, then runs the extra members' `after` in order.
    fn after_all(&self, tool: &str, mut out: ToolOutput) -> ToolOutput {
        for block in &mut out.content {
            match block {
                ContentBlock::Text(text) => redact_string(&self.redactor, &mut text.text),
                ContentBlock::Other(value) => self.redact_value(value),
                ContentBlock::Thinking(_) | ContentBlock::Image(_) | ContentBlock::ToolCall(_) => {}
            }
        }
        if let Some(details) = out.details.as_mut() {
            self.redact_value(details);
        }
        self.extra.iter().fold(out, |out, member| member.after(tool, out))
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

impl GuardHook {
    /// Redacts every string in `value`, recursively (object keys are kept).
    fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(s) => redact_string(&self.redactor, s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.redact_value(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.redact_value(v)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

/// Replaces `text` with its redacted form when a secret was found.
fn redact_string(redactor: &Redactor, text: &mut String) {
    let replaced = match redactor.redact(text) {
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
    let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
    Arc::new(GuardHook {
        cx: RwLock::new(Context {
            cwd: cwd.to_path_buf(),
            home,
            child,
        }),
        redactor: Redactor::from_env(),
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
