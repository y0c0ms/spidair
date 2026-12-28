//! The tool changes of a resumed session, read from its file (`spidair_types::ToolLoads`).
//!
//! The earlier processes of the session declared each tool a load brought in mid-conversation, after the turn the load was
//! recorded on (the record lives in memory, `spidair-provider`'s `native_tools`). A process that resumes the file declares
//! those tools in its first list instead, which moves the cached prefix. This replays the registry over the session's
//! entries in order (the announcements of what a prompt loaded, the `enable_tools` and `tool_search` results, the compactions) and
//! records each load on the last turn of the request that followed it, computed from the conversation as it stood then.
//! A compaction that left a load's turn out of the conversation moves the load to the first user turn, as the live record
//! does at the request after it.

use std::sync::atomic::{AtomicU64, Ordering};

use spidair_agent::LAZY_TOOLS_TYPE;
use spidair_lazy::{ENABLE_TOOL, Registry, TOOL_SEARCH, announced};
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

/// The type of Node's announcement, in a session Node wrote: the same text, without the bundles.
const NODE_LAZY_TOOLS_TYPE: &str = "lazy-tools";

/// Whether `entry` announces what a prompt loaded.
fn is_announcement(entry: &Entry) -> bool {
    matches!(entry, Entry::CustomMessage(notice)
        if [LAZY_TOOLS_TYPE, NODE_LAZY_TOOLS_TYPE].contains(&notice.custom_type.as_str()))
}

/// The end of the request that first sent the message at `start`: the last message before the next answer. A prompt goes out
/// with its announcement and whatever was queued with it, and a run of tool results with the messages typed meanwhile.
fn request_end(path: &[Entry], start: usize) -> usize {
    let mut end = start;
    for (index, entry) in path.iter().enumerate().skip(start) {
        match entry {
            Entry::Compaction(_) => break,
            Entry::Message(m) if matches!(m.message, Message::Assistant(_)) => break,
            Entry::Message(_) | Entry::CustomMessage(_) => end = index,
            _ => {}
        }
    }
    end
}

/// The end of the request that follows a compaction at `at`: the one of the next user prompt. The agent sends no request for
/// the compaction itself.
fn request_after(path: &[Entry], at: usize) -> Option<usize> {
    let prompt = at
        + 1
        + path[at + 1..]
            .iter()
            .position(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::User(_))))?;
    Some(request_end(path, prompt))
}

/// The end (inclusive) of the run of tool results that starts at `start`.
fn results_end(path: &[Entry], start: usize) -> usize {
    let run = path[start..]
        .iter()
        .take_while(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::ToolResult(_))))
        .count();
    start + run - 1
}

/// Restores what the prompt of the announcement `entry` loaded. The announcement says it, not the prompt: a prompt that names a
/// bundle and has none did not load it (older engines loaded nothing for a message typed during a run).
fn restore_announced(registry: &Registry, entry: &Entry) {
    if let Entry::CustomMessage(notice) = entry
        && let Some(content) = &notice.content
    {
        let text = content.text();
        let (bundles, tools) = announced(&text);
        if bundles.is_empty() {
            registry.restore(&tools);
        }
        for bundle in bundles {
            registry.restore_bundle(bundle, &tools);
        }
    }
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
        let names = |key: &str| -> Option<Vec<&str>> {
            let list = details?.get(key)?.as_array()?;
            Some(list.iter().filter_map(|v| v.as_str()).collect())
        };
        if result.tool_name == ENABLE_TOOL {
            match (details.and_then(|d| d["bundle"].as_str()), names("tools")) {
                (Some(bundle), Some(tools)) => registry.restore_bundle(bundle, &tools),
                (Some(bundle), None) => registry.restore(&[bundle]),
                _ => {}
            }
        } else if result.tool_name == TOOL_SEARCH {
            registry.restore(&names("loaded").unwrap_or_default());
        } else if result.tool_name == crate::mcp_login::TOOL_NAME && !result.is_error {
            // This process has the server's tools from its start, in the `mcp` bundle with every other server's.
            match (names("tools"), details.and_then(|d| d["server"].as_str())) {
                (Some(tools), _) => registry.restore(&tools),
                (None, Some(server)) => registry.restore_prefixed(&format!("mcp__{server}__")),
                _ => {}
            }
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
        let after = declared_names(self.registry, self.native);
        if end.is_some() && end == self.first_request {
            self.first_declared.clone_from(&after);
        }
        let names = new_names(&before, after);
        self.events.push(Event { end, compaction, names });
    }

    /// Replays the entry at `index` and returns the index of the next one.
    fn entry(&mut self, index: usize) -> usize {
        let path = self.path;
        match &path[index] {
            Entry::Message(entry) => match &entry.message {
                // Its request is the session's first; what a prompt loads is in the announcement behind it.
                Message::User(_) => {
                    if self.first_request.is_none() {
                        self.first_request = Some(request_end(path, index));
                        self.first_declared = declared_names(self.registry, self.native);
                    }
                    index + 1
                }
                Message::ToolResult(_) => {
                    let end = results_end(path, index);
                    let results = &path[index..=end];
                    // Other results load nothing, and there are tens of thousands of them in a long session.
                    if results.iter().any(loads_tools) {
                        let request = request_end(path, index);
                        self.step(Some(request), false, |registry| restore_results(registry, results));
                    }
                    end + 1
                }
                _ => index + 1,
            },
            entry if is_announcement(entry) => {
                let request = request_end(path, index);
                self.step(Some(request), false, |registry| restore_announced(registry, entry));
                index + 1
            }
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

    /// A registry as the start builds it: the tools of every server are in the one bundle `mcp`.
    fn with_servers() -> Registry {
        let tools = ["mcp__spidair__login", "mcp__web__find"].map(|name| Arc::new(Remote(name)) as Arc<dyn Tool>);
        let web = Bundle::new("web", &["search the web"], vec![Arc::new(Remote("web_search"))]);
        Registry::new(Vec::new(), vec![Bundle::new("mcp", &[], tools.into()), web], None)
    }

    /// Each load of `session` as its anchor and its names.
    fn anchored(session: &Session, registry: &Registry) -> Vec<(Option<ToolAnchor>, Vec<String>)> {
        let path = session.path_entries().unwrap();
        let record = loads(session, &path, registry);
        record.loads.into_iter().map(|load| (load.anchor, load.names)).collect()
    }

    fn after(call: &str, name: &str) -> (Option<ToolAnchor>, Vec<String>) {
        (Some(ToolAnchor::Result(call.into())), vec![name.into()])
    }

    /// After a restart the server's tools are in the bundle `mcp`: the replay looked for a bundle of the server's name, found
    /// none, and the tools the conversation says are loaded were not there.
    #[test]
    fn the_tools_of_a_sign_in_are_loaded_from_the_bundle_of_all_servers() {
        for details in [
            json!({"server": "web", "tools": ["mcp__web__find", "mcp__web__gone"]}),
            // As older engines wrote it.
            json!({"server": "web"}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut session = Session::create(dir.path(), dir.path()).unwrap();
            user(&mut session, "connect it");
            let found = Some(json!({"loaded": ["mcp__spidair__login"]}));
            round(&mut session, "c1", TOOL_SEARCH, found);
            round(&mut session, "c2", crate::mcp_login::TOOL_NAME, Some(details));
            assert_eq!(
                anchored(&session, &with_servers()),
                [after("c1", "mcp__spidair__login"), after("c2", "mcp__web__find")]
            );
        }
    }

    /// With the whole bundle loaded before the sign-in, the replay declared the server's tools at that earlier turn: the cached
    /// conversation from there on was sent again.
    #[test]
    fn a_bundle_that_has_grown_since_loads_what_it_had_then() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "connect it");
        let bundle = Some(json!({"bundle": "mcp", "tools": ["mcp__spidair__login"]}));
        round(&mut session, "c1", ENABLE_TOOL, bundle);
        let signed = Some(json!({"server": "web", "tools": ["mcp__web__find"]}));
        round(&mut session, "c2", crate::mcp_login::TOOL_NAME, signed);
        assert_eq!(
            anchored(&session, &with_servers()),
            [after("c1", "mcp__spidair__login"), after("c2", "mcp__web__find")]
        );
    }

    fn announce(session: &mut Session, custom_type: &str, text: &str) {
        let text = spidair_types::UserContent::Text(text.into());
        session.append_custom_message(custom_type, text, false, None).unwrap();
    }

    /// A message typed during a run loaded nothing, and the resume loaded its bundle all the same: a tool change at a turn that
    /// had none. The announcement says what was loaded, and where.
    #[test]
    fn a_prompt_loads_what_its_announcement_says() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "start");
        round(&mut session, "c1", "bash", None);
        user(&mut session, "search the web, typed during the run of an older engine");
        round(&mut session, "c2", "bash", None);
        assert_eq!(anchored(&session, &with_servers()), []);

        user(&mut session, "search the web");
        announce(
            &mut session,
            LAZY_TOOLS_TYPE,
            "[spidair] Bundles loaded: web. Tools loaded: web_search. Call it.",
        );
        let last = user(&mut session, "and one more, queued with it");
        let found = anchored(&session, &with_servers());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, ["web_search"]);
        let Some(Entry::Message(last)) = session
            .path_entries()
            .unwrap()
            .into_iter()
            .find(|e| e.id() == last.as_str())
        else {
            panic!("the last message")
        };
        assert_eq!(
            found[0].0,
            ToolAnchor::of(&last.message),
            "the last turn of the request"
        );
    }

    /// Node's announcement names no bundle; the first request's loads are in its list, wherever in it they were announced.
    #[test]
    fn a_load_of_the_first_request_is_in_its_list() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        user(&mut session, "search the web");
        announce(
            &mut session,
            NODE_LAZY_TOOLS_TYPE,
            "[spidair] Tools loaded: web_search. Call each one.",
        );
        round(&mut session, "c1", "bash", None);
        let record = loads(&session, &session.path_entries().unwrap(), &with_servers());
        assert!(record.first.contains(&"web_search".to_owned()), "{record:?}");
        assert!(record.loads.is_empty(), "{record:?}");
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
        let server = Some(json!({"server": "web", "tools": ["web_tool"]}));
        round(&mut session, "c7", crate::mcp_login::TOOL_NAME, server);
        user(&mut session, "after the sign-in");
        let expected = loads(&session, &session.path_entries().unwrap(), &registry());
        assert!(expected.loads.len() >= 3, "{expected:?}");
        // The turn of the first load is gone with the compaction: the load is on the first turn of what is sent after it, the
        // summary.
        let sent = convert_to_llm(&session.build_context().unwrap().messages);
        let summary = ToolAnchor::turns(&sent).first().map(|(_, anchor)| anchor.clone());
        assert_eq!(expected.loads[0].anchor, summary);
        let left_out = Some(ToolAnchor::Result("c5".to_owned()));
        assert!(
            expected.loads.iter().any(|load| load.anchor == left_out),
            "a load on a result the outline leaves out: {expected:?}"
        );
        let outline = session.path_outline(&READ_RESULTS).unwrap();
        assert_eq!(loads(&session, &outline, &registry()), expected);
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

    /// The provider's record of a session starts at generation 0 and takes only a newer one: also the first record a process
    /// reads from a file has to be newer than that.
    #[test]
    fn the_record_of_a_resumed_session_is_newer_than_none() {
        assert!(signed_in(false).generation > 0);
    }

    /// The process ended right after a compaction and the prompt after it: the file's last entry is that prompt, and the
    /// resume reads it all the same.
    #[test]
    fn a_session_that_ends_with_the_first_prompt_after_a_compaction_is_resumed() {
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
        session.append_custom("ext", Some(json!({"state": 1}))).unwrap();
        user(&mut session, "go on");
        let registry = registry();
        registry.add_bundle(Bundle::new("vcc_recall", &[], vec![Arc::new(Remote("recall_tool"))]));
        let Some(Entry::Message(prompt)) = session.path_entries().unwrap().pop() else {
            panic!("the prompt ends the file")
        };
        assert_eq!(
            anchored(&session, &registry),
            [(ToolAnchor::of(&prompt.message), vec!["recall_tool".to_owned()])]
        );
    }
}
