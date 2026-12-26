//! The host of compaction: persists Pi-format compaction entries through the shared session and reports the
//! context the session builds afterwards (see `spidair_agent::Compaction`).

use std::collections::HashMap;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};
use spidair::config::{CompactionSettings, auto_threshold, overflow_retry_allowed};
use spidair_agent::{CompactOutcome, Compaction, context_tokens};
use spidair_compact::{CompactInput, Source};
use spidair_session::{Entry, NewCompaction, Session};
use spidair_todo::{TodoItem, TodoState, TodoStatus};
use spidair_types::{BoxFuture, CancelToken, Error, Message, Model, Result, log_line};

use crate::compact_headless;

/// The session both the saver and the compaction host write through. Locks are sync and never held across an await.
pub(crate) type SharedSession = Arc<Mutex<Session>>;

/// Locks the shared session (a poisoned lock still holds a consistent session: every write is one line).
pub(crate) fn lock(session: &SharedSession) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session's id and file as the extension host takes them (`ExtHost::set_session`); `None` without a session.
pub(crate) fn session_facts(session: Option<&SharedSession>) -> Option<(String, PathBuf)> {
    session.map(|shared| {
        let session = lock(shared);
        (session.id().to_owned(), session.path().to_owned())
    })
}

/// The compaction of one session file: thresholds from the settings, entries through the session.
pub(crate) struct HostCompaction {
    session: SharedSession,
    settings: CompactionSettings,
}

impl HostCompaction {
    pub(crate) fn new(session: SharedSession, settings: CompactionSettings) -> Self {
        Self { session, settings }
    }
}

impl Compaction for HostCompaction {
    fn threshold(&self, model: &Model) -> Option<u64> {
        auto_threshold(&self.settings, model)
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
            let session = Arc::clone(&self.session);
            let messages = messages.to_vec();
            // The compaction reads and writes the session file: it runs on a blocking thread, which alone holds the lock.
            tokio::task::spawn_blocking(move || compact_session(&mut lock(&session), &messages))
                .await
                .map_err(|e| Error::Session(format!("compaction: {e}")))?
        })
    }
}

/// Which rules a compaction follows. Both share the entry mapping and the session write of [`compact_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    /// Interactive: pi-vcc's cut and digest, the agent's context tokens.
    Vcc,
    /// Headless: Pi's cut, the Node compaction-guard summary, Pi's context tokens (`compact_headless`).
    Headless,
}

impl Policy {
    /// Index of the first kept message (0 = nothing to drop).
    fn cut(self, messages: &[Message], sources: &[Source<'_>]) -> usize {
        match self {
            Policy::Vcc => spidair_compact::cut_index(sources),
            Policy::Headless => compact_headless::cut(messages),
        }
    }

    /// The token count the compaction reports as `tokens_before`.
    fn tokens(self, messages: &[Message]) -> u64 {
        match self {
            Policy::Vcc => context_tokens(messages),
            Policy::Headless => compact_headless::tokens(messages),
        }
    }

    /// The summary of the `dropped` entries (oldest first); `first_kept` is the id of the first kept entry.
    fn summary(
        self,
        session: &Session,
        first_kept: &str,
        dropped: &[Source<'_>],
        previous: Option<&str>,
    ) -> Result<String> {
        Ok(match self {
            Policy::Vcc => {
                let todo = crate::todo::session_list(session).map(|list| todo_lines(&list));
                spidair_compact::compact(&CompactInput {
                    dropped,
                    previous_summary: previous,
                    todo: todo.as_deref(),
                })
            }
            // The guard's notes and todo list read the whole path before the cut.
            Policy::Headless => compact_headless::summary(&session.path_entries()?, first_kept, dropped, previous),
        })
    }
}

/// The todo list for a summary, a line per item, the open ones first: a long list is cut at its end. Empty for no items.
fn todo_lines(list: &TodoState) -> String {
    let (open, done): (Vec<&TodoItem>, Vec<&TodoItem>) =
        list.items.iter().partition(|item| item.status != TodoStatus::Done);
    let lines: Vec<String> = open.into_iter().chain(done).map(TodoItem::line).collect();
    lines.join("\n")
}

/// Compacts `messages` (the agent's context) into one persisted compaction entry of `session`, with the interactive
/// (vcc) policy.
pub(crate) fn compact_session(session: &mut Session, messages: &[Message]) -> Result<CompactOutcome> {
    compact_with(session, messages, Policy::Vcc)
}

/// Compacts `messages` (the agent's context) into one persisted compaction entry of `session` under `policy`.
///
/// The work is the context's: the path is read from its start (the last compaction's first kept entry), the refs come
/// from the index, and the previous summary is the last compaction's. Only the headless summary reads the whole path.
pub(crate) fn compact_with(session: &mut Session, messages: &[Message], policy: Policy) -> Result<CompactOutcome> {
    let from = session.context_start();
    let branch = session.path_from(from)?;
    // The entry id behind each context message, from the projection that builds the context: a mapping of its own went
    // wrong for every entry the projection treats specially (a kept compaction, a dropped prompt).
    let (ids, context): (Vec<String>, Vec<Message>) = session.sourced_messages(&branch, from).into_iter().unzip();
    let messages = session_order(&context, messages)?;
    let refs = branch_refs(&branch, session.path_refs_from(from));
    let sources = sources(messages, &ids, &refs)?;
    let cut = policy.cut(messages, &sources);
    if cut == 0 {
        // Pi's words (agent-session.js: "Nothing to compact (session too small)"), shown after "Compaction failed:".
        return Err(Error::Session("Nothing to compact (session too small)".into()));
    }
    let dropped: Vec<Source<'_>> = sources[..cut]
        .iter()
        .copied()
        .filter(|s| !matches!(s.message, Message::CompactionSummary(_)))
        .collect();
    if dropped.is_empty() {
        // A cut that drops only earlier summaries would write an entry that leaves the context unchanged.
        return Err(Error::Session("Nothing to compact (the cut drops no message)".into()));
    }
    let previous_summary = last_summary(&branch);
    let first_kept_entry_id = ids[cut].clone();
    let summary = policy.summary(session, &first_kept_entry_id, &dropped, previous_summary.as_deref())?;
    let tokens_before = policy.tokens(messages);
    session.append_compaction(NewCompaction {
        summary: summary.clone(),
        first_kept_entry_id: Some(first_kept_entry_id.clone()),
        tokens_before,
        ..NewCompaction::default()
    })?;
    let messages = session.build_context()?.messages;
    Ok(CompactOutcome {
        messages,
        summary,
        tokens_before,
        first_kept_entry_id: Some(first_kept_entry_id),
    })
}

/// The summary of the last compaction entry of `branch` (the context's entries, which hold the last compaction), if any.
fn last_summary(branch: &[Entry]) -> Option<String> {
    branch.iter().rev().find_map(|e| match e {
        Entry::Compaction(c) => Some(c.summary.clone()),
        _ => None,
    })
}

/// The messages a compaction works on. They are the agent's when they equal the session context. When the two hold the same
/// messages in another order, the session's are used: that is the order a resume gives, and the outcome replaces the
/// agent's messages with the session's context, so the agent is re-synced from the file. A message on one side only is
/// refused. Both cases are logged as one line of kinds, counts and hashes (see `mismatch_line`), never content.
fn session_order<'a>(session: &'a [Message], agent: &'a [Message]) -> Result<&'a [Message]> {
    if session == agent {
        return Ok(agent);
    }
    let (only_session, only_agent) = multiset_gap(session, agent);
    let same = only_session == 0 && only_agent == 0;
    let verdict = if same {
        "compacting from the session file's order"
    } else {
        "refused"
    };
    log_line(&format!("{}; {verdict}", mismatch_line(session, agent)));
    if same {
        Ok(session)
    } else {
        Err(Error::Session(format!(
            "compaction: the session context differs from the agent messages {}",
            mismatch_detail(session, agent)
        )))
    }
}

/// The first index where the two lists differ, the kind of the message on each side (no content) and both counts.
fn mismatch_detail(session: &[Message], agent: &[Message]) -> String {
    let at = first_difference(session, agent);
    format!(
        "at #{at} (session: {}, agent: {}); {} vs {} messages",
        kind_at(session, at),
        kind_at(agent, at),
        session.len(),
        agent.len()
    )
}

/// The first index where `session` and `agent` differ (the shorter length when one is a prefix of the other).
fn first_difference(session: &[Message], agent: &[Message]) -> usize {
    session
        .iter()
        .zip(agent)
        .position(|(s, a)| s != a)
        .unwrap_or(session.len().min(agent.len()))
}

/// The log line of a mismatch: the detail, whether the two sides hold the same messages in another order (the messages
/// compared by hash, with the counts of those on one side only), and the hashes at the first difference.
fn mismatch_line(session: &[Message], agent: &[Message]) -> String {
    let (only_session, only_agent) = multiset_gap(session, agent);
    let order = if only_session == 0 && only_agent == 0 {
        "yes".to_owned()
    } else {
        format!("no ({only_session} only in the session, {only_agent} only in the agent)")
    };
    let at = first_difference(session, agent);
    format!(
        "compaction: the session context differs from the agent messages {}; same messages in another order: {order}; \
         hashes at #{at}: {} vs {}",
        mismatch_detail(session, agent),
        hash_at(session, at),
        hash_at(agent, at)
    )
}

/// How many messages of each list have no equal message in the other (as a multiset of content hashes).
fn multiset_gap(session: &[Message], agent: &[Message]) -> (usize, usize) {
    let (session, agent) = (hashes(session), hashes(agent));
    (unmatched(&session, &agent), unmatched(&agent, &session))
}

/// The number of hashes of `list` that `other` has no equal one for (each `other` hash matches once).
fn unmatched(list: &[String], other: &[String]) -> usize {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for hash in other {
        *counts.entry(hash).or_default() += 1;
    }
    list.iter()
        .filter(|hash| match counts.get_mut(hash.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .count()
}

fn hashes(messages: &[Message]) -> Vec<String> {
    messages.iter().map(message_hash).collect()
}

/// The hash of the message's stored JSON, 16 hex digits: enough to tell two messages apart in a log.
fn message_hash(message: &Message) -> String {
    let bytes = serde_json::to_vec(message).unwrap_or_default();
    let mut hex = String::with_capacity(16);
    for byte in Sha256::digest(bytes).iter().take(8) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The hash of the message at `at`, or `none` past the end.
fn hash_at(messages: &[Message], at: usize) -> String {
    messages.get(at).map_or_else(|| "none".to_owned(), message_hash)
}

/// What the message at `at` is, or `end of context` past its end.
fn kind_at(messages: &[Message], at: usize) -> String {
    messages
        .get(at)
        .map_or_else(|| "end of context".to_owned(), message_kind)
}

/// The kind of a message without its content: its role, and the type of a custom message.
fn message_kind(message: &Message) -> String {
    match message {
        Message::User(m) if matches!(m.content, spidair_types::UserContent::Text(_)) => "user text".into(),
        Message::User(_) => "user blocks".into(),
        Message::Assistant(_) => "assistant".into(),
        Message::ToolResult(_) => "tool result".into(),
        Message::System(_) => "system".into(),
        Message::BashExecution(_) => "bash execution".into(),
        Message::Custom(m) => format!("custom notice ({})", m.custom_type),
        Message::BranchSummary(_) => "branch summary".into(),
        Message::CompactionSummary(_) => "compaction summary".into(),
        Message::Other(_) => "unknown message".into(),
    }
}

/// The `#N` ref of each entry id of `branch` (see `Session::path_refs_from`, which gives them in the same order). A summary
/// written here cites the same entry a pi-vcc summary of the same file would: the refs are Node pi-vcc's
/// (`spidair_compact::counted_entry`), the position among the session's message entries counted over the whole file.
fn branch_refs(branch: &[Entry], refs: Vec<Option<u64>>) -> HashMap<String, Option<u64>> {
    branch
        .iter()
        .zip(refs)
        .map(|(entry, n)| (entry.id().to_owned(), n))
        .collect()
}

/// The compaction sources of `messages`: each message with its entry's `#N` ref.
fn sources<'a>(
    messages: &'a [Message],
    ids: &[String],
    refs: &HashMap<String, Option<u64>>,
) -> Result<Vec<Source<'a>>> {
    messages
        .iter()
        .zip(ids)
        .map(|(message, id)| {
            let n = *refs
                .get(id)
                .ok_or_else(|| Error::Session(format!("compaction: entry {id} is not on disk")))?;
            Ok(Source { n, message })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use serde_json::{Value, json};
    use spidair::config::{AgentDir, CompactionSettings, Config, Env};
    use spidair_agent::{Agent, AgentConfig, Compaction};
    use spidair_provider::Auth;
    use spidair_session::{Entry, Saver, Session, entries_loaded_on_this_thread};
    use spidair_types::{
        AssistantMessage, BoxFuture, CancelToken, ContentBlock, Message, Model, Result, Secret, StopReason, Tool,
        ToolCall, ToolContext, ToolDef, ToolOutcome, ToolOutput, ToolResultMessage, UserMessage,
    };
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::{HostCompaction, Policy, SharedSession, compact_session, compact_with};
    use crate::args::Args;

    /// Characters per message: big enough that the kept tail is smaller than the conversation.
    pub(crate) const BIG: usize = 100_000;

    /// An anthropic-messages model `anth/claude-test` with a literal key and a 200k window.
    pub(crate) const MODELS_JSON: &str = r#"{"providers": {
        "anth": {"baseUrl": "http://127.0.0.1:9", "api": "anthropic-messages", "apiKey": "sk-test-literal",
                 "models": [{"id": "claude-test", "name": "Claude test", "contextWindow": 200000}]}}}"#;

    pub(crate) fn config(dir: &Path) -> Config {
        std::fs::write(dir.join("models.json"), MODELS_JSON).expect("models.json");
        Config::load(AgentDir::new(dir), Env::fixed(std::iter::empty::<(&str, &str)>())).expect("config")
    }

    pub(crate) fn model(config: &Config) -> Model {
        config
            .models()
            .iter()
            .find(|m| m.provider == "anth")
            .cloned()
            .expect("anth model")
    }

    /// A session file of six alternating user and assistant messages, each about `BIG` characters.
    pub(crate) fn big_session(dir: &Path) -> Session {
        let mut session = Session::create(dir, Path::new("/work")).expect("create");
        for i in 0..6 {
            session.append_message(numbered(i)).expect("append");
        }
        session
    }

    /// Message `i` of [`big_session`]: alternating user and assistant text, `i` then `BIG` characters.
    fn numbered(i: usize) -> Message {
        if i.is_multiple_of(2) {
            Message::User(UserMessage::new(format!("{i} {}", "u".repeat(BIG))))
        } else {
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(format!("{i} {}", "a".repeat(BIG)))],
                api: "anthropic-messages".into(),
                provider: "anth".into(),
                model: "claude-test".into(),
                ..AssistantMessage::default()
            })
        }
    }

    /// An assistant message with `content` from the test model.
    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "anthropic-messages".into(),
            provider: "anth".into(),
            model: "claude-test".into(),
            ..AssistantMessage::default()
        })
    }

    pub(crate) fn compaction_count(path: &Path) -> usize {
        Session::open(path)
            .expect("reopen")
            .path_entries()
            .expect("path")
            .iter()
            .filter(|e| matches!(e, Entry::Compaction(_)))
            .count()
    }

    #[test]
    fn threshold_follows_the_settings() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let model = model(&config);
        let listed = CompactionSettings {
            auto_tokens: Some(1000),
            auto_models: vec!["anth/claude-test".into()],
            ..CompactionSettings::default()
        };
        let unlisted = CompactionSettings {
            auto_models: vec!["other/model".into()],
            ..listed.clone()
        };
        let shared: SharedSession = Arc::new(Mutex::new(big_session(dir.path())));
        assert_eq!(
            HostCompaction::new(shared.clone(), listed).threshold(&model),
            Some(1000)
        );
        assert_eq!(HostCompaction::new(shared, unlisted).threshold(&model), None);
        let no_settings: SharedSession = Arc::new(Mutex::new(big_session(&dir.path().join("b"))));
        assert_eq!(
            HostCompaction::new(no_settings, CompactionSettings::default()).threshold(&model),
            None
        );
    }

    #[tokio::test]
    async fn compact_persists_one_entry_and_reopens_to_the_same_context() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = big_session(dir.path());
        let path = session.path().to_owned();
        let messages = session.build_context().expect("context").messages;
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let host = HostCompaction::new(shared, CompactionSettings::default());
        let outcome = host.compact(&messages, CancelToken::new()).await.expect("compact");

        assert_eq!(compaction_count(&path), 1, "exactly one compaction entry");
        assert!(matches!(outcome.messages.first(), Some(Message::CompactionSummary(_))));
        assert!(outcome.messages.len() < messages.len());
        assert!(outcome.first_kept_entry_id.is_some());
        let reopened = Session::open(&path).expect("reopen");
        assert_eq!(reopened.build_context().expect("context").messages, outcome.messages);
    }

    /// Appends `turns` tool turns numbered from `from`: a user message, an assistant tool call, its result and a short
    /// answer. The user message and the result are about 3k tokens each, so the 22k kept tail spans several turns.
    fn tool_turns(session: &mut Session, from: usize, turns: usize) {
        for i in from..from + turns {
            let id = format!("call-{i}");
            let messages = [
                Message::User(UserMessage::new(format!("{i} {}", "u".repeat(12_000)))),
                assistant(vec![ContentBlock::ToolCall(ToolCall::new(
                    &id,
                    "read",
                    serde_json::json!({"path": "a"}),
                ))]),
                Message::ToolResult(ToolResultMessage {
                    tool_call_id: id,
                    tool_name: "read".into(),
                    content: vec![ContentBlock::text(format!("{i} {}", "r".repeat(12_000)))],
                    ..ToolResultMessage::default()
                }),
                assistant(vec![ContentBlock::text(format!("done {i}"))]),
            ];
            for message in messages {
                session.append_message(message).expect("append");
            }
        }
    }

    #[test]
    fn a_session_with_a_dropped_prompt_still_compacts() {
        // A prompt the provider refused is dropped from the context by a `context_edit`; its entry stays in the file. The
        // compaction counted that entry as a message, so every later compaction of the session refused.
        for policy in [Policy::Vcc, Policy::Headless] {
            let dir = tempfile::tempdir().expect("temp dir");
            let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
            tool_turns(&mut session, 0, 12);
            let refused = session
                .append_message(Message::User(UserMessage::new("refused prompt")))
                .expect("append");
            session.append_context_drop(&refused).expect("drop");
            tool_turns(&mut session, 12, 2);
            let messages = session.build_context().expect("context").messages;
            let outcome = compact_with(&mut session, &messages, policy).unwrap_or_else(|e| panic!("{policy:?}: {e}"));
            assert!(outcome.messages.len() < messages.len());
            assert!(!outcome.summary.contains("refused prompt"), "{}", outcome.summary);
            assert_every_result_has_its_call(&outcome.messages, 1);
            // The kept tail is the end of the conversation as it was: no entry is paired with its neighbour.
            let kept = &outcome.messages[1..];
            assert_eq!(kept, &messages[messages.len() - kept.len()..], "{policy:?}");
        }
    }

    /// One prompt, then `calls` tool calls with results of about 3k tokens each, then an answer: a run with a single
    /// user message.
    fn tool_loop(session: &mut Session, calls: usize) {
        session
            .append_message(Message::User(UserMessage::new(format!("go {}", "u".repeat(12_000)))))
            .expect("append");
        for i in 0..calls {
            let id = format!("call-{i}");
            session
                .append_message(assistant(vec![ContentBlock::ToolCall(ToolCall::new(
                    &id,
                    "read",
                    serde_json::json!({"path": "a"}),
                ))]))
                .expect("append");
            session
                .append_message(Message::ToolResult(ToolResultMessage {
                    tool_call_id: id,
                    tool_name: "read".into(),
                    content: vec![ContentBlock::text(format!("{i} {}", "r".repeat(12_000)))],
                    ..ToolResultMessage::default()
                }))
                .expect("append");
        }
        session
            .append_message(assistant(vec![ContentBlock::text("done")]))
            .expect("append");
    }

    /// Every tool result in `context` answers a call in `context` (Anthropic refuses an orphan result on every request).
    fn assert_every_result_has_its_call(context: &[Message], round: usize) {
        let calls: Vec<&str> = context
            .iter()
            .filter_map(|m| match m {
                Message::Assistant(a) => Some(a.tool_calls().map(|c| c.id.as_str()).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        for m in context {
            if let Message::ToolResult(r) = m {
                assert!(
                    calls.contains(&r.tool_call_id.as_str()),
                    "round {round}: the result of {} lost its call",
                    r.tool_call_id
                );
            }
        }
    }

    /// Compacts `session` and checks the result: the first kept entry is a user message (the one the cut chose), and
    /// every tool result in the new context answers a call that is still in it.
    fn compact_and_check(session: &mut Session, round: usize) {
        let messages = session.build_context().expect("context").messages;
        let outcome = compact_session(session, &messages).unwrap_or_else(|e| panic!("round {round}: {e}"));
        let kept = outcome.first_kept_entry_id.expect("first kept");
        let entry = session
            .path_entries()
            .expect("path")
            .into_iter()
            .find(|e| e.id() == kept)
            .expect("kept entry on the path");
        assert!(
            matches!(&entry, Entry::Message(m) if matches!(m.message, Message::User(_))),
            "round {round}: the first kept entry is the user message the cut chose, got {entry:?}"
        );
        let context = session.build_context().expect("context").messages;
        assert_every_result_has_its_call(&context, round);
    }

    /// One call of the real todo tool, and its result, as a run saves them.
    async fn todo_call(session: &mut Session, tool: &dyn Tool, args: Value) {
        let call = ToolCall::new("todo", spidair_todo::TOOL_NAME, args.clone());
        session
            .append_message(assistant(vec![ContentBlock::ToolCall(call)]))
            .expect("append");
        let Ok(ToolOutcome::Done(out)) = tool.execute("todo".into(), args, ToolContext::default()).await else {
            panic!("the todo tool answers at once");
        };
        session
            .append_message(Message::ToolResult(out.into_message("todo", spidair_todo::TOOL_NAME)))
            .expect("append");
    }

    /// Every one of the 28 summaries the engine had written held the tool's receipt ("0/8 done") in place of the list.
    #[tokio::test]
    async fn a_summary_holds_the_todo_list_and_not_the_tools_receipt() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        let tool = crate::todo::todo_tool(None).expect("tool");
        let calls = [
            json!({"action": "set", "items": [{"text": "wire the cache"}, {"text": "tune the pool"}, {"text": "write the record"}]}),
            json!({"action": "update", "id": 1, "status": "done"}),
        ];
        for args in calls {
            todo_call(&mut session, tool.as_ref(), args).await;
        }
        tool_turns(&mut session, 0, 12);
        let messages = session.build_context().expect("context").messages;
        let summary = compact_session(&mut session, &messages).expect("compact").summary;
        for text in ["wire the cache", "tune the pool", "write the record"] {
            assert!(summary.contains(text), "{text} is lost:\n{summary}");
        }
        assert!(!summary.contains("/3 done"), "{summary}");

        session.append_custom(crate::todo::CLEAR_ENTRY, None).expect("clear");
        tool_turns(&mut session, 12, 12);
        let messages = session.build_context().expect("context").messages;
        let summary = compact_session(&mut session, &messages).expect("compact").summary;
        assert!(
            !summary.contains("tune the pool"),
            "a cleared list is not carried on:\n{summary}"
        );
    }

    #[test]
    fn compacting_again_soon_keeps_from_the_user_message_the_cut_chose() {
        // The second and third cuts land inside the range the previous compaction kept, where the message-to-entry
        // mapping used to be shifted by the summary's place (the benchmark's round 2 kept a lone `toolResult`).
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        tool_turns(&mut session, 0, 12);
        compact_and_check(&mut session, 1);
        tool_turns(&mut session, 12, 1);
        compact_and_check(&mut session, 2);
        tool_turns(&mut session, 13, 1);
        compact_and_check(&mut session, 3);
        let path = session.path().to_owned();
        assert_eq!(compaction_count(&path), 3);
    }

    #[test]
    fn a_summary_cites_the_refs_recall_opens() {
        // `#N` counts message entries only, as Node's pi-vcc numbers them (`Session::path_refs_from`): the model change before the
        // conversation takes no number, so the first message is `#0`, not line 1. A summary citing line numbers would
        // send a recall (Node's or this engine's) to the wrong entry.
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        session
            .append_model_change("anth", "claude-test")
            .expect("model change");
        let rule = format!("Always answer with the word walrus. {}", "u".repeat(BIG));
        let messages = std::iter::once(Message::User(UserMessage::new(rule))).chain((1..6).map(|i| {
            if i % 2 == 1 {
                Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::text(format!("{i} {}", "a".repeat(BIG)))],
                    api: "anthropic-messages".into(),
                    provider: "anth".into(),
                    model: "claude-test".into(),
                    ..AssistantMessage::default()
                })
            } else {
                Message::User(UserMessage::new(format!("{i} {}", "u".repeat(BIG))))
            }
        }));
        for message in messages {
            session.append_message(message).expect("append");
        }
        let path = session.path().to_owned();
        let messages = session.build_context().expect("context").messages;
        let outcome = compact_session(&mut session, &messages).expect("compact");
        let cited = outcome
            .summary
            .lines()
            .find(|line| line.contains("walrus"))
            .expect("the rule is in the summary");
        assert!(cited.ends_with("(#0)"), "{cited}");
        // What the summary cites is what recall opens: the same ref space.
        let index = spidair_compact::RecallIndex::open(&path).expect("index");
        let entry = index.entry(0).expect("entry").expect("content");
        assert!(entry.contains("walrus"), "{entry}");
        for (n, cited) in outcome
            .summary
            .match_indices("(#")
            .filter_map(|(at, _)| outcome.summary[at + 2..].split(')').next()?.parse::<u64>().ok())
            .enumerate()
        {
            assert!(index.entry(cited).expect("entry").is_some(), "citation {n} is #{cited}");
        }
    }

    #[test]
    fn a_session_too_small_to_compact_says_so_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        session
            .append_message(Message::User(UserMessage::new("hi")))
            .expect("append");
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("hello")],
                api: "anthropic-messages".into(),
                provider: "anth".into(),
                model: "claude-test".into(),
                ..AssistantMessage::default()
            }))
            .expect("append");
        let path = session.path().to_owned();
        let messages = session.build_context().expect("context").messages;
        let before = std::fs::read(&path).expect("read");
        let err = compact_session(&mut session, &messages).expect_err("nothing to drop");
        assert_eq!(err.to_string(), "session: Nothing to compact (session too small)");
        assert_eq!(std::fs::read(&path).expect("read"), before, "no line written");
    }

    #[test]
    fn compaction_reads_a_session_with_garbage_lines() {
        // A crash or a second writer can leave blank, torn or non-UTF-8 lines in the file; the session skips them on
        // open. The refs of the entries must still be the positions Recall opens, and compaction must not fail.
        let dir = tempfile::tempdir().expect("temp dir");
        let session = big_session(dir.path());
        let path = session.path().to_owned();
        drop(session);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open for append");
        file.write_all(b"not json\n\n{\"type\":\"message\",\"id\":\"tor\xff\xfe\n{\"type\":\"message\",\"id\":\"cut")
            .expect("garbage");
        drop(file);
        let mut session = Session::open(&path).expect("reopen");
        for i in 6..8 {
            session.append_message(numbered(i)).expect("append");
        }

        let refs = session.path_refs_from(0);
        let index = spidair_compact::RecallIndex::open(&path).expect("index");
        assert_eq!(index.ref_count(), 8);
        for (n, (entry, cited)) in session.path_entries().expect("path").iter().zip(refs).enumerate() {
            assert_eq!(cited, Some(n as u64), "the ref of {}", entry.id());
            let rendered = index.entry(n as u64).expect("entry").expect("content");
            let marker = if n.is_multiple_of(2) { "u" } else { "a" };
            assert!(
                rendered.contains(&format!("{n} {}", marker.repeat(20))),
                "#{n} is entry {n}"
            );
        }

        let messages = session.build_context().expect("context").messages;
        compact_session(&mut session, &messages).expect("compaction past the garbage lines");
        assert_eq!(compaction_count(&path), 1);
    }

    /// A session with a compaction and one turn after it, plus `abandoned` messages of 20k characters on a branch off the
    /// path: the same path and context for any `abandoned`, a bigger file.
    fn compacted_with_abandoned_branch(dir: &Path, abandoned: usize) -> Session {
        let mut session = Session::create(dir, Path::new("/work")).expect("create");
        tool_turns(&mut session, 0, 12);
        let messages = session.build_context().expect("context").messages;
        compact_session(&mut session, &messages).expect("first compaction");
        tool_turns(&mut session, 12, 1);
        let leaf = session.leaf_id().expect("leaf").to_owned();
        let root = session.path_entries().expect("path")[0].id().to_owned();
        session.branch(&root).expect("branch");
        for _ in 0..abandoned {
            session
                .append_message(Message::User(UserMessage::new("x".repeat(20_000))))
                .expect("append");
        }
        session.branch(&leaf).expect("back on the path");
        session
    }

    #[test]
    fn compaction_reads_the_context_window_not_the_file() {
        // The same path and context in a small file and in one with 300 abandoned messages (about 6 MB): the compaction
        // parses the same entries, fewer than the path holds (the entries before the context are not read), and writes
        // the same summary (the abandoned messages are after the context, so the context's refs do not move).
        let small_dir = tempfile::tempdir().expect("temp dir");
        let large_dir = tempfile::tempdir().expect("temp dir");
        let mut small = compacted_with_abandoned_branch(small_dir.path(), 0);
        let mut large = compacted_with_abandoned_branch(large_dir.path(), 300);
        let small_size = std::fs::metadata(small.path()).expect("metadata").len();
        let large_size = std::fs::metadata(large.path()).expect("metadata").len();
        assert!(large_size >= 5 * small_size, "{small_size} and {large_size} bytes");
        let (small_summary, small_read, small_window) = compact_measured(&mut small);
        let (large_summary, large_read, _) = compact_measured(&mut large);
        assert_eq!(large_summary, small_summary);
        assert_eq!(large_read, small_read, "the same entries are read from either file");
        // The context is read three times (the branch, the append's context, the outcome's context): no pass over the
        // path before the context.
        assert!(
            small_read <= 3 * small_window,
            "the compaction read {small_read} entries for a context window of {small_window}"
        );
    }

    /// Compacts the context of `session` once more; returns the summary, the entries the compaction parsed and the
    /// context window (the path entries from the context's start).
    fn compact_measured(session: &mut Session) -> (String, u64, u64) {
        tool_turns(session, 13, 1);
        let messages = session.build_context().expect("context").messages;
        let window = session.path_entries().expect("path").len() - session.context_start();
        let before = entries_loaded_on_this_thread();
        let outcome = compact_session(session, &messages).expect("compaction");
        (outcome.summary, entries_loaded_on_this_thread() - before, window as u64)
    }

    #[test]
    fn one_prompt_tool_loop_compacts_and_keeps_each_call_with_its_result() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        tool_loop(&mut session, 40);
        let messages = session.build_context().expect("context").messages;
        let outcome = compact_session(&mut session, &messages).expect("a one-prompt run compacts");
        assert!(outcome.messages.len() < messages.len(), "the context shrinks");
        assert_every_result_has_its_call(&outcome.messages, 1);
        assert_eq!(compaction_count(session.path()), 1);
    }

    #[test]
    fn compacting_again_with_no_new_prompt_writes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = Session::create(dir.path(), Path::new("/work")).expect("create");
        tool_loop(&mut session, 40);
        let messages = session.build_context().expect("context").messages;
        compact_session(&mut session, &messages).expect("first compaction");
        let path = session.path().to_owned();
        let before = std::fs::read(&path).expect("read");
        let messages = session.build_context().expect("context").messages;
        assert!(
            compact_session(&mut session, &messages).is_err(),
            "the second cut drops nothing new"
        );
        assert_eq!(std::fs::read(&path).expect("read"), before, "no line written");
    }

    #[test]
    fn a_mismatch_names_the_first_differing_message_by_kind() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = big_session(dir.path());
        let context = session.build_context().expect("context").messages;
        let notice = Message::Custom(spidair_types::CustomMessage {
            custom_type: "cache_bust".into(),
            content: spidair_types::UserContent::Text("a notice".into()),
            display: false,
            details: None,
            timestamp: 0,
            extra: spidair_types::Extra::new(),
        });
        let mut inserted = context.clone();
        inserted.insert(2, notice);
        let error = compact_session(&mut session, &inserted).expect_err("a notice the session lacks");
        assert_eq!(
            error.to_string(),
            "session: compaction: the session context differs from the agent messages at #2 (session: user blocks, \
             agent: custom notice (cache_bust)); 6 vs 7 messages"
        );
        let mut shorter = context;
        shorter.pop();
        let error = compact_session(&mut session, &shorter).expect_err("one message fewer");
        assert!(
            error
                .to_string()
                .ends_with("at #5 (session: assistant, agent: end of context); 6 vs 5 messages"),
            "{error}"
        );
    }

    #[test]
    fn a_mismatch_line_has_kinds_counts_and_hashes_but_no_content() {
        let notice = Message::Custom(spidair_types::CustomMessage {
            custom_type: "cache_bust".into(),
            content: spidair_types::UserContent::Text("secret notice text".into()),
            display: false,
            details: None,
            timestamp: 0,
            extra: spidair_types::Extra::new(),
        });
        let dir = tempfile::tempdir().expect("temp dir");
        let context = big_session(dir.path()).build_context().expect("context").messages;
        let mut reordered = context.clone();
        reordered.swap(2, 3);
        let line = super::mismatch_line(&context, &reordered);
        assert!(line.contains("same messages in another order: yes"), "{line}");
        assert!(
            line.contains("at #2 (session: user blocks, agent: assistant)"),
            "{line}"
        );
        let mut inserted = context.clone();
        inserted.insert(2, notice);
        let line = super::mismatch_line(&context, &inserted);
        assert!(
            line.contains("same messages in another order: no (0 only in the session, 1 only in the agent)"),
            "{line}"
        );
        assert!(!line.contains("secret notice text") && !line.contains("aaaa"), "{line}");
        assert!(line.contains("6 vs 7 messages"), "{line}");
        // The two messages at the first difference are told apart by their hashes.
        let (_, hashes) = line.split_once("hashes at #2: ").expect("hashes");
        let (ours, theirs) = hashes.split_once(" vs ").expect("two hashes");
        for hash in [ours, theirs] {
            assert!(
                hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "{line}"
            );
        }
        assert_ne!(ours, theirs, "{line}");
    }

    #[test]
    fn a_reordered_context_compacts_from_the_session_file_and_resyncs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = big_session(dir.path());
        let path = session.path().to_owned();
        let mut reordered = session.build_context().expect("context").messages;
        reordered.swap(2, 3);
        let outcome = compact_session(&mut session, &reordered).expect("the same messages in another order compact");
        assert_eq!(compaction_count(&path), 1, "one entry written");
        assert!(matches!(outcome.messages.first(), Some(Message::CompactionSummary(_))));
        // The session's order was summarised, not the agent's: the same session compacted as it is gives this summary.
        let other = tempfile::tempdir().expect("temp dir");
        let mut unswapped = big_session(other.path());
        let context = unswapped.build_context().expect("context").messages;
        let expected = compact_session(&mut unswapped, &context).expect("compact").summary;
        assert_eq!(outcome.summary, expected);
        let reopened = Session::open(&path).expect("reopen");
        assert_eq!(
            reopened.build_context().expect("context").messages,
            outcome.messages,
            "the agent gets the session file's context"
        );
    }

    #[test]
    fn a_message_missing_on_one_side_is_refused_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = big_session(dir.path());
        let path = session.path().to_owned();
        let mut missing = session.build_context().expect("context").messages;
        missing.remove(1);
        let before = std::fs::read(&path).expect("read");
        let error = compact_session(&mut session, &missing).expect_err("a message the agent lacks");
        assert!(
            error
                .to_string()
                .ends_with("at #1 (session: assistant, agent: user blocks); 6 vs 5 messages"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).expect("read"), before, "no line written");
    }

    #[tokio::test]
    async fn manual_compact_of_a_built_file_session_persists_one_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let session = big_session(dir.path());
        let path: PathBuf = session.path().to_owned();
        drop(session);
        let args = Args::try_parse_from(["spidair", "--session", path.to_str().expect("utf-8 path")]).expect("args");
        let built = crate::setup::build(&args, &config, dir.path(), Vec::new(), &env).expect("build");
        built
            .agent
            .compact()
            .await
            .expect("manual compact without auto settings");
        assert_eq!(compaction_count(&path), 1);
    }

    #[tokio::test]
    async fn recall_is_offered_for_file_sessions_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config = config(dir.path());
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let session = big_session(dir.path());
        let path = session.path().to_owned();
        drop(session);
        let file = Args::try_parse_from([
            "spidair",
            "--session",
            path.to_str().expect("utf-8 path"),
            "--tools",
            "recall",
        ])
        .expect("args");
        assert!(
            crate::setup::build(&file, &config, dir.path(), Vec::new(), &env).is_ok(),
            "recall for a file session"
        );
        let memory = Args::try_parse_from(["spidair", "--no-session", "--tools", "recall"]).expect("args");
        assert!(
            crate::setup::build(&memory, &config, dir.path(), Vec::new(), &env).is_err(),
            "no recall without a session file"
        );
    }

    /// The window of the interactive test model, in tokens, and its output limit.
    const WINDOW_TOKENS: u64 = 60_000;
    const MODEL_OUTPUT: u64 = 8192;
    /// Characters of each tool result: about 5,000 tokens by the mock's count (request bytes / 4).
    const RESULT_CHARS: usize = 20_000;

    /// Calls `read` with a result of [`RESULT_CHARS`] characters.
    struct BigRead;

    impl Tool for BigRead {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: "read".into(),
                description: "Read a file".into(),
                parameters: json!({"type": "object", "properties": {"n": {"type": "integer"}}}),
                ..Default::default()
            }
        }

        fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async move {
                Ok(ToolOutcome::Done(ToolOutput::text(format!(
                    "{args} {}",
                    "r".repeat(RESULT_CHARS)
                ))))
            })
        }
    }

    /// The scripted Anthropic API: the first `calls` requests call `read` (each with its own `n`), the rest answer `done`.
    /// Every reply reports the request's size (body bytes / 4) as its input tokens, as the API counts the prompt.
    struct Scripted {
        calls: usize,
        served: AtomicUsize,
    }

    impl Respond for Scripted {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let n = self.served.fetch_add(1, Ordering::SeqCst);
            let input = u64::try_from(request.body.len()).unwrap_or(u64::MAX) / 4;
            let events = if n < self.calls {
                stream(
                    &json!({"type": "tool_use", "id": format!("toolu_{n}"), "name": "read", "input": {}}),
                    &[json!({"type": "input_json_delta", "partial_json": json!({"n": n}).to_string()})],
                    "tool_use",
                    input,
                )
            } else {
                stream(
                    &json!({"type": "text", "text": ""}),
                    &[json!({"type": "text_delta", "text": "done"})],
                    "end_turn",
                    input,
                )
            };
            ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
        }
    }

    /// One Anthropic reply: a message with one content block `block` streamed as `deltas`, then `stop`.
    fn stream(block: &Value, deltas: &[Value], stop: &str, input: u64) -> String {
        let mut events = vec![
            json!({"type": "message_start", "message": {"id": "msg_test", "model": "claude-test",
                "usage": {"input_tokens": input, "output_tokens": 1,
                    "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": block}),
        ];
        events.extend(
            deltas
                .iter()
                .map(|d| json!({"type": "content_block_delta", "index": 0, "delta": d})),
        );
        events.push(json!({"type": "content_block_stop", "index": 0}));
        events.push(json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}}));
        events.push(json!({"type": "message_stop"}));
        events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or_default()))
            .collect::<Vec<String>>()
            .concat()
    }

    /// An interactive run of the session `shared` on the mock API at `server`: the agent compacts with [`HostCompaction`]
    /// and the session saver writes its events, as an interactive run does.
    async fn interactive_run(server: &MockServer, shared: &SharedSession, prompt: &str) -> Agent {
        let model = Model {
            id: "claude-test".into(),
            name: "claude-test".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: server.uri(),
            context_window: WINDOW_TOKENS,
            max_tokens: MODEL_OUTPUT,
            compat: Some(json!({"supportsMidConvoSystemMessages": true})),
            ..Model::default()
        };
        let provider =
            spidair_provider::provider_for(&model, Auth::ApiKey(Secret("test-key".into()))).expect("provider");
        let mut cfg = AgentConfig::new(provider, model);
        cfg.tools = vec![Arc::new(BigRead)];
        cfg.compaction =
            Some(Arc::new(HostCompaction::new(shared.clone(), CompactionSettings::default())) as Arc<dyn Compaction>);
        let agent = Agent::new(cfg);
        let saver = Saver::start(agent.subscribe(), Some(shared.clone()));
        agent.prompt(UserMessage::new(prompt)).await;
        saver.finish().await.expect("saver");
        agent
    }

    /// The error texts of the failed responses in `agent`'s conversation.
    fn errors(agent: &Agent) -> Vec<String> {
        agent
            .messages()
            .iter()
            .filter_map(|m| match m {
                Message::Assistant(a) if a.stop_reason == StopReason::Error => a.error_message.clone(),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn an_interactive_tool_loop_at_the_window_compacts_once_and_retries_with_the_normal_limit() {
        // 14 calls of about 5,000 tokens each reach the window's room for an answer after about 10 of them: the request
        // after that one is refused, compacted and retried, and no request goes out with a clamped output limit.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Scripted {
                calls: 14,
                served: AtomicUsize::new(0),
            })
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("temp dir");
        let session = Session::create(dir.path(), Path::new("/work")).expect("create");
        let path = session.path().to_owned();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let agent = interactive_run(&server, &shared, "go").await;

        assert_eq!(compaction_count(&path), 1, "one compaction");
        assert!(
            matches!(agent.messages().last(), Some(Message::Assistant(a)) if a.stop_reason == StopReason::Stop),
            "the run ends with the answer"
        );
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(
            requests.len(),
            15,
            "14 calls and the answer; the refused request is not sent"
        );
        // Every request, the retry included, is sent at or above the floor (see `convert::output_limit`).
        for (n, request) in requests.iter().enumerate() {
            let body: Value = request.body_json().expect("json body");
            let sent = body["max_tokens"].as_u64().expect("max_tokens");
            assert!(
                sent >= MODEL_OUTPUT.min(4096),
                "request {n} is sent with {sent} output tokens"
            );
        }
        // The retry is the request after the compaction, the first one smaller than the request before it.
        let retry = requests
            .windows(2)
            .find(|pair| pair[1].body.len() < pair[0].body.len())
            .expect("a retry after the compaction");
        let body: Value = retry[1].body_json().expect("json body");
        assert_eq!(body["max_tokens"].as_u64(), Some(MODEL_OUTPUT), "the retry's limit");
    }

    #[tokio::test]
    async fn an_interactive_overflow_that_compaction_cannot_cut_ends_the_run_with_one_error() {
        // One prompt of about 50,000 tokens: the window leaves no room for an answer and the prompt is the whole tail, so
        // the cut drops nothing. The run ends with the overflow's error; nothing is sent and no entry is written.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Scripted {
                calls: 0,
                served: AtomicUsize::new(0),
            })
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("temp dir");
        let session = Session::create(dir.path(), Path::new("/work")).expect("create");
        let path = session.path().to_owned();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let agent = interactive_run(&server, &shared, &"x".repeat(200_000)).await;

        assert!(
            server.received_requests().await.expect("recording").is_empty(),
            "no request is sent"
        );
        assert_eq!(compaction_count(&path), 0, "no entry is written");
        let errors = errors(&agent);
        assert_eq!(errors.len(), 1, "one error ends the run: {errors:?}");
        assert!(errors[0].contains("context window exceeded"), "{}", errors[0]);
    }
}
