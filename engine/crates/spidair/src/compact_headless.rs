//! The headless compaction guard: Node's `compaction-guard` (`extensions/compaction-guard/index.ts`) on the session host.
//! No model is called. The cut is Pi's (`pi_cut_index`, keep 20k tokens), the summary is the guard's digest with its
//! assistant notes and todo list (`spidair_compact::headless_summary`), and the threshold is Pi's
//! `contextWindow - reserveTokens` (see `config::headless_threshold`). The headless profile offers no todo tool, but a
//! session started elsewhere can carry todo results, so the list is read from the branch as the interactive host does.
//!
//! The churn guard: a threshold compaction is suppressed for [`MIN_TURNS_BETWEEN_AUTO_COMPACT`] responses after the
//! last compaction (counted by [`LifecycleHook::after_response`], Node's `turn_end`). Only the threshold is
//! suppressed; `compact` (manual or forced) is never refused.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use spidair::config::{CompactionSettings, headless_threshold, overflow_retry_allowed};
use spidair_agent::{CompactOutcome, Compaction, LifecycleHook};
use spidair_compact::{HeadlessInput, KEEP_TOKENS, Source, headless_summary, pi_context_tokens, pi_cut_index};
use spidair_session::Entry;
use spidair_todo::list_text;
use spidair_types::{BoxFuture, CancelToken, Error, Message, Model, Result, Usage};

use crate::compact_host::{Policy, SharedSession, compact_with, lock};
use crate::todo::branch_state;

/// Minimum assistant responses between two threshold compactions after one (Node's compaction-guard
/// `MIN_TURNS_BETWEEN_AUTO_COMPACT`).
pub(crate) const MIN_TURNS_BETWEEN_AUTO_COMPACT: u32 = 4;

/// Whether a compaction happened and how many responses came after it.
#[derive(Debug, Default)]
struct Churn {
    compacted_once: bool,
    turns_since: u32,
}

type SharedChurn = Arc<Mutex<Churn>>;

/// Locks the churn state (a poisoned lock still holds two plain values).
fn churn_lock(churn: &Mutex<Churn>) -> MutexGuard<'_, Churn> {
    churn.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The headless guard of one session file: thresholds from the settings and Pi's reserve, entries through the session.
pub(crate) struct HeadlessCompaction {
    session: SharedSession,
    settings: CompactionSettings,
    churn: SharedChurn,
}

impl HeadlessCompaction {
    pub(crate) fn new(session: SharedSession, settings: CompactionSettings) -> Self {
        Self {
            session,
            settings,
            churn: Arc::new(Mutex::new(Churn::default())),
        }
    }

    /// The lifecycle hook that counts the responses after a compaction. Install it with the compaction.
    pub(crate) fn hook(&self) -> Arc<dyn LifecycleHook> {
        Arc::new(ChurnHook(Arc::clone(&self.churn)))
    }
}

impl Compaction for HeadlessCompaction {
    fn threshold(&self, model: &Model) -> Option<u64> {
        let suppressed = {
            let churn = churn_lock(&self.churn);
            churn.compacted_once && churn.turns_since < MIN_TURNS_BETWEEN_AUTO_COMPACT
        };
        if suppressed {
            return None;
        }
        headless_threshold(&self.settings, model)
    }

    fn overflow_retry(&self, model: &Model) -> bool {
        overflow_retry_allowed(&self.settings, model)
    }

    fn recovers_overflow(&self) -> bool {
        true
    }

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(Error::Aborted);
            }
            // The compaction reads and writes the session file: it runs on a blocking thread, which alone holds the lock.
            let session = Arc::clone(&self.session);
            let messages = messages.to_vec();
            let outcome =
                tokio::task::spawn_blocking(move || compact_with(&mut lock(&session), &messages, Policy::Headless))
                    .await
                    .map_err(|e| Error::Session(format!("compaction: {e}")))??;
            let mut churn = churn_lock(&self.churn);
            churn.compacted_once = true;
            churn.turns_since = 0;
            Ok(outcome)
        })
    }

    fn checks_each_response(&self) -> bool {
        true
    }

    fn tokens(&self, messages: &[Message]) -> u64 {
        pi_context_tokens(messages)
    }
}

/// Counts the responses after a compaction (Node's `turn_end` counter).
struct ChurnHook(SharedChurn);

impl LifecycleHook for ChurnHook {
    fn after_response(&self, _turn: u32, _usage: &Usage) {
        let mut churn = churn_lock(&self.0);
        if churn.compacted_once {
            churn.turns_since = churn.turns_since.saturating_add(1);
        }
    }
}

// ============================================================================
// The headless policy (see `compact_host::Policy::Headless`)
// ============================================================================

/// The first kept context message: Pi's `findCutPoint` with the 20k-token tail.
pub(crate) fn cut(messages: &[Message]) -> usize {
    pi_cut_index(messages, KEEP_TOKENS)
}

/// The context token count a headless compaction reports (Pi's estimate after a compaction).
pub(crate) fn tokens(messages: &[Message]) -> u64 {
    pi_context_tokens(messages)
}

/// The guard's summary of `dropped` (oldest first, no compaction summaries). The notes read the message entries of the
/// whole path before `first_kept`, the todo list is the branch's, and `previous` is the last compaction summary.
pub(crate) fn summary(path: &[Entry], first_kept: &str, dropped: &[Source<'_>], previous: Option<&str>) -> String {
    let dropped: Vec<Message> = dropped.iter().map(|s| s.message.clone()).collect();
    let before_cut = before_cut(path, first_kept);
    let state = branch_state(path.iter().cloned());
    let todo = (!state.items.is_empty()).then(|| list_text(&state));
    headless_summary(&HeadlessInput {
        dropped: &dropped,
        before_cut: &before_cut,
        previous_summary: previous,
        todo: todo.as_deref(),
    })
}

/// The message entries of `path` before the entry `first_kept` (all of them when it is not on the path).
fn before_cut(path: &[Entry], first_kept: &str) -> Vec<Message> {
    path.iter()
        .take_while(|e| e.id() != first_kept)
        .filter_map(|e| match e {
            Entry::Message(m) => Some(m.message.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use spidair::config::CompactionSettings;
    use spidair_agent::{Compaction, LifecycleHook};
    use spidair_compact::{KEEP_TOKENS, pi_message_tokens};
    use spidair_session::{Entry, Session};
    use spidair_todo::{TOOL_NAME, TodoState};
    use spidair_types::{
        AssistantMessage, CancelToken, ContentBlock, Message, ToolCall, ToolResultMessage, Usage, UserMessage,
    };

    use super::HeadlessCompaction;
    use crate::compact_host::SharedSession;
    use crate::compact_host::tests::{BIG, big_session, compaction_count, config, model};

    /// The window of the test model (`anth/claude-test`, `MODELS_JSON`).
    const WINDOW: u64 = 200_000;

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "anthropic-messages".into(),
            provider: "anth".into(),
            model: "claude-test".into(),
            ..AssistantMessage::default()
        })
    }

    fn short_result(id: &str, name: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![ContentBlock::text("ok")],
            ..ToolResultMessage::default()
        })
    }

    /// One tool step: an assistant message of `BIG` characters that calls `read`, then its short result.
    fn step(session: &mut Session, i: usize) {
        let call = ToolCall::new(format!("c{i}"), "read", json!({"path": format!("src/p{i}.rs")}));
        let text = format!("{i} {}", "a".repeat(BIG));
        session
            .append_message(assistant(vec![ContentBlock::text(text), ContentBlock::ToolCall(call)]))
            .expect("append");
        session
            .append_message(short_result(&format!("c{i}"), "read"))
            .expect("append");
    }

    /// A todo call and its result: the list is two items, one done.
    fn todo_result(session: &mut Session) {
        let state = json!({
            "items": [
                {"id": 1, "text": "Read server config", "status": "done"},
                {"id": 2, "text": "Run tests", "status": "pending"}
            ],
            "nextId": 3
        });
        session
            .append_message(assistant(vec![ContentBlock::ToolCall(ToolCall::new(
                "t1",
                TOOL_NAME,
                json!({"action": "list"}),
            ))]))
            .expect("append");
        session
            .append_message(Message::ToolResult(ToolResultMessage {
                tool_call_id: "t1".into(),
                tool_name: TOOL_NAME.into(),
                content: vec![ContentBlock::text("ok")],
                details: Some(json!({ "state": state })),
                ..ToolResultMessage::default()
            }))
            .expect("append");
    }

    /// One request, optionally a decision and a todo list, then a long tool loop, a thank-you and a final answer.
    fn tool_loop(dir: &Path, notes: bool) -> Session {
        let mut session = Session::create(dir, Path::new("/work")).expect("create");
        session
            .append_message(Message::User(UserMessage::new("fix the parser")))
            .expect("append");
        if notes {
            session
                .append_message(assistant(vec![ContentBlock::text(
                    "Decisions:\n- Keep the port strict at 8447",
                )]))
                .expect("append");
            todo_result(&mut session);
            session
                .append_message(Message::User(UserMessage::new("continue")))
                .expect("append");
        }
        for i in 0..4 {
            step(&mut session, i);
        }
        session
            .append_message(Message::User(UserMessage::new("thanks")))
            .expect("append");
        session
            .append_message(assistant(vec![ContentBlock::text("done")]))
            .expect("append");
        session
    }

    fn headless(session: Session, settings: CompactionSettings) -> (HeadlessCompaction, SharedSession) {
        let shared: SharedSession = Arc::new(Mutex::new(session));
        (HeadlessCompaction::new(shared.clone(), settings), shared)
    }

    /// `times` responses of the agent (their turn numbers do not matter to the count).
    fn respond(hook: &dyn LifecycleHook, times: u32) {
        for turn in 1..=times {
            hook.after_response(turn, &Usage::default());
        }
    }

    #[test]
    fn before_any_compaction_the_threshold_ignores_the_responses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let model = model(&config);
        let (guard, _) = headless(big_session(dir.path()), CompactionSettings::default());
        let hook = guard.hook();
        respond(hook.as_ref(), 10);
        assert_eq!(guard.threshold(&model), Some(WINDOW - 16_384));
    }

    #[tokio::test]
    async fn after_a_compaction_the_threshold_waits_four_responses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let model = model(&config);
        let session = big_session(dir.path());
        let messages = session.build_context().expect("context").messages;
        let (guard, _) = headless(session, CompactionSettings::default());
        let hook = guard.hook();
        guard.compact(&messages, CancelToken::new()).await.expect("compact");
        respond(hook.as_ref(), 3);
        assert_eq!(guard.threshold(&model), None, "three responses: still suppressed");
        respond(hook.as_ref(), 1);
        assert_eq!(
            guard.threshold(&model),
            Some(WINDOW - 16_384),
            "four responses: allowed"
        );
    }

    #[tokio::test]
    async fn a_failed_compaction_does_not_reset_the_count() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let model = model(&config);
        let session = big_session(dir.path());
        let messages = session.build_context().expect("context").messages;
        let (guard, _) = headless(session, CompactionSettings::default());
        let hook = guard.hook();
        guard.compact(&messages, CancelToken::new()).await.expect("compact");
        respond(hook.as_ref(), 2);
        let mut stale = messages.clone();
        stale.pop();
        assert!(guard.compact(&stale, CancelToken::new()).await.is_err());
        assert_eq!(guard.threshold(&model), None, "the failure kept the two responses");
        respond(hook.as_ref(), 2);
        assert_eq!(guard.threshold(&model), Some(WINDOW - 16_384));
    }

    #[tokio::test]
    async fn a_headless_compaction_writes_one_digest_and_keeps_a_tail() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = tool_loop(dir.path(), false);
        let path = session.path().to_owned();
        let messages = session.build_context().expect("context").messages;
        let (guard, _) = headless(session, CompactionSettings::default());
        let outcome = guard.compact(&messages, CancelToken::new()).await.expect("compact");

        assert!(
            outcome.summary.starts_with("Compacted without a model:"),
            "{}",
            outcome.summary
        );
        assert_eq!(compaction_count(&path), 1, "exactly one compaction entry");
        assert!(matches!(outcome.messages.first(), Some(Message::CompactionSummary(_))));
        let tail: usize = outcome.messages[1..].iter().map(pi_message_tokens).sum();
        assert!(
            tail >= KEEP_TOKENS || outcome.messages.len() == messages.len(),
            "kept tail {tail} tokens"
        );
        let reopened = Session::open(&path).expect("reopen");
        assert_eq!(reopened.build_context().expect("context").messages, outcome.messages);
    }

    #[tokio::test]
    async fn the_notes_carry_the_branch_todo_list_and_the_decisions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = tool_loop(dir.path(), true);
        let messages = session.build_context().expect("context").messages;
        let (guard, _) = headless(session, CompactionSettings::default());
        let outcome = guard.compact(&messages, CancelToken::new()).await.expect("compact");
        let summary = &outcome.summary;
        assert!(summary.contains("\n\n[Assistant Notes]\n"), "{summary}");
        assert!(
            summary.contains("Todo list (latest state):\n[x] #1 Read server config\n[ ] #2 Run tests"),
            "{summary}"
        );
        assert!(summary.contains("- Keep the port strict at 8447"), "{summary}");
    }

    #[test]
    fn the_branch_todo_list_is_read_from_the_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        todo_result(&mut session);
        let path: Vec<Entry> = session.path_entries().expect("path");
        let state: TodoState = crate::todo::branch_state(path.iter().cloned());
        assert_eq!(state.items.len(), 2);
    }

    #[test]
    fn the_threshold_is_pi_default_reserve_without_an_auto_compact_setting() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let model = model(&config);
        let (default, _) = headless(big_session(dir.path()), CompactionSettings::default());
        assert_eq!(default.threshold(&model), Some(WINDOW - 16_384));
        let (listed, _) = headless(
            big_session(&dir.path().join("b")),
            CompactionSettings {
                auto_tokens: Some(1000),
                auto_models: vec!["anth/claude-test".into()],
                ..CompactionSettings::default()
            },
        );
        assert_eq!(
            listed.threshold(&model),
            Some(1000),
            "/auto-compact keeps its threshold"
        );
        let (off, _) = headless(
            big_session(&dir.path().join("c")),
            CompactionSettings {
                enabled: false,
                ..CompactionSettings::default()
            },
        );
        assert_eq!(off.threshold(&model), None);
    }

    #[test]
    fn the_guard_checks_each_response_and_counts_tokens_as_pi_does() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (guard, _) = headless(big_session(dir.path()), CompactionSettings::default());
        assert!(guard.checks_each_response());
        // Pi takes the last answer's usage and estimates only what came after it: 8 characters are 2 tokens.
        let answer = AssistantMessage {
            content: vec![ContentBlock::text("ok")],
            usage: Usage {
                total_tokens: 50_000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        let messages = vec![
            Message::User(UserMessage::new("hi")),
            Message::Assistant(answer),
            Message::User(UserMessage::new("12345678")),
        ];
        assert_eq!(guard.tokens(&messages), 50_002);
    }
}
