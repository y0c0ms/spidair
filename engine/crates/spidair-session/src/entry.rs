//! Session file lines: the header and the tree entries, in Pi's JSON shapes (`session-manager.ts`).
//!
//! Field order follows the objects Pi builds, so lines we write serialise like Pi's `JSON.stringify`. Entries of
//! types this crate does not know, and entries whose fields do not parse, are kept as raw JSON in
//! [`Entry::Other`].

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spidair_types::{ContentBlock, Extra, Message, UserContent, mend_surrogates};

use crate::inbox::InboxItem;

/// Session format version Pi writes (`CURRENT_SESSION_VERSION`).
pub const CURRENT_VERSION: u64 = 3;

/// The first line of a session file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    /// Always `session`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Format version (absent in version 1 files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// Session id (UUID v7).
    pub id: String,
    /// ISO creation time.
    #[serde(default)]
    pub timestamp: String,
    /// Working directory of the session.
    #[serde(default)]
    pub cwd: String,
    /// File of the session this one was forked from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    /// Unknown fields (`title`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A conversation message (`type: "message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id (`null` for a root).
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The message.
    pub message: Message,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The model was switched (`type: "model_change"`).
///
/// Legacy files carry the whole `provider/model` in one `model` field; the
/// split happens at the first `/`, in place, and is consumed from the extra
/// map so the line round-trips as a modern `model_change`.
///
/// Deliberate divergence from Pi: Pi's `buildSessionContext` returns `model: {}` for a legacy line (it reads only
/// the split fields), while this crate keeps the split (fork behaviour). Test:
/// `legacy_model_change_differs_from_pi_only_in_model_field`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChangeEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// Provider name.
    #[serde(default)]
    pub provider: String,
    /// Model id.
    #[serde(default)]
    pub model_id: String,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl<'de> Deserialize<'de> for ModelChangeEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            id: String,
            #[serde(default)]
            parent_id: Option<String>,
            #[serde(default)]
            timestamp: String,
            #[serde(default)]
            provider: String,
            #[serde(default)]
            model_id: String,
            #[serde(flatten)]
            extra: Extra,
        }
        let mut raw = Raw::deserialize(deserializer)?;
        // Legacy file: `{"model": "prov/id"}` with no split fields. Split at
        // the first `/`; an unsplittable `model` is left for the extra map.
        if raw.provider.is_empty()
            && raw.model_id.is_empty()
            && let Some(model) = raw.extra.get("model").and_then(|v| v.as_str()).map(str::to_owned)
            && let Some((provider, model_id)) = model.split_once('/')
        {
            raw.extra.remove("model");
            provider.clone_into(&mut raw.provider);
            model_id.clone_into(&mut raw.model_id);
        }
        Ok(Self {
            id: raw.id,
            parent_id: raw.parent_id,
            timestamp: raw.timestamp,
            provider: raw.provider,
            model_id: raw.model_id,
            extra: raw.extra,
        })
    }
}

/// The thinking level was switched (`type: "thinking_level_change"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingLevelChangeEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The new level (`off` ... `max`); stored as-is, including `null`.
    #[serde(default)]
    pub thinking_level: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// History before `first_kept_entry_id` was summarised (`type: "compaction"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The summary text.
    #[serde(default)]
    pub summary: String,
    /// First entry kept after the summary (the compaction's own id when nothing is kept).
    #[serde(default)]
    pub first_kept_entry_id: String,
    /// Context tokens before compaction.
    #[serde(default)]
    pub tokens_before: u64,
    /// Compactor specific data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Usage of the summary request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// True when an extension made the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_hook: Option<bool>,
    /// The system prompt state at compaction time, replayed before the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_message: Option<Message>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The leaf moved back to `parent_id`, with a summary of the branch it left (`type: "branch_summary"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummaryEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The leaf the branch left from (`root` when there was none).
    #[serde(default)]
    pub from_id: Option<String>,
    /// The summary text.
    #[serde(default)]
    pub summary: String,
    /// Summariser specific data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Usage of the summary request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// True when an extension made the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_hook: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Extension state, never sent to the model (`type: "custom"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomEntry {
    /// Extension defined kind.
    #[serde(default)]
    pub custom_type: String,
    /// Extension data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An extension message that is sent to the model (`type: "custom_message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomMessageEntry {
    /// Extension defined kind.
    #[serde(default)]
    pub custom_type: String,
    /// Text or blocks for the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<UserContent>,
    /// True when the UI shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<bool>,
    /// Extension data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The session's display name was set (`type: "session_info"`). The latest one is the name; an empty one clears it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfoEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The name (Pi stores it with line breaks turned into spaces and trimmed).
    #[serde(default)]
    pub name: Option<String>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Replaces (or with `replacement: null` removes) the model content of `target_id` (`type: "context_edit"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEditEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The edited entry.
    #[serde(default)]
    pub target_id: String,
    /// `{"content": ...}`, or `null` to drop the entry from the context.
    #[serde(default)]
    pub replacement: Option<Value>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Replaces one block of the message of `target_id` with a note, because the provider refused it (`type: "repair"`). The
/// context applies it on every build, after the context edits, so the request prefix is the same from then on. A repair
/// is written only for a message entry or a custom message (one message each).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The entry whose message is repaired.
    #[serde(default)]
    pub target_id: String,
    /// The block of the message's content; `None` for a tool result's whole output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<usize>,
    /// The note that takes the block's place.
    pub replacement: ContentBlock,
    /// Why the provider refused the block.
    #[serde(default)]
    pub reason: String,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An inbox item written as a snapshot (`type: "inbox"`): the latest snapshot of an item id is the item. Entries of
/// older spidair versions read as [`Entry::Other`] and stay tree nodes (see [`InboxItem`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxEntry {
    /// Entry id.
    pub id: String,
    /// Parent entry id.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// ISO time.
    #[serde(default)]
    pub timestamp: String,
    /// The item as it is now.
    pub item: InboxItem,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One entry of the session tree, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    /// `message`
    Message(MessageEntry),
    /// `model_change`
    ModelChange(ModelChangeEntry),
    /// `thinking_level_change`
    ThinkingLevelChange(ThinkingLevelChangeEntry),
    /// `compaction`
    Compaction(CompactionEntry),
    /// `branch_summary`
    BranchSummary(BranchSummaryEntry),
    /// `custom`
    Custom(CustomEntry),
    /// `custom_message`
    CustomMessage(CustomMessageEntry),
    /// `context_edit`
    ContextEdit(ContextEditEntry),
    /// `repair`
    Repair(RepairEntry),
    /// `session_info`
    SessionInfo(SessionInfoEntry),
    /// `inbox`
    Inbox(InboxEntry),
    /// Any other entry (`label`, `usage`, newer types), kept verbatim.
    #[serde(untagged)]
    Other(Value),
}

/// The fields that place an entry in the tree: what is left of one whose line does not read (see [`Entry::read`]).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    #[serde(rename = "type", default)]
    kind: String,
    id: String,
    parent_id: Option<String>,
}

impl Entry {
    /// The entry with `parent` as its parent.
    ///
    /// # Errors
    /// The entry does not go through JSON.
    pub(crate) fn with_parent(&self, parent: Option<&str>) -> serde_json::Result<Self> {
        let mut value = serde_json::to_value(self)?;
        value["parentId"] = json!(parent);
        serde_json::from_value(value)
    }

    /// Reads the line `bytes`, which the index took as an entry. The index skips over the fields it does not need, so it
    /// takes lines that the full parser refuses. One of them must not keep the session from opening: half a surrogate
    /// pair in its text is replaced (see [`mend_surrogates`]), and a line that still does not read (nesting past the
    /// parser's limit, a number out of range) is an [`Entry::Other`] with its place in the tree and nothing else.
    ///
    /// # Errors
    /// The line is not an entry: it has no id, or it is not JSON.
    pub(crate) fn read(bytes: &[u8]) -> serde_json::Result<Self> {
        if let Ok(entry) = serde_json::from_slice(bytes) {
            return Ok(entry);
        }
        if let Ok(entry) = serde_json::from_slice(&mend_surrogates(bytes)) {
            return Ok(entry);
        }
        let place: Place = serde_json::from_slice(bytes)?;
        Ok(Self::Other(
            json!({"type": place.kind, "id": place.id, "parentId": place.parent_id}),
        ))
    }

    /// The entry id (empty for an unknown entry without one).
    pub fn id(&self) -> &str {
        match self {
            Self::Message(e) => &e.id,
            Self::ModelChange(e) => &e.id,
            Self::ThinkingLevelChange(e) => &e.id,
            Self::Compaction(e) => &e.id,
            Self::BranchSummary(e) => &e.id,
            Self::Custom(e) => &e.id,
            Self::CustomMessage(e) => &e.id,
            Self::ContextEdit(e) => &e.id,
            Self::Repair(e) => &e.id,
            Self::SessionInfo(e) => &e.id,
            Self::Inbox(e) => &e.id,
            Self::Other(v) => v.get("id").and_then(Value::as_str).unwrap_or(""),
        }
    }

    /// The parent entry id.
    pub fn parent_id(&self) -> Option<&str> {
        match self {
            Self::Message(e) => e.parent_id.as_deref(),
            Self::ModelChange(e) => e.parent_id.as_deref(),
            Self::ThinkingLevelChange(e) => e.parent_id.as_deref(),
            Self::Compaction(e) => e.parent_id.as_deref(),
            Self::BranchSummary(e) => e.parent_id.as_deref(),
            Self::Custom(e) => e.parent_id.as_deref(),
            Self::CustomMessage(e) => e.parent_id.as_deref(),
            Self::ContextEdit(e) => e.parent_id.as_deref(),
            Self::Repair(e) => e.parent_id.as_deref(),
            Self::SessionInfo(e) => e.parent_id.as_deref(),
            Self::Inbox(e) => e.parent_id.as_deref(),
            Self::Other(v) => v.get("parentId").and_then(Value::as_str),
        }
    }

    /// The `type` string.
    pub fn kind(&self) -> &str {
        match self {
            Self::Message(_) => "message",
            Self::ModelChange(_) => "model_change",
            Self::ThinkingLevelChange(_) => "thinking_level_change",
            Self::Compaction(_) => "compaction",
            Self::BranchSummary(_) => "branch_summary",
            Self::Custom(_) => "custom",
            Self::CustomMessage(_) => "custom_message",
            Self::ContextEdit(_) => "context_edit",
            Self::Repair(_) => "repair",
            Self::SessionInfo(_) => "session_info",
            Self::Inbox(_) => "inbox",
            Self::Other(v) => v.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }
}
