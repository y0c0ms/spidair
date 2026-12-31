//! The inbox: what the operator should see of a session, kept as entries of type `inbox`.
//!
//! An item is written as a snapshot each time it changes (an entry holds the whole item); the latest snapshot of an
//! item id is the item, and the first snapshot's entry id is the id. Three kinds of item:
//!
//! - [`Thread`]: the operator's messages sent while a run was busy, with the agent's replies (`you` and `me` lines,
//!   each with its time and the message entry it came from). An explicit answer (the `answer` tool) wins over the
//!   automatic reply, which is the first assistant text after the message was consumed.
//! - [`Question`]: a question the agent asked: through the `ask` tool (it does not wait; its default is taken when
//!   the run ends unanswered) or through the `ask_user_question` dialog (recorded answered). One that nobody has to
//!   answer any more is closed, with why ([`Question::closed`]): a subagent run's when the run takes no reply, the
//!   agent's when the operator answered it in the chat (the agent says so with the `answer` tool), a command guard's
//!   notice when the run that was blocked went on, or after a day.
//! - [`Progress`]: a milestone the agent reported with the `progress` tool.
//!
//! Capture is driven by the agent's events in the order they are saved ([`crate::save_event`]). A user message is
//! busy when the run has already produced an assistant message: it was queued or steered during the run. An idle
//! prompt starts a run and creates nothing. The tools' calls are recorded from their arguments when their results are
//! saved, so the tools themselves need no session.
//!
//! Entries of older spidair versions read as unknown entries and stay tree nodes; see the tolerance tests.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spidair_types::ids::now_ms;
use spidair_types::{AssistantMessage, Error, Extra, Message, Result, StopReason, ToolResultMessage, UserMessage};

use crate::entry::{Entry, InboxEntry};
use crate::index::Kind;
use crate::session::Session;

/// The `answer` tool: the operator's answer to a thread, recorded as an explicit `me` line.
pub const ANSWER_TOOL: &str = "answer";
/// The `ask` tool: a question that does not block the run.
pub const ASK_TOOL: &str = "ask";
/// The `progress` tool: a milestone.
pub const PROGRESS_TOOL: &str = "progress";
/// `spidair_ask::TOOL_NAME`: the blocking questionnaire, recorded as answered questions.
pub const ASK_USER_TOOL: &str = "ask_user_question";

/// [`Question::closed`]: the subagent run that asked takes no reply any more.
pub const CLOSED_RUN_ENDED: &str = "its run ended";
/// [`Question::closed`]: the operator answered it in the chat.
pub const CLOSED_CHAT: &str = "answered in the chat";
/// [`Question::closed`]: a command guard's notice from a day ago or more.
pub const CLOSED_OLD: &str = "a day old";
/// [`Question::closed`]: a command guard's notice whose run finished without the blocked call.
pub const CLOSED_WENT_ON: &str = "the run went on";
/// [`Question::closed`]: the operator dismissed it.
pub const CLOSED_DISMISSED: &str = "dismissed";

/// How long a command guard's notice waits.
const NOTICE_LIFE_MS: u64 = 24 * 60 * 60 * 1000;

/// The word the `ask` tool's receipt gives the agent for its question: `answer` with it closes the question the operator
/// answered in the chat. It is the number of the question in the session (see [`Session::last_ask_number`]): a provider's
/// call ids are not used, some repeat from one turn to the next.
pub fn ask_handle(number: u64) -> String {
    format!("q-{number}")
}

/// The key of an `ask` result's details that holds the question's [`ask_handle`].
pub const ASK_HANDLE_DETAIL: &str = "handle";

/// An answer the operator gave in the chat to a question a subagent run asked, which the run still has to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatReply {
    /// The question's id.
    pub question: String,
    /// The run that asked.
    pub run: String,
    /// The answer, as the agent recorded it.
    pub answer: String,
}

/// The tools whose calls the capture reads.
const RECORDED_CALLS: [&str; 4] = [ANSWER_TOOL, ASK_TOOL, PROGRESS_TOOL, ASK_USER_TOOL];

/// One inbox item (the `item` of an `inbox` entry), tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InboxItem {
    /// An answer thread.
    Thread(Thread),
    /// A question.
    Question(Question),
    /// A progress milestone.
    Progress(Progress),
}

/// The kinds of [`InboxItem`], for filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// [`InboxItem::Thread`].
    Thread,
    /// [`InboxItem::Question`].
    Question,
    /// [`InboxItem::Progress`].
    Progress,
}

impl InboxItem {
    /// The item id.
    pub fn id(&self) -> &str {
        match self {
            Self::Thread(t) => &t.id,
            Self::Question(q) => &q.id,
            Self::Progress(p) => &p.id,
        }
    }

    /// The kind of the item.
    pub fn kind(&self) -> ItemKind {
        match self {
            Self::Thread(_) => ItemKind::Thread,
            Self::Question(_) => ItemKind::Question,
            Self::Progress(_) => ItemKind::Progress,
        }
    }

    /// True when the item is unread: a thread whose last line is the agent's and that is not done, a question with no
    /// answer that is not done, a progress milestone not seen yet.
    pub fn is_unread(&self) -> bool {
        match self {
            Self::Thread(t) => !t.done && t.items.last().is_some_and(|l| l.from == Speaker::Me),
            Self::Question(q) => !q.done && q.answer.is_none(),
            Self::Progress(p) => !p.seen,
        }
    }
}

/// An answer thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    /// The item id (the entry that opened the thread).
    pub id: String,
    /// The lines, in order.
    #[serde(default)]
    pub items: Vec<ThreadLine>,
    /// True once the operator marked it done (it leaves the unread count and moves to the seen list).
    #[serde(default)]
    pub done: bool,
}

/// Who speaks in a thread line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaker {
    /// The operator.
    You,
    /// The agent.
    Me,
}

/// One line of a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLine {
    /// Who said it.
    pub from: Speaker,
    /// Unix time in ms.
    pub at: u64,
    /// The message entry the line came from (`None` for an explicit answer, which the tool recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The text.
    pub text: String,
    /// True for an answer the agent gave through the `answer` tool.
    #[serde(default, skip_serializing_if = "is_false")]
    pub explicit: bool,
}

/// The subagent run a question or milestone came from: its run id and agent name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRef {
    /// The run id.
    pub id: String,
    /// The agent's name.
    pub agent: String,
}

/// A question the agent asked.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of the entry in the session file: each is its own field there"
)]
pub struct Question {
    /// The item id (the entry that recorded the question).
    pub id: String,
    /// The question.
    pub text: String,
    /// The subagent run that asked it: answering replies to the run. `None` for the session's own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunRef>,
    /// The options, in order (empty for a free-text question).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The option taken when the run ends unanswered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The option the agent recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// The answer: an option or free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// True when `answer` is the default that was taken, not the operator's.
    #[serde(default, skip_serializing_if = "is_false")]
    pub by_default: bool,
    /// Unix time in ms.
    pub asked_at: u64,
    /// Unix time in ms of the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<u64>,
    /// True once the operator dismissed it or it was answered in a dialog (it moves to the seen list).
    #[serde(default, skip_serializing_if = "is_false")]
    pub done: bool,
    /// True when the session's own agent asked the same question with `ask` after the subagent run asked it: one item
    /// with both sources, so the run's question is not listed twice.
    #[serde(default, skip_serializing_if = "is_false")]
    pub also_asked: bool,
    /// The word the agent knows its question by (see [`ask_handle`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// A command guard's notice of a call it did not run while nobody could answer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub notice: bool,
    /// Why it no longer waits, when it closed without an answer given to it in the tab (see the `CLOSED_` words).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
}

impl Question {
    /// Whether it still waits for the operator.
    pub fn waits(&self) -> bool {
        !self.done && self.answer.is_none()
    }

    /// Whether it is a command guard's notice. Those an older spidair wrote are known by their words.
    pub fn is_notice(&self) -> bool {
        self.notice
            || self.run.is_none()
                && self.handle.is_none()
                && (self.text.starts_with("The command guard blocked ")
                    || self.text.starts_with("A ") && self.text.contains(" call did not run. "))
    }

    fn close(&mut self, why: &str) {
        self.done = true;
        self.closed = Some(why.to_owned());
    }
}

/// A progress milestone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// The item id (the entry that recorded it).
    pub id: String,
    /// The milestone.
    pub text: String,
    /// The track it belongs to (a free label), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// The subagent run that reported it. `None` for the session's own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunRef>,
    /// Unix time in ms.
    pub at: u64,
    /// True once the operator has seen it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub seen: bool,
}

/// Unread items per kind (the tab badge is their sum).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InboxCounts {
    /// Unread threads.
    pub threads: usize,
    /// Unanswered questions.
    pub questions: usize,
    /// Progress milestones not seen.
    pub progress: usize,
}

impl InboxCounts {
    /// The badge: the unread items of all kinds.
    pub fn total(&self) -> usize {
        self.threads + self.questions + self.progress
    }
}

/// The unread counts of `items`.
pub fn unread_counts(items: &[InboxItem]) -> InboxCounts {
    let mut counts = InboxCounts::default();
    for item in items.iter().filter(|i| i.is_unread()) {
        match item.kind() {
            ItemKind::Thread => counts.threads += 1,
            ItemKind::Question => counts.questions += 1,
            ItemKind::Progress => counts.progress += 1,
        }
    }
    counts
}

/// What the capture remembers between the events of a session (never written to the file).
#[derive(Debug, Default)]
pub(crate) struct InboxTracker {
    /// The current run has produced an assistant message: a user message now is busy.
    assistant_seen: bool,
    /// The thread the current run's messages join.
    open: Option<String>,
    /// The thread whose next assistant text becomes its automatic `me` line.
    pending_me: Option<String>,
    /// The thread the next user message joins (see [`Session::continue_thread`]).
    reply: Option<String>,
    /// Calls the capture records, until their results are saved: call id, tool name, arguments.
    calls: Vec<(String, String, Value)>,
    /// Questions asked in the current run that have a default: they take it when the run ends unanswered.
    asked: Vec<String>,
    /// Command guard notices filed in the current run: the run that goes on to its end leaves them behind.
    notices: Vec<String>,
    /// The current run's last response failed: the run did not go on to its end.
    failed: bool,
    /// Chat answers to subagent runs' questions, until the host takes them.
    chat_replies: Vec<ChatReply>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_false(b: &bool) -> bool {
    !*b
}

/// The text of a string argument, if it is one.
fn str_arg(args: &Value, name: &str) -> Option<String> {
    args.get(name).and_then(Value::as_str).map(str::to_owned)
}

/// The chosen labels of a multi-select answer, joined; `None` when none was chosen.
fn selected_text(answer: &Value) -> Option<String> {
    let picked: Vec<&str> = answer
        .get("selected")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    (!picked.is_empty()).then(|| picked.join(", "))
}

/// The strings of an array argument (non-strings are skipped).
fn str_list(args: &Value, name: &str) -> Vec<String> {
    args.get(name)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Whether two question texts are the same question: case, runs of white space and the final punctuation do not count.
fn same_question(a: &str, b: &str) -> bool {
    let key = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
            .trim_end_matches(['?', '.', '!'])
            .trim_end()
            .to_owned()
    };
    key(a) == key(b)
}

/// The thread that `target` names (its id, or the id of a message among its lines); with no target, the latest one
/// that is not done.
fn thread_for_answer(threads: Vec<Thread>, target: Option<&str>) -> Option<Thread> {
    match target {
        Some(t) => threads
            .into_iter()
            .find(|th| th.id == t || th.items.iter().any(|l| l.source.as_deref() == Some(t))),
        None => threads.into_iter().rev().find(|th| !th.done),
    }
}

impl Session {
    /// The inbox items of the file, in the order they were first written, each as its latest snapshot. `kind` keeps
    /// one kind only. Reads only the inbox entries.
    pub fn inbox_items(&self, kind: Option<ItemKind>) -> Result<Vec<InboxItem>> {
        let mut items: Vec<InboxItem> = Vec::new();
        let mut position: HashMap<String, usize> = HashMap::new();
        for entry in self.load(&self.indices_of(&Kind::Inbox))? {
            let Entry::Inbox(InboxEntry { item, .. }) = entry else {
                continue;
            };
            if let Some(&i) = position.get(item.id()) {
                items[i] = item;
            } else {
                position.insert(item.id().to_owned(), items.len());
                items.push(item);
            }
        }
        Ok(items
            .into_iter()
            .filter(|i| kind.is_none_or(|k| i.kind() == k))
            .collect())
    }

    /// The unread counts (see [`InboxItem::is_unread`]).
    pub fn inbox_counts(&self) -> Result<InboxCounts> {
        Ok(unread_counts(&self.inbox_items(None)?))
    }

    /// Marks a thread or a question done (`d`): it leaves the unread count.
    pub fn mark_done(&mut self, id: &str) -> Result<()> {
        match self.inbox_item(id)? {
            InboxItem::Thread(mut t) => {
                t.done = true;
                self.put_item(InboxItem::Thread(t))
            }
            InboxItem::Question(mut q) => {
                q.close(CLOSED_DISMISSED);
                self.put_item(InboxItem::Question(q))
            }
            InboxItem::Progress(_) => Err(Error::Session(format!("inbox item {id} is progress: use mark_seen"))),
        }
    }

    /// Dismisses the questions of `ids` that still wait (the Todo tab's `D`: the ones it asked about, so one that came
    /// after the question stays). Returns how many.
    pub fn dismiss_questions(&mut self, ids: &[String]) -> Result<usize> {
        let mut waiting = self.waiting_questions()?;
        waiting.retain(|q| ids.contains(&q.id));
        let count = waiting.len();
        for mut q in waiting {
            q.close(CLOSED_DISMISSED);
            self.put_item(InboxItem::Question(q))?;
        }
        Ok(count)
    }

    /// The ids of the subagent runs whose questions still wait, each once.
    pub fn waiting_question_runs(&self) -> Result<Vec<String>> {
        let mut runs: Vec<String> = self
            .waiting_questions()?
            .into_iter()
            .filter_map(|q| q.run.map(|run| run.id))
            .collect();
        runs.sort_unstable();
        runs.dedup();
        Ok(runs)
    }

    /// Closes the questions nobody has to answer any more at `now` (unix ms): a subagent run's when `run_waits` says the
    /// run takes no reply, unless the session's agent asked it too, and a command guard's notice a day after it was
    /// filed. Returns how many.
    pub fn close_stale_questions(&mut self, now: u64, run_waits: &dyn Fn(&str) -> bool) -> Result<usize> {
        let mut closed = 0;
        for mut q in self.waiting_questions()? {
            let why = match &q.run {
                Some(run) if !q.also_asked && !run_waits(&run.id) => CLOSED_RUN_ENDED,
                None if q.is_notice() && now.saturating_sub(q.asked_at) >= NOTICE_LIFE_MS => CLOSED_OLD,
                _ => continue,
            };
            q.close(why);
            self.put_item(InboxItem::Question(q))?;
            closed += 1;
        }
        Ok(closed)
    }

    /// The questions that still wait, in the order they were first written.
    fn waiting_questions(&self) -> Result<Vec<Question>> {
        Ok(self
            .inbox_items(Some(ItemKind::Question))?
            .into_iter()
            .filter_map(|i| match i {
                InboxItem::Question(q) if q.waits() => Some(q),
                _ => None,
            })
            .collect())
    }

    /// The waiting question the `answer` tool's `target` names: the operator answered it in the chat.
    pub fn chat_question(&self, target: Option<&str>) -> Result<Option<Question>> {
        let Some(target) = target else {
            return Ok(None);
        };
        Ok(self
            .waiting_questions()?
            .into_iter()
            .rev()
            .find(|q| (q.run.is_none() || q.also_asked) && (q.handle.as_deref() == Some(target) || q.id == target)))
    }

    /// The chat answers that runs still have to get, each given once. The host sends each as a reply to its run, and then
    /// closes the question with [`Session::close_answered_in_chat`]: a host that sends none leaves them waiting.
    pub fn take_chat_replies(&mut self) -> Vec<ChatReply> {
        std::mem::take(&mut self.inbox.chat_replies)
    }

    /// Closes question `id` with the `answer` given in the chat, if it still waits.
    pub fn close_answered_in_chat(&mut self, id: &str, answer: &str) -> Result<()> {
        let InboxItem::Question(mut q) = self.inbox_item(id)? else {
            return Err(Error::Session(format!("inbox item {id} is not a question")));
        };
        if !q.waits() {
            return Ok(());
        }
        q.answer = Some(answer.to_owned());
        q.answered_at = Some(now_ms());
        q.close(CLOSED_CHAT);
        self.put_item(InboxItem::Question(q))
    }

    /// The highest number an `ask` question of the session has (see [`ask_handle`]); 0 without one.
    pub fn last_ask_number(&self) -> Result<u64> {
        Ok(self
            .inbox_items(Some(ItemKind::Question))?
            .into_iter()
            .filter_map(|i| match i {
                InboxItem::Question(q) => q.handle?.strip_prefix("q-")?.parse().ok(),
                _ => None,
            })
            .max()
            .unwrap_or(0))
    }

    /// Marks a progress milestone seen.
    pub fn mark_seen(&mut self, id: &str) -> Result<()> {
        match self.inbox_item(id)? {
            InboxItem::Progress(mut p) => {
                p.seen = true;
                self.put_item(InboxItem::Progress(p))
            }
            _ => Err(Error::Session(format!("inbox item {id} is not progress"))),
        }
    }

    /// Records a question that subagent run `run` asked its supervisor (its `contact_supervisor` need or its `ask` tool).
    /// The operator's answer replies to the run (see [`Session::question_run`]).
    pub fn record_run_question(
        &mut self,
        run: RunRef,
        text: String,
        options: Vec<String>,
        default: Option<String>,
        recommended: Option<String>,
    ) -> Result<()> {
        self.append_inbox(|id| {
            InboxItem::Question(Question {
                id,
                text,
                run: Some(run),
                options,
                default,
                recommended,
                answer: None,
                by_default: false,
                asked_at: now_ms(),
                answered_at: None,
                done: false,
                also_asked: false,
                handle: None,
                notice: false,
                closed: None,
            })
        })
        .map(|_| ())
    }

    /// Records a question the session's own agent could not put to the operator (the command guard, in away mode, where
    /// nobody can answer): an unanswered Question with no run and no options.
    pub fn record_question(&mut self, text: String) -> Result<()> {
        let id = self.append_inbox(|id| {
            InboxItem::Question(Question {
                id,
                text,
                run: None,
                options: Vec::new(),
                default: None,
                recommended: None,
                answer: None,
                by_default: false,
                asked_at: now_ms(),
                answered_at: None,
                done: false,
                also_asked: false,
                handle: None,
                notice: true,
                closed: None,
            })
        })?;
        self.inbox.notices.push(id);
        Ok(())
    }

    /// Records a milestone that subagent run `run` reported (its `progress_update` or its `progress` tool).
    pub fn record_run_progress(&mut self, run: RunRef, text: String, track: Option<String>) -> Result<()> {
        self.append_inbox(|id| {
            InboxItem::Progress(Progress {
                id,
                text,
                track,
                run: Some(run),
                at: now_ms(),
                seen: false,
            })
        })
        .map(|_| ())
    }

    /// The subagent run question `id` came from, when it came from one.
    pub fn question_run(&self, id: &str) -> Result<Option<RunRef>> {
        match self.inbox_item(id)? {
            InboxItem::Question(q) => Ok(q.run),
            _ => Err(Error::Session(format!("inbox item {id} is not a question"))),
        }
    }

    /// Records the operator's answer to question `id` (an option or free text). Returns the text to send to the model
    /// as the operator's message: the question and the answer. An answer the operator gave wins over a default that was
    /// taken; any other earlier answer is an error.
    pub fn answer_question(&mut self, id: &str, answer: &str) -> Result<String> {
        let InboxItem::Question(mut q) = self.inbox_item(id)? else {
            return Err(Error::Session(format!("inbox item {id} is not a question")));
        };
        if q.answer.is_some() && !q.by_default {
            return Err(Error::Session(format!("question {id} is already answered")));
        }
        if let Some(why) = &q.closed {
            return Err(Error::Session(format!("question {id} is closed: {why}")));
        }
        q.answer = Some(answer.to_owned());
        q.by_default = false;
        q.answered_at = Some(now_ms());
        let text = format!("{}\n\nAnswer: {answer}", q.text);
        self.put_item(InboxItem::Question(q))?;
        Ok(text)
    }

    /// The reply attachment for item `id` (the prompt chip): the question, and the earlier answer when there is one.
    /// `None` when there is no such item.
    pub fn reply_attachment(&self, id: &str) -> Result<Option<String>> {
        let items = self.inbox_items(None)?;
        let Some(item) = items.into_iter().find(|i| i.id() == id) else {
            return Ok(None);
        };
        Ok(Some(match item {
            InboxItem::Thread(t) => {
                let question = t.items.iter().rev().find(|l| l.from == Speaker::You);
                let answer = t.items.iter().rev().find(|l| l.from == Speaker::Me);
                let question = question.map_or("", |l| l.text.as_str());
                match answer {
                    Some(a) => format!("Re: {question}\nEarlier answer: {}", a.text),
                    None => format!("Re: {question}"),
                }
            }
            InboxItem::Question(q) => match q.answer {
                Some(a) => format!("Re: {}\nAnswer: {a}", q.text),
                None => format!("Re: {}", q.text),
            },
            InboxItem::Progress(p) => format!("Re: {}", p.text),
        }))
    }

    /// Whether the `answer` tool has a thread to answer: the one `target` names, or with no target the latest one that
    /// is not done.
    pub fn has_thread_for_answer(&self, target: Option<&str>) -> Result<bool> {
        let threads = self
            .inbox_items(Some(ItemKind::Thread))?
            .into_iter()
            .filter_map(|i| match i {
                InboxItem::Thread(t) => Some(t),
                _ => None,
            })
            .collect();
        Ok(thread_for_answer(threads, target).is_some())
    }

    /// The next user message joins thread `id` (a reply sent with the chip), even when no run is busy. A thread that
    /// is done does not take it: the message opens a new one.
    pub fn continue_thread(&mut self, id: &str) -> Result<()> {
        match self.inbox_item(id)? {
            InboxItem::Thread(_) => {
                self.inbox.reply = Some(id.to_owned());
                Ok(())
            }
            _ => Err(Error::Session(format!("inbox item {id} is not a thread"))),
        }
    }

    /// Run started: the run's busy state starts empty.
    pub(crate) fn inbox_run_started(&mut self) {
        self.inbox = InboxTracker {
            pending_me: self.inbox.pending_me.take(),
            reply: self.inbox.reply.take(),
            ..InboxTracker::default()
        };
    }

    /// Run ended: its busy state and calls end with it (the questions it asked wait for the settle).
    pub(crate) fn inbox_run_ended(&mut self) {
        self.inbox.assistant_seen = false;
        self.inbox.open = None;
        self.inbox.calls.clear();
    }

    /// The run settled: a run that was not aborted takes the default of each question it asked that is still
    /// unanswered. One that also did not fail leaves behind the command guard's notices of the calls it went on without.
    pub(crate) fn inbox_settled(&mut self, aborted: bool) -> Result<()> {
        let asked = std::mem::take(&mut self.inbox.asked);
        let mut notices = std::mem::take(&mut self.inbox.notices);
        if std::mem::take(&mut self.inbox.failed) {
            notices.clear();
        }
        if aborted {
            return Ok(());
        }
        for id in notices {
            if let InboxItem::Question(mut q) = self.inbox_item(&id)?
                && q.waits()
            {
                q.close(CLOSED_WENT_ON);
                self.put_item(InboxItem::Question(q))?;
            }
        }
        for id in asked {
            let InboxItem::Question(mut q) = self.inbox_item(&id)? else {
                continue;
            };
            if q.answer.is_some() || q.done {
                continue;
            }
            let Some(default) = q.default.clone() else {
                continue;
            };
            q.answer = Some(default);
            q.by_default = true;
            q.answered_at = Some(now_ms());
            self.put_item(InboxItem::Question(q))?;
        }
        Ok(())
    }

    /// Records what the inbox takes from the message `id` the session just appended.
    pub(crate) fn inbox_message(&mut self, id: &str, message: &Message) -> Result<()> {
        match message {
            Message::User(m) => self.user_message(id, m),
            Message::Assistant(m) => self.assistant_message(id, m),
            Message::ToolResult(m) => self.tool_result(id, m),
            _ => Ok(()),
        }
    }

    fn user_message(&mut self, id: &str, m: &UserMessage) -> Result<()> {
        let busy = self.inbox.assistant_seen;
        let reply = self.inbox.reply.take();
        if !busy && reply.is_none() {
            return Ok(());
        }
        let open = match reply.or_else(|| self.inbox.open.clone()) {
            Some(thread) => self.open_thread(&thread)?,
            None => None,
        };
        let line = ThreadLine {
            from: Speaker::You,
            at: m.timestamp,
            source: Some(id.to_owned()),
            text: m.content.text(),
            explicit: false,
        };
        let thread = match open {
            Some(mut t) => {
                t.items.push(line);
                let thread = t.id.clone();
                self.put_item(InboxItem::Thread(t))?;
                thread
            }
            None => self.append_inbox(|thread| {
                InboxItem::Thread(Thread {
                    id: thread,
                    items: vec![line],
                    done: false,
                })
            })?,
        };
        self.inbox.open = Some(thread.clone());
        self.inbox.pending_me = Some(thread);
        Ok(())
    }

    fn assistant_message(&mut self, id: &str, m: &AssistantMessage) -> Result<()> {
        self.inbox.assistant_seen = true;
        self.inbox.failed = m.stop_reason == StopReason::Error;
        for call in m.tool_calls().filter(|c| RECORDED_CALLS.contains(&c.name.as_str())) {
            self.inbox
                .calls
                .push((call.id.clone(), call.name.clone(), call.arguments.clone()));
        }
        let text = m.text();
        if text.trim().is_empty() {
            return Ok(());
        }
        if let Some(thread) = self.inbox.pending_me.take() {
            self.add_reply(
                &thread,
                ThreadLine {
                    from: Speaker::Me,
                    at: now_ms(),
                    source: Some(id.to_owned()),
                    text,
                    explicit: false,
                },
            )?;
        }
        Ok(())
    }

    fn tool_result(&mut self, id: &str, m: &ToolResultMessage) -> Result<()> {
        let Some(at) = self.inbox.calls.iter().position(|(call, _, _)| *call == m.tool_call_id) else {
            return Ok(());
        };
        let (_, name, args) = self.inbox.calls.remove(at);
        if m.is_error {
            return Ok(());
        }
        match name.as_str() {
            ANSWER_TOOL => self.answer_call(&args),
            ASK_TOOL => self.ask_call(&args, m.details.as_ref()),
            PROGRESS_TOOL => self.progress_call(&args),
            ASK_USER_TOOL => self.asked_call(id, &args, m.details.as_ref()),
            _ => Ok(()),
        }
    }

    /// The `answer` tool: the answer the operator gave in the chat to the question it names, which closes it (a subagent
    /// run's question once the run has the answer); else an explicit `me` line on the thread it names (or the latest
    /// open one).
    fn answer_call(&mut self, args: &Value) -> Result<()> {
        let Some(text) = str_arg(args, "text") else {
            return Ok(());
        };
        let target = str_arg(args, "thread_or_message_id");
        if let Some(q) = self.chat_question(target.as_deref())? {
            let Some(run) = q.run else {
                return self.close_answered_in_chat(&q.id, &text);
            };
            self.inbox.chat_replies.push(ChatReply {
                question: q.id,
                run: run.id,
                answer: text,
            });
            return Ok(());
        }
        let threads = self.inbox_items(Some(ItemKind::Thread))?;
        let threads: Vec<Thread> = threads
            .into_iter()
            .filter_map(|i| match i {
                InboxItem::Thread(t) => Some(t),
                _ => None,
            })
            .collect();
        let Some(thread) = thread_for_answer(threads, target.as_deref()) else {
            return Ok(());
        };
        self.add_reply(
            &thread.id,
            ThreadLine {
                from: Speaker::Me,
                at: now_ms(),
                source: None,
                text,
                explicit: true,
            },
        )?;
        if self.inbox.pending_me.as_deref() == Some(thread.id.as_str()) {
            self.inbox.pending_me = None;
        }
        Ok(())
    }

    /// The `ask` tool: an unanswered question; its default (if any) is taken when the run settles.
    fn ask_call(&mut self, args: &Value, details: Option<&Value>) -> Result<()> {
        let Some(text) = str_arg(args, "question") else {
            return Ok(());
        };
        let handle = details.and_then(|d| str_arg(d, ASK_HANDLE_DETAIL));
        if let Some(run_question) = self.open_run_question(&text)? {
            return self.put_item(InboxItem::Question(Question {
                also_asked: true,
                handle,
                ..run_question
            }));
        }
        let question = self.append_inbox(|question_id| {
            InboxItem::Question(Question {
                id: question_id,
                text,
                run: None,
                options: str_list(args, "options"),
                default: str_arg(args, "default"),
                recommended: str_arg(args, "recommended"),
                answer: None,
                by_default: false,
                asked_at: now_ms(),
                answered_at: None,
                done: false,
                also_asked: false,
                handle,
                notice: false,
                closed: None,
            })
        })?;
        if args.get("default").is_some() {
            self.inbox.asked.push(question);
        }
        Ok(())
    }

    /// The open question a subagent run asked whose text is `text` (compared with [`same_question`]), if any: the
    /// session's agent asking it again links to that item instead of adding a second one.
    fn open_run_question(&self, text: &str) -> Result<Option<Question>> {
        Ok(self
            .inbox_items(Some(ItemKind::Question))?
            .into_iter()
            .find_map(|i| match i {
                InboxItem::Question(q)
                    if q.run.is_some() && q.answer.is_none() && !q.done && same_question(&q.text, text) =>
                {
                    Some(q)
                }
                _ => None,
            }))
    }

    /// The `progress` tool: a milestone.
    fn progress_call(&mut self, args: &Value) -> Result<()> {
        let Some(text) = str_arg(args, "text") else {
            return Ok(());
        };
        self.append_inbox(|id| {
            InboxItem::Progress(Progress {
                id,
                text,
                track: str_arg(args, "track"),
                run: None,
                at: now_ms(),
                seen: false,
            })
        })
        .map(|_| ())
    }

    /// The `ask_user_question` dialog: one answered question per question asked, with the answer the dialog gave.
    fn asked_call(&mut self, id: &str, args: &Value, details: Option<&Value>) -> Result<()> {
        let answers = details.and_then(|d| d.get("answers")).and_then(Value::as_array);
        let questions = args
            .get("questions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (index, q) in questions.iter().enumerate() {
            let Some(text) = str_arg(q, "question") else {
                continue;
            };
            let answer = answers.and_then(|list| {
                list.iter()
                    .find(|a| a.get("questionIndex").and_then(Value::as_u64) == u64::try_from(index).ok())
            });
            let answer = answer.and_then(|a| str_arg(a, "answer").or_else(|| selected_text(a)));
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|o| o.iter().filter_map(|x| str_arg(x, "label")).collect())
                .unwrap_or_default();
            let answered_at = answer.is_some().then(now_ms);
            let question_id = format!("{id}:{index}");
            self.put_item(InboxItem::Question(Question {
                id: question_id,
                text,
                run: None,
                options,
                default: None,
                recommended: None,
                answer,
                by_default: false,
                asked_at: now_ms(),
                answered_at,
                done: true,
                also_asked: false,
                handle: None,
                notice: false,
                closed: None,
            }))?;
        }
        Ok(())
    }

    /// Adds `line` to thread `thread`. An explicit line replaces the automatic reply after the operator's last line
    /// (or is added); an automatic one is dropped when an explicit one came after the operator's last line. A thread
    /// that does not exist is left alone.
    fn add_reply(&mut self, thread: &str, line: ThreadLine) -> Result<()> {
        let Some(mut t) = self
            .inbox_items(Some(ItemKind::Thread))?
            .into_iter()
            .find_map(|i| match i {
                InboxItem::Thread(t) if t.id == thread => Some(t),
                _ => None,
            })
        else {
            return Ok(());
        };
        let start = t
            .items
            .iter()
            .rposition(|l| l.from == Speaker::You)
            .map_or(0, |i| i + 1);
        let automatic = t.items[start..]
            .iter()
            .position(|l| l.from == Speaker::Me && !l.explicit)
            .map(|i| i + start);
        if line.explicit {
            match automatic {
                Some(i) => t.items[i] = line,
                None => t.items.push(line),
            }
        } else if t.items[start..].iter().any(|l| l.explicit) {
            return Ok(());
        } else {
            t.items.push(line);
        }
        self.put_item(InboxItem::Thread(t))?;
        Ok(())
    }

    /// The thread `id` when it exists and is not done.
    fn open_thread(&self, id: &str) -> Result<Option<Thread>> {
        Ok(self
            .inbox_items(Some(ItemKind::Thread))?
            .into_iter()
            .find_map(|i| match i {
                InboxItem::Thread(t) if t.id == id && !t.done => Some(t),
                _ => None,
            }))
    }

    /// The item `id` (its latest snapshot).
    fn inbox_item(&self, id: &str) -> Result<InboxItem> {
        self.inbox_items(None)?
            .into_iter()
            .find(|i| i.id() == id)
            .ok_or_else(|| Error::Session(format!("no inbox item {id}")))
    }

    /// Appends an inbox entry whose item is built from its own entry id; returns that id.
    fn append_inbox(&mut self, item: impl FnOnce(String) -> InboxItem) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            let item = item(id.clone());
            Entry::Inbox(InboxEntry {
                id,
                parent_id,
                timestamp,
                item,
                extra: Extra::new(),
            })
        })
    }

    /// Writes a new snapshot of an existing item.
    fn put_item(&mut self, item: InboxItem) -> Result<()> {
        self.append(|id, parent_id, timestamp| {
            Entry::Inbox(InboxEntry {
                id,
                parent_id,
                timestamp,
                item,
                extra: Extra::new(),
            })
        })
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn selected_text_joins_the_chosen_labels_and_is_none_without_any() {
        assert_eq!(selected_text(&json!({"selected": ["a", "b"]})), Some("a, b".to_owned()));
        assert_eq!(selected_text(&json!({"selected": ["only"]})), Some("only".to_owned()));
        assert_eq!(selected_text(&json!({"selected": []})), None);
        assert_eq!(selected_text(&json!({"answer": "x"})), None);
    }

    #[test]
    fn a_false_flag_is_left_out_of_the_serialized_line() {
        let line = ThreadLine {
            from: Speaker::Me,
            at: 1,
            source: None,
            text: "t".into(),
            explicit: false,
        };
        let value = serde_json::to_value(&line).unwrap();
        assert!(value.get("explicit").is_none(), "{value}");
        let explicit = ThreadLine { explicit: true, ..line };
        assert_eq!(serde_json::to_value(&explicit).unwrap()["explicit"], json!(true));
    }
}
