//! Module `logic` of `loop-guard`: port of `extensions/loop-guard/logic.ts`.
//!
//! Decisions only, no host calls: what counts as a repeat, when to steer, when to refuse a call, and what to say.
//! `lib.rs` feeds it the tool calls, tool results, turn ends and streamed text, and delivers what it returns.
//!
//! Repeats: a call's key is its tool name and the canonical JSON of its args. A streak grows while the same key is issued
//! again in a later turn with the same result (volatile parts normalized first). The ladder: observe, steer, block, stop.
//! Other loops: a cycle of 2..5 calls repeated 3+ times, the same failing call, and the same assistant text turn after
//! turn. Broken args use the broken rungs. Waiting (sleep, polls with an unchanged result) is steered, never blocked.
//! Text loops are watched in `shared_repetition`.

use std::collections::{HashMap, HashSet};

use regex::Regex;
use serde_json::{Map, Value};

use crate::js::{collapse_spaces, json_text, replace_durations, short, string_of, string_or_empty, trim};
use crate::shared_repetition::{RepeatFinding, TextLoopWatch};

/// The loop-guard settings. Counts are whole numbers of at least 1; the defaults are `Default`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopGuardConfig {
    /// Whether the guard is on. When off, the extension registers nothing.
    pub enabled: bool,
    /// Repeats at which a streak is first recorded (log only).
    pub observe_at: u64,
    /// Repeats at which a steer is queued.
    pub steer_at: u64,
    /// Repeats at which the call is refused.
    pub block_at: u64,
    /// Refused repeats at which the agent is told to stop and report.
    pub stop_at: u64,
    /// Repeats of a call with broken args at which a steer is queued.
    pub broken_steer_at: u64,
    /// Repeats of a call with broken args at which the call is refused.
    pub broken_block_at: u64,
    /// Identical poll results at which a steer is queued.
    pub poll_steer_at: u64,
    /// Whether the text-loop watch is on.
    pub text_loop: bool,
    /// Occurrences of one 50-character chunk of prose that make a text loop.
    pub text_chunk_at: u64,
    /// Repeats of one sentence within the last 40 sentences that make a text loop.
    pub text_sentence_at: u64,
    /// Text-loop detections in one turn at which the message is aborted.
    pub text_abort_at: u64,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            observe_at: 2,
            steer_at: 3,
            block_at: 5,
            stop_at: 8,
            broken_steer_at: 2,
            broken_block_at: 3,
            poll_steer_at: 30,
            text_loop: true,
            text_chunk_at: 10,
            text_sentence_at: 4,
            text_abort_at: 2,
        }
    }
}

/// `normalizeConfig`: every count must be a whole number of at least 1, else its default. Unknown keys are ignored.
pub fn normalize_config(raw: &Map<String, Value>) -> LoopGuardConfig {
    let d = LoopGuardConfig::default();
    let count = |key: &str, default: u64| match raw.get(key).and_then(Value::as_f64) {
        Some(v) if v.is_finite() && v.fract() == 0.0 && v >= 1.0 => f64_to_count(v),
        _ => default,
    };
    let flag = |key: &str, default: bool| raw.get(key).and_then(Value::as_bool).unwrap_or(default);
    LoopGuardConfig {
        enabled: flag("enabled", d.enabled),
        observe_at: count("observeAt", d.observe_at),
        steer_at: count("steerAt", d.steer_at),
        block_at: count("blockAt", d.block_at),
        stop_at: count("stopAt", d.stop_at),
        broken_steer_at: count("brokenSteerAt", d.broken_steer_at),
        broken_block_at: count("brokenBlockAt", d.broken_block_at),
        poll_steer_at: count("pollSteerAt", d.poll_steer_at),
        text_loop: flag("textLoop", d.text_loop),
        text_chunk_at: count("textChunkAt", d.text_chunk_at),
        text_sentence_at: count("textSentenceAt", d.text_sentence_at),
        text_abort_at: count("textAbortAt", d.text_abort_at),
    }
}

/// A whole, positive number of the config (checked by the caller). Values beyond u64 saturate, which no count reaches.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the caller passes a whole number of at least 1; the cast saturates at u64::MAX, which no count reaches"
)]
fn f64_to_count(v: f64) -> u64 {
    v as u64
}

/// A tool call as the host reports it (`tool_call`). A missing `input` is `Value::Null`, which the source treats alike.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    /// The call's id: the key of its pending entry.
    pub tool_call_id: String,
    /// The tool's name.
    pub tool_name: String,
    /// The call's args.
    pub input: Value,
}

/// A tool result as the host reports it (`tool_result`). `content` is `None` when the field is missing.
#[derive(Debug, Clone, Copy)]
pub struct ToolOutcome<'a> {
    /// The id of the call this result belongs to.
    pub tool_call_id: &'a str,
    /// Whether the call failed (the JavaScript truthiness of `isError`).
    pub is_error: bool,
    /// The result content, or `None` when the host sent no `content`.
    pub content: Option<&'a Value>,
}

/// What the guard asks for on one event: messages to deliver before the next model call, and a reason to refuse the call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Steer messages, in the order they were earned.
    pub steers: Vec<String>,
    /// The reason the call is refused, if it is.
    pub block: Option<String>,
}

/// What the guard does with streamed text: a steer to queue for the turn's end, and whether to abort the message now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextVerdict {
    /// Steer messages, in the order they were earned.
    pub steers: Vec<String>,
    /// Whether the message is aborted now.
    pub abort: bool,
}

/// The state of one turn: its distinct calls, whether it issued only polls, and its text-loop counts.
#[derive(Debug, Clone)]
struct Turn {
    keys: HashSet<String>,
    issued: u64,
    only_polls: bool,
    text_hits: u64,
    text_steered: bool,
    text_aborted: bool,
}

impl Turn {
    fn new() -> Self {
        Self {
            keys: HashSet::new(),
            issued: 0,
            only_polls: true,
            text_hits: 0,
            text_steered: false,
            text_aborted: false,
        }
    }
}

/// The streak of one tool: its last key, its count, its last result, and the edit count at that time.
#[derive(Debug, Clone)]
struct Streak {
    key: String,
    count: u64,
    result: Option<String>,
    edits: u64,
}

/// The cycle last seen: its calls, its identity, its repeats, and whether it was steered.
#[derive(Debug, Clone)]
struct Cycle {
    keys: Vec<String>,
    id: String,
    reps: u64,
    steered: bool,
}

/// A call issued in this turn, waiting for its result.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the fields are the flags of the source's pending record, one per question asked at the result"
)]
struct Pending {
    key: String,
    tool: String,
    poll: bool,
    broken: bool,
    counted: bool,
    count: u64,
    edited: bool,
    blocked: bool,
}

/// A poll whose results are identical so far.
#[derive(Debug, Clone)]
struct Polled {
    result: String,
    count: u64,
    since: f64,
    steered: bool,
}

/// The result of one failing call, and how many times in a row it failed the same way.
#[derive(Debug, Clone)]
struct Tally {
    result: String,
    count: u64,
}

/// The assistant text of the last turns, and how many turns in a row said the same thing.
#[derive(Debug, Clone, Default)]
struct Monologue {
    text: String,
    count: u64,
}

/// The state of the guard. Replaced by `LoopState::new()` on a new session or a user message.
#[derive(Debug)]
pub struct LoopState {
    turn: Turn,
    edits: u64,
    streaks: HashMap<String, Streak>,
    history: Vec<String>,
    cycle: Option<Cycle>,
    errors: HashMap<String, Tally>,
    polls: HashMap<String, Polled>,
    monologue: Monologue,
    text: TextLoopWatch,
    calls: HashMap<String, Pending>,
    /// What the guard did, newest last. For diagnosis and tests.
    log: Vec<String>,
}

impl Default for LoopState {
    fn default() -> Self {
        Self::new()
    }
}

impl LoopState {
    /// The empty state (`newLoopState()`).
    pub fn new() -> Self {
        Self {
            turn: Turn::new(),
            edits: 0,
            streaks: HashMap::new(),
            history: Vec::new(),
            cycle: None,
            errors: HashMap::new(),
            polls: HashMap::new(),
            monologue: Monologue::default(),
            text: TextLoopWatch::default(),
            calls: HashMap::new(),
            log: Vec::new(),
        }
    }

    /// What the guard did, newest last (up to 100 entries).
    pub fn log(&self) -> &[String] {
        &self.log
    }
}

const MIN_CYCLE_LEN: usize = 2;
const MAX_CYCLE_LEN: usize = 5;
const MIN_CYCLE_REPS: usize = 3;
const HISTORY_MAX: usize = 40;
const LOG_MAX: usize = 100;
const LABEL_MAX: usize = 160;
const EDIT_TOOLS: [&str; 2] = ["edit", "write"];
const POLL_MARKERS: [&str; 4] = ["pq result", "pq status", "until ", "subagent status"];

/// Quantities of the rules, from the config: the observe, steer, block and stop counts of one kind of call.
struct Rungs {
    observe: Option<u64>,
    steer: u64,
    block: u64,
    stop: Option<u64>,
}

/// Broken args skip observe and stop: they are either fixed quickly or refused.
fn rungs_for(broken: bool, cfg: &LoopGuardConfig) -> Rungs {
    if broken {
        Rungs {
            observe: None,
            steer: cfg.broken_steer_at,
            block: cfg.broken_block_at,
            stop: None,
        }
    } else {
        Rungs {
            observe: Some(cfg.observe_at),
            steer: cfg.steer_at,
            block: cfg.block_at,
            stop: Some(cfg.stop_at),
        }
    }
}

/// `startTurn`: a new turn starts with no calls, and no pending results.
pub fn start_turn(st: &mut LoopState) {
    st.turn = Turn::new();
    st.calls.clear();
}

/// `startMessage`: an assistant message starts streaming, and its text is watched from the first character.
pub fn start_message(st: &mut LoopState) {
    st.text = TextLoopWatch::default();
}

/// `onTextDelta`: a chunk of assistant text streamed. A text loop is steered once per turn. The next detection in the
/// same turn aborts the message.
pub fn on_text_delta(st: &mut LoopState, cfg: &LoopGuardConfig, delta: &str) -> TextVerdict {
    let mut verdict = TextVerdict::default();
    if !cfg.text_loop {
        return verdict;
    }
    let Some(found) = st.text.push(delta, cfg.text_chunk_at, cfg.text_sentence_at) else {
        return verdict;
    };
    st.turn.text_hits += 1;
    record(
        st,
        format!("text loop {} x{}: {}", found.kind, found.count, short(&found.text, 80)),
    );
    if !st.turn.text_steered {
        st.turn.text_steered = true;
        verdict.steers.push(text_loop_steer_text(&found));
    }
    if st.turn.text_hits >= cfg.text_abort_at && !st.turn.text_aborted {
        st.turn.text_aborted = true;
        verdict.abort = true;
        let hits = st.turn.text_hits;
        record(st, format!("abort: text loop, detection {hits} in this turn"));
    }
    verdict
}

/// `onToolCall`: a tool call is about to run. Decides a refusal, and counts the call toward its streak and the cycle
/// history.
pub fn on_tool_call(st: &mut LoopState, cfg: &LoopGuardConfig, call: &ToolCall) -> Verdict {
    let key = key_of(&call.tool_name, &call.input);
    let label = short(&key, LABEL_MAX);
    let poll = is_poll(&call.tool_name, &call.input);
    let broken = has_broken_args(&call.input);
    let counted = st.turn.keys.insert(key.clone());
    st.turn.issued += 1;
    if !poll {
        st.turn.only_polls = false;
    }

    // Provisional: the streak if this call's result matches the last one. The result decides at on_tool_result.
    let prior = st.streaks.get(&call.tool_name).filter(|s| s.key == key);
    let prior_count = prior.map(|s| s.count);
    let prior_edits = prior.map(|s| s.edits);
    let count = if poll {
        0
    } else if counted {
        prior_count.map_or(1, |c| c + 1)
    } else {
        prior_count.unwrap_or(0)
    };
    let edited = prior_edits.is_some_and(|edits| st.edits > edits);
    if EDIT_TOOLS.contains(&call.tool_name.as_str()) {
        st.edits += 1;
    }

    let mut verdict = Verdict::default();
    if !poll && counted {
        verdict.steers.extend(record_history(st, cfg, &key));
    }
    let rungs = rungs_for(broken, cfg);
    let stopped = !poll && rungs.stop.is_some_and(|stop| count >= stop);
    if stopped && counted && Some(count) == rungs.stop {
        verdict.steers.push(stop_text(&label, count));
    }
    if !poll && counted && Some(count) == rungs.observe {
        record(st, format!("observe {label} x{count}"));
    }
    let block = refusal(
        st,
        cfg,
        &RefusalCheck {
            key: &key,
            label: &label,
            poll,
            broken,
            count,
            edited,
            rungs: &rungs,
        },
    );

    if let Some(reason) = &block {
        record(st, format!("block {label}: {reason}"));
        // A refused repeat still counts: the model is re-issuing the call after the last result it saw.
        if !poll && counted {
            let result = st
                .streaks
                .get(&call.tool_name)
                .filter(|s| s.key == key)
                .and_then(|s| s.result.clone());
            st.streaks.insert(
                call.tool_name.clone(),
                Streak {
                    key: key.clone(),
                    count,
                    result,
                    edits: st.edits,
                },
            );
        }
    }
    let pending = Pending {
        key,
        tool: call.tool_name.clone(),
        poll,
        broken,
        counted,
        count,
        edited,
        blocked: block.is_some(),
    };
    st.calls.insert(call.tool_call_id.clone(), pending);
    verdict.block = block;
    verdict
}

/// What the refusal check needs about one call.
#[derive(Clone, Copy)]
struct RefusalCheck<'a> {
    key: &'a str,
    label: &'a str,
    poll: bool,
    broken: bool,
    count: u64,
    edited: bool,
    rungs: &'a Rungs,
}

/// The first reason to refuse the call, in the source's order: stop, error repeat, cycle, repeat, monologue.
fn refusal(st: &LoopState, cfg: &LoopGuardConfig, check: &RefusalCheck<'_>) -> Option<String> {
    let RefusalCheck {
        key,
        label,
        poll,
        broken,
        count,
        edited,
        rungs,
    } = *check;
    let stopped = !poll && rungs.stop.is_some_and(|stop| count >= stop);
    [
        stopped.then(|| stop_text(label, count)),
        error_block(st, cfg, key, label),
        cycle_block(st, cfg, key, poll),
        (!poll && count >= rungs.block).then(|| repeat_block_text(label, count, edited, broken)),
        (!poll && st.monologue.count >= cfg.block_at).then(|| monologue_block_text(st.monologue.count)),
    ]
    .into_iter()
    .flatten()
    .next()
}

/// `onToolResult`: a tool call finished. Commits its streak step, error and poll state, and the steers they earn.
pub fn on_tool_result(st: &mut LoopState, cfg: &LoopGuardConfig, outcome: &ToolOutcome<'_>, now: f64) -> Verdict {
    let mut verdict = Verdict::default();
    let Some(p) = st.calls.remove(outcome.tool_call_id) else {
        return verdict;
    };
    if p.blocked || !p.counted {
        return verdict;
    }
    let result = result_text(outcome.content);
    let label = short(&p.key, LABEL_MAX);

    if !p.poll {
        let same = st
            .streaks
            .get(&p.tool)
            .is_some_and(|s| s.key == p.key && s.result.as_deref() == Some(result.as_str()));
        let count = if same { p.count } else { 1 };
        st.streaks.insert(
            p.tool.clone(),
            Streak {
                key: p.key.clone(),
                count,
                result: Some(result.clone()),
                edits: st.edits,
            },
        );
        let rungs = rungs_for(p.broken, cfg);
        if Some(count) == rungs.observe {
            record(st, format!("observe {label} x{count}"));
        }
        if count == rungs.steer {
            verdict
                .steers
                .push(repeat_steer_text(&label, count, p.edited, p.broken));
        }
    }

    if outcome.is_error {
        let count = match st.errors.get(&p.key) {
            Some(prev) if prev.result == result => prev.count + 1,
            _ => 1,
        };
        st.errors.insert(p.key.clone(), Tally { result, count });
        if count == cfg.steer_at {
            verdict
                .steers
                .push(error_steer_text(&label, count, &error_summary(outcome.content)));
        }
        return verdict;
    }
    st.errors.remove(&p.key);
    if !p.poll {
        return verdict;
    }

    let mut entry = match st.polls.remove(&p.key) {
        Some(prev) if prev.result == result => Polled {
            count: prev.count + 1,
            ..prev
        },
        _ => Polled {
            result,
            count: 1,
            since: now,
            steered: false,
        },
    };
    if entry.count >= cfg.poll_steer_at && !entry.steered {
        entry.steered = true;
        let polls = entry.count;
        record(st, format!("poll {label} x{polls}"));
        verdict
            .steers
            .push(poll_steer_text(&label, polls, minutes_since(entry.since, now)));
    }
    st.polls.insert(p.key, entry);
    verdict
}

/// `onTurnEnd`: the assistant turn ended. Scores the monologue and returns its steer. A waiting turn (polls only) is not
/// scored.
pub fn on_turn_end(st: &mut LoopState, cfg: &LoopGuardConfig, text: &str) -> Verdict {
    st.calls.clear();
    let mut verdict = Verdict::default();
    if st.turn.issued > 0 && st.turn.only_polls {
        return verdict;
    }
    let said = collapse_spaces(text);
    if said.is_empty() {
        st.monologue = Monologue::default();
        return verdict;
    }
    let count = if said == st.monologue.text {
        st.monologue.count + 1
    } else {
        1
    };
    st.monologue = Monologue {
        text: said.clone(),
        count,
    };
    if count == cfg.steer_at {
        verdict.steers.push(monologue_steer_text(count, &said));
    }
    verdict
}

/// `assistantText`: the text of an assistant message (tool-only turns have none).
pub fn assistant_text(message: &Value) -> String {
    if message["role"] != "assistant" {
        return String::new();
    }
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .map(|b| string_or_empty(b.get("text")))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A repeat found in the cycle history: the cycle's calls and how many times they repeat.
#[derive(Debug)]
struct FoundCycle {
    keys: Vec<String>,
    reps: u64,
}

/// Records one call in the history and returns the cycle steer when this cycle is first seen at the steer count.
fn record_history(st: &mut LoopState, cfg: &LoopGuardConfig, key: &str) -> Option<String> {
    st.history.push(key.to_string());
    if st.history.len() > HISTORY_MAX {
        let excess = st.history.len() - HISTORY_MAX;
        st.history.drain(..excess);
    }
    let Some(found) = detect_cycle(&st.history) else {
        st.cycle = None;
        return None;
    };
    let id = cycle_id(&found.keys);
    if st.cycle.as_ref().is_none_or(|c| c.id != id) {
        st.cycle = Some(Cycle {
            keys: found.keys.clone(),
            id,
            reps: found.reps,
            steered: false,
        });
    }
    let cycle = st.cycle.as_mut()?;
    cycle.reps = found.reps;
    if cycle.steered || found.reps < cfg.steer_at {
        return None;
    }
    cycle.steered = true;
    record(st, format!("cycle x{}: {}", found.reps, found.keys.join(" -> ")));
    Some(cycle_steer_text(&found.keys, found.reps))
}

/// The cycle that ends the history and repeats 3+ times, with the most repetitions (the shortest on a tie).
fn detect_cycle(history: &[String]) -> Option<FoundCycle> {
    let mut best: Option<FoundCycle> = None;
    for len in MIN_CYCLE_LEN..=MAX_CYCLE_LEN {
        if history.len() < len {
            break;
        }
        let tail = history.len() - len;
        let mut reps = 1;
        while reps * len <= tail && same_run(history, tail - reps * len, tail, len) {
            reps += 1;
        }
        let keys = history[tail..].to_vec();
        let distinct = keys.iter().collect::<HashSet<_>>().len();
        let reps = u64::try_from(reps).unwrap_or(u64::MAX);
        if reps >= MIN_CYCLE_REPS as u64 && distinct > 1 && best.as_ref().is_none_or(|b| reps > b.reps) {
            best = Some(FoundCycle { keys, reps });
        }
    }
    best
}

fn same_run(history: &[String], a: usize, b: usize, len: usize) -> bool {
    (0..len).all(|i| history[a + i] == history[b + i])
}

/// The cycle's identity, the same wherever the repeats start: its smallest rotation.
fn cycle_id(keys: &[String]) -> String {
    let mut best = String::new();
    for i in 0..keys.len() {
        let rotation = keys[i..]
            .iter()
            .chain(&keys[..i])
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        if i == 0 || rotation < best {
            best = rotation;
        }
    }
    best
}

/// A cycle that repeats `blockAt` times refuses the calls that are part of it (not polls).
fn cycle_block(st: &LoopState, cfg: &LoopGuardConfig, key: &str, poll: bool) -> Option<String> {
    let cycle = st.cycle.as_ref()?;
    if poll || cycle.reps < cfg.block_at || !cycle.keys.iter().any(|k| k == key) {
        return None;
    }
    Some(cycle_block_text(cycle.keys.len(), cycle.reps))
}

/// A call that failed the same way `blockAt` times in a row is refused.
fn error_block(st: &LoopState, cfg: &LoopGuardConfig, key: &str, label: &str) -> Option<String> {
    let tally = st.errors.get(key)?;
    (tally.count >= cfg.block_at).then(|| error_block_text(label, tally.count))
}

/// `isPoll`: a bash wait or poll (sleep, or a command that reads a job's state). Other tools never poll.
pub fn is_poll(tool: &str, input: &Value) -> bool {
    if tool != "bash" {
        return false;
    }
    let Some(command) = input.get("command").and_then(Value::as_str) else {
        return false;
    };
    let c = trim(command);
    starts_with_sleep(c) || POLL_MARKERS.iter().any(|m| c.contains(m))
}

/// `/^sleep\b/`: "sleep" at the start, not followed by a word character.
fn starts_with_sleep(c: &str) -> bool {
    c.strip_prefix("sleep").is_some_and(|rest| {
        !rest
            .chars()
            .next()
            .is_some_and(|n| n.is_ascii_alphanumeric() || n == '_')
    })
}

/// `hasBrokenArgs`: args that cannot be a real call: not an object, no args, or a missing or empty value.
pub fn has_broken_args(input: &Value) -> bool {
    match input {
        Value::Object(map) => map.is_empty() || map.values().any(|v| v.is_null() || v.as_str() == Some("")),
        _ => true,
    }
}

/// `keyOf`: the tool name and the canonical JSON of its args.
pub fn key_of(tool: &str, input: &Value) -> String {
    format!("{tool} {}", json_text(input))
}

/// `resultHash`'s input: the result text with the volatile parts normalized. Two runs with the same outcome give the same
/// text. The source hashes it with SHA-1; equality is all that is used, so the text itself is kept.
fn result_text(content: Option<&Value>) -> String {
    normalize_volatile(&text_of(content))
}

/// `errorSummary`: the first non-blank line of the error text, trimmed and shortened for the message to the agent.
pub fn error_summary(content: Option<&Value>) -> String {
    let text = text_of(content);
    let first = text.split('\n').find(|line| !trim(line).is_empty()).unwrap_or("");
    short(trim(first), 160)
}

/// `textOf`: the text of a result. An array of blocks gives its text parts and `<type>` for the others.
fn text_of(content: Option<&Value>) -> String {
    match content {
        None => String::new(),
        Some(Value::Array(blocks)) => blocks.iter().map(block_text).collect::<Vec<_>>().join("\n"),
        Some(other) => json_text(other),
    }
}

fn block_text(block: &Value) -> String {
    match block.get("type") {
        Some(Value::String(kind)) if kind == "text" => string_or_empty(block.get("text")),
        other => format!("<{}>", string_of(other)),
    }
}

/// `normalizeVolatile`: replaces times, durations, pids and temp paths, which change on every run without changing the
/// outcome.
pub fn normalize_volatile(text: &str) -> String {
    static PATTERNS: std::sync::LazyLock<[Regex; 4]> = std::sync::LazyLock::new(|| {
        [
            r"[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?Z?",
            r"(?-u:\b)[0-9]{1,2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?(?-u:\b)",
            r"(?i)(?-u:\b)pid[\s=:]*[0-9]+",
            r#"/tmp/[^\s'"`)]*"#,
        ]
        .map(|p| Regex::new(p).unwrap_or_else(|e| panic!("static pattern {p}: {e}")))
    });
    let [date_time, clock, pid, tmp] = &*PATTERNS;
    let text = date_time.replace_all(text, "<time>");
    let text = clock.replace_all(&text, "<time>");
    let text = replace_durations(&text);
    let text = pid.replace_all(&text, "pid <n>");
    tmp.replace_all(&text, "/tmp/<path>").into_owned()
}

/// `minutesSince`: whole minutes since `since`, rounded like `Math.round`, and at least 1.
fn minutes_since(since: f64, now: f64) -> u64 {
    let minutes = ((now - since) / 60_000.0 + 0.5).floor().max(1.0);
    f64_to_count(minutes)
}

/// Adds one line to the log, keeping the newest `LOG_MAX` lines.
fn record(st: &mut LoopState, text: String) {
    st.log.push(text);
    if st.log.len() > LOG_MAX {
        let excess = st.log.len() - LOG_MAX;
        st.log.drain(..excess);
    }
}

fn repeat_body(label: &str, n: u64, edited: bool, broken: bool) -> String {
    if broken {
        return format!(
            "`{label}` was issued {n} times in a row with empty or broken arguments. Fix the arguments before calling it again."
        );
    }
    if edited {
        return format!(
            "Your changes did not change the result of `{label}` ({n} times). The fix is not reaching the cause: re-read the error, check that you edit the right file, or ask for help."
        );
    }
    format!(
        "`{label}` has returned the same result {n} times in a row. The result will not change; try a different approach or report the blocker."
    )
}

fn repeat_steer_text(label: &str, n: u64, edited: bool, broken: bool) -> String {
    format!("Loop guard: {}", repeat_body(label, n, edited, broken))
}

fn repeat_block_text(label: &str, n: u64, edited: bool, broken: bool) -> String {
    format!("Loop guard: blocked. {}", repeat_body(label, n, edited, broken))
}

fn stop_text(label: &str, n: u64) -> String {
    format!(
        "Loop guard: stop. `{label}` has been refused as a repeat {n} times. Do not call it again. Stop now and end your reply with a report of the blocker."
    )
}

fn error_steer_text(label: &str, n: u64, summary: &str) -> String {
    format!(
        "Loop guard: `{label}` failed the same way {n} times ({summary}). Change the arguments or the approach, or report the blocker."
    )
}

fn error_block_text(label: &str, n: u64) -> String {
    format!(
        "Loop guard: blocked. `{label}` has failed the same way {n} times. Change the arguments or the approach, or report the blocker."
    )
}

fn cycle_steer_text(keys: &[String], reps: u64) -> String {
    let chain = keys.iter().map(|k| short(k, 60)).collect::<Vec<_>>().join(" -> ");
    format!(
        "Loop guard: your last calls repeat a cycle of {} calls {reps} times with no change between the repeats: {chain}. Try a different approach or report the blocker.",
        keys.len()
    )
}

fn cycle_block_text(len: usize, reps: u64) -> String {
    format!(
        "Loop guard: blocked. This call is part of a cycle of {len} calls that has repeated {reps} times. Try a different approach or report the blocker."
    )
}

fn monologue_steer_text(n: u64, said: &str) -> String {
    format!(
        "Loop guard: your last {n} replies say the same thing: \"{}\". Say what is different now and act on it, or report the blocker.",
        short(said, 120)
    )
}

fn monologue_block_text(n: u64) -> String {
    format!(
        "Loop guard: blocked. Your last {n} replies said the same thing and no progress followed. Say what is different now and act on it, or report the blocker."
    )
}

fn text_loop_steer_text(found: &RepeatFinding) -> String {
    format!(
        "Loop guard: your reply repeats itself: \"{}\"; stop, state what you know, and take one concrete next step or report the blocker.",
        short(&found.text, 100)
    )
}

fn poll_steer_text(label: &str, n: u64, minutes: u64) -> String {
    format!(
        "Loop guard: you polled `{label}` {n} times and the output did not change for about {minutes} min. Check the job is alive (pq status, the log mtime, the process) instead of waiting."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> LoopGuardConfig {
        LoopGuardConfig::default()
    }

    fn call(tool: &str, input: Value) -> ToolCall {
        ToolCall {
            tool_call_id: format!("id-{tool}-{input}"),
            tool_name: tool.to_string(),
            input,
        }
    }

    /// Issues one call in a fresh turn and returns its verdict (the call is pending until `finish`).
    fn issue(st: &mut LoopState, cfg: &LoopGuardConfig, tool: &str, input: Value) -> (ToolCall, Verdict) {
        start_turn(st);
        let c = call(tool, input);
        let v = on_tool_call(st, cfg, &c);
        (c, v)
    }

    /// Delivers the result of a pending call.
    fn finish(st: &mut LoopState, cfg: &LoopGuardConfig, c: &ToolCall, content: &Value, is_error: bool) -> Verdict {
        let outcome = ToolOutcome {
            tool_call_id: &c.tool_call_id,
            is_error,
            content: Some(content),
        };
        on_tool_result(st, cfg, &outcome, 0.0)
    }

    fn text(s: &str) -> Value {
        json!([{"type": "text", "text": s}])
    }

    #[test]
    fn config_takes_whole_numbers_of_at_least_one_and_defaults_the_rest() {
        let empty = normalize_config(&Map::new());
        assert_eq!(empty, LoopGuardConfig::default());
        let raw = json!({
            "enabled": false, "observeAt": 4, "steerAt": 0, "blockAt": 1.5, "stopAt": "9",
            "brokenSteerAt": -2, "brokenBlockAt": 7.0, "pollSteerAt": 1e30, "textLoop": "yes",
            "textChunkAt": 3, "textSentenceAt": null, "textAbortAt": 1,
        });
        let cfg = normalize_config(raw.as_object().expect("object"));
        assert!(!cfg.enabled);
        assert_eq!(cfg.observe_at, 4);
        assert_eq!(cfg.steer_at, 3, "0 is not a count");
        assert_eq!(cfg.block_at, 5, "1.5 is not whole");
        assert_eq!(cfg.stop_at, 8, "a string is not a number");
        assert_eq!(cfg.broken_steer_at, 2, "negative is not a count");
        assert_eq!(cfg.broken_block_at, 7);
        assert_eq!(cfg.poll_steer_at, u64::MAX, "a huge count saturates");
        assert!(cfg.text_loop, "a non-boolean keeps the default");
        assert_eq!(cfg.text_chunk_at, 3);
        assert_eq!(cfg.text_sentence_at, 4);
        assert_eq!(cfg.text_abort_at, 1);
    }

    #[test]
    fn polls_are_bash_sleeps_or_job_status_reads() {
        assert!(is_poll("bash", &json!({"command": "  sleep 5"})));
        assert!(is_poll("bash", &json!({"command": "sleep"})));
        assert!(
            !is_poll("bash", &json!({"command": "sleeper --run"})),
            "sleep needs a word boundary"
        );
        assert!(is_poll("bash", &json!({"command": "pq status job1"})));
        assert!(is_poll("bash", &json!({"command": "echo done; subagent status 2"})));
        assert!(is_poll(
            "bash",
            &json!({"command": "until test -f x; do sleep 1; done"})
        ));
        assert!(!is_poll("read", &json!({"command": "sleep 5"})), "only bash polls");
        assert!(
            !is_poll("bash", &json!({"command": 3})),
            "a non-string command is not a poll"
        );
        assert!(!is_poll("bash", &json!({"cmd": "sleep 5"})));
        assert!(!is_poll("bash", &Value::Null));
    }

    #[test]
    fn broken_args_are_not_objects_or_have_an_empty_value() {
        assert!(has_broken_args(&Value::Null));
        assert!(has_broken_args(&json!("text")));
        assert!(has_broken_args(&json!([1])));
        assert!(has_broken_args(&json!({})));
        assert!(has_broken_args(&json!({"path": null})));
        assert!(has_broken_args(&json!({"path": ""})));
        assert!(!has_broken_args(&json!({"path": "a", "limit": 0})));
    }

    #[test]
    fn keys_are_the_tool_and_the_canonical_args() {
        assert_eq!(key_of("read", &json!({"b": 1, "a": "x"})), r#"read {"a":"x","b":1}"#);
        assert_eq!(key_of("ls", &Value::Null), "ls null");
    }

    #[test]
    fn volatile_parts_are_normalized_before_a_result_is_compared() {
        assert_eq!(
            normalize_volatile("at 12:30:05 and 2024-01-02T03:04:05.5Z"),
            "at <time> and <time>"
        );
        assert_eq!(
            normalize_volatile("built in 2.5s and 3 minutes"),
            "built in <duration> and <duration>"
        );
        assert_eq!(normalize_volatile("took 1h 30m 5s total"), "took <duration> total");
        assert_eq!(normalize_volatile("10ms and 5 mins"), "<duration> and <duration>");
        assert_eq!(normalize_volatile("5 minutesx stays"), "5 minutesx stays");
        assert_eq!(normalize_volatile("abc5s stays"), "abc5s stays");
        assert_eq!(normalize_volatile("pid=123 and PID 77"), "pid <n> and pid <n>");
        // The path runs to the next whitespace, quote, backtick or parenthesis: the comma is part of it, as in the source.
        assert_eq!(normalize_volatile("wrote /tmp/x/y.txt, ok"), "wrote /tmp/<path> ok");
        // A unit followed by a letter is not a duration; the next unit in order is tried.
        assert_eq!(normalize_volatile("5 secs"), "<duration>");
        assert_eq!(normalize_volatile("5 seconds."), "<duration>.");
        // A number with no unit is not a duration.
        assert_eq!(normalize_volatile("5 items"), "5 items");
        // The repeat stops at the first number that has no unit after it.
        assert_eq!(normalize_volatile("took 1h 30 cats"), "took <duration> 30 cats");
        assert_eq!(normalize_volatile("end 5"), "end 5");
    }

    #[test]
    fn result_text_joins_blocks_and_shows_non_text_blocks_by_type() {
        let content = json!([{"type": "text", "text": "hello"}, {"type": "image"}, "bare", null, {"type": "text"}]);
        assert_eq!(text_of(Some(&content)), "hello\n<image>\n<undefined>\n<undefined>\n");
        assert_eq!(text_of(None), "");
        assert_eq!(text_of(Some(&Value::Null)), "null");
        assert_eq!(text_of(Some(&json!({"k": [1]}))), r#"{"k":[1]}"#);
        assert_eq!(text_of(Some(&json!([{"type": 7}]))), "<7>");
        assert_eq!(text_of(Some(&json!([{"type": {"a": 1}}]))), "<[object Object]>");
    }

    #[test]
    fn error_summary_is_the_first_non_blank_line_shortened() {
        let lines = json!([{"type": "text", "text": "\n   \n  first real line  \nsecond"}]);
        assert_eq!(error_summary(Some(&lines)), "first real line");
        assert_eq!(error_summary(Some(&json!([{"type": "text", "text": "   "}]))), "");
        assert_eq!(error_summary(None), "");
        let long = "x".repeat(200);
        assert_eq!(error_summary(Some(&json!(long))).len(), 160);
    }

    #[test]
    fn assistant_text_reads_only_assistant_text_parts() {
        let msg = json!({"role": "assistant", "content": [
            {"type": "text", "text": "one"}, {"type": "thinking", "thinking": "hidden"}, {"type": "text"}, {"type": "text", "text": "two"}
        ]});
        assert_eq!(assistant_text(&msg), "one\n\ntwo");
        assert_eq!(
            assistant_text(&json!({"role": "assistant", "content": "plain"})),
            "plain"
        );
        assert_eq!(assistant_text(&json!({"role": "assistant"})), "");
        assert_eq!(assistant_text(&json!({"role": "assistant", "content": 4})), "");
        assert_eq!(assistant_text(&json!({"role": "user", "content": "no"})), "");
        assert_eq!(assistant_text(&Value::Null), "");
    }

    #[test]
    fn a_cycle_is_two_to_five_calls_repeated_three_times_with_more_than_one_call() {
        let h = |v: &[&str]| v.iter().copied().map(String::from).collect::<Vec<_>>();
        let found = detect_cycle(&h(&["a", "b", "a", "b", "a", "b"])).expect("cycle");
        assert_eq!((found.keys, found.reps), (h(&["a", "b"]), 3));
        assert!(
            detect_cycle(&h(&["a", "a", "a"])).is_none(),
            "one repeated call is a streak, not a cycle"
        );
        assert!(
            detect_cycle(&h(&["a", "b", "a", "b"])).is_none(),
            "two repeats are not enough"
        );
        assert!(detect_cycle(&h(&["a"])).is_none());
        assert_eq!(
            cycle_id(&h(&["b", "a"])),
            cycle_id(&h(&["a", "b"])),
            "the same cycle has one id"
        );
        assert_ne!(cycle_id(&h(&["a", "b"])), cycle_id(&h(&["a", "c"])));
    }

    #[test]
    fn the_repeat_ladder_steers_then_blocks_then_stops() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"path": "src/a.rs"});
        let result = json!([{"type": "text", "text": "same"}]);
        for n in 1..=4u64 {
            let (c, v) = issue(&mut st, &cfg, "read", input.clone());
            assert!(v.block.is_none(), "call {n} is not refused");
            let r = finish(&mut st, &cfg, &c, &result, false);
            if n == 3 {
                assert_eq!(r.steers.len(), 1);
                assert!(r.steers[0].contains("has returned the same result 3 times in a row"));
            } else {
                assert!(r.steers.is_empty(), "no steer at {n}");
            }
        }
        assert!(
            st.log().iter().any(|l| l.starts_with("observe ") && l.ends_with("x2")),
            "observe logged at 2"
        );
        let (_, v) = issue(&mut st, &cfg, "read", input.clone());
        assert!(v.block.expect("blocked at 5").contains("blocked. `read"));
        // A refused repeat still counts: the next one is refused too, and the eighth is the stop.
        for _ in 6..=7 {
            let (_, v) = issue(&mut st, &cfg, "read", input.clone());
            assert!(v.block.is_some());
        }
        let (_, v) = issue(&mut st, &cfg, "read", input);
        assert!(v.block.expect("stopped").starts_with("Loop guard: stop."));
        assert!(st.log().iter().any(|l| l.starts_with("block ")));
    }

    #[test]
    fn a_changed_result_restarts_the_streak() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"path": "p"});
        for i in 0..6 {
            let (c, _) = issue(&mut st, &cfg, "read", input.clone());
            let r = finish(&mut st, &cfg, &c, &text(&format!("result {i}")), false);
            assert!(r.steers.is_empty(), "each result differs, so there is no streak");
        }
    }

    #[test]
    fn a_second_identical_call_in_one_turn_is_one_call() {
        let cfg = cfg();
        let mut st = LoopState::new();
        // Each turn issues the same call twice. Counted once a turn, the third turn is the third repeat, whatever the
        // second copy answers.
        let mut steers = Vec::new();
        for turn in 0..3 {
            start_turn(&mut st);
            let first = ToolCall {
                tool_call_id: format!("first{turn}"),
                ..call("read", json!({"path": "q"}))
            };
            on_tool_call(&mut st, &cfg, &first);
            let twice = ToolCall {
                tool_call_id: format!("second{turn}"),
                ..first.clone()
            };
            assert!(on_tool_call(&mut st, &cfg, &twice).block.is_none());
            steers.push(finish(&mut st, &cfg, &first, &text("same"), false).steers.len());
            steers.push(finish(&mut st, &cfg, &twice, &text("other"), false).steers.len());
        }
        assert_eq!(steers, [0, 0, 0, 0, 1, 0]);
        // A result for an unknown id is ignored.
        let unknown = ToolCall {
            tool_call_id: "nope".into(),
            ..call("read", json!({"path": "q"}))
        };
        assert_eq!(finish(&mut st, &cfg, &unknown, &text("x"), false), Verdict::default());
    }

    #[test]
    fn broken_args_use_their_own_rungs() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"path": ""});
        let (c, _) = issue(&mut st, &cfg, "read", input.clone());
        assert_eq!(finish(&mut st, &cfg, &c, &text("err"), false).steers.len(), 0);
        let (c, _) = issue(&mut st, &cfg, "read", input.clone());
        let r = finish(&mut st, &cfg, &c, &text("err"), false);
        assert!(r.steers[0].contains("with empty or broken arguments"));
        let (_, v) = issue(&mut st, &cfg, "read", input);
        assert!(
            v.block
                .expect("refused at 3")
                .contains("was issued 3 times in a row with empty or broken arguments")
        );
    }

    #[test]
    fn a_repeat_after_an_edit_is_reported_as_an_edit_problem() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"path": "lib.rs"});
        let (c, _) = issue(&mut st, &cfg, "read", input.clone());
        finish(&mut st, &cfg, &c, &text("compile error"), false);
        // Edits between the same reads: the streak sees them as "between" two runs.
        let mut block = None;
        for i in 0..5 {
            let (e, _) = issue(&mut st, &cfg, "edit", json!({"path": format!("f{i}")}));
            finish(&mut st, &cfg, &e, &text("ok"), false);
            let (c, v) = issue(&mut st, &cfg, "read", input.clone());
            if v.block.is_some() {
                block = v.block;
                break;
            }
            finish(&mut st, &cfg, &c, &text("compile error"), false);
        }
        let block = block.expect("refused after the edits did not change the result");
        assert!(
            block.contains("Your changes did not change the result of `read"),
            "{block}"
        );
    }

    #[test]
    fn a_failing_call_is_steered_then_refused_when_it_fails_the_same_way() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"pattern": "foo("});
        let err = json!([{"type": "text", "text": "regex parse error\nunclosed group"}]);
        let mut steers = Vec::new();
        for _ in 0..3 {
            let (c, _) = issue(&mut st, &cfg, "grep", input.clone());
            steers = finish(&mut st, &cfg, &c, &err, true).steers;
        }
        assert!(
            steers
                .iter()
                .any(|s| s.contains("failed the same way 3 times (regex parse error)"))
        );
        // A repeat of a failing call that is not a poll is refused by the repeat rung first (the streak counts calls).
        for _ in 0..2 {
            let (c, _) = issue(&mut st, &cfg, "grep", input.clone());
            finish(&mut st, &cfg, &c, &err, true);
        }
        let (_, v) = issue(&mut st, &cfg, "grep", input);
        // The refused call counted too, so the count is 6 here.
        assert!(
            v.block
                .expect("refused")
                .contains("has returned the same result 6 times")
        );
        // A poll has no streak, so its failures reach the error rung: refused at the fifth failure.
        let poll = json!({"command": "pq status j"});
        for _ in 0..5 {
            let (c, v) = issue(&mut st, &cfg, "bash", poll.clone());
            assert!(v.block.is_none());
            finish(&mut st, &cfg, &c, &err, true);
        }
        let (_, v) = issue(&mut st, &cfg, "bash", poll);
        assert!(v.block.expect("refused").contains("has failed the same way 5 times"));
        // A different error restarts the tally; a success clears it.
        let ok = json!({"command": "pq status k"});
        let (c, _) = issue(&mut st, &cfg, "bash", ok.clone());
        finish(&mut st, &cfg, &c, &err, true);
        let (c, _) = issue(&mut st, &cfg, "bash", ok.clone());
        finish(&mut st, &cfg, &c, &json!([{"type": "text", "text": "other"}]), true);
        assert_eq!(
            st.errors.get(&key_of("bash", &ok)).map(|t| t.count),
            Some(1),
            "a different error restarts the tally"
        );
        let (c, _) = issue(&mut st, &cfg, "bash", ok.clone());
        finish(&mut st, &cfg, &c, &text("fine"), false);
        assert!(!st.errors.contains_key(&key_of("bash", &ok)));
    }

    #[test]
    fn a_repeating_cycle_is_steered_once_then_refused() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let a = json!({"path": "a"});
        let b = json!({"pattern": "b"});
        let mut steer_at_six = Vec::new();
        for turn in 1..=10 {
            let (tool, input) = if turn % 2 == 1 {
                ("read", a.clone())
            } else {
                ("grep", b.clone())
            };
            let (c, v) = issue(&mut st, &cfg, tool, input);
            if turn == 6 {
                steer_at_six = v.steers.clone();
            }
            if turn == 9 {
                let block = v.block.clone().unwrap_or_default();
                assert!(block.contains("has returned the same result 5 times"), "{block}");
            }
            if turn == 10 {
                let block = v.block.unwrap_or_default();
                assert!(
                    block.contains("part of a cycle of 2 calls that has repeated 5 times"),
                    "{block}"
                );
            }
            finish(&mut st, &cfg, &c, &text("same"), false);
        }
        assert!(
            steer_at_six
                .iter()
                .any(|s| s.contains("repeat a cycle of 2 calls 3 times"))
        );
        assert!(st.log().iter().any(|l| l.starts_with("cycle x3:")));
    }

    #[test]
    fn a_poll_with_the_same_result_is_steered_at_its_count_and_never_refused() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"command": "sleep 5"});
        let mut steers = Vec::new();
        for n in 0..30u32 {
            start_turn(&mut st);
            let c = call("bash", input.clone());
            let v = on_tool_call(&mut st, &cfg, &c);
            assert!(v.block.is_none(), "polls are never refused");
            let outcome = ToolOutcome {
                tool_call_id: &c.tool_call_id,
                is_error: false,
                content: Some(&text("still running")),
            };
            // The first result is at 0 ms; the last one, two minutes later.
            let now = if n == 29 { 120_000.0 } else { 0.0 };
            steers = on_tool_result(&mut st, &cfg, &outcome, now).steers;
        }
        assert_eq!(steers.len(), 1);
        assert!(steers[0].contains("you polled `bash {\"command\":\"sleep 5\"}` 30 times"));
        assert!(steers[0].contains("for about 2 min"), "{}", steers[0]);
        // A poll whose result changes starts again: no steer.
        start_turn(&mut st);
        let c = call("bash", input);
        on_tool_call(&mut st, &cfg, &c);
        let outcome = ToolOutcome {
            tool_call_id: &c.tool_call_id,
            is_error: false,
            content: Some(&text("different")),
        };
        assert_eq!(on_tool_result(&mut st, &cfg, &outcome, 0.0).steers.len(), 0);
    }

    #[test]
    fn a_poll_that_fails_is_not_counted_as_a_poll() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let (c, _) = issue(&mut st, &cfg, "bash", json!({"command": "pq status j"}));
        let r = finish(&mut st, &cfg, &c, &text("boom"), true);
        assert_eq!(r.steers.len(), 0);
        assert!(
            !st.polls
                .contains_key(&key_of("bash", &json!({"command": "pq status j"})))
        );
    }

    #[test]
    fn a_monologue_is_steered_then_refused_and_an_empty_turn_resets_it() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let said = "I am stuck on the same thing.";
        let mut steer = None;
        for _ in 0..3 {
            start_turn(&mut st);
            steer = steer.or(on_turn_end(&mut st, &cfg, said).steers.into_iter().next());
        }
        assert!(
            steer
                .expect("steered at 3")
                .contains("your last 3 replies say the same thing")
        );
        for _ in 0..2 {
            start_turn(&mut st);
            on_turn_end(&mut st, &cfg, said);
        }
        // A tool call in the next turn is refused: five identical replies and no progress.
        let (_, v) = issue(&mut st, &cfg, "read", json!({"path": "m"}));
        assert!(
            v.block
                .expect("refused")
                .contains("Your last 5 replies said the same thing")
        );
        // An empty reply resets the count.
        start_turn(&mut st);
        assert_eq!(on_turn_end(&mut st, &cfg, " \n ").steers.len(), 0);
        assert_eq!(st.monologue.count, 0);
    }

    #[test]
    fn a_waiting_turn_is_not_scored_as_a_monologue() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let (c, _) = issue(&mut st, &cfg, "bash", json!({"command": "sleep 1"}));
        finish(&mut st, &cfg, &c, &text("x"), false);
        assert_eq!(on_turn_end(&mut st, &cfg, "waiting again").steers.len(), 0);
        assert_eq!(st.monologue.count, 0, "polls-only turns are not scored");
    }

    #[test]
    fn a_text_loop_is_steered_once_then_aborted_at_the_second_detection() {
        let cfg = cfg();
        let mut st = LoopState::new();
        start_message(&mut st);
        let line = "The same sentence keeps coming back here again and again. ";
        let mut steers = 0;
        let mut aborts = 0;
        for _ in 0..30 {
            let v = on_text_delta(&mut st, &cfg, line);
            steers += v.steers.len();
            aborts += usize::from(v.abort);
        }
        assert_eq!(steers, 1, "steered once per turn");
        assert_eq!(aborts, 1, "aborted once per turn");
        assert!(st.log().iter().any(|l| l.starts_with("text loop sentence")));
        assert!(st.log().iter().any(|l| l.starts_with("abort: text loop")));
        // A new turn may steer again.
        start_turn(&mut st);
        let v = on_text_delta(&mut st, &cfg, line);
        assert!(
            v.steers.is_empty() && !v.abort,
            "the watch is not a new one until the message starts"
        );
    }

    #[test]
    fn a_text_loop_watch_can_be_turned_off() {
        let cfg = LoopGuardConfig {
            text_loop: false,
            ..LoopGuardConfig::default()
        };
        let mut st = LoopState::new();
        let line = "The same sentence keeps coming back here again and again. ";
        for _ in 0..30 {
            assert_eq!(on_text_delta(&mut st, &cfg, line), TextVerdict::default());
        }
        assert_eq!(st.log().len(), 0);
    }

    #[test]
    fn the_history_and_the_log_are_capped() {
        let cfg = cfg();
        let mut st = LoopState::new();
        for i in 0..45 {
            let (c, _) = issue(&mut st, &cfg, "ls", json!({"path": format!("d{i}")}));
            finish(&mut st, &cfg, &c, &text("list"), false);
        }
        assert_eq!(st.history.len(), HISTORY_MAX);
        for i in 0..101 {
            let tool = format!("t{i}");
            let (c, _) = issue(&mut st, &cfg, &tool, json!({"x": 1}));
            finish(&mut st, &cfg, &c, &text("r"), false);
            let (c, _) = issue(&mut st, &cfg, &tool, json!({"x": 1}));
            finish(&mut st, &cfg, &c, &text("r"), false);
        }
        assert_eq!(st.log().len(), LOG_MAX);
    }

    #[test]
    fn a_refused_call_is_recorded_in_the_log() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let input = json!({"path": "log"});
        for _ in 0..5 {
            let (c, _) = issue(&mut st, &cfg, "read", input.clone());
            finish(&mut st, &cfg, &c, &text("same"), false);
        }
        let (_, v) = issue(&mut st, &cfg, "read", input);
        assert!(v.block.is_some());
        assert!(st.log().last().is_some_and(|l| l.starts_with("block read {")));
    }

    #[test]
    fn a_turn_end_steer_and_a_turn_start_reset_the_pending_calls() {
        let cfg = cfg();
        let mut st = LoopState::new();
        let (_, _) = issue(&mut st, &cfg, "read", json!({"path": "z"}));
        on_turn_end(&mut st, &cfg, "done");
        assert_eq!(st.calls.len(), 0);
        let (_, _) = issue(&mut st, &cfg, "read", json!({"path": "z"}));
        start_turn(&mut st);
        assert_eq!(st.calls.len(), 0);
        assert_eq!(LoopState::default().history.len(), 0);
    }
}
