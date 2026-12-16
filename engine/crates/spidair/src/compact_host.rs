//! The host of compaction: persists Pi-format compaction entries through the shared session and reports the
//! context the session builds afterwards (see `spidair_agent::Compaction`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use spidair::config::{CompactionSettings, auto_threshold, overflow_retry_allowed};
use spidair_agent::{CompactOutcome, Compaction, context_tokens};
use spidair_compact::{CompactInput, Source};
use spidair_session::{Entry, NewCompaction, Session};
use spidair_types::{BoxFuture, CancelToken, Error, Message, Model, Result};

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

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(Error::Aborted);
            }
            // Sync section: no await while the session lock is held.
            let mut session = lock(&self.session);
            compact_session(&mut session, messages)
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
    fn summary(self, path: &[Entry], first_kept: &str, dropped: &[Source<'_>], previous: Option<&str>) -> String {
        match self {
            Policy::Vcc => spidair_compact::compact(&CompactInput {
                dropped,
                previous_summary: previous,
            }),
            Policy::Headless => compact_headless::summary(path, first_kept, dropped, previous),
        }
    }
}

/// Compacts `messages` (the agent's context) into one persisted compaction entry of `session`, with the interactive
/// (vcc) policy.
pub(crate) fn compact_session(session: &mut Session, messages: &[Message]) -> Result<CompactOutcome> {
    compact_with(session, messages, Policy::Vcc)
}

/// Compacts `messages` (the agent's context) into one persisted compaction entry of `session` under `policy`.
pub(crate) fn compact_with(session: &mut Session, messages: &[Message], policy: Policy) -> Result<CompactOutcome> {
    let context = session.build_context()?;
    if context.messages != messages {
        return Err(Error::Session(
            "compaction: the session context differs from the agent messages".into(),
        ));
    }
    let path = session.path_entries()?;
    let ids = context_entry_ids(&path)?;
    if ids.len() != messages.len() {
        return Err(Error::Session(
            "compaction: cannot map the context to session entries".into(),
        ));
    }
    let refs = refs_by_id(session.path())?;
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
    let previous_summary = last_summary(&path);
    let first_kept_entry_id = ids[cut].clone();
    let summary = policy.summary(&path, &first_kept_entry_id, &dropped, previous_summary.as_deref());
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

/// The summary of the last compaction entry on the path, if any.
fn last_summary(path: &[Entry]) -> Option<String> {
    path.iter().rev().find_map(|e| match e {
        Entry::Compaction(c) => Some(c.summary.clone()),
        _ => None,
    })
}

/// The entry id behind each message of `build_context`, in the same order: the last compaction first (its system
/// message, when it has one, and its summary), then the kept range without its system messages, then what follows the
/// compaction, as `build_context` selects them. Listing the kept range before the compaction paired every kept message
/// with an entry `1 + system` places later, so a second compaction recorded the entry after the user message it cut
/// at (a `toolResult` whose call was dropped, which Anthropic refuses on every later request).
fn context_entry_ids(path: &[Entry]) -> Result<Vec<String>> {
    let last = path.iter().rposition(|e| matches!(e, Entry::Compaction(_)));
    let mut ids = Vec::new();
    let Some(c) = last else {
        ids.extend(path.iter().flat_map(|e| contributes(e, false)));
        return Ok(ids);
    };
    let Entry::Compaction(compaction) = &path[c] else {
        return Err(Error::Session("compaction: entry kind changed".into()));
    };
    let kept_start = path[..c].iter().position(|e| e.id() == compaction.first_kept_entry_id);
    ids.extend(contributes(&path[c], false));
    if let Some(start) = kept_start {
        ids.extend(path[start..c].iter().flat_map(|e| contributes(e, true)));
    }
    ids.extend(path[c + 1..].iter().flat_map(|e| contributes(e, false)));
    Ok(ids)
}

/// The messages `entry` gives to the context, as their entry id (one per message). `kept` drops system messages and
/// earlier compactions: `build_context` projects only the last compaction (the first entry it selects), so a kept range
/// that reaches back past an earlier compaction (a compaction soon after another) gives nothing for that entry. Counting
/// it made the ids one longer than the messages, and the third compaction refused ("cannot map the context").
fn contributes(entry: &Entry, kept: bool) -> Vec<String> {
    let id = entry.id().to_owned();
    match entry {
        Entry::Message(e) if kept && matches!(e.message, Message::System(_)) => Vec::new(),
        Entry::Compaction(_) if kept => Vec::new(),
        Entry::Message(_) | Entry::CustomMessage(_) => vec![id],
        Entry::BranchSummary(e) if !e.summary.is_empty() => vec![id],
        Entry::Compaction(e) => vec![id; 1 + usize::from(e.system_message.is_some())],
        _ => Vec::new(),
    }
}

/// `#N` ref of each entry id in the session file, `None` for an entry outside the ref space; the last occurrence of
/// an id wins.
///
/// The refs are Node pi-vcc's (`spidair_compact::counted_entry`): the position among the session's message entries,
/// counted over the whole file so that abandoned branches and earlier compaction windows keep their numbers. A
/// summary written here cites the same entry a pi-vcc summary of the same file would.
///
/// Lines that are not JSON (blank, torn, non-UTF-8) are skipped and take no number, as the session and the recall index
/// skip them, so the numbers match the index's.
fn refs_by_id(path: &Path) -> Result<HashMap<String, Option<u64>>> {
    let bytes = std::fs::read(path)?;
    let mut refs = HashMap::new();
    let mut next = 0;
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else {
            next += u64::from(spidair_compact::counted_entry(&value));
            continue;
        };
        let n = spidair_compact::counted_entry(&value).then(|| {
            next += 1;
            next - 1
        });
        refs.insert(id.to_owned(), n);
    }
    Ok(refs)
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
    use std::sync::{Arc, Mutex};

    use clap::Parser;
    use spidair::config::{AgentDir, CompactionSettings, Config, Env};
    use spidair_agent::Compaction;
    use spidair_session::{Entry, Session};
    use spidair_types::{
        AssistantMessage, CancelToken, ContentBlock, Message, Model, ToolCall, ToolResultMessage, UserMessage,
    };

    use super::{HostCompaction, SharedSession, compact_session};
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
        // `#N` counts message entries only, as Node's pi-vcc numbers them (`refs_by_id`): the model change before the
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

        let refs = super::refs_by_id(&path).expect("refs");
        let index = spidair_compact::RecallIndex::open(&path).expect("index");
        assert_eq!(index.ref_count(), 8);
        for (n, entry) in session.path_entries().expect("path").iter().enumerate() {
            assert_eq!(refs[entry.id()], Some(n as u64), "the ref of entry {n}");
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
    fn a_mismatch_returns_an_error_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut session = big_session(dir.path());
        let path = session.path().to_owned();
        let mut messages = session.build_context().expect("context").messages;
        messages.pop();
        let before = std::fs::read(&path).expect("read");
        assert!(compact_session(&mut session, &messages).is_err());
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
}
