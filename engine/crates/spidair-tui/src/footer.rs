//! The status lines below the editor, in the look of spidair's `status-line` extension: items joined by the glyph set's separator,
//! each line dropping its least important items first when the terminal is narrow, never wrapping.
//!
//! Line 1: model and thinking level, provider, folder, git branch, session name, cost.
//! Line 2: context use, background jobs, tokens in/out, cache reads/writes, extension statuses (Pi `setStatus`).
//! An extension may replace both lines (Pi `setFooter`) with [`Footer::set_override`].
//! With the prompt frame on the editor ([`Footer::set_native`]) the two lines are replaced by the frame's borders, which
//! carry the jobs; only the plan badge, the budget line and the extension statuses remain, on one line.

use std::collections::BTreeMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::{Map, Value};
use spidair_types::{
    AgentEvent, AssistantEvent, ContentBlock, Extra, Message, StopReason, SystemMessage, Usage, UserContent,
};
use unicode_width::UnicodeWidthStr;

use crate::component::Component;
use crate::prompt_frame::icons::{Glyphs, IconMode, glyphs};
use crate::theme::{Theme, Token};

/// The separator between items: the glyph set's, with a space either side.
fn separator(g: &Glyphs) -> String {
    format!(" {} ", g.separator)
}

/// What the footer shows. The app updates it from session and agent events.
#[derive(Debug, Clone, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts the footer shows, each read by name"
)]
pub struct FooterData {
    /// Plan mode is on: the footer shows the `PLAN` badge.
    pub plan: bool,
    /// Working directory as displayed (the app shortens the home directory to `~`).
    pub cwd: String,
    /// Current git branch.
    pub git_branch: Option<String>,
    /// Session name (Pi `/name`).
    pub session_name: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Provider of the model.
    pub provider: Option<String>,
    /// Thinking level (`off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`); `None` when the model does not
    /// reason.
    pub thinking_level: Option<String>,
    /// Tokens in the context (Pi's context estimate): `context_base` plus `context_trailing`, or the whole estimate
    /// ([`FooterData::context_messages`] and [`FooterData::context_system`]) when there is no usage or a context
    /// edit or compaction follows it. Only finished messages count, so a streaming answer does not change it; `None`
    /// when unknown.
    pub context_used: Option<u64>,
    /// Usage tokens of the last message whose usage counts for the context (a finished answer that did not fail or
    /// stop short); `None` before one.
    pub context_base: Option<u64>,
    /// Estimated tokens of the messages after `context_base` (all messages while there is none).
    pub context_trailing: u64,
    /// A context edit or a compaction follows the last usable usage on the session path (the app asks
    /// `Session::context_edit_follows_usage`): the context is then estimated whole, as Pi's
    /// `estimateProjectedContextTokens` does.
    pub context_edited: bool,
    /// Estimated tokens of the messages other than the system message, in the whole-context estimate.
    pub context_messages: u64,
    /// Estimated tokens of the system message of the context (the system messages merged, as Pi's
    /// `getCurrentSystemMessage`), in the whole-context estimate.
    pub context_system: u64,
    /// Context window of the model; 0 hides the context item.
    pub context_window: u64,
    /// Input tokens of the session.
    pub tokens_in: u64,
    /// Output tokens of the session.
    pub tokens_out: u64,
    /// Cache reads of the session.
    pub cache_read: u64,
    /// Cache writes of the session.
    pub cache_write: u64,
    /// Cost of the session in dollars.
    pub cost: f64,
    /// Running background jobs.
    pub jobs: usize,
    /// Extension statuses by key (Pi `setStatus`), shown in key order.
    pub statuses: BTreeMap<String, String>,
    /// Provider usage text (the host's `footer_text`); the prompt frame shows it when set.
    pub usage: Option<String>,
    /// Usage wait note (the host's `usage_wait_note`); the prompt frame shows it when set.
    pub wait_note: Option<String>,
    /// The session is not being saved (its file is gone, takes no writes or is read-only): the prompt frame says so for
    /// as long as it lasts.
    pub not_saved: bool,
    /// A resume after a usage limit is planned while the agent is idle: one Esc at the empty prompt cancels it.
    pub resume_pending: bool,
    /// Active subagent runs (the host's registry); the prompt frame shows the swarm count when above zero.
    pub swarm: usize,
    /// The current model's runtime state when it is a local one (llama-swap's `starting` or `stopping`, from the
    /// host's `GET /running`): the prompt frame's state item says so instead of the model looking idle. `None` for a
    /// state that is not shown (ready, or a provider without one).
    pub model_state: Option<crate::prompt_frame::ModelState>,
    /// Usage of the assistant message streaming now, as last counted from its `usage` events; `None` between
    /// messages. The stream's usage is cumulative per message, so [`FooterData::add_event`] adds only the change
    /// and the final `message_end` replaces the live value without counting the message twice.
    pub streaming: Option<Usage>,
}

impl FooterData {
    /// Adds the usage of an agent event. Streamed usage (`usage` stream events) updates the totals live; a finished
    /// assistant message settles them to its final usage. True when the values changed.
    pub fn add_event(&mut self, event: &AgentEvent) -> bool {
        match event {
            AgentEvent::MessageStart { message } if matches!(message.as_ref(), Message::Assistant(_)) => {
                // A message that never ended keeps the usage it reported; the next one starts from nothing.
                self.streaming = None;
                false
            }
            AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::Usage { usage },
            } => {
                if self.streaming.as_ref() == Some(usage) {
                    return false;
                }
                let counted = self.streaming.replace(usage.clone()).unwrap_or_default();
                self.move_totals(&counted, usage);
                true
            }
            AgentEvent::MessageEnd { message } => {
                let Message::Assistant(m) = message.as_ref() else {
                    // Another message (the user's, a tool result) changes the context estimate only.
                    let before = self.context_used;
                    self.settle_context(message);
                    return self.context_used != before;
                };
                let counted = self.streaming.take().unwrap_or_default();
                self.move_totals(&counted, &m.usage);
                self.settle_context(message);
                true
            }
            _ => false,
        }
    }

    /// Counts one message of a resumed context: an assistant message's totals, and its part of the context.
    pub fn add_message(&mut self, message: &Message) {
        if let Message::Assistant(m) = message {
            self.move_totals(&Usage::default(), &m.usage);
        }
        self.settle_context(message);
    }

    /// Replaces the context with `messages` (the agent's messages after a compaction, or at a run's end). The
    /// caller then sets [`FooterData::set_context_edited`] from the session.
    pub fn set_context(&mut self, messages: &[Message]) {
        self.context_base = None;
        self.context_trailing = 0;
        self.context_edited = false;
        self.context_messages = 0;
        self.context_system = 0;
        for message in messages {
            self.settle_context(message);
        }
        self.context_system = current_system_tokens(messages);
        self.context_used = Some(self.context_in_use());
    }

    /// Sets whether a context edit or compaction follows the last usable usage (see [`FooterData::context_edited`]).
    pub fn set_context_edited(&mut self, edited: bool) {
        self.context_edited = edited;
        if self.context_used.is_some() {
            self.context_used = Some(self.context_in_use());
        }
    }

    /// Counts `message` in the context, as Pi's `estimateContextTokens` does: a usable assistant usage restarts the
    /// count, any other message adds its estimate.
    fn settle_context(&mut self, message: &Message) {
        let tokens = estimate_tokens(message);
        match message {
            // The system messages of the context are merged by `set_context`; one arriving alone is its estimate.
            Message::System(_) => self.context_system = tokens,
            _ => self.context_messages += tokens,
        }
        match context_usage(message) {
            Some(used) => {
                self.context_base = Some(used);
                self.context_trailing = 0;
                // A usage after the last edit or compaction: the count starts from it again.
                self.context_edited = false;
            }
            None => self.context_trailing += tokens,
        }
        self.context_used = Some(self.context_in_use());
    }

    /// The context in use: the usage and what follows it, or the whole estimate when there is no usage or an edit or
    /// compaction follows it (Pi's `estimateProjectedContextTokens`).
    fn context_in_use(&self) -> u64 {
        match self.context_base {
            Some(base) if !self.context_edited => base + self.context_trailing,
            _ => self.context_system + self.context_messages,
        }
    }

    /// Replaces the `old` usage of a message in the totals with its `new` usage; the context in use is `new`'s total.
    fn move_totals(&mut self, old: &Usage, new: &Usage) {
        self.tokens_in = self.tokens_in.saturating_sub(old.input) + new.input;
        self.tokens_out = self.tokens_out.saturating_sub(old.output) + new.output;
        self.cache_read = self.cache_read.saturating_sub(old.cache_read) + new.cache_read;
        self.cache_write = self.cache_write.saturating_sub(old.cache_write) + new.cache_write;
        self.cost += new.cost.total - old.cost.total;
    }
}

/// Characters of an image in the context estimate (Pi's `ESTIMATED_IMAGE_CHARS`).
const ESTIMATED_IMAGE_CHARS: u64 = 4800;

/// The tokens of a message's usage when it counts for the context (Pi's `getAssistantUsage`): an answer that was not
/// aborted or failed, with tokens. Its total is the reported total, or the sum of its parts when none is reported.
fn context_usage(message: &Message) -> Option<u64> {
    let Message::Assistant(m) = message else {
        return None;
    };
    if matches!(m.stop_reason, StopReason::Aborted | StopReason::Error) {
        return None;
    }
    let u = &m.usage;
    let tokens = if u.total_tokens > 0 {
        u.total_tokens
    } else {
        u.input + u.output + u.cache_read + u.cache_write
    };
    (tokens > 0).then_some(tokens)
}

/// Pi's `estimateTokens`: the characters of a message's text (UTF-16 units, as JavaScript counts them), a quarter of
/// them rounded up.
fn estimate_tokens(message: &Message) -> u64 {
    let chars = match message {
        Message::User(m) => user_chars(&m.content),
        Message::System(m) => user_chars(&m.content) + extra_chars(&m.extra),
        Message::Custom(m) => user_chars(&m.content),
        Message::ToolResult(m) => blocks_chars(&m.content),
        Message::Assistant(m) => m
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text(t) => utf16_len(&t.text),
                ContentBlock::Thinking(t) => utf16_len(&t.thinking),
                ContentBlock::ToolCall(c) => utf16_len(&c.name) + utf16_len(&c.arguments.to_string()),
                _ => 0,
            })
            .sum(),
        Message::BashExecution(m) => utf16_len(&m.command) + utf16_len(&m.output),
        Message::BranchSummary(m) => utf16_len(&m.summary),
        Message::CompactionSummary(m) => utf16_len(&m.summary),
        Message::Other(_) => 0,
    };
    chars.div_ceil(4)
}

fn user_chars(content: &UserContent) -> u64 {
    match content {
        UserContent::Text(text) => utf16_len(text),
        UserContent::Blocks(blocks) => blocks_chars(blocks),
    }
}

fn blocks_chars(blocks: &[ContentBlock]) -> u64 {
    blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text(t) => utf16_len(&t.text),
            ContentBlock::Image(_) => ESTIMATED_IMAGE_CHARS,
            _ => 0,
        })
        .sum()
}

/// Characters of a system message's sections and added tools (its `sections` and `toolsAdded` fields).
fn extra_chars(extra: &Extra) -> u64 {
    let sections = extra.get("sections").and_then(Value::as_object).map_or(0, |sections| {
        sections.values().filter_map(Value::as_str).map(utf16_len).sum()
    });
    let tools = extra.get("toolsAdded").map_or(0, |tools| utf16_len(&tools.to_string()));
    sections + tools
}

/// Applies a `sections` patch: `null` removes a section, anything else sets it.
fn patch_sections(sections: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (name, value) in patch {
        sections.remove(name);
        if !value.is_null() {
            sections.insert(name.clone(), value.clone());
        }
    }
}

/// Pi's `getCurrentSystemMessage` estimate: the system messages of `messages` merged (texts joined by a blank line,
/// sections patched by name, tools added and removed by name), estimated as one message.
fn current_system_tokens(messages: &[Message]) -> u64 {
    let mut texts = Vec::new();
    let mut sections = Map::new();
    let mut tools: Vec<(String, Value)> = Vec::new();
    let mut merged = Extra::new();
    for message in messages {
        let Message::System(m) = message else { continue };
        let text = m.content.text();
        if !text.is_empty() {
            texts.push(text);
        }
        if let Some(patch) = m.extra.get("sections").and_then(Value::as_object) {
            patch_sections(&mut sections, patch);
        }
        let named = |key: &str| m.extra.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let name_of = |t: &Value| t.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
        for t in named("toolsRemoved") {
            tools.retain(|(n, _)| *n != name_of(&t));
        }
        for t in named("toolsAdded") {
            let name = name_of(&t);
            tools.retain(|(n, _)| *n != name);
            tools.push((name, t));
        }
    }
    if !sections.is_empty() {
        merged.insert("sections".into(), Value::Object(sections));
    }
    if !tools.is_empty() {
        merged.insert("toolsAdded".into(), tools.into_iter().map(|(_, t)| t).collect());
    }
    let merged = SystemMessage {
        content: UserContent::Text(texts.join("\n\n")),
        timestamp: 0,
        extra: merged,
    };
    estimate_tokens(&Message::System(merged))
}

fn utf16_len(text: &str) -> u64 {
    u64::try_from(text.encode_utf16().count()).unwrap_or(u64::MAX)
}

impl Default for Footer {
    fn default() -> Self {
        Self::new(FooterData::default())
    }
}

/// The footer component: two status lines from [`FooterData`], or an extension's own lines.
#[derive(Debug, Clone)]
pub struct Footer {
    /// The values shown; set fields directly.
    pub data: FooterData,
    custom: Option<Vec<Line<'static>>>,
    native: bool,
    budget: Option<String>,
    /// The glyph set of the lines (the icon mode's, see [`Footer::set_icon_mode`]).
    glyphs: &'static Glyphs,
}

impl Footer {
    /// A footer showing `data`.
    pub fn new(data: FooterData) -> Self {
        Self {
            data,
            custom: None,
            native: false,
            budget: None,
            glyphs: glyphs(IconMode::Nerd),
        }
    }

    /// The glyph set of the lines: nerd keeps the symbols, unicode and ascii draw only what their tier draws.
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.glyphs = glyphs(mode);
    }

    /// Replaces the status lines with `lines` (Pi `setFooter`); `None` restores them.
    pub fn set_override(&mut self, lines: Option<Vec<Line<'static>>>) {
        self.custom = lines;
    }

    /// True while the prompt frame replaces the two default lines: only the plan badge, the budget line and the
    /// extension statuses are drawn, on one line.
    pub fn set_native(&mut self, native: bool) {
        self.native = native;
    }

    /// Shows or hides the `PLAN` badge.
    pub fn set_plan(&mut self, on: bool) {
        self.data.plan = on;
    }

    /// Shows `line` (for example `turns 3/10`) in the second line; `None` hides it.
    pub fn set_budget_line(&mut self, line: Option<String>) {
        self.budget = line;
    }

    /// The lines for `width` columns.
    fn lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        if let Some(lines) = &self.custom {
            return lines.clone();
        }
        let d = &self.data;
        if self.native {
            let items = native_items(d, self.budget.as_deref(), theme);
            return if items.is_empty() {
                Vec::new()
            } else {
                vec![join(fit(items, width, self.glyphs), theme, self.glyphs)]
            };
        }
        let g = self.glyphs;
        vec![
            join(fit(top_items(d, g, theme), width, g), theme, g),
            join(
                fit(bottom_items(d, self.budget.as_deref(), g, theme), width, g),
                theme,
                g,
            ),
        ]
    }
}

impl Component for Footer {
    fn height(&mut self, _width: u16) -> u16 {
        if let Some(lines) = &self.custom {
            return u16::try_from(lines.len()).unwrap_or(u16::MAX);
        }
        match (self.native, has_native_items(&self.data, self.budget.is_some())) {
            (true, false) => 0,
            (true, true) => 1,
            (false, _) => 2,
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        for (line, y) in self
            .lines(usize::from(area.width), theme)
            .iter()
            .zip(area.top()..area.bottom())
        {
            buf.set_line(area.x, y, line, area.width);
        }
    }
}

/// One footer item: its spans and its rank (0 always stays; higher ranks go first when space is short).
struct Item {
    rank: u8,
    spans: Vec<Span<'static>>,
}

impl Item {
    fn width(&self) -> usize {
        self.spans.iter().map(|s| s.content.width()).sum()
    }
}

fn item(rank: u8, spans: Vec<Span<'static>>) -> Item {
    Item { rank, spans }
}

/// An icon in muted, a space, the value in text color.
fn labelled(rank: u8, icon: &'static str, value: &str, theme: &Theme) -> Item {
    item(
        rank,
        vec![
            Span::styled(icon, theme.fg(Token::Muted)),
            Span::styled(format!(" {value}"), theme.fg(Token::Text)),
        ],
    )
}

fn top_items(d: &FooterData, g: &Glyphs, theme: &Theme) -> Vec<Item> {
    let mut model = vec![match &d.model {
        Some(m) => Span::styled(m.clone(), theme.fg(Token::Text)),
        None => Span::styled("no-model", theme.fg(Token::Dim)),
    }];
    if let Some(level) = &d.thinking_level {
        let (glyph, token) = thinking(level, g);
        if !glyph.is_empty() {
            model.push(Span::styled(format!(" {glyph}"), theme.fg(token)));
        }
        model.push(Span::styled(format!(" {level}"), theme.fg(Token::Dim)));
    }
    let mut items = Vec::new();
    if d.plan {
        items.push(plan_item(theme));
    }
    items.push(item(0, model));
    if let Some(p) = &d.provider {
        items.push(item(6, vec![Span::styled(p.clone(), theme.fg(Token::Dim))]));
    }
    items.push(labelled(3, g.folder, &d.cwd, theme));
    if let Some(b) = &d.git_branch {
        items.push(labelled(2, g.branch, b, theme));
    }
    if let Some(n) = &d.session_name {
        items.push(item(4, vec![Span::styled(n.clone(), theme.fg(Token::Accent))]));
    }
    items.push(item(5, vec![Span::styled(cost(d.cost), theme.fg(Token::Text))]));
    items
}

fn bottom_items(d: &FooterData, budget: Option<&str>, g: &Glyphs, theme: &Theme) -> Vec<Item> {
    let mut items = Vec::new();
    if d.context_window > 0 {
        let window = tokens(d.context_window);
        let (text, token) = match d.context_used {
            None => (format!("{} ?/{window}", g.context), Token::Dim),
            Some(used) => {
                #[expect(clippy::cast_precision_loss, reason = "a percentage for display")]
                let pct = used as f64 * 100.0 / d.context_window as f64;
                let token = if pct > 90.0 {
                    Token::Error
                } else if pct > 70.0 {
                    Token::Warning
                } else {
                    Token::Muted
                };
                (format!("{} {pct:.0}%/{window}", g.context), token)
            }
        };
        items.push(item(0, vec![Span::styled(text, theme.fg(token))]));
    }
    if let Some(line) = budget {
        items.push(item(1, vec![Span::styled(line.to_owned(), theme.fg(Token::Muted))]));
    }
    items.extend(jobs_item(d, theme));
    items.push(labelled(2, g.up, &tokens(d.tokens_in), theme));
    items.push(labelled(2, g.down, &tokens(d.tokens_out), theme));
    if d.cache_read > 0 || d.cache_write > 0 {
        let value = format!("R{} W{}", tokens(d.cache_read), tokens(d.cache_write));
        items.push(labelled(4, g.cache_hit, &value, theme));
    }
    items.extend(status_items(d, theme));
    items
}

/// The running background jobs, when there are any.
fn jobs_item(d: &FooterData, theme: &Theme) -> Option<Item> {
    (d.jobs > 0).then(|| {
        let s = if d.jobs == 1 { "" } else { "s" };
        item(
            1,
            vec![Span::styled(format!("{} job{s}", d.jobs), theme.fg(Token::Accent))],
        )
    })
}

/// What stays of the footer with the prompt frame on: the plan badge, the budget line and the extension statuses.
fn native_items(d: &FooterData, budget: Option<&str>, theme: &Theme) -> Vec<Item> {
    let mut items = Vec::new();
    if d.plan {
        items.push(plan_item(theme));
    }
    if let Some(line) = budget {
        items.push(item(1, vec![Span::styled(line.to_owned(), theme.fg(Token::Muted))]));
    }
    items.extend(status_items(d, theme));
    items
}

/// The `PLAN` badge of plan mode.
fn plan_item(theme: &Theme) -> Item {
    item(
        0,
        vec![Span::styled(
            "PLAN",
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
        )],
    )
}

/// True when [`native_items`] has anything to show.
fn has_native_items(d: &FooterData, budget: bool) -> bool {
    d.plan || budget || !d.statuses.is_empty()
}

/// The extension statuses, one item each, in key order.
fn status_items(d: &FooterData, theme: &Theme) -> Vec<Item> {
    d.statuses
        .values()
        .map(|status| {
            let clean = status.split_whitespace().collect::<Vec<_>>().join(" ");
            item(3, vec![Span::styled(clean, theme.fg(Token::Text))])
        })
        .collect()
}

/// Pi's thinking-level glyph and theme color.
fn thinking(level: &str, g: &Glyphs) -> (&'static str, Token) {
    match level {
        "minimal" => (g.thinking_level[1], Token::ThinkingMinimal),
        "low" => (g.thinking_level[2], Token::ThinkingLow),
        "medium" => (g.thinking_level[3], Token::ThinkingMedium),
        "high" => (g.thinking_level[4], Token::ThinkingHigh),
        "xhigh" => (g.thinking_level[5], Token::ThinkingXhigh),
        "max" => (g.thinking_level[6], Token::ThinkingMax),
        _ => (g.thinking_level[0], Token::ThinkingOff),
    }
}

/// Dollars: four decimals below one cent so small costs show (`$0.0006`), three from one cent up (`$0.012`).
/// Zero is below one cent, so an idle session shows `$0.0000`.
fn cost(dollars: f64) -> String {
    if dollars < 0.01 {
        format!("${dollars:.4}")
    } else {
        format!("${dollars:.3}")
    }
}

/// Token counts: 999, 1.2k, 123k, 1.2M (status-line's `fmtTokens`).
fn tokens(n: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "rounded for display")]
    let f = n as f64;
    let short = |v: f64, unit: &str| {
        let s = format!("{v:.1}");
        format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => short(f / 1e3, "k"),
        10_000..999_500 => format!("{:.0}k", f / 1e3),
        999_500..9_950_000 => short(f / 1e6, "M"),
        _ => format!("{:.0}M", f / 1e6),
    }
}

/// Drops the highest-ranked items (the last of equal rank first) until the line fits `width`.
fn fit(mut items: Vec<Item>, width: usize, g: &Glyphs) -> Vec<Item> {
    let total = |items: &[Item]| {
        items.iter().map(Item::width).sum::<usize>() + items.len().saturating_sub(1) * separator(g).width()
    };
    while total(&items) > width {
        let worst = items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.rank > 0)
            .max_by_key(|&(i, it)| (it.rank, i))
            .map(|(i, _)| i);
        let Some(worst) = worst else { break };
        items.remove(worst);
    }
    items
}

fn join(items: Vec<Item>, theme: &Theme, g: &Glyphs) -> Line<'static> {
    let sep: Style = theme.fg(Token::Border);
    let mut spans = Vec::new();
    for (i, it) in items.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(separator(g), sep));
        }
        spans.extend(it.spans);
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spidair_types::{AssistantMessage, Cost};

    #[test]
    fn token_counts() {
        let cases = [
            (999, "999"),
            (1_000, "1k"),
            (1_250, "1.2k"),
            (123_400, "123k"),
            (999_499, "999k"),
            (999_500, "1M"),
            (1_250_000, "1.2M"),
            (12_000_000, "12M"),
        ];
        for (n, want) in cases {
            assert_eq!(tokens(n), want, "{n}");
        }
    }

    #[test]
    fn cost_precision() {
        let cases = [
            (0.0, "$0.0000"),
            (0.0006, "$0.0006"),
            (0.0099, "$0.0099"),
            (0.01, "$0.010"),
            (1.2345, "$1.234"),
        ];
        for (dollars, want) in cases {
            assert_eq!(cost(dollars), want, "{dollars}");
        }
    }

    #[test]
    fn fit_drops_high_ranks_last_first() {
        let t = Theme::default();
        let mk = |rank, text: &'static str| item(rank, vec![Span::raw(text)]);
        let g = glyphs(IconMode::Nerd);
        let line = |w| {
            join(
                fit(vec![mk(0, "aaaa"), mk(2, "bb"), mk(3, "cc"), mk(3, "dd")], w, g),
                &t,
                g,
            )
            .to_string()
        };
        // The nerd separator is nf-md-chevron_right U+F0142.
        assert_eq!(line(22), "aaaa \u{F0142} bb \u{F0142} cc \u{F0142} dd");
        assert_eq!(line(16), "aaaa \u{F0142} bb \u{F0142} cc");
        assert_eq!(line(9), "aaaa \u{F0142} bb");
        assert_eq!(line(2), "aaaa", "rank 0 stays even when too wide");
    }

    fn usage(input: u64, output: u64, cost: f64) -> Usage {
        Usage {
            input,
            output,
            total_tokens: input + output,
            cost: Cost {
                total: cost,
                ..Cost::default()
            },
            ..Usage::default()
        }
    }

    fn start() -> AgentEvent {
        AgentEvent::MessageStart {
            message: Box::new(Message::Assistant(AssistantMessage::default())),
        }
    }

    fn streamed(usage: Usage) -> AgentEvent {
        AgentEvent::MessageUpdate {
            assistant_message_event: AssistantEvent::Usage { usage },
        }
    }

    fn end(usage: Usage) -> AgentEvent {
        AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                usage,
                ..AssistantMessage::default()
            })),
        }
    }

    /// The totals as the footer shows them: (in, out, context, cost), the cost rounded to nanodollars so that
    /// adding and taking back float amounts compares equal.
    fn shown(d: &FooterData) -> (u64, u64, Option<u64>, f64) {
        (d.tokens_in, d.tokens_out, d.context_used, (d.cost * 1e9).round() / 1e9)
    }

    #[test]
    fn streamed_usage_counts_live_and_message_end_does_not_double_count() {
        let mut d = FooterData::default();
        assert!(!d.add_event(&start()));
        assert_eq!(shown(&d), (0, 0, None, 0.0));

        // Usage is cumulative per message: each event moves the totals by the change only.
        assert!(d.add_event(&streamed(usage(100, 0, 0.001))));
        assert_eq!(
            shown(&d),
            (100, 0, None, 0.001),
            "a streaming answer is not in the context yet"
        );
        assert!(d.add_event(&streamed(usage(100, 20, 0.0015))));
        assert_eq!(shown(&d), (100, 20, None, 0.0015));
        assert!(
            !d.add_event(&streamed(usage(100, 20, 0.0015))),
            "same usage changes nothing"
        );

        // The final message replaces the live estimate of this message.
        assert!(d.add_event(&end(usage(100, 25, 0.002))));
        assert_eq!(shown(&d), (100, 25, Some(125), 0.002));
        assert!(d.streaming.is_none());
    }

    #[test]
    fn next_message_adds_to_the_totals_of_the_last() {
        let mut d = FooterData::default();
        d.add_event(&start());
        d.add_event(&end(usage(100, 25, 0.002)));
        assert!(!d.add_event(&start()));
        assert!(d.add_event(&streamed(usage(50, 5, 0.0005))));
        assert_eq!(shown(&d), (150, 30, Some(125), 0.0025));
        assert!(d.add_event(&end(usage(50, 5, 0.0005))));
        assert_eq!(shown(&d), (150, 30, Some(55), 0.0025));
    }

    #[test]
    fn message_end_without_usage_events_counts_once() {
        let mut d = FooterData::default();
        assert!(d.add_event(&end(usage(10, 5, 0.01))));
        assert_eq!(shown(&d), (10, 5, Some(15), 0.01));
    }

    #[test]
    fn unfinished_message_keeps_its_live_usage_and_the_next_one_counts_fresh() {
        let mut d = FooterData::default();
        d.add_event(&start());
        d.add_event(&streamed(usage(10, 0, 0.001)));
        d.add_event(&start());
        d.add_event(&streamed(usage(5, 0, 0.0005)));
        assert_eq!(shown(&d), (15, 0, None, 0.0015));
    }

    fn user(text: &str) -> Message {
        Message::User(spidair_types::UserMessage::new(text))
    }

    fn answer(usage: Usage, stop_reason: StopReason) -> Message {
        Message::Assistant(AssistantMessage {
            usage,
            stop_reason,
            ..AssistantMessage::default()
        })
    }

    #[test]
    fn a_usage_without_a_total_counts_its_parts() {
        let parts = Usage {
            input: 3,
            output: 4,
            cache_read: 5,
            cache_write: 6,
            ..Usage::default()
        };
        assert_eq!(context_usage(&answer(parts, StopReason::Stop)), Some(18));
        assert_eq!(context_usage(&answer(Usage::default(), StopReason::Stop)), None);
    }

    #[test]
    fn aborted_and_failed_answers_do_not_count_for_the_context() {
        let mut d = FooterData::default();
        d.set_context(&[answer(usage(50, 0, 0.0), StopReason::Stop)]);
        assert_eq!(d.context_used, Some(50));
        // The failed answer is a message after the last usable one: its estimate (none here) adds to the count.
        d.add_message(&answer(usage(900, 0, 0.0), StopReason::Aborted));
        d.add_message(&answer(usage(900, 0, 0.0), StopReason::Error));
        assert_eq!(d.context_used, Some(50));
        assert!(d.context_base.is_some());
    }

    #[test]
    fn messages_after_the_last_usage_add_their_estimate() {
        let mut d = FooterData::default();
        d.set_context(&[user("abcd"), answer(usage(100, 0, 0.0), StopReason::Stop)]);
        assert_eq!(
            (d.context_base, d.context_trailing, d.context_used),
            (Some(100), 0, Some(100))
        );
        let result = Message::ToolResult(spidair_types::ToolResultMessage {
            content: vec![ContentBlock::text("x".repeat(41))],
            ..spidair_types::ToolResultMessage::default()
        });
        assert!(d.add_event(&AgentEvent::MessageEnd {
            message: Box::new(result)
        }));
        assert_eq!(
            (d.context_trailing, d.context_used),
            (11, Some(111)),
            "41 characters round up to 11 tokens"
        );
    }

    #[test]
    fn without_any_usage_the_context_is_the_estimate_of_the_messages() {
        let mut d = FooterData::default();
        d.set_context(&[user("abcd"), user("abcde")]);
        assert_eq!((d.context_base, d.context_used), (None, Some(3)));
    }

    #[test]
    fn user_messages_and_tool_events_change_only_the_context() {
        let mut d = FooterData::default();
        let user = AgentEvent::MessageEnd {
            message: Box::new(Message::User(spidair_types::UserMessage::new("hi"))),
        };
        assert!(d.add_event(&user), "the user's message moves the context estimate");
        assert_eq!((d.tokens_in, d.tokens_out, d.cost), (0, 0, 0.0));
        assert_eq!(d.context_used, Some(1), "two characters round up to one token");
        assert!(!d.add_event(&AgentEvent::AgentStart));
        assert_eq!(d.context_used, Some(1));
    }

    fn system(text: &str, extra: Value) -> Message {
        Message::System(SystemMessage {
            content: UserContent::Text(text.to_owned()),
            timestamp: 1,
            extra: serde_json::from_value(extra).unwrap(),
        })
    }

    #[test]
    fn a_system_message_estimates_its_sections_and_added_tools() {
        // "abcd" and the section "linux" are 9 characters; the added tool is `[{"name":"t"}]`, 14 more.
        let plain = system("abcd", json!({"sections": {"env": "linux"}}));
        assert_eq!(estimate_tokens(&plain), 3);
        let tools = system("abcd", json!({"toolsAdded": [{"name": "t"}]}));
        assert_eq!(estimate_tokens(&tools), 5, "4 + 14 characters");
    }

    #[test]
    fn the_whole_estimate_merges_the_system_messages_as_pi_does() {
        // Texts joined by a blank line: "abcd\n\nef" (8). Sections patched by name: env removed, x kept (2).
        let messages = [
            system("abcd", json!({"sections": {"env": "linux"}})),
            system("ef", json!({"sections": {"env": null, "x": "yy"}})),
        ];
        assert_eq!(
            current_system_tokens(&messages),
            3,
            "10 characters round up to 3 tokens"
        );
        assert_eq!(current_system_tokens(&[]), 0);
    }

    #[test]
    fn an_edit_after_the_usage_estimates_the_whole_context() {
        let mut d = FooterData::default();
        d.set_context(&[
            system("sys", json!({})),
            user("abcd"),
            answer(usage(100, 0, 0.0), StopReason::Stop),
            user("abcdefgh"),
        ]);
        assert_eq!(d.context_used, Some(102), "the usage and 2 tokens after it");
        d.set_context_edited(true);
        assert_eq!(d.context_used, Some(4), "system 1, user 1, user 2: the whole estimate");
        d.set_context_edited(false);
        assert_eq!(d.context_used, Some(102));
    }

    #[test]
    fn a_usage_after_the_edit_clears_the_flag() {
        let mut d = FooterData::default();
        d.set_context(&[user("abcd"), answer(usage(100, 0, 0.0), StopReason::Stop)]);
        d.set_context_edited(true);
        assert_eq!(d.context_used, Some(1));
        assert!(d.add_event(&end(usage(50, 0, 0.0))));
        assert!(!d.context_edited);
        assert_eq!(d.context_used, Some(50));
    }

    #[test]
    fn a_compacted_context_counts_from_its_estimate_not_the_usage_before() {
        let mut d = FooterData::default();
        d.add_event(&end(usage(360_000, 0, 0.0)));
        assert_eq!(d.context_used, Some(360_000));
        // The compaction's summary and the kept tail carry no usage: the whole context is estimated.
        d.set_context(&[user("summary"), user("tail")]);
        d.set_context_edited(true);
        assert_eq!(d.context_used, Some(3), "7 and 4 characters: 2 and 1 tokens");
        assert!(d.add_event(&AgentEvent::MessageEnd {
            message: Box::new(user("prompt"))
        }));
        assert_eq!(
            d.context_used,
            Some(5),
            "the prompt's 2 tokens add to the estimate, not to the 360k usage"
        );
    }

    #[test]
    fn without_usage_the_context_is_the_whole_estimate_with_the_system_merged() {
        let mut d = FooterData::default();
        d.set_context(&[system("abcd", json!({})), user("abcde")]);
        assert_eq!((d.context_base, d.context_used), (None, Some(3)));
        // Two system messages count as one merged text, "abcd\n\nefgh" (3 tokens), not as the last of them (1).
        d.set_context(&[system("abcd", json!({})), system("efgh", json!({})), user("abcde")]);
        assert_eq!((d.context_base, d.context_used), (None, Some(5)));
    }

    #[test]
    fn native_frame_keeps_only_statuses() {
        let mut f = Footer::new(FooterData {
            model: Some("m".into()),
            jobs: 2,
            statuses: BTreeMap::from([("lint".into(), "ok".into())]),
            ..FooterData::default()
        });
        assert_eq!(f.height(80), 2);
        f.set_native(true);
        assert_eq!(f.height(80), 1);
        let t = Theme::default();
        assert_eq!(
            f.lines(80, &t)[0].to_string(),
            "ok",
            "the jobs are on the frame's bottom row"
        );
        f.data.statuses.clear();
        assert_eq!(f.height(80), 0, "nothing else: no line");
        f.set_native(false);
        assert_eq!(f.height(80), 2);
    }

    #[test]
    fn plan_badge_follows_the_flag() {
        let t = Theme::default();
        let mut f = Footer::new(FooterData {
            model: Some("m".into()),
            ..FooterData::default()
        });
        let top = |f: &Footer| f.lines(80, &t)[0].to_string();
        assert!(!top(&f).contains("PLAN"));
        f.set_plan(true);
        assert!(top(&f).starts_with("PLAN \u{F0142} m"), "{}", top(&f));
        assert!(f.data.plan);
        f.set_plan(false);
        assert!(!top(&f).contains("PLAN"));
    }

    #[test]
    fn budget_line_shows_only_when_set() {
        let t = Theme::default();
        let mut f = Footer::new(FooterData::default());
        let bottom = |f: &Footer| f.lines(80, &t)[1].to_string();
        assert!(!bottom(&f).contains("turns"));
        f.set_budget_line(Some("turns 3/10".into()));
        assert!(bottom(&f).contains("turns 3/10"), "{}", bottom(&f));
        f.set_budget_line(None);
        assert!(!bottom(&f).contains("turns"));
    }

    #[test]
    fn override_replaces_lines() {
        let mut f = Footer::new(FooterData::default());
        assert_eq!(f.height(80), 2);
        f.set_override(Some(vec![Line::from("custom")]));
        assert_eq!(f.height(80), 1);
        assert_eq!(f.lines(80, &Theme::default())[0].to_string(), "custom");
        f.set_override(None);
        assert_eq!(f.height(80), 2);
    }
}
