//! Markdown transformer chain for extensions.
//!
//! Transformers change only what is displayed. The stored text of an entry is never modified: [`Pipeline::render_batch`]
//! returns new strings and leaves its input alone. Stages run in load order, each one receiving the output of the
//! stage before it. A stage that returns `Err` keeps the previous text and the chain continues. Only finished entries
//! are transformed, and a batch stops calling transformers once its time budget is spent.

use std::time::{Duration, Instant};

/// Kind of a transcript entry, as seen by a Markdown transformer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// A user message.
    User,
    /// An assistant text message.
    Assistant,
    /// Assistant thinking (reasoning) content.
    AssistantThinking,
    /// The result of a tool call.
    ToolResult,
}

/// Kinds a transformer applies to when it does not name its own (`messageTypes` unset).
pub const DEFAULT_KINDS: [MessageKind; 3] = [
    MessageKind::User,
    MessageKind::Assistant,
    MessageKind::AssistantThinking,
];

/// Time budget for one render batch. Transformers are not called once it is spent.
pub const BATCH_BUDGET: Duration = Duration::from_millis(250);

/// A Markdown transformer. Receives the current display text and returns the new display text.
pub trait MarkdownTransformer: Send {
    /// Transform `text`. `Err` means the transformer failed; the caller keeps the text it passed in.
    ///
    /// # Errors
    /// Returns a message when the transformer cannot produce output.
    fn transform(&mut self, text: &str) -> Result<String, String>;
}

/// One transcript entry to render. Borrowed; rendering never changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry<'a> {
    /// Kind of the entry.
    pub kind: MessageKind,
    /// Stored Markdown text of the entry.
    pub text: &'a str,
    /// `true` once the entry is complete. Streaming entries are `false`.
    pub finished: bool,
}

struct Stage {
    kinds: Vec<MessageKind>,
    transformer: Box<dyn MarkdownTransformer>,
}

/// Ordered list of Markdown transformer stages.
#[derive(Default)]
pub struct Pipeline {
    stages: Vec<Stage>,
}

impl Pipeline {
    /// Create an empty pipeline.
    #[must_use]
    pub const fn new() -> Self {
        Self { stages: Vec::new() }
    }

    /// Append a stage at the end of the load order. `kinds` of `None` means [`DEFAULT_KINDS`].
    pub fn add(&mut self, kinds: Option<Vec<MessageKind>>, transformer: Box<dyn MarkdownTransformer>) {
        let kinds = kinds.unwrap_or_else(|| DEFAULT_KINDS.to_vec());
        self.stages.push(Stage { kinds, transformer });
    }

    /// `true` when no stage is registered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    /// Render display text for `entries`. Returns one string per entry, in the same order.
    ///
    /// An unfinished entry, or an entry with no stage for its kind, comes back unchanged. Otherwise every matching
    /// stage runs in load order. Before each call, if `budget` has elapsed since the batch started, the remaining
    /// stages are skipped and the current text is kept.
    pub fn render_batch(&mut self, entries: &[Entry<'_>], budget: Duration) -> Vec<String> {
        let started = Instant::now();
        entries
            .iter()
            .map(|entry| {
                if entry.finished {
                    self.run_stages(entry.kind, entry.text, started, budget)
                } else {
                    entry.text.to_string()
                }
            })
            .collect()
    }

    /// Run the stages that apply to `kind` over `text`, in load order, until the batch budget is spent.
    fn run_stages(&mut self, kind: MessageKind, text: &str, started: Instant, budget: Duration) -> String {
        let mut current = text.to_string();
        for stage in self.stages.iter_mut().filter(|stage| stage.kinds.contains(&kind)) {
            if started.elapsed() >= budget {
                break;
            }
            // Fail-open: an `Err` keeps the previous text.
            if let Ok(next) = stage.transformer.transform(&current) {
                current = next;
            }
        }
        current
    }
}
