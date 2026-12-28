//! The items of the prompt frame's two borders, in Node's order. Port of the item builders of `format.ts`.

use super::fit::{content_width, fit_text, fit_text_end};
use super::format::{context_color, fmt_cost, fmt_elapsed, fmt_rate, fmt_tokens, fmt_ttft, js_round, num};
use super::icons::Glyphs;
use super::{FrameInput, LinkNote, StateName};
use crate::editor::{FrameItem, FrameSegment};
use crate::theme::Token;

/// Thinking levels in order; the index selects the glyph and the colour.
const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const LEVEL_TOKENS: [Token; 7] = [
    Token::ThinkingOff,
    Token::ThinkingMinimal,
    Token::ThinkingLow,
    Token::ThinkingMedium,
    Token::ThinkingHigh,
    Token::ThinkingXhigh,
    Token::ThinkingMax,
];

fn seg(text: impl Into<String>, token: Token, bold: bool) -> FrameSegment {
    FrameSegment {
        text: text.into(),
        token,
        bold,
    }
}

fn item(rank: u8, segments: Vec<FrameSegment>) -> FrameItem {
    FrameItem {
        id: None,
        rank,
        segments,
    }
}

fn state_name(state: StateName) -> &'static str {
    match state {
        StateName::Loading => "loading",
        StateName::Ready => "ready",
        StateName::Swapping => "swapping",
        StateName::Busy => "busy",
        StateName::Blocked => "blocked",
        StateName::Stopping => "stopping",
    }
}

fn state_index(state: StateName) -> usize {
    match state {
        StateName::Loading => 0,
        StateName::Ready => 1,
        StateName::Swapping => 2,
        StateName::Busy => 3,
        StateName::Blocked => 4,
        StateName::Stopping => 5,
    }
}

fn state_token(state: StateName) -> Token {
    match state {
        StateName::Loading | StateName::Swapping | StateName::Stopping => Token::Warning,
        StateName::Ready => Token::Success,
        StateName::Busy => Token::Text,
        StateName::Blocked => Token::Error,
    }
}

/// The model name, then the thinking level with a fill that matches the level. `name_max` shortens the name.
pub(super) fn model_item(input: &FrameInput, g: &Glyphs, name_max: Option<usize>) -> FrameItem {
    let name = if input.model.is_empty() {
        "no-model"
    } else {
        input.model.as_str()
    };
    let shown = name_max.map_or_else(|| name.to_owned(), |max| fit_text(name, max, g.ellipsis));
    let mut segs = vec![seg(
        shown,
        if input.model.is_empty() {
            Token::Dim
        } else {
            Token::Text
        },
        false,
    )];
    if let Some(level) = &input.thinking {
        let i = LEVELS.iter().position(|l| l == level).unwrap_or(0);
        // A tier with no level glyph (unicode) prints the level's name alone.
        if !g.thinking_level[i].is_empty() {
            segs.push(seg(" ", Token::Text, false));
            segs.push(seg(g.thinking_level[i], LEVEL_TOKENS[i], false));
        }
        segs.push(seg(format!(" {level}"), Token::Dim, false));
    }
    item(0, segs)
}

/// The state, with its detail when there is one. Bold only while pulsing, and only for loading and blocked.
fn state_items(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    let Some(model_state) = &input.state else {
        return Vec::new();
    };
    let state = model_state.state;
    let bold = input.pulse && matches!(state, StateName::Loading | StateName::Blocked);
    let color = state_token(state);
    let label = match model_state.detail.as_deref().filter(|d| !d.is_empty()) {
        Some(detail) => format!("{}: {detail}", state_name(state)),
        None => state_name(state).to_owned(),
    };
    vec![item(
        2,
        vec![
            seg(g.state[state_index(state)], color, bold),
            seg(" ", Token::Text, bold),
            seg(label, color, bold),
        ],
    )]
}

fn folder_item(input: &FrameInput, g: &Glyphs) -> FrameItem {
    item(
        4,
        vec![
            seg(g.folder, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(&input.cwd_label, Token::Text, false),
        ],
    )
}

fn branch_items(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    let Some(branch) = input.branch.as_deref().filter(|b| !b.is_empty()) else {
        return Vec::new();
    };
    let mut segs = vec![
        seg(g.branch, Token::Muted, false),
        seg(" ", Token::Text, false),
        seg(branch, Token::Text, false),
    ];
    if input.dirty > 0 {
        segs.push(seg(
            format!(" {}{}", g.dirty_prefix, input.dirty),
            Token::Warning,
            false,
        ));
    }
    vec![item(3, segs)]
}

/// Dollars, no icon. `local` in dim only for a local provider, which has no cost.
fn cost_item(input: &FrameInput) -> FrameItem {
    if input.local {
        item(5, vec![seg("local", Token::Dim, false)])
    } else {
        item(5, vec![seg(fmt_cost(input.cost), Token::Text, false)])
    }
}

/// The wait note while the agent waits for a usage reset. Only when set.
fn wait_note_item(input: &FrameInput) -> Option<FrameItem> {
    let note = input.wait_note.as_deref().filter(|n| !n.is_empty())?;
    Some(item(1, vec![seg(note, Token::Warning, false)]))
}

/// Whether `items` still hold the wait note of `input`.
pub(super) fn shows_wait_note(items: &[FrameItem], input: &FrameInput) -> bool {
    items
        .iter()
        .flat_map(|item| &item.segments)
        .any(|segment| Some(segment.text.as_str()) == input.wait_note.as_deref())
}

pub(super) fn top_items(input: &FrameInput, g: &Glyphs, name_max: Option<usize>) -> Vec<FrameItem> {
    // The key owner leads the border and is never dropped (rank 0): the operator must see whose keys these are.
    let mut items: Vec<FrameItem> = input
        .keys_owner
        .as_ref()
        .map(|owner| item(0, vec![seg(format!("keys: {owner}"), Token::Accent, true)]))
        .into_iter()
        .collect();
    items.extend(not_saved_item(input));
    items.push(model_item(input, g, name_max));
    items.extend(state_items(input, g));
    items.extend(wait_note_item(input));
    items.push(folder_item(input, g));
    items.extend(branch_items(input, g));
    items.push(cost_item(input));
    items
}

/// The top border while the pointer or the keys are on a link: which one the keys are on, and where it leads. The end of a path
/// tells it from its neighbours, so a long one loses its start, and the verb before that.
pub(super) fn link_items(input: &FrameInput, link: &LinkNote, budget: i64, g: &Glyphs) -> Vec<FrameItem> {
    let mut items: Vec<FrameItem> = not_saved_item(input).into_iter().collect();
    if let Some((at, of)) = link.step {
        items.push(item(0, vec![seg(format!("link {at}/{of}"), Token::Accent, true)]));
    }
    // What is left for the path, behind the separator of the items in front of it.
    items.push(item(0, Vec::new()));
    let room = usize::try_from(budget - content_width(&items)).unwrap_or(0);
    items.pop();
    let verb = format!("{} ", link.verb);
    let whole = verb.chars().count() + link.path.chars().count() <= room;
    let path = seg(fit_text_end(&link.path, room, g.ellipsis), Token::MdLink, false);
    let verb = whole.then(|| seg(verb, Token::Muted, false));
    items.push(item(0, verb.into_iter().chain([path]).collect()));
    items
}

/// The session is not kept: never dropped, so whoever looks away from the notice still learns it.
fn not_saved_item(input: &FrameInput) -> Option<FrameItem> {
    input
        .not_saved
        .then(|| item(0, vec![seg("NOT SAVED", Token::Error, true)]))
}

/// Context percent of the bottom row, labelled with the context symbol so it is not taken for the cache hit rate.
/// Rounded like the screen; a percent that is not finite is left out.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a rounded percent of a context window is far inside i64"
)]
fn context_item(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    let Some(pct) = input.context.percent.filter(|p| p.is_finite()).map(js_round) else {
        return Vec::new();
    };
    vec![item(
        1,
        vec![seg(
            format!("{} {}%", g.context, pct as i64),
            context_color(Some(pct)),
            false,
        )],
    )]
}

/// The live run's spinner and elapsed time, or the frozen duration of the last answer. Hidden with `elapsed: false`.
fn duration_items(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    if !input.elapsed {
        return Vec::new();
    }
    if let Some(working) = &input.working {
        let spinner = g
            .spinner
            .get(working.spinner_frame % g.spinner.len())
            .or(g.spinner.first())
            .copied()
            .unwrap_or("");
        return vec![item(
            1,
            vec![
                seg(spinner, Token::Accent, false),
                seg(" ", Token::Text, false),
                seg(fmt_elapsed(working.elapsed_ms), Token::Text, false),
            ],
        )];
    }
    let ms = input.last_run_ms.unwrap_or(0);
    vec![item(
        1,
        vec![
            seg(g.duration, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(fmt_elapsed(ms), Token::Text, false),
        ],
    )]
}

/// The cache hit rate of the latest response: cache reads over all input. `-` until there is input to count.
#[expect(clippy::cast_possible_truncation, reason = "a rounded percent in 0..=100 fits i64")]
fn cache_hit_text(input: &FrameInput) -> String {
    let Some(latest) = &input.latest else {
        return "-".to_owned();
    };
    let denom = num(latest.input) + num(latest.cache_read) + num(latest.cache_write);
    if denom > 0.0 {
        format!("{}%", js_round(num(latest.cache_read) / denom * 100.0) as i64)
    } else {
        "-".to_owned()
    }
}

/// The running background jobs, when there are any.
fn jobs_items(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    if input.jobs == 0 {
        return Vec::new();
    }
    let s = if input.jobs == 1 { "" } else { "s" };
    vec![item(
        6,
        vec![
            seg(g.jobs, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(format!("{} job{s}", input.jobs), Token::Text, false),
        ],
    )]
}

pub(super) fn bottom_items(input: &FrameInput, g: &Glyphs) -> Vec<FrameItem> {
    let mut items = context_item(input, g);
    if let Some(swarm) = input.swarm.as_ref().filter(|s| s.total > 0) {
        items.push(item(
            2,
            vec![seg(format!("swarm {}", swarm.total), Token::Accent, false)],
        ));
    }
    items.extend(duration_items(input, g));
    items.push(item(
        3,
        vec![
            seg(g.up, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(fmt_tokens(input.tokens_in), Token::Text, false),
        ],
    ));
    items.push(item(
        3,
        vec![
            seg(g.down, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(fmt_tokens(input.tokens_out), Token::Text, false),
        ],
    ));
    items.push(item(
        4,
        vec![
            seg(g.cache_hit, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(cache_hit_text(input), Token::Text, false),
        ],
    ));
    if let Some(usage) = input.usage.as_deref().filter(|u| !u.is_empty()) {
        items.push(item(3, vec![seg(usage, Token::Muted, false)]));
    }
    if let Some(thinking) = input.thinking_tokens {
        items.push(item(
            3,
            vec![
                seg(g.think_tokens, Token::Accent, false),
                seg(" ", Token::Text, false),
                seg(fmt_tokens(thinking), Token::Text, false),
            ],
        ));
    }
    let tps = input
        .timing
        .as_ref()
        .and_then(|t| t.decode_tps)
        .map_or_else(|| "-".to_owned(), fmt_rate);
    items.push(item(
        6,
        vec![
            seg(g.speed, Token::Muted, false),
            seg(" ", Token::Text, false),
            seg(tps, Token::Text, false),
        ],
    ));
    items.extend(jobs_items(input, g));
    if let Some(ttft) = input
        .timing
        .as_ref()
        .and_then(|t| t.ttft_ms)
        .filter(|_| input.show_ttft)
    {
        items.push(item(
            7,
            vec![
                seg(g.ttft, Token::Muted, false),
                seg(" ", Token::Text, false),
                seg(fmt_ttft(ttft), Token::Text, false),
            ],
        ));
    }
    items
}
