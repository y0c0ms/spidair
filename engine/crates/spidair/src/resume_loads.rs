//! The tool changes of a resumed session, read from its file (`spidair_types::ToolLoads`).
//!
//! The earlier processes of the session declared each tool a load brought in mid-conversation, at the message count the
//! load was recorded at (the record lives in memory, `spidair-provider`'s `native_tools`). A process that resumes the file
//! declares those tools in its first list instead, which moves the cached prefix. This replays the registry over the
//! session's entries in order (the prompts that named a bundle, the `enable_tools` and `tool_search` results, the
//! compactions) and records each load with the message count of the request that followed it, computed from the
//! conversation as it stood then.

use spidair_agent::LAZY_TOOLS_TYPE;
use spidair_lazy::{ENABLE_TOOL, Registry, TOOL_SEARCH};
use spidair_session::{Entry, messages_of_path};
use spidair_types::{Message, ToolLoad, ToolLoads, convert_to_llm};

/// The message count of a change whose request has not been sent: the provider pins it to the first request's length.
const PENDING: usize = usize::MAX;

/// One step of the replay: the path position of the last entry of the request that followed it (`None` when no request
/// has followed it yet in the file), whether it was a compaction, and the tools it newly declared.
struct Event {
    end: Option<usize>,
    compaction: bool,
    names: Vec<String>,
}

/// The names of the tools `registry` declares for a model of `native`. Syncs the loaded tools into the declared list.
fn declared_names(registry: &Registry, native: bool) -> Vec<String> {
    registry
        .declared_tools(native)
        .iter()
        .map(|tool| tool.definition().name)
        .collect()
}

/// The tools declared after `before` that were not declared before, in declaration order.
fn new_names(before: &[String], after: Vec<String>) -> Vec<String> {
    after.into_iter().filter(|name| !before.contains(name)).collect()
}

/// The end of a user prompt at `index`: the prompt itself, or its announcement of loads when the file holds one (the
/// announcement is the entry after the prompt).
fn prompt_end(path: &[Entry], index: usize) -> usize {
    match path.get(index + 1) {
        Some(Entry::CustomMessage(notice)) if notice.custom_type == LAZY_TOOLS_TYPE => index + 1,
        _ => index,
    }
}

/// The end of the request that follows a compaction at `at`: the next user prompt (and its announcement). The agent sends
/// no request for the compaction itself.
fn request_after(path: &[Entry], at: usize) -> Option<usize> {
    let prompt = at
        + 1
        + path[at + 1..]
            .iter()
            .position(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::User(_))))?;
    Some(prompt_end(path, prompt))
}

/// True when a request was sent after path position `end`: the agent's response to one follows it (`last_answer` is the
/// position of the last assistant message of the path).
fn answered(last_answer: Option<usize>, end: usize) -> bool {
    last_answer.is_some_and(|last| last > end)
}

/// The end (inclusive) of the run of tool results that starts at `start`: one request follows the whole run.
fn results_end(path: &[Entry], start: usize) -> usize {
    let run = path[start..]
        .iter()
        .take_while(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::ToolResult(_))))
        .count();
    start + run - 1
}

/// Restores what one tool result of `enable_tools` or `tool_search` loaded (the names the result's details carry).
fn restore_result(registry: &Registry, entry: &Entry) {
    if let Entry::Message(entry) = entry
        && let Message::ToolResult(result) = &entry.message
    {
        let details = result.details.as_ref();
        if result.tool_name == ENABLE_TOOL {
            let bundle = details.and_then(|d| d["bundle"].as_str());
            registry.restore(&bundle.into_iter().collect::<Vec<_>>());
        } else if result.tool_name == TOOL_SEARCH {
            let loaded: Vec<&str> = details
                .and_then(|d| d["loaded"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .collect();
            registry.restore(&loaded);
        }
    }
}

/// The replay of one session: the registry as the earlier processes left it, and the events in order.
struct Replay<'a> {
    registry: &'a Registry,
    native: bool,
    path: &'a [Entry],
    events: Vec<Event>,
    /// The end of the first prompt: its request is the session's first, so the tools it declares are that request's own list
    /// and not changes (a prompt that names a bundle loads it before the first request).
    first_request: Option<usize>,
}

impl Replay<'_> {
    /// Applies `apply` to the registry, and records the tools it newly declares as one event.
    fn step(&mut self, end: Option<usize>, compaction: bool, apply: impl FnOnce(&Registry)) {
        let before = declared_names(self.registry, self.native);
        apply(self.registry);
        let names = new_names(&before, declared_names(self.registry, self.native));
        self.events.push(Event { end, compaction, names });
    }

    /// Replays the entry at `index` and returns the index of the next one.
    fn entry(&mut self, index: usize) -> usize {
        let path = self.path;
        match &path[index] {
            Entry::Message(entry) => match &entry.message {
                Message::User(user) => {
                    let text = user.content.text();
                    let end = prompt_end(path, index);
                    self.first_request.get_or_insert(end);
                    self.step(Some(end), false, |registry| {
                        registry.on_prompt(&text);
                    });
                    end + 1
                }
                Message::ToolResult(_) => {
                    let end = results_end(path, index);
                    self.step(Some(end), false, |registry| {
                        path[index..=end]
                            .iter()
                            .for_each(|entry| restore_result(registry, entry));
                    });
                    end + 1
                }
                _ => index + 1,
            },
            Entry::Compaction(_) => {
                // The agent declares the bundles a compaction loads (`Registry::on_compaction`) when the compaction runs.
                self.step(request_after(path, index), true, Registry::on_compaction);
                index + 1
            }
            _ => index + 1,
        }
    }
}

/// Replays the registry over `path` (the active path from the root), the state the earlier processes left, and returns
/// the session's tool changes. `None` for a model without mid-conversation tool changes, or a session with none.
pub(crate) fn tool_loads(session: &str, path: &[Entry], registry: &Registry, native: bool) -> Option<ToolLoads> {
    // The replay runs for every model: it is also how a resumed session's loads reach the registry (a dispatcher model
    // loads them into its declared list). Only a native model's record is sent with its requests.
    registry.set_native(native);
    let mut replay = Replay {
        registry,
        native,
        path,
        events: Vec::new(),
        first_request: None,
    };
    let mut index = 0;
    while index < path.len() {
        index = replay.entry(index);
    }
    let Replay {
        events, first_request, ..
    } = replay;
    let last_answer = path
        .iter()
        .rposition(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::Assistant(_))));
    // The message count of each event's request: the conversation as it stood then. A request not yet sent (or not answered
    // in the file) is counted by the resumed process's own first request, which the provider pins to its length.
    // Only the events that carry a load, or shrink a change (a compaction), need a count: the others are not measured.
    let lengths: Vec<usize> = events
        .iter()
        .map(|event| match event.end {
            Some(end) if event.compaction || (answered(last_answer, end) && !event.names.is_empty()) => {
                convert_to_llm(&messages_of_path(&path[..=end])).len()
            }
            _ => PENDING,
        })
        .collect();
    let loads: Vec<ToolLoad> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            !event.names.is_empty()
                && event
                    .end
                    .is_none_or(|end| first_request.is_none_or(|first| end > first))
        })
        .map(|(i, event)| ToolLoad {
            at: lengths[i],
            names: event.names.clone(),
            shrinks: events[i + 1..]
                .iter()
                .zip(&lengths[i + 1..])
                .filter(|(later, len)| later.compaction && **len != PENDING)
                .map(|(_, &len)| len)
                .collect(),
        })
        .collect();
    (native && !loads.is_empty()).then(|| ToolLoads {
        session: session.to_owned(),
        loads,
    })
}
