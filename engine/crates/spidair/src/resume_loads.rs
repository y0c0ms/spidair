//! The tool changes of a resumed session, read from its file (`spidair_types::ToolLoads`).
//!
//! The earlier processes of the session declared each tool a load brought in mid-conversation, after the turn the load was
//! recorded on (the record lives in memory, `spidair-provider`'s `native_tools`). A process that resumes the file declares
//! those tools in its first list instead, which moves the cached prefix. This replays the registry over the session's
//! entries in order (the prompts that named a bundle, the `enable_tools` and `tool_search` results, the compactions) and
//! records each load on the last turn of the request that followed it, computed from the conversation as it stood then.
//! A compaction that left a load's turn out of the conversation moves the load to the first user turn, as the live record
//! does at the request after it.

use std::sync::atomic::{AtomicU64, Ordering};

use spidair_agent::LAZY_TOOLS_TYPE;
use spidair_lazy::{ENABLE_TOOL, Registry, TOOL_SEARCH};
use spidair_session::{Entry, Session, messages_of_path};
use spidair_types::{Message, Result, ToolAnchor, ToolLoad, ToolLoads, convert_to_llm};

/// The conversations this process has shown so far (`ToolLoads::generation`).
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// One step of the replay: the path position of the last entry of the request that followed it (`None` when no request
/// has followed it yet in the file), whether it was a compaction, and the tools it newly declared.
struct Event {
    end: Option<usize>,
    compaction: bool,
    names: Vec<String>,
}

/// The tools whose results the replay reads: their details say what they loaded ([`restore_result`]). The path it gets is an
/// outline that leaves the other results out (`Session::path_outline`): every other result only marks its turn.
pub(crate) const READ_RESULTS: [&str; 3] = [ENABLE_TOOL, TOOL_SEARCH, crate::mcp_login::TOOL_NAME];

/// Puts the call ids of the session's file into the anchors of a record made over an outline of its path.
pub(crate) fn name_calls(record: &mut ToolLoads, session: &Session) -> Result<()> {
    for load in &mut record.loads {
        if let Some(ToolAnchor::Result(call)) = &mut load.anchor
            && let Some(named) = session.outlined_call(call)?
        {
            *call = named;
        }
    }
    Ok(())
}

/// Whether `entry` is a result of a tool that loads tools.
fn loads_tools(entry: &Entry) -> bool {
    matches!(entry, Entry::Message(m) if matches!(&m.message, Message::ToolResult(r) if READ_RESULTS.contains(&r.tool_name.as_str())))
}

/// The names of the tools `registry` declares for a model of `native`. Syncs the loaded tools into the declared list.
fn declared_names(registry: &Registry, native: bool) -> Vec<String> {
    registry.declared_names(native)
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

/// The end (inclusive) of the run of tool results that starts at `start`: one request follows the whole run.
fn results_end(path: &[Entry], start: usize) -> usize {
    let run = path[start..]
        .iter()
        .take_while(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::ToolResult(_))))
        .count();
    start + run - 1
}

/// Restores what a run of tool results loaded.
fn restore_results(registry: &Registry, results: &[Entry]) {
    for entry in results {
        restore_result(registry, entry);
    }
}

/// Restores what one tool result of `enable_tools`, `tool_search` or the MCP sign-in loaded (the names the result's details
/// carry). A server's bundle this process does not have (it is not connected) is ignored. A tool added here goes into
/// [`READ_RESULTS`] too, or a resume does not read its results.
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
        } else if result.tool_name == crate::mcp_login::TOOL_NAME && !result.is_error {
            let server = details.and_then(|d| d["server"].as_str());
            registry.restore(&server.into_iter().collect::<Vec<_>>());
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
    /// The tools the registry declared after that first prompt: the first request's list (`ToolLoads::first`).
    first_declared: Vec<String>,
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
                    let first = self.first_request.is_none();
                    self.step(Some(end), false, |registry| {
                        registry.on_prompt(&text);
                    });
                    if first {
                        self.first_request = Some(end);
                        self.first_declared = declared_names(self.registry, self.native);
                    }
                    end + 1
                }
                Message::ToolResult(_) => {
                    let end = results_end(path, index);
                    let results = &path[index..=end];
                    // Other results load nothing, and there are tens of thousands of them in a long session.
                    if results.iter().any(loads_tools) {
                        self.step(Some(end), false, |registry| restore_results(registry, results));
                    }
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

/// The turns of the conversation the request that followed path position `end` sent, with their anchors.
fn turns_at(path: &[Entry], end: usize) -> Vec<(usize, ToolAnchor)> {
    ToolAnchor::turns(&convert_to_llm(&messages_of_path(&path[..=end])))
}

/// Replays the registry over `path` (the active path from the root), the state the earlier processes left, and returns
/// the session's tool changes and first list. `None` for a model without mid-conversation tool changes.
///
/// `core` are the names of the tools the agent declares itself (`read`, `bash`, …): they are not the registry's, and the
/// first list is them plus the registry's names that the first request declared. `part_of`: see [`ToolLoads::part_of`].
pub(crate) fn tool_loads(
    session: &str,
    path: &[Entry],
    registry: &Registry,
    native: bool,
    core: &[String],
    part_of: Vec<String>,
) -> Option<ToolLoads> {
    // The replay runs for every model: it is also how a resumed session's loads reach the registry (a dispatcher model
    // loads them into its declared list). Only a native model's record is sent with its requests.
    registry.set_native(native);
    let mut replay = Replay {
        registry,
        native,
        path,
        events: Vec::new(),
        first_request: None,
        first_declared: Vec::new(),
    };
    let mut index = 0;
    while index < path.len() {
        index = replay.entry(index);
    }
    let Replay {
        events,
        first_request,
        first_declared,
        ..
    } = replay;
    // Each load goes on the last turn of the request that followed it; a load no request followed has none yet.
    let mut loads: Vec<(usize, ToolLoad)> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| {
            !event.names.is_empty()
                && event
                    .end
                    .is_none_or(|end| first_request.is_none_or(|first| end > first))
        })
        .map(|(i, event)| {
            let anchor = event
                .end
                .and_then(|end| turns_at(path, end).last().map(|(_, anchor)| anchor.clone()));
            (
                i,
                ToolLoad {
                    anchor,
                    names: event.names.clone(),
                },
            )
        })
        .collect();
    // A compaction leaves out the turns before it that are not kept: a load on one of those goes to the first user turn of
    // the conversation the compaction's request sends, as the live record moves it (`native_tools::ToolChanges::resolve`).
    for (j, event) in events.iter().enumerate().filter(|(_, event)| event.compaction) {
        let Some(end) = event.end else { continue };
        let turns = turns_at(path, end);
        let first_user = turns
            .iter()
            .find(|(_, anchor)| matches!(anchor, ToolAnchor::User { .. }))
            .map(|(_, anchor)| anchor.clone());
        for (_, load) in loads.iter_mut().filter(|(i, _)| *i < j) {
            if load
                .anchor
                .as_ref()
                .is_some_and(|anchor| !turns.iter().any(|(_, turn)| turn == anchor))
            {
                load.anchor.clone_from(&first_user);
            }
        }
    }
    let loads: Vec<ToolLoad> = loads.into_iter().map(|(_, load)| load).collect();
    // The record is kept for every native session, even with no load: its first list is what a resumed process declares,
    // and a bundle its first prompt names must not join that list (`native_tools::Session::start`).
    let first = if first_request.is_some() {
        let mut first = core.to_vec();
        first.extend(first_declared.into_iter().filter(|name| !core.contains(name)));
        first
    } else {
        Vec::new()
    };
    native.then(|| ToolLoads {
        session: session.to_owned(),
        first,
        loads,
        generation: GENERATION.fetch_add(1, Ordering::Relaxed) + 1,
        part_of,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::{Value, json};
    use spidair_lazy::Bundle;
    use spidair_session::NewCompaction;
    use spidair_types::{
        AssistantMessage, BoxFuture, ContentBlock, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
        ToolResultMessage, UserMessage,
    };

    use super::*;

    /// A tool of an MCP server's bundle, by name.
    struct Remote(&'static str);

    impl Tool for Remote {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: self.0.into(),
                ..ToolDef::default()
            }
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text(""))) })
        }
    }

    /// The loads a replay finds for a session whose one tool call was the sign-in to the MCP server `web`, which failed
    /// when `is_error`.
    fn signed_in(is_error: bool) -> ToolLoads {
        let dir = tempfile::tempdir().expect("dir");
        let mut session = Session::create(dir.path(), dir.path()).expect("session");
        let result = ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: crate::mcp_login::TOOL_NAME.into(),
            content: vec![ContentBlock::text("Signed in to web.")],
            details: Some(json!({"server": "web"})),
            is_error,
            ..ToolResultMessage::default()
        };
        for message in [
            Message::User(UserMessage::new("connect it")),
            Message::Assistant(AssistantMessage::default()),
            Message::ToolResult(result),
        ] {
            session.append_message(message).expect("saved");
        }
        let registry = Registry::new(Vec::new(), Vec::new(), None);
        registry.add_bundle(Bundle::new("web", &[], vec![Arc::new(Remote("mcp__web__find"))]));
        let path = session.path_outline(&READ_RESULTS).expect("path");
        tool_loads("s", &path, &registry, true, &[], Vec::new()).expect("a native model's loads")
    }

    #[test]
    fn a_signed_in_server_is_loaded_again_when_the_conversation_is_replayed() {
        let loads = signed_in(false);
        assert!(!loads.first.contains(&"mcp__web__find".to_owned()), "{loads:?}");
        assert_eq!(loads.loads.len(), 1, "{loads:?}");
        assert_eq!(loads.loads[0].names, ["mcp__web__find"]);
        assert_eq!(loads.loads[0].anchor, Some(ToolAnchor::Result("t1".into())));
        assert!(signed_in(true).loads.is_empty(), "a sign-in that failed loaded nothing");
    }

    fn registry() -> Registry {
        let bundles = [
            ("alpha", "alpha_tool"),
            ("beta", "beta_tool"),
            ("gamma", "gamma_tool"),
            ("web", "web_tool"),
        ]
        .map(|(id, tool)| Bundle::new(id, &[], vec![Arc::new(Remote(tool)) as Arc<dyn Tool>]));
        Registry::new(Vec::new(), bundles.into(), None)
    }

    fn user(session: &mut Session, text: &str) -> String {
        session.append_message(Message::User(UserMessage::new(text))).unwrap()
    }

    /// An answer and the result of its call of `tool`, with `details`. Returns the result's entry id.
    fn round(session: &mut Session, call: &str, tool: &str, details: Option<Value>) -> String {
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("thinking about it at length")],
                ..AssistantMessage::default()
            }))
            .unwrap();
        result(session, call, tool, details)
    }

    fn result(session: &mut Session, call: &str, tool: &str, details: Option<Value>) -> String {
        let result = ToolResultMessage {
            tool_call_id: call.into(),
            tool_name: tool.into(),
            content: vec![ContentBlock::text("a long output")],
            details,
            ..ToolResultMessage::default()
        };
        session.append_message(Message::ToolResult(result)).unwrap()
    }

    /// The tool changes over `path`, with the call ids of the file.
    fn loads(session: &Session, path: &[Entry], registry: &Registry) -> ToolLoads {
        let core = vec!["bash".to_owned(), "read".to_owned()];
        let mut record = tool_loads("s", path, registry, true, &core, Vec::new()).expect("a native session");
        name_calls(&mut record, session).unwrap();
        // Each replay is a generation of its own.
        ToolLoads {
            generation: 0,
            ..record
        }
    }

    /// The outline gives the tool changes of the whole path, turn for turn, so a resumed session's next request is the
    /// same: loads anchored on a plain result, on one an edit dropped, on a prompt, and moved by a compaction.
    #[test]
    fn the_outline_gives_the_tool_changes_of_the_whole_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "start");
        round(&mut session, "c1", "bash", None);
        round(&mut session, "c2", ENABLE_TOOL, Some(json!({"bundle": "alpha"})));
        let plain = round(&mut session, "c3", "bash", Some(json!({"big": "details"})));
        session.append_custom("ext", Some(json!({"state": "much"}))).unwrap();
        session.append_context_drop(&plain).unwrap();
        let kept = user(&mut session, "name beta now");
        // The search's result and a plain one answer the same request: the load goes on the last of them.
        round(&mut session, "c4", TOOL_SEARCH, Some(json!({"loaded": ["gamma"]})));
        result(&mut session, "c5", "read", None);
        session
            .append_compaction(NewCompaction {
                summary: "summary".into(),
                first_kept_entry_id: Some(kept),
                ..NewCompaction::default()
            })
            .unwrap();
        user(&mut session, "after the compaction");
        round(&mut session, "c6", "bash", None);
        let server = Some(json!({"server": "web"}));
        round(&mut session, "c7", crate::mcp_login::TOOL_NAME, server);
        user(&mut session, "after the sign-in");
        let expected = loads(&session, &session.path_entries().unwrap(), &registry());
        assert!(expected.loads.len() >= 3, "{expected:?}");
        let left_out = Some(ToolAnchor::Result("c5".to_owned()));
        assert!(
            expected.loads.iter().any(|load| load.anchor == left_out),
            "a load on a result the outline leaves out: {expected:?}"
        );
        let outline = session.path_outline(&READ_RESULTS).unwrap();
        assert_eq!(loads(&session, &outline, &registry()), expected);
    }

    /// The tools a resume of `session` finds, with a bundle every compaction loads (`vcc_recall`) beside those of [`registry`].
    fn resumed(session: &Session) -> ToolLoads {
        let registry = registry();
        registry.add_bundle(Bundle::new("vcc_recall", &[], vec![Arc::new(Remote("recall_tool"))]));
        loads(session, &session.path_outline(&READ_RESULTS).unwrap(), &registry)
    }

    /// The turns of the conversation the next request of `session` sends.
    fn turns(session: &Session) -> Vec<ToolAnchor> {
        let messages = convert_to_llm(&session.build_context().unwrap().messages);
        ToolAnchor::turns(&messages)
            .into_iter()
            .map(|(_, anchor)| anchor)
            .collect()
    }

    fn load(anchor: &ToolAnchor, tool: &str) -> ToolLoad {
        ToolLoad {
            anchor: Some(anchor.clone()),
            names: vec![tool.to_owned()],
        }
    }

    /// A prompt that names a bundle is sent with the announcement of its tools after it: that is the last turn of the request
    /// which declared them, so it is the turn the live record has them on, and the resumed one too.
    #[test]
    fn a_prompts_tools_are_declared_again_after_their_announcement() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "start");
        round(&mut session, "c1", "bash", None);
        user(&mut session, "name beta now");
        session
            .append_custom_message_at(
                LAZY_TOOLS_TYPE,
                "beta_tool is loaded".into(),
                false,
                None,
                1_700_000_000_000,
            )
            .unwrap();
        round(&mut session, "c2", "bash", None);
        let found = resumed(&session).loads;
        let announcement = ToolAnchor::of(&Message::User(UserMessage {
            timestamp: 1_700_000_000_000,
            ..UserMessage::new("beta_tool is loaded")
        }));
        assert_eq!(found, [load(&announcement.unwrap(), "beta_tool")]);
    }

    /// The process was killed after it sent a prompt, and the next one went on with a job's result. The tools were declared
    /// after the prompt, and stay there whatever follows it in the file.
    #[test]
    fn a_message_of_a_later_request_does_not_move_the_tools_of_the_prompt_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "start");
        round(&mut session, "c1", "bash", None);
        session
            .append_compaction(NewCompaction {
                summary: "summary".into(),
                ..NewCompaction::default()
            })
            .unwrap();
        user(&mut session, "go on");
        let prompt = turns(&session).last().unwrap().clone();
        let expected = [load(&prompt, "recall_tool")];
        assert_eq!(resumed(&session).loads, expected, "killed before the answer");
        session
            .append_custom_message("job_result", "job 1 is done".into(), true, None)
            .unwrap();
        assert_ne!(turns(&session).last(), Some(&prompt));
        assert_eq!(resumed(&session).loads, expected, "a request later");
    }

    /// After a compaction: tools whose turn it left out go after the first turn that is left (the summary), tools whose turn it
    /// kept stay, and the tools it loads itself go after the next prompt, which is the last entry of the file here.
    #[test]
    fn a_compaction_moves_only_the_tools_whose_turn_it_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "start");
        round(&mut session, "c1", ENABLE_TOOL, Some(json!({"bundle": "alpha"})));
        let kept = user(&mut session, "go on");
        round(&mut session, "c2", ENABLE_TOOL, Some(json!({"bundle": "gamma"})));
        round(&mut session, "c3", "bash", None);
        session
            .append_compaction(NewCompaction {
                summary: "summary".into(),
                first_kept_entry_id: Some(kept),
                ..NewCompaction::default()
            })
            .unwrap();
        session.append_custom("ext", Some(json!({"state": 1}))).unwrap();
        user(&mut session, "after the compaction");
        let turns = turns(&session);
        assert_eq!(turns.len(), 5, "summary, kept prompt, two results, prompt: {turns:?}");
        assert_eq!(
            resumed(&session).loads,
            [
                load(&turns[0], "alpha_tool"),
                load(&ToolAnchor::Result("c2".to_owned()), "gamma_tool"),
                load(&turns[4], "recall_tool"),
            ]
        );
    }

    /// A provider's record of a conversation that came with no loads has the number 0, and only a higher one replaces it: the
    /// first replay of a process counts too, and each one more than the last.
    #[test]
    fn every_replay_replaces_the_record_made_before_it() {
        let first = signed_in(false).generation;
        assert!(first > 0, "{first}");
        assert!(signed_in(false).generation > first);
    }

    /// The same on a copy of a real session: `SPIDAIR_REPLAY_SESSION=<copy> cargo test the_outline_of_a_real -- --ignored`.
    #[test]
    #[ignore = "needs a copy of a session file in SPIDAIR_REPLAY_SESSION"]
    fn the_outline_of_a_real_session_gives_the_same_tool_changes() {
        let Some(file) = std::env::var_os("SPIDAIR_REPLAY_SESSION") else {
            return;
        };
        let session = Session::open(std::path::Path::new(&file)).unwrap();
        let bundles = || {
            let named = spidair_lazy::STANDARD_BUNDLES.iter().map(|bundle| {
                Bundle::new(
                    bundle.id,
                    bundle.triggers,
                    vec![Arc::new(Remote(bundle.id)) as Arc<dyn Tool>],
                )
            });
            Registry::new(Vec::new(), named.collect(), None)
        };
        let expected = loads(&session, &session.path_entries().unwrap(), &bundles());
        let outline = session.path_outline(&READ_RESULTS).unwrap();
        println!("{} loads", expected.loads.len());
        assert_eq!(loads(&session, &outline, &bundles()), expected);
    }
}
