//! Hooks: the tool hook checks tool calls before they run and rewrites their results (command guard, secret
//! redaction); lifecycle hooks watch prompts, turns and sessions.

use std::sync::Arc;

use spidair_types::{BoxFuture, CancelToken, ThinkingLevel, ToolCall, ToolOutput, Usage};

/// Checks and rewrites tool calls and their results (command guard, secret redaction).
pub trait ToolHook: Send + Sync {
    /// Awaited before [`before`](Self::before) for each call that would run (the tool exists, the arguments are valid).
    /// `Err(text)` blocks the call like `before` does; the run's abort cancels the wait and the call does not run.
    /// The default allows every call (approval prompts are an implementation of this).
    fn gate(&self, _tool_call_id: &str, _tool: &str, _args: &serde_json::Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// `Err(text)` blocks the call: the tool does not run and the model gets `text` as an error result.
    fn before(&self, tool: &str, args: &serde_json::Value) -> Result<(), String>;

    /// Like [`ToolHook::before`], with the call's id. The agent calls this one. The default ignores the id and
    /// calls `before`, so existing hooks keep working; a hook that keys its state by call id (for example a loop
    /// guard that pairs a call with its result) overrides it.
    fn before_call(&self, tool_call_id: &str, tool: &str, args: &serde_json::Value) -> Result<(), String> {
        let _ = tool_call_id;
        self.before(tool, args)
    }

    /// Rewrites a tool result or background job result before it is emitted, stored or sent to the model.
    fn after(&self, tool: &str, out: ToolOutput) -> ToolOutput;

    /// Like [`ToolHook::after`], with the id of the call that gave the result (its partial results and its job's result
    /// too). The agent calls this one. The default ignores the id and calls `after`; a hook that needs to know which call
    /// this is (calls of one batch run at the same time) overrides it, together with [`ToolHook::before_call`].
    fn after_result(&self, tool_call_id: &str, tool: &str, out: ToolOutput) -> ToolOutput {
        let _ = tool_call_id;
        self.after(tool, out)
    }

    /// Called at the start of each turn (one model response and the calls it makes), in the agent's turn, before that
    /// turn's first [`ToolHook::before_call`] and before its model request. A hook that resets its per-turn state here
    /// is therefore never asked about a call of the new turn before the reset. The default does nothing.
    fn turn_start(&self) {}

    /// Called once per batch of calls (one response's calls), after every call of the batch has finished and before
    /// any call's [`ToolHook::after_call`]. `outs` are the batch's final results in call order (refused calls too), and
    /// the hook may rewrite them. The agent awaits it; the run's abort does not cut it short, so a hook that waits
    /// on a process must watch `cancel` itself. The default does nothing.
    fn after_batch<'a>(
        &'a self,
        calls: &'a [ToolCall],
        outs: &'a mut [ToolOutput],
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, ()> {
        let _ = (calls, outs, cancel);
        Box::pin(async {})
    }

    /// Observes a finished call's final result (after [`ToolHook::after`]), with its id and `is_error`. The agent
    /// calls it synchronously, once per call of a batch, in call order, before the next request's
    /// [`ToolHook::before_call`]: the same order as `before_call`. Refused calls (blocked, unknown, invalid arguments)
    /// are reported too. The default does nothing.
    fn after_call(&self, tool_call_id: &str, tool: &str, output: &ToolOutput) {
        let _ = (tool_call_id, tool, output);
    }
}

/// Several tool hooks run in order: [`ToolHook::before`] stops at the first `Err`, [`ToolHook::after`] feeds each
/// hook's output to the next.
#[derive(Default)]
pub struct HookChain {
    hooks: Vec<Arc<dyn ToolHook>>,
}

impl HookChain {
    /// A chain of `hooks`, run in the given order.
    pub fn new(hooks: Vec<Arc<dyn ToolHook>>) -> Self {
        Self { hooks }
    }

    /// Adds `hook` at the end of the chain.
    pub fn push(&mut self, hook: Arc<dyn ToolHook>) {
        self.hooks.push(hook);
    }
}

impl ToolHook for HookChain {
    /// Each hook's `gate`, in order; the first `Err` denies. Overridden so the members' gates are not skipped by the
    /// trait default (the agent awaits every gate before any `before`).
    fn gate(&self, tool_call_id: &str, tool: &str, args: &serde_json::Value) -> BoxFuture<'_, Result<(), String>> {
        let (id, tool, args) = (tool_call_id.to_owned(), tool.to_owned(), args.clone());
        Box::pin(async move {
            for hook in &self.hooks {
                hook.gate(&id, &tool, &args).await?;
            }
            Ok(())
        })
    }

    fn before(&self, tool: &str, args: &serde_json::Value) -> Result<(), String> {
        self.hooks.iter().try_for_each(|hook| hook.before(tool, args))
    }

    /// Each member's `before_call`, in order: the members that key their state by call id see the id.
    fn before_call(&self, tool_call_id: &str, tool: &str, args: &serde_json::Value) -> Result<(), String> {
        self.hooks
            .iter()
            .try_for_each(|hook| hook.before_call(tool_call_id, tool, args))
    }

    fn after(&self, tool: &str, out: ToolOutput) -> ToolOutput {
        self.hooks.iter().fold(out, |out, hook| hook.after(tool, out))
    }

    /// Each member's `after_result`, each fed the output of the one before: the members that pair it with a call see the id.
    fn after_result(&self, tool_call_id: &str, tool: &str, out: ToolOutput) -> ToolOutput {
        self.hooks
            .iter()
            .fold(out, |out, hook| hook.after_result(tool_call_id, tool, out))
    }

    /// Each member's `after_batch`, in order, each awaited before the next.
    fn after_batch<'a>(
        &'a self,
        calls: &'a [ToolCall],
        outs: &'a mut [ToolOutput],
        cancel: &'a CancelToken,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            for hook in &self.hooks {
                hook.after_batch(calls, &mut *outs, cancel).await;
            }
        })
    }

    /// Each member's `after_call`, in order (the agent calls it once per finished call).
    fn after_call(&self, tool_call_id: &str, tool: &str, output: &ToolOutput) {
        for hook in &self.hooks {
            hook.after_call(tool_call_id, tool, output);
        }
    }

    /// Each member's `turn_start`, in order.
    fn turn_start(&self) {
        for hook in &self.hooks {
            hook.turn_start();
        }
    }
}

/// Watches the run's prompts, turns and sessions. Every method has a no-op default.
///
/// The agent calls them outside its lock, so a hook may take time; the agent waits for it (see the agent docs).
pub trait LifecycleHook: Send + Sync {
    /// A session started (fired by the app layer, not by the agent).
    fn session_start(&self) {}
    /// A user prompt was submitted, whichever way (a new run, a steer or a follow-up); `Err(text)` refuses it: it
    /// reaches no request and is not recorded.
    fn prompt_submit(&self, _prompt: &str) -> Result<(), String> {
        Ok(())
    }
    /// The work on a user prompt begins: a run that holds one starts, or a follow-up's turn does. Called under the
    /// agent's lock: it must be quick and must not call the agent.
    fn run_start(&self) {}
    /// Before each provider request; `turn` is 1-based within the run. `Err(text)` ends the run before the request:
    /// the run ends with an assistant error message carrying `text` (the same path as a provider error).
    fn before_turn(&self, _turn: u32) -> Result<(), String> {
        Ok(())
    }
    /// A model response is final (its message is complete), before its tool calls run; `turn` is 1-based within the
    /// run and `usage` is that response's token usage. Fired once per model response, in order, including responses
    /// that call tools. Not fired for a response that ended in an error or an abort, nor for a turn `before_turn`
    /// refused.
    fn after_response(&self, _turn: u32, _usage: &Usage) {}
    /// The final response of the run: the one with no tool calls, which ends the run (when no steering or follow-up
    /// is queued). Fired after [`LifecycleHook::after_response`] for that response, with its token usage. Responses
    /// that call tools never fire it.
    fn turn_end(&self, _turn: u32, _usage: &Usage) {}
    /// The session ended (fired by the app layer, not by the agent).
    fn session_end(&self) {}
    /// The model of the session changed to `model` (a `/model` switch or a switch the host made): a hook that depends on
    /// the model's settings, such as the budget's prices, takes them from here.
    fn model_changed(&self, _model: &spidair_types::Model) {}
    /// The request effort of the session, given the chosen level (`base`). Each hook maps it in order. For a model that
    /// takes mid-conversation effort it is called for every request; for any other model once, when the effort is fixed: the
    /// session's first request, and the first request after a compaction (see `Agent::request_thinking`). The default keeps `base`.
    fn request_thinking(&self, base: ThinkingLevel) -> ThinkingLevel {
        base
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;

    /// Records its name in `log`; `before` denies with `deny` when set; `after` appends its name to the text.
    struct Recorder {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
        deny: Option<&'static str>,
    }

    impl ToolHook for Recorder {
        fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("before {}", self.name));
            self.deny.map_or(Ok(()), |text| Err(text.to_owned()))
        }

        fn after(&self, _tool: &str, mut out: ToolOutput) -> ToolOutput {
            self.log.lock().unwrap().push(format!("after {}", self.name));
            out.content.push(spidair_types::ContentBlock::text(self.name));
            out
        }
    }

    fn recorder(name: &'static str, log: &Arc<Mutex<Vec<String>>>, deny: Option<&'static str>) -> Arc<dyn ToolHook> {
        Arc::new(Recorder {
            name,
            log: Arc::clone(log),
            deny,
        })
    }

    #[test]
    fn before_runs_in_order_and_first_err_denies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut chain = HookChain::default();
        chain.push(recorder("a", &log, None));
        chain.push(recorder("b", &log, Some("no")));
        chain.push(recorder("c", &log, None));
        assert_eq!(chain.before("bash", &json!({})), Err("no".to_owned()));
        assert_eq!(
            *log.lock().unwrap(),
            ["before a", "before b"],
            "c never runs after the deny"
        );
    }

    #[test]
    fn after_folds_in_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let chain = HookChain::new(vec![recorder("a", &log, None), recorder("b", &log, None)]);
        let out = chain.after("bash", ToolOutput::text("x"));
        let texts: Vec<_> = out.content.iter().filter_map(|b| b.as_text()).collect();
        assert_eq!(texts, ["x", "a", "b"]);
        assert_eq!(*log.lock().unwrap(), ["after a", "after b"]);
    }

    /// Gates (refusing when `deny`) and records each call of `gate` and `before` in `log`.
    struct Gated {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
        deny: bool,
    }
    impl ToolHook for Gated {
        fn gate(&self, _id: &str, _tool: &str, _args: &serde_json::Value) -> BoxFuture<'_, Result<(), String>> {
            self.log.lock().unwrap().push(format!("gate {}", self.name));
            let verdict = if self.deny {
                Err(format!("{} refused", self.name))
            } else {
                Ok(())
            };
            Box::pin(async move { verdict })
        }
        fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("before {}", self.name));
            Ok(())
        }
        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    #[tokio::test]
    async fn gate_stops_at_the_first_refusal_and_later_gates_do_not_run() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let hook = |name, deny| {
            Arc::new(Gated {
                name,
                log: Arc::clone(&log),
                deny,
            }) as Arc<dyn ToolHook>
        };
        let chain = HookChain::new(vec![hook("plan", true), hook("approve", false)]);
        let verdict = chain.gate("call-1", "write", &json!({})).await;
        assert_eq!(verdict, Err("plan refused".to_owned()));
        assert_eq!(
            *log.lock().unwrap(),
            ["gate plan"],
            "the approval gate never sees a refused call"
        );

        let log2 = Arc::new(Mutex::new(Vec::new()));
        let open_hook = |name| {
            Arc::new(Gated {
                name,
                log: Arc::clone(&log2),
                deny: false,
            }) as Arc<dyn ToolHook>
        };
        let open = HookChain::new(vec![open_hook("a"), open_hook("b")]);
        assert!(open.gate("call-2", "read", &json!({})).await.is_ok());
        assert_eq!(*log2.lock().unwrap(), ["gate a", "gate b"]);
    }

    /// Records the id of each `before_call` and `after_call` it sees, in `log`.
    struct ByCall {
        name: &'static str,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ToolHook for ByCall {
        fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("{} before (no id)", self.name));
            Ok(())
        }

        fn before_call(&self, id: &str, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
            self.log.lock().unwrap().push(format!("{} before_call {id}", self.name));
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }

        fn after_call(&self, id: &str, _tool: &str, _output: &ToolOutput) {
            self.log.lock().unwrap().push(format!("{} after_call {id}", self.name));
        }
    }

    #[test]
    fn the_chain_forwards_the_call_id_to_its_members() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let member = |name| {
            Arc::new(ByCall {
                name,
                log: Arc::clone(&log),
            }) as Arc<dyn ToolHook>
        };
        let chain = HookChain::new(vec![member("guard"), member("user")]);
        assert!(chain.before_call("c1", "bash", &json!({})).is_ok());
        chain.after_call("c1", "bash", &ToolOutput::text("x"));
        assert_eq!(
            *log.lock().unwrap(),
            [
                "guard before_call c1",
                "user before_call c1",
                "guard after_call c1",
                "user after_call c1"
            ]
        );
    }

    /// Counts the `turn_start` calls it gets.
    #[derive(Default)]
    struct TurnCounter(AtomicUsize);

    impl ToolHook for TurnCounter {
        fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }

        fn turn_start(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn the_chain_forwards_turn_start_to_every_member() {
        let members = [Arc::new(TurnCounter::default()), Arc::new(TurnCounter::default())];
        let chain = HookChain::new(members.iter().map(|m| m.clone() as Arc<dyn ToolHook>).collect());
        chain.turn_start();
        chain.turn_start();
        for member in &members {
            assert_eq!(member.0.load(Ordering::SeqCst), 2);
        }
    }

    /// A lifecycle hook that overrides nothing.
    struct Plain;

    impl LifecycleHook for Plain {}

    #[test]
    fn a_lifecycle_hook_that_maps_no_thinking_level_keeps_the_configured_one() {
        assert_eq!(Plain.request_thinking(ThinkingLevel::High), ThinkingLevel::High);
    }

    #[test]
    fn empty_chain_allows_and_passes_output() {
        let chain = HookChain::default();
        assert!(chain.before("bash", &json!({})).is_ok());
        assert_eq!(chain.after("bash", ToolOutput::text("x")), ToolOutput::text("x"));
    }
}
