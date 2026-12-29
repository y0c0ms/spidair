//! Headless compaction guard: a deterministic summary of the dropped messages, with no model call.
//!
//! Port of Node's `compaction-guard` (`digest.ts` and `notes.ts`), plus the parts of Pi's `compaction.js` the guard
//! needs: the token estimate of a message, the context token estimate after a compaction, and the cut point that
//! keeps a verbatim tail. Everything here is pure: the same input gives the same output.
//!
//! JS lengths are counted in UTF-16 code units (`.length`), like the Node source, so the limits match it exactly.

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use spidair_types::{AssistantMessage, ContentBlock, Extra, Message, StopReason, ToolResultMessage, UserContent};

/// Pi's `keepRecentTokens`: the verbatim tail a headless compaction keeps.
pub const KEEP_TOKENS: usize = 20_000;

const DIGEST_LIMIT: usize = 4000;
const LINE_LIMIT: usize = 320;
const EARLIER_LIMIT: usize = 600;
const CMD_LIMIT: usize = 120;
const MAX_FILES: usize = 15;
const NOTES_LIMIT: usize = 1500;
const NOTES_HEADER: &str = "[Assistant Notes]";
const NOTES_TITLE: &str = "Assistant decisions and conclusions, newest first:";
const TODO_LIMIT: usize = 600;
const HEAD_LIMIT: usize = 240;
const ITEM_LIMIT: usize = 200;
const ITEMS_PER_TURN: usize = 8;
const IMAGE_CHARS: usize = 4800;

/// Inputs of one headless summary.
#[derive(Debug, Clone, Copy)]
pub struct HeadlessInput<'a> {
    /// Messages being dropped, oldest first (the caller excludes `CompactionSummary` messages). Node's `messagesToSummarize`.
    pub dropped: &'a [Message],
    /// Messages of the whole branch before the first kept message, oldest first (Node: `branchEntries` before `firstKeptEntryId`; the decisions come from here, newest first).
    pub before_cut: &'a [Message],
    /// The previous compaction summary text, if any (digest shows its first 600 chars, as Node).
    pub previous_summary: Option<&'a str>,
    /// Node's `listText(state)` of the todo list at the end of the branch: one item per line, WITHOUT the header. The header and the 600-char cap are added here (`todoBlock`). None when there is no todo list.
    pub todo: Option<&'a str>,
}

/// Pi's `estimateTokens(message)` = ceil(chars / 4). Chars are UTF-16 units (JS `.length`) of the text, thinking and
/// tool call (name + JSON of the arguments); an image counts 4800 chars; bash = command + output; summaries = their
/// length; system = content + `sections` + `toolsAdded`; custom and tool result = text blocks.
pub fn pi_message_tokens(message: &Message) -> usize {
    message_chars(message).div_ceil(4)
}

/// Pi's `estimateContextTokens` with the post-compaction rule. Only an assistant usage after the last compaction summary
/// counts (usage from before a compaction is stale); aborted, errored and zero-total usage is skipped. The result is
/// that usage total plus the estimate of the messages after it. Without a usable usage, the sum of all estimates.
pub fn pi_context_tokens(messages: &[Message]) -> u64 {
    let start = messages
        .iter()
        .rposition(|m| matches!(m, Message::CompactionSummary(_)))
        .map_or(0, |i| i + 1);
    let usage = (start..messages.len())
        .rev()
        .find_map(|i| usage_total(&messages[i]).map(|t| (i, t)));
    match usage {
        Some((i, total)) => total + messages[i + 1..].iter().map(tokens_u64).sum::<u64>(),
        None => messages.iter().map(tokens_u64).sum(),
    }
}

/// Pi's `findCutPoint` over messages: the index of the first kept message (0 means nothing to drop).
///
/// Valid cut points are User, Assistant, `BashExecution`, Custom, `BranchSummary` and `CompactionSummary` messages. Walking
/// back from the end, at the first message where the running total reaches `keep_tokens`, the cut is the first valid
/// point at or after it (else the last valid point). It can cut inside one long tool loop, at an assistant message.
/// With no valid point the result is 0; when the total never reaches `keep_tokens`, it is the first valid point.
pub fn pi_cut_index(messages: &[Message], keep_tokens: usize) -> usize {
    let valid: Vec<usize> = (0..messages.len()).filter(|&i| is_cut_point(&messages[i])).collect();
    let Some(&first_valid) = valid.first() else {
        return 0;
    };
    let mut accumulated = 0;
    for i in (0..messages.len()).rev() {
        let tokens = pi_message_tokens(&messages[i]);
        if tokens == 0 {
            continue;
        }
        accumulated += tokens;
        if accumulated >= keep_tokens {
            return valid
                .iter()
                .copied()
                .find(|&cut| cut >= i)
                .or_else(|| valid.last().copied())
                .unwrap_or(first_valid);
        }
    }
    first_valid
}

/// The notes.ts + digest.ts summary of `input`: the digest, then the notes after a blank line when there are any.
/// Pure: same input, same output.
pub fn headless_summary(input: &HeadlessInput<'_>) -> String {
    let notes = build_notes(input.before_cut, input.todo);
    digest(input.dropped, input.previous_summary, &notes)
}

// ============================================================================
// JS helpers
// ============================================================================

/// JS `\s` (also the set `trim` removes).
fn js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

/// JS `.length`: UTF-16 code units.
fn jlen(s: &str) -> usize {
    s.encode_utf16().count()
}

/// A length as the signed budget arithmetic needs it (budgets can go negative, as in the Node source).
fn signed(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// digest.ts / notes.ts `oneLine`: whitespace runs become one space, trimmed; over `limit` units it is cut to
/// `limit - 1` units and an ellipsis is added. A surrogate pair is never split: Rust cannot hold a lone surrogate, so
/// the cut stops before it (one unit shorter than JS in that case).
fn one_line(text: &str, limit: usize) -> String {
    let flat = text
        .split(js_ws)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if jlen(&flat) <= limit {
        return flat;
    }
    let mut out = String::new();
    let mut units = 0;
    for c in flat.chars() {
        if units + c.len_utf16() > limit - 1 {
            break;
        }
        out.push(c);
        units += c.len_utf16();
    }
    out.push('…');
    out
}

/// Node's `userText` for message content: text parts joined with ' ' (other parts count as empty).
fn user_text(content: &UserContent) -> String {
    match content {
        UserContent::Text(text) => text.clone(),
        UserContent::Blocks(blocks) => join_text(blocks),
    }
}

fn join_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .map(|b| b.as_text().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================================
// Digest (digest.ts)
// ============================================================================

/// The first path-like argument (`path`, `file_path`, `filePath`), trimmed and non-empty.
fn file_path_of(args: &Value) -> Option<String> {
    ["path", "file_path", "filePath"].iter().find_map(|key| {
        args.get(key)
            .and_then(Value::as_str)
            .map(|s| s.trim_matches(js_ws))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    })
}

/// The `command` argument, trimmed and non-empty.
fn command_of(args: &Value) -> Option<String> {
    args.get("command")
        .and_then(Value::as_str)
        .map(|s| s.trim_matches(js_ws))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// How a call is named in the summary: `name path`, `name "command"`, or `name`.
fn call_label(name: &str, args: &Value) -> String {
    if let Some(file) = file_path_of(args) {
        return format!("{name} {file}");
    }
    match command_of(args) {
        Some(cmd) => format!("{name} \"{}\"", one_line(&cmd, CMD_LIMIT)),
        None => name.to_owned(),
    }
}

struct LastBash {
    id: String,
    cmd: String,
    out: Option<String>,
}

/// What the digest collects from the dropped messages, in order.
#[derive(Default)]
struct Tally {
    requests: Vec<String>,
    results: usize,
    tools: HashMap<String, usize>,
    /// Files in the order they were last touched, each with its actions (read, edit, ...) in first-seen order.
    files: Vec<(String, Vec<String>)>,
    cancelled: Vec<String>,
    last_bash: Option<LastBash>,
}

impl Tally {
    fn request(&mut self, text: &str) {
        let text = one_line(text, LINE_LIMIT);
        if !text.is_empty() {
            self.requests.push(text);
        }
    }

    /// The calls of an assistant message. A call counts as done only when a tool result answers it.
    fn calls(&mut self, content: &[ContentBlock], answered: &HashSet<&str>) {
        for block in content {
            let ContentBlock::ToolCall(call) = block else {
                continue;
            };
            if !answered.contains(call.id.as_str()) {
                self.cancelled.push(call_label(&call.name, &call.arguments));
                continue;
            }
            *self.tools.entry(call.name.clone()).or_default() += 1;
            if let Some(file) = file_path_of(&call.arguments) {
                self.touch(file, &call.name);
            }
            if call.name == "bash" {
                self.bash_started(&call.id, &call.arguments);
            }
        }
    }

    fn bash_started(&mut self, id: &str, args: &Value) {
        if let Some(cmd) = command_of(args) {
            self.last_bash = Some(LastBash {
                id: id.to_owned(),
                cmd,
                out: None,
            });
        }
    }

    /// Records `action` on `file`, moving the file to the end (most recently touched last).
    fn touch(&mut self, file: String, action: &str) {
        let mut actions = match self.files.iter().position(|(f, _)| *f == file) {
            Some(i) => self.files.remove(i).1,
            None => Vec::new(),
        };
        if !actions.iter().any(|a| a == action) {
            actions.push(action.to_owned());
        }
        self.files.push((file, actions));
    }

    fn result(&mut self, result: &ToolResultMessage) {
        self.results += 1;
        if result.tool_name != "bash" {
            return;
        }
        if let Some(bash) = self.last_bash.as_mut().filter(|b| b.id == result.tool_call_id) {
            let out = one_line(&join_text(&result.content), CMD_LIMIT);
            if !out.is_empty() {
                bash.out = Some(out);
            }
        }
    }

    fn head(&self, total: usize, previous: Option<&str>) -> Vec<String> {
        let mut head = vec![format!(
            "Compacted without a model: {total} earlier messages were dropped ({} user requests, {} tool results).",
            self.requests.len(),
            self.results
        )];
        if let Some(prev) = previous.filter(|p| !p.is_empty()) {
            head.push(format!("Earlier summary: {}", one_line(prev, EARLIER_LIMIT)));
        }
        head
    }

    fn tail(&self) -> Vec<String> {
        let mut tail = Vec::new();
        if !self.files.is_empty() {
            let recent = &self.files[self.files.len().saturating_sub(MAX_FILES)..];
            let list = recent
                .iter()
                .map(|(file, actions)| format!("{file} ({})", actions.join(",")))
                .collect::<Vec<_>>()
                .join(", ");
            tail.push(format!("Files touched: {list}."));
        }
        if !self.cancelled.is_empty() {
            let shown = &self.cancelled[self.cancelled.len().saturating_sub(MAX_FILES)..];
            let earlier = self.cancelled.len() - shown.len();
            let note = if earlier > 0 {
                format!(" ({earlier} earlier omitted)")
            } else {
                String::new()
            };
            tail.push(format!(
                "Cancelled with no result (not done): {}{note}.",
                shown.join(", ")
            ));
        }
        if let Some(bash) = &self.last_bash {
            let cmd = one_line(&bash.cmd, CMD_LIMIT);
            tail.push(match &bash.out {
                Some(out) => format!("Last command: {cmd} -> {out}"),
                None => format!("Last command: {cmd}"),
            });
        }
        if !self.tools.is_empty() {
            let mut counts: Vec<(&String, &usize)> = self.tools.iter().collect();
            counts.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.encode_utf16().cmp(b.0.encode_utf16())));
            let list = counts
                .iter()
                .map(|(name, n)| format!("{name} x{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            tail.push(format!("Tools used: {list}."));
        }
        tail
    }

    /// The summary text. The newest requests are kept within `DIGEST_LIMIT`; the oldest are dropped and counted.
    fn render(&self, total: usize, previous: Option<&str>) -> String {
        let head = self.head(total, previous);
        let tail = self.tail();
        // Room left for the request lines, with the placeholder for the count of dropped ones.
        let placeholder = format!("User requests, oldest first ({} oldest omitted):", self.requests.len());
        let mut fixed_lines = head.clone();
        fixed_lines.push(placeholder);
        fixed_lines.extend(tail.iter().cloned());
        let mut budget = signed(DIGEST_LIMIT) - signed(jlen(&fixed_lines.join("\n"))) - 1;
        let mut kept: Vec<String> = Vec::new();
        for request in self.requests.iter().rev() {
            let line = format!("- {request}");
            let cost = signed(jlen(&line)) + 1;
            if cost > budget {
                break;
            }
            budget -= cost;
            kept.push(line);
        }
        kept.reverse();
        let omitted = self.requests.len() - kept.len();
        let mut lines = head;
        if !self.requests.is_empty() {
            let note = if omitted > 0 {
                format!(" ({omitted} oldest omitted)")
            } else {
                String::new()
            };
            lines.push(format!("User requests, oldest first{note}:"));
            lines.extend(kept);
        }
        lines.extend(tail);
        lines.join("\n")
    }
}

/// digest.ts `digestMessages`: the summary of the dropped messages, with `notes` appended after a blank line when set.
fn digest(dropped: &[Message], previous: Option<&str>, notes: &str) -> String {
    let answered: HashSet<&str> = dropped
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some(r.tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let mut tally = Tally::default();
    for message in dropped {
        match message {
            Message::User(u) => tally.request(&spidair_types::without_voice_notes(&user_text(&u.content))),
            Message::Assistant(a) => tally.calls(&a.content, &answered),
            Message::ToolResult(r) => tally.result(r),
            _ => {}
        }
    }
    let text = tally.render(dropped.len(), previous);
    if notes.is_empty() {
        text
    } else {
        format!("{text}\n\n{notes}")
    }
}

// ============================================================================
// Notes (notes.ts)
// ============================================================================

/// Whether a line opens or closes a fenced code block (`/^\s*(```|~~~)/`).
fn is_fence(line: &str) -> bool {
    let t = line.trim_start_matches(js_ws);
    t.starts_with("```") || t.starts_with("~~~")
}

/// The rest of a line after its list marker (`-`, `*`, `•`, `+`, or 1-3 digits then `.` or `)`).
fn marker_end(body: &str) -> Option<&str> {
    if let Some(rest) = body.strip_prefix(['-', '*', '•', '+']) {
        return Some(rest);
    }
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&digits) {
        return None;
    }
    body[digits..].strip_prefix(['.', ')'])
}

/// The text of a list item line, or None. Same as notes.ts `LIST_ITEM_RE` `^\s{0,6}(?:[-*•+]|\d{1,3}[.)])\s+(\S.*)$`:
/// up to 6 leading spaces, a bullet or a 1-3 digit number with `.` or `)`, then spaces and text with no line break.
fn list_item(line: &str) -> Option<&str> {
    let body = line.trim_start_matches(js_ws);
    if line.chars().count() - body.chars().count() > 6 {
        return None;
    }
    let after_marker = marker_end(body)?;
    let text = after_marker.trim_start_matches(js_ws);
    let spaced = text.len() < after_marker.len();
    if !spaced || text.is_empty() || text.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some(text)
}

/// The list items of a text, in order, one bounded line each. Lines inside fenced code blocks are skipped.
fn list_items(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.split('\n') {
        if is_fence(line) {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if let Some(body) = list_item(line) {
            let item = one_line(&body.replace("**", ""), ITEM_LIMIT);
            if !item.is_empty() {
                out.push(item);
            }
        }
    }
    out
}

/// The first prose of a text (list lines and code dropped), as one bounded line.
fn head_line(text: &str) -> String {
    let mut fenced = false;
    let mut prose: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if is_fence(line) {
            fenced = !fenced;
            continue;
        }
        if fenced || list_item(line).is_some() {
            continue;
        }
        prose.push(line);
    }
    one_line(&prose.join(" ").replace("**", ""), HEAD_LIMIT)
}

/// One turn's lines worth keeping: the final assistant text's head, then its list items.
struct Turn {
    head: String,
    items: Vec<String>,
}

impl Turn {
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if !self.head.is_empty() {
            lines.push(format!("- {}", self.head));
        }
        for item in &self.items {
            lines.push(if self.head.is_empty() {
                format!("- {item}")
            } else {
                format!("  - {item}")
            });
        }
        lines
    }
}

fn assistant_text(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(ContentBlock::as_text)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Ends the turn being collected: its head from the final text, and items from the final text first, then from the
/// earlier texts of the turn (newest first), at most `ITEMS_PER_TURN` in all.
fn close_turn(texts: &mut Vec<String>, turns: &mut Vec<Turn>) {
    if let Some((last, earlier)) = texts.split_last() {
        let head = head_line(last);
        let items: Vec<String> = std::iter::once(last)
            .chain(earlier.iter().rev())
            .flat_map(|t| list_items(t))
            .take(ITEMS_PER_TURN)
            .collect();
        if !head.is_empty() || !items.is_empty() {
            turns.push(Turn { head, items });
        }
    }
    texts.clear();
}

/// The turns of `messages`, oldest first. A user message closes the turn before it. Errored and aborted assistant
/// replies are skipped.
fn turn_lines(messages: &[Message]) -> Vec<Turn> {
    let mut turns = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for message in messages {
        match message {
            Message::User(_) => close_turn(&mut texts, &mut turns),
            Message::Assistant(a) if a.stop_reason != StopReason::Error && a.stop_reason != StopReason::Aborted => {
                let text = assistant_text(&a.content);
                let text = text.trim_matches(js_ws);
                if !text.is_empty() {
                    texts.push(text.to_owned());
                }
            }
            _ => {}
        }
    }
    close_turn(&mut texts, &mut turns);
    turns
}

/// `todoBlock`: the header and the list, cut at item boundaries to `TODO_LIMIT` units, with a count of the items left out.
fn todo_block(todo: Option<&str>) -> Option<String> {
    let lines: Vec<&str> = todo.filter(|t| !t.is_empty())?.split('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in &lines {
        let cost = jlen(line) + 1;
        if size + cost > TODO_LIMIT {
            break;
        }
        kept.push(*line);
        size += cost;
    }
    let mut body: Vec<String> = kept.iter().map(|l| (*l).to_owned()).collect();
    if kept.len() < lines.len() {
        body.push(format!("(+{} more items)", lines.len() - kept.len()));
    }
    Some(format!("Todo list (latest state):\n{}", body.join("\n")))
}

/// Key for the dedupe: the rendered line without its `- ` bullet, lowercased.
fn dedupe_key(rendered: &str) -> String {
    let body = rendered.trim_start_matches(js_ws);
    body.strip_prefix("- ").unwrap_or(rendered).to_lowercase()
}

/// notes.ts `buildNotes`: the header, the todo block, then the assistant's decisions newest turn first, deduped, within
/// `NOTES_LIMIT`. Empty when there is nothing to note.
fn build_notes(messages: &[Message], todo: Option<&str>) -> String {
    let mut parts = vec![NOTES_HEADER.to_owned()];
    parts.extend(todo_block(todo));
    let mut budget = signed(NOTES_LIMIT) - signed(jlen(&parts.join("\n"))) - signed(jlen(NOTES_TITLE)) - 2;
    let mut seen: HashSet<String> = HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    'turns: for turn in turn_lines(messages).iter().rev() {
        for rendered in turn.lines() {
            let key = dedupe_key(&rendered);
            if seen.contains(&key) {
                continue;
            }
            let cost = signed(jlen(&rendered)) + 1;
            if cost > budget {
                break 'turns;
            }
            budget -= cost;
            seen.insert(key);
            kept.push(rendered);
        }
    }
    if !kept.is_empty() {
        parts.push(NOTES_TITLE.to_owned());
        parts.extend(kept);
    }
    if parts.len() > 1 {
        parts.join("\n")
    } else {
        String::new()
    }
}

// ============================================================================
// Pi token estimates (compaction.js)
// ============================================================================

/// UTF-16 chars of a text or a block list: text blocks by length, images as 4800, the rest 0.
fn content_chars(blocks: &[ContentBlock]) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text(t) => jlen(&t.text),
            ContentBlock::Image(_) => IMAGE_CHARS,
            _ => 0,
        })
        .sum()
}

fn user_chars(content: &UserContent) -> usize {
    match content {
        UserContent::Text(text) => jlen(text),
        UserContent::Blocks(blocks) => content_chars(blocks),
    }
}

/// JS truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// A system message's `sections` (string values) and `toolsAdded` (JSON), as Pi counts them.
fn system_extra_chars(extra: &Extra) -> usize {
    let sections: usize = extra.get("sections").and_then(Value::as_object).map_or(0, |s| {
        s.values()
            .map(|v| match v {
                Value::String(t) => jlen(t),
                _ => 0,
            })
            .sum()
    });
    let tools = extra
        .get("toolsAdded")
        .filter(|v| truthy(v))
        .map_or(0, |v| jlen(&v.to_string()));
    sections + tools
}

fn assistant_block_chars(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text(t) => jlen(&t.text),
        ContentBlock::Thinking(t) => jlen(&t.thinking),
        ContentBlock::ToolCall(c) => jlen(&c.name) + jlen(&c.arguments.to_string()),
        _ => 0,
    }
}

fn message_chars(message: &Message) -> usize {
    match message {
        Message::User(m) => user_chars(&m.content),
        Message::System(m) => user_chars(&m.content) + system_extra_chars(&m.extra),
        Message::Assistant(m) => m.content.iter().map(assistant_block_chars).sum(),
        Message::ToolResult(m) => content_chars(&m.content),
        Message::BashExecution(m) => jlen(&m.command) + jlen(&m.output),
        Message::Custom(m) => user_chars(&m.content),
        Message::BranchSummary(m) => jlen(&m.summary),
        Message::CompactionSummary(m) => jlen(&m.summary),
        Message::Other(_) => 0,
    }
}

fn tokens_u64(message: &Message) -> u64 {
    u64::try_from(pi_message_tokens(message)).unwrap_or(u64::MAX)
}

/// Pi's `calculateContextTokens` for a usable assistant message (not aborted or errored, total above 0).
fn usage_total(message: &Message) -> Option<u64> {
    let Message::Assistant(AssistantMessage { usage, stop_reason, .. }) = message else {
        return None;
    };
    if matches!(stop_reason, StopReason::Aborted | StopReason::Error) {
        return None;
    }
    let total = if usage.total_tokens > 0 {
        usage.total_tokens
    } else {
        usage.input + usage.output + usage.cache_read + usage.cache_write
    };
    (total > 0).then_some(total)
}

/// Pi's `isCutPointMessage`: user-like and assistant messages, never a tool result, system or other.
fn is_cut_point(message: &Message) -> bool {
    matches!(
        message,
        Message::User(_)
            | Message::Assistant(_)
            | Message::BashExecution(_)
            | Message::Custom(_)
            | Message::BranchSummary(_)
            | Message::CompactionSummary(_)
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_types::{
        BashExecutionMessage, BranchSummaryMessage, CompactionSummaryMessage, CustomMessage, SystemMessage,
        ThinkingContent, ToolCall, Usage, UserMessage,
    };

    use super::*;

    // ---- fixtures in Pi's shapes -------------------------------------------------------------------------------

    fn user(text: &str) -> Message {
        Message::User(UserMessage {
            content: UserContent::from(text),
            ..Default::default()
        })
    }

    fn call(id: &str, name: &str, args: Value) -> ContentBlock {
        ContentBlock::ToolCall(ToolCall::new(id, name, args))
    }

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            stop_reason: StopReason::Stop,
            ..Default::default()
        })
    }

    fn reply_text(text: &str) -> Message {
        assistant(vec![ContentBlock::text(text)])
    }

    fn with_stop(text: &str, stop_reason: StopReason) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason,
            ..Default::default()
        })
    }

    fn reply(id: &str, name: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![ContentBlock::text(text)],
            ..Default::default()
        })
    }

    /// One assistant turn making `calls`, each answered with `output`.
    fn answered(calls: &[(&str, &str, Value)], output: &str) -> Vec<Message> {
        let mut out = vec![assistant(
            calls
                .iter()
                .map(|(id, name, args)| call(id, name, args.clone()))
                .collect(),
        )];
        out.extend(calls.iter().map(|(id, name, _)| reply(id, name, output)));
        out
    }

    fn digest_of(messages: &[Message]) -> String {
        headless_summary(&HeadlessInput {
            dropped: messages,
            before_cut: &[],
            previous_summary: None,
            todo: None,
        })
    }

    /// The line of `text` that starts with `prefix`.
    fn line_starting<'t>(text: &'t str, prefix: &str) -> Option<&'t str> {
        text.lines().find(|l| l.starts_with(prefix))
    }

    fn usage_message(total: u64, text: &str, stop_reason: StopReason) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason,
            usage: Usage {
                total_tokens: total,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    fn compaction_summary(summary: &str) -> Message {
        Message::CompactionSummary(CompactionSummaryMessage {
            summary: summary.into(),
            ..Default::default()
        })
    }

    // ---- digest.ts ported ----------------------------------------------------------------------------------------

    #[test]
    fn digest_counts_what_was_dropped_lists_requests_and_tools() {
        let mut msgs = vec![user("fix the parser")];
        msgs.push(assistant(vec![
            ContentBlock::text("working"),
            call("t0", "read", json!({})),
            call("t1", "edit", json!({})),
            call("t2", "read", json!({})),
        ]));
        msgs.push(reply("t0", "read", "out"));
        msgs.push(reply("t1", "edit", "out"));
        msgs.push(reply("t2", "read", "out"));
        msgs.push(user("now the tests"));
        let text = digest_of(&msgs);
        assert!(
            text.starts_with(
                "Compacted without a model: 6 earlier messages were dropped (2 user requests, 3 tool results)."
            ),
            "{text}"
        );
        assert!(
            text.contains("User requests, oldest first:\n- fix the parser\n- now the tests"),
            "{text}"
        );
        assert!(text.contains("Tools used: read x2, edit x1."), "{text}");
    }

    #[test]
    fn digest_is_deterministic() {
        // Tools with equal counts are listed by name, whatever order they were counted in.
        let msgs = answered(
            &[
                ("1", "h", json!({})),
                ("2", "c", json!({})),
                ("3", "f", json!({})),
                ("4", "a", json!({})),
                ("5", "g", json!({})),
                ("6", "d", json!({})),
                ("7", "b", json!({})),
                ("8", "e", json!({})),
            ],
            "ok",
        );
        let text = digest_of(&msgs);
        assert!(
            text.contains("Tools used: a x1, b x1, c x1, d x1, e x1, f x1, g x1, h x1."),
            "{text}"
        );
    }

    #[test]
    fn long_requests_are_cut_to_one_line_and_the_newest_are_kept() {
        let long = "x".repeat(5000);
        let many: Vec<Message> = (0..200).map(|i| user(&format!("request {i} {long}"))).collect();
        let text = digest_of(&many);
        assert!(jlen(&text) <= DIGEST_LIMIT, "length {}", jlen(&text));
        assert!(!text.contains(&long), "a single long request is not copied whole");
        assert!(text.contains("- request 199 "), "the newest requests are kept");
        assert!(!text.contains("- request 0 "), "the oldest are dropped first");
        assert!(text.contains("User requests, oldest first ("), "{text}");
        assert!(text.contains(" oldest omitted):\n"), "{text}");
    }

    #[test]
    fn newest_requests_kept_budget_counts_the_omitted_ones() {
        let many: Vec<Message> = (0..100)
            .map(|i| user(&format!("req {i:03} {}", "y".repeat(100))))
            .collect();
        let text = digest_of(&many);
        let header = line_starting(&text, "User requests, oldest first").expect("header");
        let omitted: usize = header
            .split(['(', ' '])
            .find_map(|w| w.parse().ok())
            .expect("omitted count");
        let shown = text.lines().filter(|l| l.starts_with("- req ")).count();
        assert_eq!(shown + omitted, 100);
        assert!(text.contains("- req 099 "), "{text}");
    }

    #[test]
    fn an_earlier_summary_is_carried_in_cut_to_a_short_line() {
        let text = headless_summary(&HeadlessInput {
            dropped: &[user("next")],
            before_cut: &[],
            previous_summary: Some(&"older work ".repeat(100)),
            todo: None,
        });
        let line = line_starting(&text, "Earlier summary: older work").expect("line");
        assert!(jlen(line) <= 620, "{}", jlen(line));
    }

    #[test]
    fn an_empty_earlier_summary_is_not_carried() {
        let text = headless_summary(&HeadlessInput {
            dropped: &[user("next")],
            before_cut: &[],
            previous_summary: Some(""),
            todo: None,
        });
        assert!(!text.contains("Earlier summary"), "{text}");
    }

    #[test]
    fn no_messages_still_gives_a_valid_summary() {
        assert_eq!(
            digest_of(&[]),
            "Compacted without a model: 0 earlier messages were dropped (0 user requests, 0 tool results)."
        );
    }

    #[test]
    fn files_touched_and_last_bash_command_with_its_outcome() {
        let mut msgs = vec![user("bind strictly to port 8447")];
        msgs.extend(answered(
            &[("1", "read", json!({"path": "src/server.ts"}))],
            "PORT=3000",
        ));
        msgs.extend(answered(&[("2", "edit", json!({"path": "src/retry.ts"}))], "ok"));
        msgs.extend(answered(
            &[("3", "bash", json!({"command": "npm test"}))],
            "6 passing (120ms)",
        ));
        let text = digest_of(&msgs);
        assert!(
            text.contains("Files touched: src/server.ts (read), src/retry.ts (edit)."),
            "{text}"
        );
        assert!(text.contains("Last command: npm test -> 6 passing (120ms)"), "{text}");
    }

    #[test]
    fn files_are_listed_in_last_touched_order_with_their_actions() {
        let mut msgs = answered(&[("1", "read", json!({"path": "src/a.ts"}))], "x");
        msgs.extend(answered(&[("2", "edit", json!({"path": "src/a.ts"}))], "x"));
        msgs.extend(answered(&[("3", "read", json!({"path": "src/b.ts"}))], "x"));
        msgs.extend(answered(&[("4", "read", json!({"path": "src/a.ts"}))], "x"));
        let text = digest_of(&msgs);
        assert!(
            text.contains("Files touched: src/b.ts (read), src/a.ts (read,edit)."),
            "{text}"
        );
    }

    #[test]
    fn only_the_last_fifteen_files_are_listed() {
        let mut msgs = Vec::new();
        for i in 0..20 {
            let id = format!("r{i}");
            let path = format!("src/f{i}.ts");
            msgs.extend(answered(&[(id.as_str(), "read", json!({"path": path}))], "x"));
        }
        let text = digest_of(&msgs);
        assert!(text.contains("src/f5.ts (read)"), "{text}");
        assert!(!text.contains("src/f4.ts"), "{text}");
    }

    #[test]
    fn a_cancelled_turn_lists_unanswered_calls_as_cancelled_and_not_done() {
        let msgs = vec![
            user("Move the retry client to the new port and run the tests."),
            assistant(vec![
                ContentBlock::text("Reading."),
                call("a", "read", json!({"path": "src/retry.ts"})),
                call("b", "bash", json!({"command": "npm test"})),
            ]),
            reply("a", "read", "export const retry = 3;"),
            reply("b", "bash", "1 failing: retry.test.ts"),
            assistant(vec![
                call("c", "write", json!({"path": "src/retry.ts"})),
                call("d", "bash", json!({"command": "npm run build"})),
                call("e", "read", json!({"path": "src/server.ts"})),
            ]),
            user("Stop. Do not change anything, just tell me where you are."),
        ];
        assert_eq!(
            digest_of(&msgs),
            [
                "Compacted without a model: 6 earlier messages were dropped (2 user requests, 2 tool results).",
                "User requests, oldest first:",
                "- Move the retry client to the new port and run the tests.",
                "- Stop. Do not change anything, just tell me where you are.",
                "Files touched: src/retry.ts (read).",
                "Cancelled with no result (not done): write src/retry.ts, bash \"npm run build\", read src/server.ts.",
                "Last command: npm test -> 1 failing: retry.test.ts",
                "Tools used: bash x1, read x1.",
            ]
            .join("\n")
        );
    }

    #[test]
    fn a_cancelled_bash_does_not_replace_the_last_command_and_its_outcome() {
        let mut msgs = answered(
            &[("b", "bash", json!({"command": "npm test"}))],
            "1 failing: retry.test.ts",
        );
        msgs.push(assistant(vec![call("d", "bash", json!({"command": "npm run build"}))]));
        let text = digest_of(&msgs);
        assert!(
            text.contains("Last command: npm test -> 1 failing: retry.test.ts\n"),
            "{text}"
        );
    }

    #[test]
    fn a_turn_with_no_results_at_all_is_all_cancelled() {
        let text = digest_of(&[user("write it"), assistant(vec![call("w", "write", json!({}))])]);
        assert!(!text.contains("Files touched"), "{text}");
        assert!(!text.contains("Tools used"), "{text}");
        assert!(!text.contains("Last command"), "{text}");
        assert!(text.ends_with("Cancelled with no result (not done): write."), "{text}");
    }

    #[test]
    fn many_cancelled_calls_are_capped_and_counted() {
        let calls: Vec<ContentBlock> = (0..20)
            .map(|i| call(&format!("w{i}"), "write", json!({"path": format!("src/f{i}.ts")})))
            .collect();
        let text = digest_of(&[assistant(calls)]);
        assert!(
            text.ends_with("Cancelled with no result (not done): write src/f5.ts, write src/f6.ts, write src/f7.ts, write src/f8.ts, write src/f9.ts, write src/f10.ts, write src/f11.ts, write src/f12.ts, write src/f13.ts, write src/f14.ts, write src/f15.ts, write src/f16.ts, write src/f17.ts, write src/f18.ts, write src/f19.ts (5 earlier omitted)."),
            "{text}"
        );
        assert!(!text.contains("src/f4.ts"), "{text}");
    }

    #[test]
    fn tools_are_sorted_by_count_then_name() {
        let msgs = answered(
            &[
                ("1", "read", json!({})),
                ("2", "read", json!({})),
                ("3", "read", json!({})),
                ("4", "bash", json!({})),
                ("5", "bash", json!({})),
                ("6", "grep", json!({})),
                ("7", "grep", json!({})),
                ("8", "edit", json!({})),
            ],
            "ok",
        );
        assert!(digest_of(&msgs).contains("Tools used: read x3, bash x2, grep x2, edit x1."));
    }

    #[test]
    fn a_long_command_is_cut_to_the_command_limit() {
        let cmd = format!("echo {}", "x".repeat(200));
        let msgs = answered(&[("1", "bash", json!({"command": cmd}))], "ok");
        let cut = format!("{}…", &cmd[..CMD_LIMIT - 1]);
        let text = digest_of(&msgs);
        assert!(text.contains(&format!("Last command: {cut} -> ok")), "{text}");
    }

    #[test]
    fn one_line_collapses_space_and_cuts_by_utf16_units() {
        assert_eq!(one_line("a   b\n\tc ", LINE_LIMIT), "a b c");
        let cut = one_line(&"x".repeat(200), CMD_LIMIT);
        assert_eq!(jlen(&cut), CMD_LIMIT);
        assert!(cut.ends_with('…'));
        // Each emoji is 2 UTF-16 units: a limit of 10 keeps 9 units (4 emoji) and the ellipsis.
        assert_eq!(one_line(&"😀".repeat(70), 10), "😀😀😀😀…");
    }

    #[test]
    fn a_summary_with_notes_appends_them_after_a_blank_line() {
        let before = vec![user("plan"), reply_text("Plan:\n1. Read the config\n2. Run the tests")];
        let text = headless_summary(&HeadlessInput {
            dropped: &[user("go")],
            before_cut: &before,
            previous_summary: None,
            todo: None,
        });
        assert!(text.contains("\n\n[Assistant Notes]\n"), "{text}");
        assert!(text.ends_with("  - Run the tests"), "{text}");
    }

    #[test]
    fn nothing_to_note_leaves_the_digest_alone() {
        let text = headless_summary(&HeadlessInput {
            dropped: &[user("hi")],
            before_cut: &[],
            previous_summary: None,
            todo: None,
        });
        assert_eq!(
            text,
            "Compacted without a model: 1 earlier messages were dropped (1 user requests, 0 tool results).\nUser requests, oldest first:\n- hi"
        );
    }

    // ---- notes.ts ported -----------------------------------------------------------------------------------------

    /// A session: turn 1 plans and decides; turn 2 has an errored reply and a fenced block; the kept tail is not passed.
    fn session_before_cut() -> Vec<Message> {
        vec![
            user("plan the port move"),
            reply_text(
                "Plan:\n1. Read server config\n2. Change the bind port to 8447\n3. Run the tests\n- Keep PORT env override for tests only\n\n**Decision**: bind strictly to 8447 and fail fast if the port is taken, no fallback port.",
            ),
            user("go"),
            Message::Assistant(AssistantMessage {
                content: vec![
                    ContentBlock::Thinking(ThinkingContent {
                        thinking: "private reasoning".into(),
                        ..Default::default()
                    }),
                    ContentBlock::text(
                        "Server bound to 8447 and fails fast when the port is taken. Next: retry client, then tests.\n- Keep PORT env override for tests only\n- Do not touch the Docker compose file\n```\n- this list line is code\n```",
                    ),
                ],
                stop_reason: StopReason::Stop,
                ..Default::default()
            }),
            with_stop("The server now binds\n- Errored list item", StopReason::Error),
        ]
    }

    const TODO: &str = "[x] #1 Read server config\n[x] #2 Bind to 8447\n[~] #3 Update retry client\n[ ] #4 Run tests";

    #[test]
    fn notes_carry_the_todo_list_verbatim_and_the_decisions_newest_turn_first() {
        let notes = build_notes(&session_before_cut(), Some(TODO));
        assert!(notes.starts_with(&format!("{NOTES_HEADER}\n")), "{notes}");
        assert!(notes.contains(&format!("Todo list (latest state):\n{TODO}")), "{notes}");
        let turn2 =
            notes.find("- Server bound to 8447 and fails fast when the port is taken. Next: retry client, then tests.");
        let turn1 =
            notes.find("- Plan: Decision: bind strictly to 8447 and fail fast if the port is taken, no fallback port.");
        assert!(
            turn2.is_some() && turn1.is_some() && turn1 > turn2,
            "newest turn first: {notes}"
        );
        for item in [
            "Keep PORT env override for tests only",
            "Do not touch the Docker compose file",
            "Read server config",
            "Change the bind port to 8447",
            "Run the tests",
        ] {
            assert!(
                notes.contains(&format!("  - {item}")),
                "keeps list item {item}: {notes}"
            );
        }
        assert_eq!(
            notes.matches("Keep PORT env override for tests only").count(),
            1,
            "deduped across turns"
        );
        assert!(!notes.contains("private reasoning"), "thinking is not kept");
        assert!(
            !notes.contains("this list line is code"),
            "list lines inside code fences are not kept"
        );
        assert!(!notes.contains("The server now binds"), "errored replies are not kept");
        assert!(
            !notes.contains("Errored list item"),
            "errored replies' lists are not kept"
        );
        assert!(jlen(&notes) <= NOTES_LIMIT);
    }

    #[test]
    fn notes_are_deterministic() {
        assert_eq!(
            build_notes(&session_before_cut(), Some(TODO)),
            build_notes(&session_before_cut(), Some(TODO))
        );
    }

    #[test]
    fn nothing_to_note_gives_an_empty_string() {
        assert_eq!(build_notes(&[], None), "");
        assert_eq!(build_notes(&[user("hi")], None), "");
        assert_eq!(build_notes(&[], Some("")), "");
    }

    #[test]
    fn many_turns_stay_under_the_notes_limit_and_the_newest_are_kept() {
        let mut msgs = Vec::new();
        for i in 0..300 {
            msgs.push(user(&format!("request {i}")));
            msgs.push(reply_text(&format!(
                "Conclusion {i}: {}\n- item {i}a\n- item {i}b",
                "detail ".repeat(60)
            )));
        }
        let notes = build_notes(&msgs, None);
        assert!(jlen(&notes) <= NOTES_LIMIT, "length {}", jlen(&notes));
        assert!(notes.contains("- Conclusion 299: "), "{notes}");
        assert!(notes.contains("  - item 299a"), "{notes}");
        assert!(!notes.contains("Conclusion 0: "), "{notes}");
    }

    #[test]
    fn a_long_todo_list_is_cut_at_item_boundaries_and_counted() {
        let todo: Vec<String> = (1..=60)
            .map(|i| format!("[ ] #{i} step number {i} of the long plan"))
            .collect();
        let notes = build_notes(&[], Some(&todo.join("\n")));
        assert!(
            notes.starts_with("[Assistant Notes]\nTodo list (latest state):\n[ ] #1 step number 1 of the long plan\n"),
            "{notes}"
        );
        let more = notes.lines().find(|l| l.starts_with("(+")).expect("count line");
        assert!(more.ends_with(" more items)"), "{more}");
        let shown = notes.lines().filter(|l| l.starts_with("[ ] #")).count();
        let left: usize = more[2..more.find(' ').expect("space")].parse().expect("count");
        assert_eq!(shown + left, 60);
        assert!(jlen(&notes) <= NOTES_LIMIT);
    }

    #[test]
    fn list_items_take_bullets_and_numbered_steps_bold_stripped_and_skip_code() {
        assert_eq!(
            list_items("Intro\n- **a**\n* b\n2) c\n10. d\n```\n- no\n```\nplain"),
            vec!["a", "b", "c", "d"]
        );
        // Four digits are not a number marker, a bullet needs a space after it, six spaces of indent are allowed, seven are not.
        assert_eq!(
            list_items("1234. four digits\n-nospace\n      - six spaces\n       - seven spaces"),
            vec!["six spaces"]
        );
    }

    // ---- pi token estimates --------------------------------------------------------------------------------------

    #[test]
    fn message_tokens_count_utf16_units_and_round_up() {
        assert_eq!(pi_message_tokens(&user("abcde")), 2);
        // Three emoji are 6 UTF-16 units (JS length): ceil(6 / 4) = 2, not 1 from the char count.
        assert_eq!(pi_message_tokens(&user("😀😀😀")), 2);
        assert_eq!(pi_message_tokens(&user("")), 0);
    }

    #[test]
    fn message_tokens_count_images_as_4800_chars_and_each_kind_as_pi() {
        let image = Message::User(UserMessage {
            content: UserContent::Blocks(vec![ContentBlock::image("AAAA", "image/png")]),
            ..Default::default()
        });
        assert_eq!(pi_message_tokens(&image), 1200);
        let tool_call = assistant(vec![
            ContentBlock::text("abcd"),
            ContentBlock::Thinking(ThinkingContent {
                thinking: "abcd".into(),
                ..Default::default()
            }),
            call("c", "read", json!({"path": "a"})),
        ]);
        // 4 + 4 + (name 4 + `{"path":"a"}` 12) = 24 chars.
        assert_eq!(pi_message_tokens(&tool_call), 6);
        let bash = Message::BashExecution(BashExecutionMessage {
            command: "ls".into(),
            output: "abcd".into(),
            ..Default::default()
        });
        assert_eq!(pi_message_tokens(&bash), 2);
        let custom = Message::Custom(CustomMessage {
            custom_type: "x".into(),
            content: UserContent::from("abcdefgh"),
            ..Default::default()
        });
        assert_eq!(pi_message_tokens(&custom), 2);
        let branch = Message::BranchSummary(BranchSummaryMessage {
            summary: "abcdefgh".into(),
            ..Default::default()
        });
        assert_eq!(pi_message_tokens(&branch), 2);
        assert_eq!(pi_message_tokens(&compaction_summary("abcdefgh")), 2);
    }

    #[test]
    fn system_counts_content_sections_and_tools_added() {
        let mut extra = Extra::new();
        extra.insert("sections".into(), json!({"a": "abcdefgh"}));
        extra.insert("toolsAdded".into(), json!(["abcdefgh"]));
        let system = Message::System(SystemMessage {
            content: UserContent::from("abcd"),
            extra,
            ..Default::default()
        });
        // 4 + 8 + len(`["abcdefgh"]`) 12 = 24 chars; without any one part the count is lower.
        assert_eq!(pi_message_tokens(&system), 6);
    }

    #[test]
    fn context_tokens_ignore_usage_from_before_a_compaction() {
        let msgs = vec![
            usage_message(5000, &"x".repeat(40), StopReason::Stop),
            compaction_summary(&"y".repeat(40)),
            user("z".repeat(8).as_str()),
        ];
        // No usage after the compaction: a full estimate, 10 + 10 + 2.
        assert_eq!(pi_context_tokens(&msgs), 22);
    }

    #[test]
    fn context_tokens_use_usage_after_the_compaction_plus_the_trailing_estimate() {
        let msgs = vec![
            usage_message(5000, &"x".repeat(40), StopReason::Stop),
            compaction_summary(&"y".repeat(40)),
            usage_message(1000, &"x".repeat(40), StopReason::Stop),
            user("z".repeat(8).as_str()),
        ];
        assert_eq!(pi_context_tokens(&msgs), 1002);
    }

    #[test]
    fn context_tokens_skip_aborted_and_errored_usage() {
        let msgs = vec![
            usage_message(100, "aaaa", StopReason::Stop),
            usage_message(9999, "bbbb", StopReason::Error),
            usage_message(9999, "cccc", StopReason::Aborted),
        ];
        // The usage source is the first message (100); the two after it add 1 token each.
        assert_eq!(pi_context_tokens(&msgs), 102);
    }

    #[test]
    fn context_tokens_without_usage_are_a_full_estimate() {
        let msgs = vec![user("aaaa"), reply_text("bbbbbbbb")];
        assert_eq!(pi_context_tokens(&msgs), 3);
    }

    #[test]
    fn context_tokens_fall_back_to_the_components_when_the_total_is_zero() {
        let msgs = vec![Message::Assistant(AssistantMessage {
            content: vec![],
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 10,
                output: 5,
                cache_read: 3,
                cache_write: 2,
                total_tokens: 0,
                ..Default::default()
            },
            ..Default::default()
        })];
        assert_eq!(pi_context_tokens(&msgs), 20);
    }

    // ---- cut point -----------------------------------------------------------------------------------------------

    #[test]
    fn the_cut_is_never_a_tool_result() {
        let big = "b".repeat(1000);
        let msgs = vec![
            user(&big),
            assistant(vec![call("1", "read", json!({"path": "a"}))]),
            reply("1", "read", &big),
            reply_text(&big),
            assistant(vec![call("2", "bash", json!({"command": "x"}))]),
            reply("2", "bash", &big),
            user(&big),
            assistant(vec![ContentBlock::text(&big)]),
            reply("3", "read", &big),
        ];
        for keep in (0..=40).map(|k| k * 1000) {
            let cut = pi_cut_index(&msgs, keep);
            assert!(cut < msgs.len(), "keep {keep}: cut {cut}");
            assert!(
                !matches!(msgs[cut], Message::ToolResult(_)),
                "keep {keep}: cut {cut} is a tool result"
            );
        }
    }

    #[test]
    fn a_single_prompt_then_a_long_tool_loop_cuts_at_an_assistant_inside_the_loop() {
        // One user prompt, then 30 tool rounds of 100 tokens per message: indices 1..=60, assistant at odd indices.
        let mut msgs = vec![user("prompt")];
        for k in 0..30 {
            msgs.push(assistant(vec![
                ContentBlock::text("a".repeat(400)),
                call(&format!("c{k}"), "read", json!({"path": "a"})),
            ]));
            msgs.push(reply(&format!("c{k}"), "read", &"r".repeat(400)));
        }
        let keep = 1000;
        let cut = pi_cut_index(&msgs, keep);
        assert_eq!(cut, 51, "ten messages of 100 tokens reach 1000 from the end");
        assert!(matches!(msgs[cut], Message::Assistant(_)));
        assert!(cut > 0);
        let tail: usize = msgs[cut..].iter().map(pi_message_tokens).sum();
        let after: usize = msgs[cut + 1..].iter().map(pi_message_tokens).sum();
        assert!(tail >= keep && after < keep, "tail {tail}, after {after}");
    }

    #[test]
    fn no_valid_cut_point_gives_zero() {
        let msgs = vec![reply("1", "read", "x"), Message::System(SystemMessage::default())];
        assert_eq!(pi_cut_index(&msgs, 10), 0);
        assert_eq!(pi_cut_index(&[], 10), 0);
    }

    #[test]
    fn when_the_total_stays_under_keep_the_first_valid_point_is_the_cut() {
        let msgs = vec![
            Message::System(SystemMessage {
                content: UserContent::from("sys"),
                ..Default::default()
            }),
            reply("1", "read", "tool"),
            user("ab"),
            reply_text("cd"),
        ];
        assert_eq!(pi_cut_index(&msgs, 10_000), 2);
    }

    #[test]
    fn past_the_threshold_with_no_valid_point_after_it_the_last_valid_point_is_the_cut() {
        let msgs = vec![
            user(&"a".repeat(400)),
            reply_text(&"b".repeat(40)),
            reply("1", "read", &"c".repeat(4000)),
        ];
        // From the end the tool result alone passes 500 tokens; no valid point is at or after it, so the last one (1).
        assert_eq!(pi_cut_index(&msgs, 500), 1);
    }

    #[test]
    fn keep_tokens_is_pi_keep_recent_tokens() {
        assert_eq!(KEEP_TOKENS, 20_000);
    }

    // ---- mutation gaps: budget and parser boundaries -------------------------------------------------------------

    fn digest_budget(user_requests: usize) -> i64 {
        let head = format!(
            "Compacted without a model: 1 earlier messages were dropped ({user_requests} user requests, 0 tool results)."
        );
        let placeholder = format!("User requests, oldest first ({user_requests} oldest omitted):");
        signed(DIGEST_LIMIT) - signed(jlen(&format!("{head}\n{placeholder}"))) - 1
    }

    #[test]
    fn a_request_line_that_exactly_fits_the_digest_budget_is_kept() {
        let request = "x".repeat(usize::try_from(digest_budget(1)).unwrap() - 3);
        let tally = Tally {
            requests: vec![request.clone()],
            ..Default::default()
        };
        let text = tally.render(1, None);
        assert!(text.lines().any(|l| l == format!("- {request}")), "{text}");
        assert!(!text.contains("oldest omitted"), "{text}");
    }

    #[test]
    fn one_unit_over_the_digest_budget_drops_the_oldest_request() {
        let request = "y".repeat(usize::try_from(digest_budget(1)).unwrap() - 2);
        let tally = Tally {
            requests: vec![request.clone()],
            ..Default::default()
        };
        let text = tally.render(1, None);
        assert!(!text.contains(&request), "{text}");
        assert!(
            text.contains("User requests, oldest first (1 oldest omitted):"),
            "{text}"
        );
    }

    #[test]
    fn the_digest_budget_shrinks_by_each_kept_request() {
        // Five requests of 1.5 KB against the 4000 budget: the newest two fit.
        let long = "z".repeat(1500);
        let tally = Tally {
            requests: ["a", "b", "c", "d", "e"].map(|tag| format!("{long}{tag}")).to_vec(),
            ..Default::default()
        };
        let text = tally.render(1, None);
        let kept: Vec<&str> = text.lines().filter(|l| l.starts_with("- zzz")).collect();
        assert_eq!(kept, [format!("- {long}d"), format!("- {long}e")], "{text}");
        assert!(text.contains("(3 oldest omitted)"), "{text}");
    }

    #[test]
    fn a_list_marker_needs_its_space_even_when_the_item_is_empty() {
        assert_eq!(list_item("-nospace"), None);
        assert_eq!(list_item("- "), None);
        assert_eq!(list_item("1.nospace"), None);
        assert_eq!(list_item("- item"), Some("item"));
    }

    #[test]
    fn a_code_fence_hides_its_lines_from_the_head() {
        assert_eq!(head_line("Intro\n```\ncode line\n```\nAfter"), "Intro After");
    }

    #[test]
    fn a_turn_with_only_prose_or_only_items_is_kept() {
        let mut turns = Vec::new();
        let mut prose = vec!["plain prose".to_owned()];
        close_turn(&mut prose, &mut turns);
        let mut items = vec!["- only an item".to_owned()];
        close_turn(&mut items, &mut turns);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].head, "plain prose");
        assert_eq!(turns[0].items, Vec::<String>::new());
        assert_eq!(turns[1].head, "");
        assert_eq!(turns[1].items, ["only an item"]);
    }

    #[test]
    fn the_todo_block_keeps_a_line_that_exactly_fills_the_limit() {
        let exact = "x".repeat(TODO_LIMIT - 1);
        let text = todo_block(Some(&exact)).expect("a todo block");
        assert!(text.ends_with(&exact), "{text}");
        assert!(!text.contains("more items"), "{text}");
    }

    #[test]
    fn the_todo_block_counts_a_line_that_does_not_fit() {
        let first = "a".repeat(499);
        let second = "b".repeat(100);
        let text = todo_block(Some(&format!("{first}\n{second}"))).expect("a todo block");
        assert!(!text.contains(&second), "{text}");
        assert!(text.ends_with("(+1 more items)"), "{text}");
    }

    #[test]
    fn the_todo_block_does_not_count_omitted_items_when_all_fit() {
        let text = todo_block(Some("short line")).expect("a todo block");
        assert!(!text.contains("more items"), "{text}");
    }

    #[test]
    fn js_truthiness_matches_javascript() {
        for (value, want) in [
            (json!(null), false),
            (json!(false), false),
            (json!(0), false),
            (json!(0.0), false),
            (json!(""), false),
            (json!(true), true),
            (json!(1), true),
            (json!(-1.5), true),
            (json!("x"), true),
            (json!([]), true),
            (json!({}), true),
        ] {
            assert_eq!(truthy(&value), want, "{value}");
        }
    }

    #[test]
    fn a_bash_message_counts_its_command_and_its_output_together() {
        let bash = Message::BashExecution(BashExecutionMessage {
            command: "abcd".into(),
            output: "abcdefgh".into(),
            ..Default::default()
        });
        assert_eq!(pi_message_tokens(&bash), 3);
    }

    /// Notes over six turns with a 200-unit conclusion each, after an oldest one of `oldest` units.
    fn notes_after_six_turns(oldest: usize) -> String {
        let mut msgs = vec![user("start"), reply_text(&"z".repeat(oldest))];
        for letter in ["a", "b", "c", "d", "e", "f"] {
            msgs.push(user("go on"));
            msgs.push(reply_text(&letter.repeat(200)));
        }
        build_notes(&msgs, None)
    }

    #[test]
    fn a_decision_that_exactly_fills_the_notes_budget_is_kept_and_one_unit_more_drops_it() {
        // Header 17, title 50 and six lines of 203 (bullet, text, newline) leave the oldest line 213 units.
        let fits = notes_after_six_turns(210);
        assert!(fits.ends_with(&format!("\n- {}", "z".repeat(210))), "{fits}");
        assert_eq!(jlen(&fits), 1499);
        let over = notes_after_six_turns(211);
        assert!(over.ends_with(&format!("\n- {}", "a".repeat(200))), "{over}");
    }
}
