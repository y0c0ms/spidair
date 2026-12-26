//! Port of `away/logic.ts`: the pure away-mode decisions. Same rules and wording as the TypeScript; each function
//! names its source. Times are epoch milliseconds as f64, like `Date.now()`.
//!
//! `on_settled` decides through the shared `spidair_loop` engine: the unchanged-progress rule and the order of the
//! decide-after-yield checks (abort, pause, condition, away's own `plan` stop, bound, stall, continue) live there, so a
//! stalled away run and a stalled `/loop` are counted by one implementation. Away keeps what is its own: the wording,
//! the events, and the no-dialog policy (`ASK_REASON` in `lib.rs`).
//!
//! Deliberate differences: the `note` of `newAwayState` is not kept (logic.ts stores it and never reads it), and the
//! todo list carries only the fields away reads (no `nextId`).

use serde_json::Value;
use spidair_loop::{Cause, Decision, Facts, MAX_UNCHANGED_ROUNDS, Stop};

pub(crate) const DEFAULT_STALL_MINUTES: f64 = 45.0;
/// Short replies to subagent notices in a row that bring the stall reminder forward.
pub(crate) const FLOOD_NOTICES: u32 = 10;
/// A reply shorter than this (after trimming) is an acknowledgement, not work.
pub(crate) const SHORT_REPLY_CHARS: usize = 80;
pub(crate) const MAX_FAILURE_LINES: usize = 3;
/// The label prefix of a running background job's signal (`background job <id>`): the sizes of its files are its progress.
pub(crate) const JOB_SIGNAL: &str = "background job ";

pub(crate) const AWAY_RULES: &str = concat!(
    "The user is away (away mode). Until they return:\n",
    "- Do not ask them anything (ask_user_question is blocked). Where you would ask, pick the option you would recommend, ",
    "state the assumption in one line, and go on.\n",
    "- Keep the planned work in the todo list and keep working through it. Do not stop while an item can still move.\n",
    "- When an item cannot go on without the user (a decision only they can make, access, a broken dependency), set it to ",
    "status blocked with the reason in its text, and continue with the other items.\n",
    "- Check real progress (commits, merges, the build queue) at least every 30-45 min. A notice that a child has a tool open is not progress.\n",
    "- When a child is stuck or a budget or cap is exhausted, fix it or restart it instead of waiting.\n",
    "- Stop only when every item is done or blocked. Then end with a short summary: done, blocked (and why), and what you assumed.",
);

/// The todo item status values of todo/list.ts that away reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Done,
    Blocked,
}

impl TodoStatus {
    /// The wire name of the status (`in_progress` with an underscore), as the fingerprint uses it.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Done => "done",
            TodoStatus::Blocked => "blocked",
        }
    }
}

/// One todo item (todo/list.ts `TodoItem`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TodoItem {
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) status: TodoStatus,
}

/// The todo list (todo/list.ts `TodoState`), only the items.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TodoState {
    pub(crate) items: Vec<TodoItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventKind {
    Dialog,
    Ask,
    Nudge,
    Stalled,
    Done,
    Blocked,
    Watchdog,
    /// The host's own machinery (a restart into a new build, a hand-over that failed): `Extension::note`.
    Host,
}

impl EventKind {
    /// The wire name of the kind, as the restarted engine's carried state writes it: the variant in `snake_case`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EventKind::Dialog => "dialog",
            EventKind::Ask => "ask",
            EventKind::Nudge => "nudge",
            EventKind::Stalled => "stalled",
            EventKind::Done => "done",
            EventKind::Blocked => "blocked",
            EventKind::Watchdog => "watchdog",
            EventKind::Host => "host",
        }
    }

    /// The kind named `name`, `None` for a name this build does not know (an event of a newer or older build is
    /// dropped, never invented).
    pub(crate) fn parse(name: &str) -> Option<Self> {
        [
            EventKind::Dialog,
            EventKind::Ask,
            EventKind::Nudge,
            EventKind::Stalled,
            EventKind::Done,
            EventKind::Blocked,
            EventKind::Watchdog,
            EventKind::Host,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AwayEvent {
    pub(crate) at: f64,
    pub(crate) kind: EventKind,
    pub(crate) text: String,
}

/// The away state (logic.ts `AwayState`). Defaults are the TypeScript `newAwayState` values except `active`.
#[derive(Debug, Clone, Default)]
pub(crate) struct AwayState {
    pub(crate) active: bool,
    pub(crate) since: f64,
    pub(crate) events: Vec<AwayEvent>,
    /// The shared continuation engine: away is a loop with no bound and no condition, whose own stop rules are the todo
    /// list (`plan`) and the unchanged-progress rule.
    pub(crate) engine: spidair_loop::Engine,
    /// A reminder about an empty list is sent once per away period.
    pub(crate) asked_for_list: bool,
    /// Nudging stopped (stalled, all done, or all blocked) until the list changes.
    pub(crate) resting: bool,
}

/// `newAwayState(now)`.
pub(crate) fn new_away_state(now: f64) -> AwayState {
    AwayState {
        active: true,
        since: now,
        ..AwayState::default()
    }
}

/// One progress signal: its last value and when that value last changed.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Signal {
    pub(crate) value: String,
    pub(crate) changed_at: f64,
}

/// The watchdog (logic.ts `Watchdog`). `signals` keeps insertion order, like the JS object it mirrors.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Watchdog {
    pub(crate) signals: Vec<(String, Signal)>,
    pub(crate) last_stall_at: Option<f64>,
    pub(crate) stalls: u32,
    /// A subagent notice was seen and the agent's reply to it is not in yet.
    pub(crate) notice_open: bool,
    /// Short replies to subagent notices in a row, since the last progress or reminder.
    pub(crate) short_replies: u32,
    /// The model provider's failed requests in a row, while it fails (see [`note_provider`]).
    pub(crate) provider: Option<ProviderStreak>,
}

/// The failed requests of the model provider in a row: when the streak began, how many replies failed, and the last
/// error.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderStreak {
    pub(crate) since: f64,
    pub(crate) replies: u32,
    pub(crate) error: String,
}

/// `hasOpenItems`: a todo item that is pending or in progress.
pub(crate) fn has_open_items(s: &TodoState) -> bool {
    s.items.iter().any(is_open)
}

fn is_open(t: &TodoItem) -> bool {
    matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress)
}

pub(crate) fn is_blocked(t: &TodoItem) -> bool {
    t.status == TodoStatus::Blocked
}

/// `todoFingerprint`: `id:status:text` per item, joined with `|`.
pub(crate) fn todo_fingerprint(s: &TodoState) -> String {
    s.items
        .iter()
        .map(|t| format!("{}:{}:{}", t.id, t.status.as_str(), t.text))
        .collect::<Vec<_>>()
        .join("|")
}

fn line(t: &TodoItem) -> String {
    format!("#{} {}", t.id, t.text)
}

/// The empty-list branch of `onSettled`: asks for the todo list once, then lets the run end.
fn ask_for_list(st: &mut AwayState, fp: &str, now: f64) -> Option<String> {
    if st.asked_for_list {
        return None;
    }
    st.asked_for_list = true;
    st.engine.stall_mut().set_fingerprint(fp);
    st.events.push(AwayEvent {
        at: now,
        kind: EventKind::Nudge,
        text: "asked for a todo list of the remaining work".into(),
    });
    Some(
        "Away mode: the user is still away. If any planned work is left, put it in the todo list now (blocked items as \
         status blocked) and continue. If everything is finished, reply with a short summary and stop."
            .into(),
    )
}

/// The `Done`/`Blocked` event of a list with no open item left (logic.ts builds it inside `onSettled`).
fn no_open_items(todo: &TodoState, now: f64) -> AwayEvent {
    let blocked: Vec<String> = todo.items.iter().filter(|t| is_blocked(t)).map(line).collect();
    if blocked.is_empty() {
        AwayEvent {
            at: now,
            kind: EventKind::Done,
            text: "all todo items done".into(),
        }
    } else {
        AwayEvent {
            at: now,
            kind: EventKind::Blocked,
            text: format!("stopped: everything left is blocked ({})", blocked.join("; ")),
        }
    }
}

/// The message of a nudge: the open items, then the instruction to go on with the next one.
fn nudge_text(left: &[&TodoItem]) -> String {
    let plural = if left.len() == 1 { " is" } else { "s are" };
    let bullets: Vec<String> = left
        .iter()
        .map(|t| format!("- {} ({})", line(t), t.status.as_str()))
        .collect();
    format!(
        "Away mode: the user is still away and {} todo item{plural} open:\n{}\nContinue with the next one. If an item cannot go on without the user, set it to blocked with the reason, then go on with the rest.",
        left.len(),
        bullets.join("\n")
    )
}

/// `onSettled`: what to do when the agent stops while the user is away. Mutates `st`. Returns the message that starts
/// the next turn, or `None` to let the run end. The decision is the shared engine's (see the module docs): away hands it
/// its own stop rule as `plan` and its own nudge as `next`, and acts on what comes back with its own events.
pub(crate) fn on_settled(st: &mut AwayState, todo: &TodoState, now: f64, aborted: bool) -> Option<String> {
    if !st.active || aborted {
        return None;
    }
    let fp = todo_fingerprint(todo);
    if st.resting {
        if st.engine.stall().fingerprint() == Some(fp.as_str()) {
            return None;
        }
        st.resting = false;
        st.engine.stall_mut().reset();
    }
    if todo.items.is_empty() {
        return ask_for_list(st, &fp, now);
    }
    let left: Vec<&TodoItem> = todo.items.iter().filter(|t| is_open(t)).collect();
    // No open item left: every item is done, or what is left is blocked. That is away's own stop rule, the engine's
    // `plan`; the list is recorded before the decision (as it always was) and the run ends without a message.
    let ending = left.is_empty().then(|| no_open_items(todo, now));
    if ending.is_some() {
        st.resting = true;
        st.engine.stall_mut().set_fingerprint(&fp);
    }
    let facts = Facts {
        aborted: false,
        paused: false,
        plan: ending.as_ref().map(|event| Stop::new(Cause::Plan, event.text.clone())),
        condition: None,
        fingerprint: &fp,
        next: if ending.is_some() {
            String::new()
        } else {
            nudge_text(&left)
        },
    };
    let left_lines: Vec<String> = left.iter().map(|t| line(t)).collect();
    match st.engine.decide_after_yield(facts, now) {
        Decision::Continue(text) => {
            st.events.push(AwayEvent {
                at: now,
                kind: EventKind::Nudge,
                text: format!("{} open: {}", left.len(), left_lines.join("; ")),
            });
            Some(text)
        }
        // Away's wording wins over the engine's stall notice: the reminder count is what the user reads.
        Decision::Stop(stop) if stop.cause == Cause::Stall => {
            st.resting = true;
            st.events.push(AwayEvent {
                at: now,
                kind: EventKind::Stalled,
                text: format!(
                    "stopped nudging: the list did not change after {MAX_UNCHANGED_ROUNDS} reminders ({})",
                    left_lines.join("; ")
                ),
            });
            None
        }
        // The `plan` stop prepared above: the event kind and the text come from `no_open_items`.
        Decision::Stop(stop) => {
            st.resting = true;
            if let Some(event) = ending {
                st.events.push(AwayEvent {
                    text: stop.text,
                    ..event
                });
            }
            None
        }
        Decision::Wait(_) => None,
    }
}

/// `observe`: records what the progress signals read now, in snapshot order. A signal whose value changed is progress:
/// its clock restarts, and the stall and notice counts start over. The first value of a signal is a baseline.
pub(crate) fn observe(wd: &mut Watchdog, snapshot: &[(String, String)], now: f64) {
    let mut changed = false;
    for (label, value) in snapshot {
        match wd.signals.iter_mut().find(|(l, _)| l == label) {
            Some((_, prev)) if prev.value == *value => {}
            Some((_, prev)) => {
                prev.value.clone_from(value);
                prev.changed_at = now;
                changed = true;
            }
            None => wd.signals.push((
                label.clone(),
                Signal {
                    value: value.clone(),
                    changed_at: now,
                },
            )),
        }
    }
    if changed {
        wd.stalls = 0;
        wd.short_replies = 0;
    }
}

/// Minutes since each signal last changed, in signal order (`Math.floor`).
pub(crate) fn signal_ages(wd: &Watchdog, now: f64) -> Vec<(String, f64)> {
    wd.signals
        .iter()
        .map(|(label, s)| (label.clone(), ((now - s.changed_at) / 60_000.0).floor()))
        .collect()
}

/// While the usage limit holds the run, nothing is expected to move: the clock restarts instead of counting.
pub(crate) fn hold_clock(wd: &mut Watchdog, now: f64) {
    for (_, s) in &mut wd.signals {
        s.changed_at = now;
    }
}

/// `stallDue`: planned work is open, the last reminder is at least `stall_ms` ago, and either no progress signal
/// changed for `stall_ms`, or the notices were answered with short replies `FLOOD_NOTICES` times in a row.
pub(crate) fn stall_due(wd: &Watchdog, now: f64, stall_ms: f64, open: bool) -> bool {
    if !open {
        return false;
    }
    if wd.last_stall_at.is_some_and(|last| now - last < stall_ms) {
        return false;
    }
    let newest = wd
        .signals
        .iter()
        .map(|(_, s)| s.changed_at)
        .fold(f64::NEG_INFINITY, f64::max);
    if !wd.signals.is_empty() && now - newest >= stall_ms {
        return true;
    }
    wd.short_replies >= FLOOD_NOTICES
}

/// `recordStall`: counts a reminder being sent. Returns its number in the row (1 for the first).
pub(crate) fn record_stall(wd: &mut Watchdog, now: f64) -> u32 {
    wd.last_stall_at = Some(now);
    wd.stalls += 1;
    wd.short_replies = 0;
    wd.stalls
}

/// `isSubagentNotice`.
pub(crate) fn is_subagent_notice(text: &str) -> bool {
    text.trim_start().starts_with("Subagent needs attention") || text.contains("pi_subagents_notice")
}

/// Follows the model provider through the assistant's replies. A reply that ended in an error is a failed request; one
/// that ended otherwise (an abort is no verdict on the provider) means it answered again. While a streak of failures
/// lasts, the reminder names the provider instead of "no progress": the work cannot move without a working provider.
pub(crate) fn note_provider(wd: &mut Watchdog, stop_reason: Option<&str>, error: Option<&str>, now: f64) {
    match stop_reason {
        Some("error") => {
            let streak = wd.provider.get_or_insert(ProviderStreak {
                since: now,
                replies: 0,
                error: String::new(),
            });
            streak.replies += 1;
            streak.error = error_line(error);
        }
        Some("aborted") | None => {}
        Some(_) => wd.provider = None,
    }
}

/// The first line of a provider error, cut to 200 characters; `unknown error` when it says nothing.
fn error_line(error: Option<&str>) -> String {
    error
        .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("unknown error")
        .chars()
        .take(200)
        .collect()
}

/// The reminder while the model provider fails: the error and since when no request has succeeded. It replaces the stall
/// wording, which would say "no progress" about a provider that cannot answer.
pub(crate) fn provider_text(streak: &ProviderStreak) -> String {
    format!(
        "The model provider is failing: {}. {} request(s) in a row have failed since {} UTC, so no request has succeeded and the work cannot move. This is not a stall of the work. Check the provider's sign-in (auth or OAuth) and its status, tell the operator what the error says, and do not restart children for it.",
        streak.error,
        streak.replies,
        hhmm(streak.since)
    )
}

/// The reminder `body` with the running background jobs listed first, so a restart is weighed against what still runs.
pub(crate) fn with_running_jobs(body: String, jobs: &[String]) -> String {
    if jobs.is_empty() {
        return body;
    }
    format!("Running background jobs ({}):\n{}\n{body}", jobs.len(), jobs.join("\n"))
}

/// The nudge `body` with the running background jobs below it, so an item that waits for one is left to it.
pub(crate) fn with_waiting_jobs(body: String, jobs: &[String]) -> String {
    if jobs.is_empty() {
        return body;
    }
    format!(
        "{body}\nStill running in the background:\n{}\nIf all that is left waits for these, end your turn: a result wakes you.",
        jobs.join("\n")
    )
}

/// Drops the signals of background jobs that are no longer running (`running` is the snapshot of this look): a finished
/// job's files stop growing, and its signal must not stay in the notice.
pub(crate) fn forget_finished_jobs(wd: &mut Watchdog, running: &[(String, String)]) {
    wd.signals
        .retain(|(label, _)| !label.starts_with(JOB_SIGNAL) || running.iter().any(|(l, _)| l == label));
}

/// `noteMessage`: follows the agent's replies to subagent notices. A reply is an assistant message without tool calls;
/// its text short enough to be an acknowledgement counts as a short reply, a longer one resets the row.
pub(crate) fn note_message(wd: &mut Watchdog, role: Option<&str>, text: &str, has_tool_calls: bool) {
    if role != Some("assistant") {
        if is_subagent_notice(text) {
            wd.notice_open = true;
        }
        return;
    }
    if !wd.notice_open || has_tool_calls {
        return;
    }
    wd.notice_open = false;
    wd.short_replies = if text.trim().encode_utf16().count() < SHORT_REPLY_CHARS {
        wd.short_replies + 1
    } else {
        0
    };
}

fn is_word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `/\berrors?\b/i` on an already lowercased line.
fn has_error_word(lower: &str) -> bool {
    lower.match_indices("error").any(|(at, _)| {
        if is_word_char(lower[..at].chars().next_back()) {
            return false;
        }
        let after = &lower[at + "error".len()..];
        let boundary_after = |rest: &str| !is_word_char(rest.chars().next());
        after.strip_prefix('s').is_some_and(boundary_after) || boundary_after(after)
    })
}

/// The failure words of the watchdog (`FAILURE_WORDS` in logic.ts), case-insensitive.
pub(crate) fn is_failure_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "fan-out",
        "exhausted",
        "blocked",
        "enospc",
        "no space left",
        "refus",
        "timed out",
        "time out",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || has_error_word(&lower)
}

/// `failureLines`: lines that name a failure, newest file first and newest line first, at most `MAX_FAILURE_LINES`.
pub(crate) fn failure_lines(files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (name, text) in files {
        let lines: Vec<&str> = text.split('\n').collect();
        for l in lines.iter().rev() {
            if out.len() >= MAX_FAILURE_LINES {
                break;
            }
            if is_failure_line(l) {
                out.push(format!("{name}: {}", l.trim().chars().take(200).collect::<String>()));
            }
        }
        if out.len() >= MAX_FAILURE_LINES {
            break;
        }
    }
    out
}

/// The stall reminder wording by level (`STALL_WORDING`); `n` is the quiet time in minutes.
fn stall_wording(level: u32, n: &str) -> String {
    match level.min(3) {
        1 => format!(
            "No progress for {n} min. Do not just acknowledge notices. Check: are subagents alive and producing commits \
             (status, their outputs: look for \"fan-out\", \"exhausted\", \"blocked\", \"BLOCKED\", errors), is the build queue running \
             or refusing jobs, is a job hung. Fix the cause or mark the item blocked."
        ),
        2 => format!(
            "Second stall: no progress for {n} min, and the last reminder changed nothing. Act now: restart or cancel the stuck \
             child or job, or set the items it blocks to blocked with the reason, then say what you did."
        ),
        _ => format!(
            "Third stall: no progress for {n} min. Stop answering notices with acknowledgements. Restart what is stuck, or mark \
             what it blocks as blocked and go on with the rest. Do not wait for it to clear by itself."
        ),
    }
}

/// `stallText`: the stall reminder. `level` is the count in the row (1, 2, 3...).
pub(crate) fn stall_text(
    level: u32,
    quiet_min: f64,
    signals: &[(String, f64)],
    short_replies: u32,
    failures: &[String],
) -> String {
    let mut out = vec![
        stall_wording(level, &js_num(quiet_min)),
        "Last change per signal:".to_string(),
    ];
    out.extend(
        signals
            .iter()
            .map(|(label, minutes)| format!("- {label}: changed {} min ago", js_num(*minutes))),
    );
    if short_replies > 0 {
        out.push(format!(
            "Notices answered with a short reply in a row: {short_replies}."
        ));
    }
    if !failures.is_empty() {
        out.push("Failure words in the newest subagent outputs:".to_string());
        out.extend(failures.iter().map(|f| format!("- {f}")));
    }
    out.join("\n")
}

/// `hhmm`: the UTC `HH:MM` of an epoch-ms time (`toISOString().slice(11, 16)`).
#[expect(
    clippy::cast_possible_truncation,
    reason = "the epoch-ms value is below 2^53 and the i64 holds it"
)]
pub(crate) fn hhmm(ms: f64) -> String {
    let secs = (ms / 1000.0).floor() as i64;
    format!(
        "{:02}:{:02}",
        secs.div_euclid(3600).rem_euclid(24),
        secs.div_euclid(60).rem_euclid(60)
    )
}

/// `report`: what the user reads on return.
pub(crate) fn report(st: &AwayState, todo: &TodoState, now: f64) -> String {
    let mins = ((now - st.since) / 60_000.0 + 0.5).floor();
    let mut out = vec![format!(
        "Away mode off (away {} min, since {} UTC).",
        js_num(mins),
        hhmm(st.since)
    )];
    let auto: Vec<&AwayEvent> = st
        .events
        .iter()
        .filter(|e| matches!(e.kind, EventKind::Dialog | EventKind::Ask))
        .collect();
    if auto.is_empty() {
        out.push("Nothing was answered for you.".into());
    } else {
        out.push("Answered for you:".into());
        out.extend(auto.iter().map(|e| format!("- {} {}", hhmm(e.at), e.text)));
    }
    if let Some(end) = st
        .events
        .iter()
        .rfind(|e| matches!(e.kind, EventKind::Stalled | EventKind::Done | EventKind::Blocked))
    {
        out.push(format!("Last state: {}.", end.text));
    }
    let host: Vec<&AwayEvent> = st.events.iter().filter(|e| e.kind == EventKind::Host).collect();
    if !host.is_empty() {
        out.push("What the engine did while you were away:".into());
        out.extend(host.iter().map(|e| format!("- {} {}", hhmm(e.at), e.text)));
    }
    // The nudges and the watchdog counts are the report's proof of what both engines did: they count the events of
    // the engine that handed the session over and of the one that took it, since a restart carries them along.
    let nudges = st.events.iter().filter(|e| e.kind == EventKind::Nudge).count();
    if nudges > 0 {
        out.push(format!("Reminders sent to keep going: {nudges}."));
    }
    let stalls: Vec<&AwayEvent> = st.events.iter().filter(|e| e.kind == EventKind::Watchdog).collect();
    if let Some(last) = stalls.last() {
        out.push(format!(
            "Progress watchdog: {} stall reminder(s); last: {}.",
            stalls.len(),
            last.text
        ));
    }
    if !todo.items.is_empty() {
        let done = todo.items.iter().filter(|t| t.status == TodoStatus::Done).count();
        let blocked: Vec<String> = todo.items.iter().filter(|t| is_blocked(t)).map(line).collect();
        let tail = if blocked.is_empty() {
            String::new()
        } else {
            format!(", blocked: {}", blocked.join("; "))
        };
        out.push(format!("Todo: {done}/{} done{tail}.", todo.items.len()));
    }
    out.join("\n")
}

/// JavaScript's number-to-string for the values away prints (integers, NaN, Infinity).
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is integral and below 1e15, so the i64 holds it"
)]
pub(crate) fn js_num(x: f64) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else if x != 0.0 && (x.abs() >= 1e21 || x.abs() < 1e-6) {
        // JS switches to exponent form outside [1e-6, 1e21): `1e+21`, `1.5e-7` (Rust's `{:e}` has the same digits).
        let text = format!("{x:e}");
        let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
        let sign = if exp.starts_with('-') { "" } else { "+" };
        format!("{mantissa}e{sign}{exp}")
    } else {
        format!("{x}")
    }
}

/// JavaScript `Number(value)` for a JSON value.
pub(crate) fn js_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_string_number(s),
        // Number([]) is 0; Number([x]) is Number(String(x)), where null and undefined print as "" and booleans and
        // objects do not parse.
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [Value::Bool(_) | Value::Object(_)] => f64::NAN,
            [one] => js_number(one),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

fn js_string_number(s: &str) -> f64 {
    let t = s.trim();
    match t {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if t
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e' | 'E')) =>
        {
            t.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// JavaScript truthiness of a JSON value (`Boolean(v)`).
pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}
