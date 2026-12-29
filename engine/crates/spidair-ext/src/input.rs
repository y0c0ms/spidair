//! Input routing: slash decisions, shortcut returns, and editor events.
//!
//! The routing order follows `docs/engine/EXT.md` section 4:
//!
//! 1. `editor_submit` fires first, for a non-empty line only.
//! 2. A built-in slash command is held for the `input` decision when an
//!    extension handles `input`; otherwise it runs at once (fast path).
//! 3. The decision, by id, consumes the line, runs the built-in, or routes a
//!    transformed text without a second `input` round trip.
//! 4. Anything else: unknown slash commands go to the extension command path,
//!    plain prompts go to the agent.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::event::{EventName, HostEvent};

/// How long a submitted built-in slash command waits for an extension's
/// `input` answer before the built-in runs on the original line. Carried from
/// the fork (`SLASH_INPUT_TIMEOUT_MS = 300` in `interactive_ftui.rs`).
pub const SLASH_INPUT_TIMEOUT: Duration = Duration::from_millis(300);

/// The built-in that queues a message while the agent works: `/queue <text>`.
pub const QUEUE_TOKEN: &str = "/queue";

/// Where a submitted line goes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The line is empty or whitespace: nothing runs.
    Nothing,
    /// A plain prompt for the agent. `dispatched` is true when the `input`
    /// event already fired for this text (a transformed prompt).
    Prompt {
        /// The prompt text as the agent receives it.
        text: String,
        /// Whether `input` has already fired for this text.
        dispatched: bool,
    },
    /// A built-in slash command that runs now, on the full line.
    Builtin {
        /// The full submitted line.
        text: String,
    },
    /// `/queue <text>`: the message is queued for the agent.
    Queue {
        /// The message after `/queue`.
        text: String,
        /// Whether `input` has already fired for this text.
        dispatched: bool,
    },
    /// An unknown slash command, routed to the extension command path.
    ExtensionCommand {
        /// The command name, without the leading slash.
        name: String,
    },
    /// A built-in is held until the `input` decision with this id arrives.
    AwaitInput {
        /// The decision id to answer with [`Router::decide`] or [`Router::poll`].
        id: u64,
        /// The held line.
        text: String,
    },
}

/// The `input` extension's answer to a held built-in.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// The extension handled the line: it is consumed, nothing runs.
    Handled,
    /// The extension did not change the line: the built-in runs.
    Continue,
    /// The extension rewrote the line: the new text is routed again.
    Transform(String),
}

/// The result of a decision or a poll.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The decision is still awaited; keep the held line.
    Pending,
    /// The line was consumed by the extension; nothing else runs.
    Consumed,
    /// Run this route now.
    Run(Route),
    /// The id does not match the pending decision; nothing changed.
    Ignored,
}

/// A submitted line: the events to send, then the route to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Submission {
    /// Host events to send before the route: `editor_submit` for a non-empty
    /// line, nothing for an empty one.
    pub events: Vec<HostEvent>,
    /// Where the line goes.
    pub route: Route,
}

/// A held built-in waiting for its `input` decision.
#[derive(Debug, Clone)]
struct Pending {
    id: u64,
    text: String,
    deadline: Instant,
}

/// Classifies submitted lines and tracks the one held built-in.
#[derive(Debug)]
pub struct Router {
    builtins: Vec<String>,
    prompt_prefixes: Vec<String>,
    pending: Option<Pending>,
    next_id: u64,
}

impl Router {
    /// A router for the given built-in slash tokens (matched against the
    /// exact first word, e.g. `"/model"`) and prompt prefixes (such as
    /// `"/template"` or `"/skill:"`, which stay prompts).
    #[must_use]
    pub fn new(builtins: &[&str], prompt_prefixes: &[&str]) -> Self {
        Self {
            builtins: builtins.iter().map(|token| (*token).to_string()).collect(),
            prompt_prefixes: prompt_prefixes.iter().map(|prefix| (*prefix).to_string()).collect(),
            pending: None,
            next_id: 1,
        }
    }

    /// The id of the held built-in, if one is waiting for its decision.
    #[must_use]
    pub fn pending_id(&self) -> Option<u64> {
        self.pending.as_ref().map(|held| held.id)
    }

    /// Route a submitted line. `has_input_handler` is true when an extension
    /// subscribed to `input`; a built-in is then held for its decision.
    pub fn submit(&mut self, line: &str, has_input_handler: bool) -> Submission {
        if line.trim().is_empty() {
            return Submission {
                events: Vec::new(),
                route: Route::Nothing,
            };
        }
        let events = vec![HostEvent::new(EventName::EditorSubmit, json!({ "text": line }))];
        let fast = self.classify(line, false);
        let route = match fast {
            Route::Builtin { .. } | Route::Queue { .. } if has_input_handler => {
                let id = self.next_id;
                self.next_id += 1;
                self.pending = Some(Pending {
                    id,
                    text: line.to_string(),
                    deadline: Instant::now() + SLASH_INPUT_TIMEOUT,
                });
                Route::AwaitInput {
                    id,
                    text: line.to_string(),
                }
            }
            other => other,
        };
        Submission { events, route }
    }

    /// Answer the held built-in `id`. An id that is not pending is ignored
    /// and leaves the current hold in place.
    pub fn decide(&mut self, id: u64, decision: Decision) -> Outcome {
        if self.pending_id() != Some(id) {
            return Outcome::Ignored;
        }
        let Some(held) = self.pending.take() else {
            return Outcome::Ignored;
        };
        match decision {
            Decision::Handled => Outcome::Consumed,
            Decision::Continue => Outcome::Run(self.classify(&held.text, false)),
            Decision::Transform(text) => Outcome::Run(self.classify(&text, true)),
        }
    }

    /// Check the held built-in `id` against `now`. Before the deadline the
    /// decision is still pending; at or after it the built-in runs on the
    /// original line.
    pub fn poll(&mut self, id: u64, now: Instant) -> Outcome {
        if self.pending_id() != Some(id) {
            return Outcome::Ignored;
        }
        let Some(held) = self.pending.as_ref() else {
            return Outcome::Ignored;
        };
        if now < held.deadline {
            return Outcome::Pending;
        }
        let text = held.text.clone();
        self.pending = None;
        Outcome::Run(self.classify(&text, false))
    }

    /// The route for `line`. `dispatched` marks a transformed text whose
    /// `input` event already fired.
    fn classify(&self, line: &str, dispatched: bool) -> Route {
        let trimmed = line.trim_start();
        if trimmed.trim().is_empty() {
            return Route::Nothing;
        }
        if !trimmed.starts_with('/') {
            return Route::Prompt {
                text: line.to_string(),
                dispatched,
            };
        }
        if self
            .prompt_prefixes
            .iter()
            .any(|prefix| trimmed.starts_with(prefix.as_str()))
        {
            return Route::Prompt {
                text: line.to_string(),
                dispatched,
            };
        }
        let word = trimmed.split_whitespace().next().unwrap_or_default();
        if !self.is_builtin(word) {
            return Route::ExtensionCommand {
                name: word.trim_start_matches('/').to_string(),
            };
        }
        if word == QUEUE_TOKEN {
            let message = trimmed[word.len()..].trim();
            if !message.is_empty() {
                return Route::Queue {
                    text: message.to_string(),
                    dispatched,
                };
            }
        }
        Route::Builtin { text: line.to_string() }
    }

    /// Whether `word` is one of the configured built-in tokens.
    fn is_builtin(&self, word: &str) -> bool {
        self.builtins.iter().any(|token| token == word)
    }
}

/// Whether a shortcut handler's return value takes an overridable editor key:
/// `true`, or an object with `handled: true`. Anything else (undefined, false,
/// other values) leaves the built-in binding to run.
#[must_use]
pub fn shortcut_handled(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.get("handled").and_then(Value::as_bool) == Some(true)
}

/// Whether `key_id` is one of the overridable editor keys, the only keys whose
/// shortcut is held until the handler answers. Other keys never wait.
#[must_use]
pub fn shortcut_held(key_id: &str, overridable: &[&str]) -> bool {
    overridable.contains(&key_id)
}

/// The `editor_paste` event for pasted text, or `None` while a picker is open
/// (the picker takes the paste). The text is sent exactly as pasted.
#[must_use]
pub fn paste_event(text: &str, picker_open: bool) -> Option<HostEvent> {
    if picker_open {
        return None;
    }
    Some(HostEvent::new(EventName::EditorPaste, json!({ "text": text })))
}
