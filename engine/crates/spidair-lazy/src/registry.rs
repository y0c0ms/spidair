//! The tool registry: the core tools, the dormant bundles, what this session has loaded, and what it declares.
//!
//! The declared list only grows: a tool that is declared keeps its place, so the prompt cache prefix stays stable.
//! A load appends the newly loaded tools (in bundle-table order) when the list is next synced.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use spidair_types::{BoxFuture, Tool, ToolDef};

use crate::dispatch::{ENABLE_TOOL, TOOL_SEARCH, USE_TOOL, announcement};
use crate::search::{Bm25Index, ToolIndex};
use crate::tools::{EnableTools, ToolSearch, UseTool};
use crate::triggers::{self, StandardBundle};

/// Checks a dormant tool call before it runs: the agent's permission and tool hooks go here.
pub trait CallGate: Send + Sync {
    /// `Ok` to run dormant tool `name` (call `call_id`) with `args`; `Err(text)` refuses the call, and `text` is its
    /// error result. Awaited, so an approval prompt can answer it.
    fn before_call<'a>(&'a self, call_id: &'a str, name: &'a str, args: &'a Value)
    -> BoxFuture<'a, Result<(), String>>;
}

/// A bundle of dormant tools, loaded as a whole by a prompt that names it or by `enable_tools`.
pub struct Bundle {
    id: String,
    phrases: Vec<String>,
    tools: Vec<Arc<dyn Tool>>,
    reserved: bool,
    unlisted: bool,
}

impl Bundle {
    /// A bundle `id` with trigger `phrases` (matched case-insensitively, on word boundaries) and `tools`.
    ///
    /// The id is a trigger too, so a prompt that names the bundle loads it. `phrases` may be empty: such a bundle
    /// loads only by its id or by `enable_tools`. This is how an MCP server's tools are registered (see
    /// [`Registry::add_bundle`]).
    pub fn new(id: impl Into<String>, phrases: &[&str], tools: Vec<Arc<dyn Tool>>) -> Self {
        let id = id.into();
        let mut all: Vec<String> = phrases.iter().map(|phrase| phrase.to_lowercase()).collect();
        all.push(id.to_lowercase());
        Self {
            id,
            phrases: all,
            tools,
            reserved: false,
            unlisted: false,
        }
    }

    /// A bundle like [`Bundle::new`] that `enable_tools` does not name, so that adding it changes no declaration a session
    /// has already sent (the menu is part of the cached prompt): a prompt that says one of its phrases loads it, and so does
    /// `tool_search`.
    pub fn unlisted(id: impl Into<String>, phrases: &[&str], tools: Vec<Arc<dyn Tool>>) -> Self {
        Self {
            unlisted: true,
            ..Self::new(id, phrases, tools)
        }
    }

    /// The standard bundle `id` with its frozen trigger phrases and its id as one more trigger, or `None` when `id` is
    /// not a standard bundle.
    ///
    /// The id is a trigger too, exactly as in [`Bundle::new`]: it is the `enable_tools` argument and a name the model
    /// or the user may say (Node's `BUNDLES` id is the same word), so a prompt that names the bundle loads it. The
    /// frozen phrase lists in [`triggers`] stay as they are; the id is appended here.
    pub fn standard(id: &str, tools: Vec<Arc<dyn Tool>>) -> Option<Self> {
        let standard: &StandardBundle = triggers::standard_bundle(id)?;
        let mut phrases: Vec<String> = standard.triggers.iter().map(|phrase| (*phrase).to_owned()).collect();
        phrases.push(standard.id.to_lowercase());
        Some(Self {
            id: standard.id.to_owned(),
            phrases,
            tools,
            reserved: false,
            unlisted: false,
        })
    }

    /// The place of the standard bundle `id` in the table, for tools that are still being asked for: the menu does not name it
    /// while it has none (see [`Registry::set_tools`]).
    pub fn reserved(id: &str) -> Option<Self> {
        Self::standard(id, Vec::new()).map(|bundle| Self {
            reserved: true,
            ..bundle
        })
    }

    /// The bundle id.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// A dormant tool: its definition, the tool that runs it, the index of its bundle, and why it cannot run here.
#[derive(Clone)]
pub(crate) struct Dormant {
    pub(crate) def: ToolDef,
    pub(crate) tool: Arc<dyn Tool>,
    pub(crate) bundle: usize,
    /// `Some(reason)` when the tool reported itself unavailable ([`Tool::unavailable`]): such a tool is never declared,
    /// announced, searched or listed. Decided when the registry is built and re-checked when its bundle loads; a tool
    /// absent from the start stays absent, so the declared list never grows mid-session.
    pub(crate) unavailable: Option<String>,
    /// Whether the menu names the tool although it is unavailable ([`Tool::listed_when_unavailable`]).
    pub(crate) listed: bool,
}

/// A bundle as the registry keeps it: id, lowercase phrases, and the names of its dormant tools.
pub(crate) struct BundleEntry {
    pub(crate) id: String,
    pub(crate) phrases: Vec<String>,
    pub(crate) tools: Vec<String>,
    /// Its tools are still being asked for (see [`Bundle::reserved`]).
    pub(crate) reserved: bool,
    /// The menu never names it (see [`Bundle::unlisted`]).
    pub(crate) unlisted: bool,
}

impl BundleEntry {
    /// Whether the menu names it: not an unlisted bundle, and not a place whose tools have not come.
    fn on_menu(&self) -> bool {
        !(self.unlisted || (self.reserved && self.tools.is_empty()))
    }
}

/// The bundle table: the bundles, their dormant tools, and every name taken so far. Grows at runtime.
#[derive(Default)]
pub(crate) struct Table {
    pub(crate) bundles: Vec<BundleEntry>,
    pub(crate) dormant: BTreeMap<String, Dormant>,
    /// Names of all dormant tools, in bundle-table order (append only).
    pub(crate) order: Vec<String>,
    /// Names that a dormant tool may not take: the core tools, the built-ins, and the dormant tools so far.
    taken: BTreeSet<String>,
    /// Bundles declared while a predicate holds (see [`Registry::declare_while`]): the bundle's index and the predicate.
    pub(crate) eager: Vec<(usize, Arc<dyn Fn() -> bool + Send + Sync>)>,
}

impl Table {
    /// A table whose names are taken by the core tools `core` and the built-ins.
    fn new(core: &[Arc<dyn Tool>]) -> Self {
        let mut taken: BTreeSet<String> = core.iter().map(|tool| tool.definition().name).collect();
        taken.extend([TOOL_SEARCH, ENABLE_TOOL, USE_TOOL].map(str::to_owned));
        Self {
            taken,
            ..Self::default()
        }
    }

    /// True while a predicate of [`Registry::declare_while`] holds for bundle `index`.
    fn eager_on(&self, index: usize) -> bool {
        self.eager.iter().any(|(bundle, on)| *bundle == index && on())
    }

    /// Appends `bundle`. A bundle whose id is taken is dropped, and so is each tool whose name is taken (first wins).
    fn add(&mut self, bundle: Bundle) {
        if self.bundles.iter().any(|entry| entry.id == bundle.id) {
            return;
        }
        let index = self.bundles.len();
        let names = self.add_tools(index, bundle.tools);
        self.order.extend(names.iter().cloned());
        self.bundles.push(BundleEntry {
            id: bundle.id,
            phrases: bundle.phrases,
            tools: names,
            reserved: bundle.reserved,
            unlisted: bundle.unlisted,
        });
    }

    /// Puts `tools` in the table as those of bundle `index`; the names that were free.
    fn add_tools(&mut self, index: usize, tools: Vec<Arc<dyn Tool>>) -> Vec<String> {
        let mut names = Vec::new();
        for tool in tools {
            let def = tool.definition();
            if !self.taken.insert(def.name.clone()) {
                continue;
            }
            let unavailable = tool.unavailable();
            let listed = tool.listed_when_unavailable();
            names.push(def.name.clone());
            self.dormant.insert(
                def.name.clone(),
                Dormant {
                    def,
                    tool,
                    bundle: index,
                    unavailable,
                    listed,
                },
            );
        }
        names
    }

    /// Replaces the tools of bundle `index`, as if the table had been built with them.
    fn set_tools(&mut self, index: usize, tools: Vec<Arc<dyn Tool>>) {
        for name in std::mem::take(&mut self.bundles[index].tools) {
            self.taken.remove(&name);
            self.dormant.remove(&name);
        }
        self.order.retain(|name| self.dormant.contains_key(name));
        let before: usize = self.bundles[..index].iter().map(|bundle| bundle.tools.len()).sum();
        let names = self.add_tools(index, tools);
        self.order.splice(before..before, names.iter().cloned());
        self.bundles[index].tools = names;
    }
}

/// What this session has loaded and declared.
#[derive(Default)]
pub(crate) struct State {
    /// Loaded bundles, by index into the bundle table.
    pub(crate) loaded_bundles: BTreeSet<usize>,
    /// Single tools that `tool_search` loaded.
    pub(crate) searched: BTreeSet<String>,
    /// Dormant tools declared to the model, in the order they were first declared (append only).
    pub(crate) declared: Vec<String>,
    /// Whether the last `declared_tools` call was for a model with native mid-conversation tool changes.
    pub(crate) native: bool,
}

/// True when dormant tool `name` can run here: it is in the table and reported itself available.
fn is_offered(table: &Table, name: &str) -> bool {
    table.dormant.get(name).is_some_and(|d| d.unavailable.is_none())
}

/// True when dormant tool `name` is loaded: it can run here, and its bundle is loaded, declared while a predicate holds, or
/// `tool_search` found it.
fn is_loaded(table: &Table, state: &State, name: &str) -> bool {
    table.dormant.get(name).is_some_and(|d| {
        d.unavailable.is_none()
            && (state.loaded_bundles.contains(&d.bundle) || state.searched.contains(name) || table.eager_on(d.bundle))
    })
}

/// The table and the session state, behind one lock so that they always agree.
#[derive(Default)]
pub(crate) struct Inner {
    pub(crate) table: Table,
    pub(crate) state: State,
}

impl Inner {
    /// Names of the loaded dormant tools, in bundle-table order.
    fn loaded_names(&self) -> Vec<String> {
        self.table
            .order
            .iter()
            .filter(|name| is_loaded(&self.table, &self.state, name))
            .cloned()
            .collect()
    }

    /// Definitions of every dormant tool that can run here, loaded or not, in bundle-table order: what `tool_search`
    /// ranks, so a query that names a loaded tool is told it is already loaded instead of silently skipped.
    fn dormant_defs(&self) -> Vec<ToolDef> {
        self.defs_where(|_| true)
    }

    /// Definitions of the offered dormant tools matching `keep`, in bundle-table order.
    fn defs_where(&self, keep: impl Fn(&str) -> bool) -> Vec<ToolDef> {
        self.table
            .order
            .iter()
            .filter(|name| is_offered(&self.table, name) && keep(name))
            .filter_map(|name| self.table.dormant.get(name).map(|d| d.def.clone()))
            .collect()
    }

    /// Bundle `index`'s tools for a load now: those that can run, and the names of those that cannot with the reason.
    ///
    /// A tool that reported itself unavailable when the registry was built was already left out of everything, so it
    /// stays out silently (a tool absent from the start stays absent). A tool that reports it only now (its credential
    /// went away, its browser was uninstalled) is skipped at this load, and the reason goes into the result the model
    /// reads.
    fn load_defs(&mut self, index: usize) -> (Vec<ToolDef>, Vec<(String, String)>) {
        let mut ready = Vec::new();
        let mut skipped = Vec::new();
        for name in &self.table.bundles[index].tools {
            let Some(dormant) = self.table.dormant.get_mut(name) else {
                continue;
            };
            // A tool unavailable from the start stays silent, except a mode's listed stand-in (see `Table::add`): the model
            // asked for a bundle whose tool cannot run in this mode, and the result says why.
            let reason = match &dormant.unavailable {
                Some(reason) if dormant.listed => Some(reason.clone()),
                Some(_) => continue,
                None => dormant
                    .tool
                    .unavailable()
                    .inspect(|reason| dormant.unavailable = Some(reason.clone())),
            };
            match reason {
                Some(reason) => skipped.push((name.clone(), reason)),
                None => ready.push(dormant.def.clone()),
            }
        }
        (ready, skipped)
    }

    /// Whether dormant tool `name` is loaded (it can run here and its bundle or `tool_search` loaded it).
    pub(crate) fn is_loaded(&self, name: &str) -> bool {
        is_loaded(&self.table, &self.state, name)
    }

    /// Names of bundle `index`'s tools that are loaded already, in bundle order: `tool_search` found them before the
    /// bundle was loaded, so the load names them as already loaded rather than as tools it brought in.
    pub(crate) fn already_loaded(&self, index: usize) -> Vec<String> {
        self.table.bundles[index]
            .tools
            .iter()
            .filter(|name| is_loaded(&self.table, &self.state, name))
            .cloned()
            .collect()
    }

    /// Appends the loaded tools that are not declared yet to the declared list (bundle-table order).
    fn sync(&mut self) {
        let Self { table, state } = self;
        for name in &table.order {
            if is_loaded(table, state, name) && !state.declared.contains(name) {
                state.declared.push(name.clone());
            }
        }
    }
}

/// State shared by the registry and its three built-in tools.
pub(crate) struct Shared {
    pub(crate) core: Vec<Arc<dyn Tool>>,
    pub(crate) gate: Option<Arc<dyn CallGate>>,
    /// The ranking `tool_search` uses ([`Bm25Index`] unless the registry was built with another one).
    pub(crate) index: Arc<dyn ToolIndex>,
    /// `enable_tools`' definition, built at its first request and then kept: its description and schema name the
    /// bundles, and a bundle registered later (an MCP server that connects mid-session) would otherwise change a
    /// declared tool's schema, which reprocesses the whole cached prompt (docs/CACHE-BUSTS.md B2). A late bundle is
    /// still loadable by id and still found by `tool_search`.
    pub(crate) enable_tools: std::sync::OnceLock<ToolDef>,
    inner: Mutex<Inner>,
}

impl Shared {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The dormant tool `name` when it is loaded, so it may run through `use_tool`.
    pub(crate) fn runnable(&self, name: &str) -> Option<Dormant> {
        let inner = self.lock();
        let dormant = inner.table.dormant.get(name)?;
        is_loaded(&inner.table, &inner.state, name).then(|| dormant.clone())
    }

    /// Names of the loaded dormant tools, in bundle-table order.
    pub(crate) fn loaded_names(&self) -> Vec<String> {
        self.lock().loaded_names()
    }

    /// Definitions of every dormant tool that can run here, loaded or not, in bundle-table order.
    pub(crate) fn dormant_defs(&self) -> Vec<ToolDef> {
        self.lock().dormant_defs()
    }

    /// Whether dormant tool `name` is loaded.
    pub(crate) fn is_loaded(&self, name: &str) -> bool {
        self.lock().is_loaded(name)
    }

    /// Bundle `index`'s tools for a load now, and the names of its tools that cannot run with the reason.
    pub(crate) fn load_defs(&self, index: usize) -> (Vec<ToolDef>, Vec<(String, String)>) {
        self.lock().load_defs(index)
    }

    /// The index of the bundle `id`.
    pub(crate) fn bundle_index(&self, id: &str) -> Option<usize> {
        self.lock().table.bundles.iter().position(|bundle| bundle.id == id)
    }

    /// The ids of the loaded bundles, in table order (what `enable_tools` reports after a load).
    pub(crate) fn loaded_bundle_ids(&self) -> Vec<String> {
        let inner = self.lock();
        inner
            .table
            .bundles
            .iter()
            .enumerate()
            .filter(|(index, _)| inner.state.loaded_bundles.contains(index))
            .map(|(_, entry)| entry.id.clone())
            .collect()
    }

    /// The ids of the listed bundles, in table order.
    pub(crate) fn bundle_ids(&self) -> Vec<String> {
        self.lock()
            .table
            .bundles
            .iter()
            .filter(|bundle| !bundle.unlisted)
            .map(|bundle| bundle.id.clone())
            .collect()
    }

    /// The bundles as `enable_tools` describes them: their ids (the enum of the `bundle` field) and one line each, in
    /// table order: the id, the tools it adds, and its summary: a standard bundle's, a single engine tool's
    /// ([`triggers::tool_bundle_summary`]). An MCP server's bundle has no summary (its tools are the summary), and a
    /// bundle with no tool in the table (every name taken or missing) says so. The lines never change during a session,
    /// so the tool description stays in the cached prefix.
    pub(crate) fn bundle_menu(&self) -> (Vec<String>, Vec<String>) {
        let inner = self.lock();
        let on_menu = inner.table.bundles.iter().filter(|bundle| bundle.on_menu());
        let ids = on_menu.map(|bundle| bundle.id.clone()).collect();
        let lines = inner
            .table
            .bundles
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.on_menu())
            .map(|(index, entry)| {
                // The tools that can run here, and the mode's stand-ins for the ones a mode cannot offer (listed, so the menu is the
                // same in every mode; a stand-in is refused at its load, see `load_defs`).
                let names: Vec<String> = inner.table.bundles[index]
                    .tools
                    .iter()
                    .filter(|name| {
                        inner
                            .table
                            .dormant
                            .get(*name)
                            .is_some_and(|d| d.unavailable.is_none() || d.listed)
                    })
                    .cloned()
                    .collect();
                let mut line = format!("- {}", entry.id);
                // A bundle whose only tool has the bundle's name says it once: `- job`, not `- job (job)`.
                if names.is_empty() {
                    line.push_str(" (no tool installed here)");
                } else if names.len() != 1 || names[0] != entry.id {
                    let _ = write!(line, " ({})", names.join(", "));
                }
                if let Some(summary) = triggers::standard_bundle(&entry.id)
                    .map(|standard| standard.summary)
                    .or_else(|| triggers::tool_bundle_summary(&entry.id))
                {
                    let _ = write!(line, ": {summary}");
                }
                line
            })
            .collect();
        (ids, lines)
    }
}

/// The agent's tool registry. Cheap to clone: clones share the same state.
#[derive(Clone)]
pub struct Registry {
    shared: Arc<Shared>,
}

impl Registry {
    /// A registry for `core` (always declared) and `bundles` (dormant until loaded), in table order.
    ///
    /// A dormant tool whose name is a core tool's, a built-in's, or of an earlier bundle is dropped: the first one
    /// wins. `gate` checks each call that `use_tool` runs. `tool_search` ranks with [`Bm25Index::default`].
    pub fn new(core: Vec<Arc<dyn Tool>>, bundles: Vec<Bundle>, gate: Option<Arc<dyn CallGate>>) -> Self {
        Self::with_index(core, bundles, gate, Arc::new(Bm25Index::default()))
    }

    /// [`Registry::new`] with another ranking for `tool_search`: a different BM25 tuning, a stub in a test, or a
    /// vector backend later (the ranking is the [`ToolIndex`] trait, so no caller changes).
    pub fn with_index(
        core: Vec<Arc<dyn Tool>>,
        bundles: Vec<Bundle>,
        gate: Option<Arc<dyn CallGate>>,
        index: Arc<dyn ToolIndex>,
    ) -> Self {
        let mut table = Table::new(&core);
        for bundle in bundles {
            table.add(bundle);
        }
        Self {
            shared: Arc::new(Shared {
                core,
                gate,
                index,
                enable_tools: std::sync::OnceLock::new(),
                inner: Mutex::new(Inner {
                    table,
                    state: State::default(),
                }),
            }),
        }
    }

    /// Adds a bundle after startup, appended after the bundles already in the table (an MCP server registers its
    /// tools this way when it connects). Its tools are dormant until a prompt names the bundle id or `enable_tools`
    /// loads it, then they are declared as usual. A bundle whose id is taken is ignored, as is a tool whose name is
    /// taken (first wins).
    ///
    /// ```no_run
    /// use std::sync::Arc;
    /// use spidair_lazy::{Bundle, Registry};
    /// # fn tools() -> Vec<Arc<dyn spidair_types::Tool>> { Vec::new() }
    ///
    /// let registry = Registry::new(Vec::new(), Vec::new(), None);
    /// // One MCP server = one bundle: its id is the server name, and no trigger phrases are needed.
    /// registry.add_bundle(Bundle::new("github", &[], tools()));
    /// ```
    pub fn add_bundle(&self, bundle: Bundle) {
        self.shared.lock().table.add(bundle);
    }

    /// Gives bundle `id` the tools `tools` in place of the ones it has, as if the registry had been built with them: for the
    /// tools of servers that answered after the start. `false`, and nothing changes, when there is no such bundle or
    /// `enable_tools` has been declared to a model already: its menu is part of the cached prompt and must not change.
    pub fn set_tools(&self, id: &str, tools: Vec<Arc<dyn Tool>>) -> bool {
        let mut inner = self.shared.lock();
        // The menu reads the table under this lock, so it has either all of these tools or was made before them.
        let Some(index) = inner.table.bundles.iter().position(|bundle| bundle.id == id) else {
            return false;
        };
        if self.shared.enable_tools.get().is_some() {
            return false;
        }
        inner.table.set_tools(index, tools);
        true
    }

    /// The names of [`Registry::declared_tools`], in its order. The menu of `enable_tools` is not made for them, so the bundles
    /// can still change afterwards (see [`Registry::set_tools`]).
    pub fn declared_names(&self, native: bool) -> Vec<String> {
        let mut inner = self.shared.lock();
        inner.state.native = native;
        if native {
            inner.sync();
        }
        let own = [TOOL_SEARCH, ENABLE_TOOL]
            .into_iter()
            .chain((!native).then_some(USE_TOOL));
        let core = self.shared.core.iter().map(|tool| tool.definition().name);
        core.chain(own.map(str::to_owned))
            .chain(inner.state.declared.iter().cloned())
            .collect()
    }

    /// Declares bundle `bundle_id` while `on` holds: its tools count as loaded at each request on which `on` is true, and
    /// a dormant tool can be called through `use_tool` while it does. A native model gets them as declared tools from the
    /// next request on, like a load; once declared a tool stays declared for the session (declarations are append-only).
    /// An id the table does not hold is ignored.
    pub fn declare_while(&self, bundle_id: &str, on: Arc<dyn Fn() -> bool + Send + Sync>) {
        let mut guard = self.shared.lock();
        if let Some(index) = guard.table.bundles.iter().position(|bundle| bundle.id == bundle_id) {
            guard.table.eager.push((index, on));
        }
    }

    /// The tools to declare on the next request.
    ///
    /// Core tools first, then `tool_search` and `enable_tools`, then `use_tool` (dispatcher mode only), then the
    /// dormant tools declared so far, in declaration order. With `native` (a model with native mid-conversation tool
    /// changes) every loaded tool is declared at once and `use_tool` is left out. Without it, a tool loaded during
    /// the session is declared only after [`Registry::on_compaction`].
    pub fn declared_tools(&self, native: bool) -> Vec<Arc<dyn Tool>> {
        let shared = &self.shared;
        let mut inner = shared.lock();
        inner.state.native = native;
        if native {
            inner.sync();
        }
        let mut tools = shared.core.clone();
        tools.push(Arc::new(ToolSearch(shared.clone())));
        tools.push(Arc::new(EnableTools(shared.clone())));
        if !native {
            tools.push(Arc::new(UseTool(shared.clone())));
        }
        tools.extend(
            inner
                .state
                .declared
                .iter()
                .filter_map(|name| inner.table.dormant.get(name))
                .map(|dormant| dormant.tool.clone()),
        );
        tools
    }

    /// Sets whether the model takes native mid-conversation tool changes, before a prompt is matched: the announcement
    /// of [`Registry::on_prompt`] depends on it (`use_tool` in dispatcher mode, the tools by name otherwise).
    pub fn set_native(&self, native: bool) {
        self.shared.lock().state.native = native;
    }

    /// Declares every loaded tool from the next request on. Call it at a compaction: the summary drops the earlier
    /// announcements, so the declared tools are the loaded ones again.
    ///
    /// The bundles of [`triggers::COMPACTION_BUNDLES`] (`recall`) load here too: the summary tells the model to call
    /// `recall`, and a model that does not load a dormant bundle by itself (haiku, in the compaction benchmark) then
    /// answered from the summary alone. The compaction rewrites the prompt prefix anyway, so declaring one more tool
    /// here costs no extra cache write.
    pub fn on_compaction(&self) {
        let mut guard = self.shared.lock();
        let Inner { table, state } = &mut *guard;
        for (index, entry) in table.bundles.iter().enumerate() {
            if triggers::COMPACTION_BUNDLES.contains(&entry.id.as_str()) {
                state.loaded_bundles.insert(index);
            }
        }
        guard.sync();
    }

    /// Loads every bundle whose trigger phrase (or id) occurs in the user's prompt `text`, as a whole.
    ///
    /// Text after `<workspace>` is not the user's and names nothing. Returns an announcement of the newly loaded
    /// bundles and their tools (the ids, then each tool's name, description and schema) for the turn, or `None` when
    /// no bundle was newly loaded. The announcement names the bundles, as Node's does, so the model can say which
    /// tools a prompt brought in.
    pub fn on_prompt(&self, text: &str) -> Option<String> {
        let prompt = text.split("<workspace>").next().unwrap_or_default().to_lowercase();
        let mut guard = self.shared.lock();
        let mut ids: Vec<String> = Vec::new();
        let mut defs = Vec::new();
        let mut skipped = Vec::new();
        for index in 0..guard.table.bundles.len() {
            if guard.state.loaded_bundles.contains(&index) || guard.table.eager_on(index) {
                continue;
            }
            let entry = &guard.table.bundles[index];
            if !entry.phrases.iter().any(|phrase| triggers::phrase_in(&prompt, phrase)) {
                continue;
            }
            let id = entry.id.clone();
            guard.state.loaded_bundles.insert(index);
            // The tools that cannot run here are left out and named instead: the announcement is what the model reads.
            let (ready, cannot) = guard.load_defs(index);
            ids.push(id);
            defs.extend(ready);
            skipped.extend(cannot);
        }
        let native = guard.state.native;
        drop(guard);
        if defs.is_empty() && skipped.is_empty() {
            return None;
        }
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut notice = if defs.is_empty() {
            // Only bundles whose tools cannot run here were named: say so rather than announce nothing.
            format!(
                "[spidair] Bundles loaded: {}. No tool of them can run on this machine.",
                ids.join(", ")
            )
        } else {
            announcement(&ids, &defs, &[], !native)
        };
        if !skipped.is_empty() {
            let _ = write!(
                notice,
                "\n\nNot loaded, they cannot run on this machine: {}.",
                skipped
                    .iter()
                    .map(|(name, reason)| format!("{name}: {reason}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
        Some(notice)
    }

    /// Forgets every load and declaration, as a registry of a new process has none: the conversation was replaced by
    /// another one, whose own loads are then replayed. The bundles stay registered.
    pub fn forget_loads(&self) {
        let state = &mut self.shared.lock().state;
        state.loaded_bundles.clear();
        state.searched.clear();
        state.declared.clear();
    }

    /// Restores the loaded set of a resumed session from names: bundle ids load their bundle, and dormant tool names
    /// load that tool. Unknown names are ignored. Declaration follows the usual rule (next compaction, or at once for
    /// a native model).
    pub fn restore(&self, names: &[&str]) {
        let mut guard = self.shared.lock();
        let Inner { table, state } = &mut *guard;
        for name in names {
            if let Some(index) = table.bundles.iter().position(|bundle| bundle.id == *name) {
                state.loaded_bundles.insert(index);
            } else if table.dormant.contains_key(*name) {
                state.searched.insert((*name).to_owned());
            }
        }
    }

    /// Restores the load of bundle `id` that brought in `tools`. The bundle can hold more by now (an MCP server that was signed
    /// in to later, a tool that can run here since): then only those tools are loaded, or the others would be declared at a turn
    /// of the conversation that never had them.
    pub fn restore_bundle(&self, id: &str, tools: &[&str]) {
        let all_then = {
            let mut guard = self.shared.lock();
            let index = guard.table.bundles.iter().position(|bundle| bundle.id == id);
            index.is_some_and(|index| {
                guard
                    .load_defs(index)
                    .0
                    .iter()
                    .all(|def| tools.contains(&def.name.as_str()))
            })
        };
        if all_then {
            self.restore(&[id]);
        } else {
            self.restore(tools);
        }
    }

    /// Restores the load of every dormant tool whose name starts with `prefix`.
    pub fn restore_prefixed(&self, prefix: &str) {
        let mut guard = self.shared.lock();
        let Inner { table, state } = &mut *guard;
        let named = table.dormant.keys().filter(|name| name.starts_with(prefix));
        state.searched.extend(named.cloned());
    }

    /// The ids of the loaded bundles, in table order.
    pub fn loaded_bundles(&self) -> Vec<String> {
        let guard = self.shared.lock();
        guard
            .table
            .bundles
            .iter()
            .enumerate()
            .filter(|(index, _)| guard.state.loaded_bundles.contains(index))
            .map(|(_, entry)| entry.id.clone())
            .collect()
    }

    /// The names of the loaded dormant tools, in bundle-table order.
    pub fn loaded_tools(&self) -> Vec<String> {
        self.shared.loaded_names()
    }
}
