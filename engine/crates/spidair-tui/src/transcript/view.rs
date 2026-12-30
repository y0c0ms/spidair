//! Rows of a tool call and its result in the work view, a port of Node's `extensions/view-mode/modes.ts` (work mode).
//!
//! A call is one header row: a glyph, the bold tool name, then a one-line summary of its key argument. A result is
//! dim and indented two spaces, first and last lines with a "┄ N lines hidden" row between. Arguments are cut to one
//! line when collapsed; the full text shows only when expanded (ctrl+o). Rows are plain data here; the transcript
//! turns them into styled lines.

use ratatui::style::Color;
use serde_json::Value;

use super::shell::highlight_shell;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text;
use crate::text::slice_or_empty;
use crate::theme::Token;

/// Result lines kept at each end of a collapsed result (the tail is where a command says how it ended).
pub(super) const WORK_HEAD_LINES: usize = 2;
pub(super) const WORK_TAIL_LINES: usize = 2;
/// ctrl+o shows up to this many result lines.
pub(super) const WORK_EXPANDED_LINES: usize = 200;
/// Under a collapsed result the body shows whole up to this many lines (hiding one line saves nothing).
const WORK_WHOLE_LINES: usize = WORK_HEAD_LINES + WORK_TAIL_LINES + 1;
pub(super) const RESULT_INDENT: &str = "  ";
/// Subagent calls draw their glyph in this indigo, which is not a theme token.
pub(super) const SUBAGENT_HEX: Color = Color::Rgb(0x8F, 0x7F, 0xE3);
/// Arguments that carry whole files or diffs: the header leaves them out.
const BODY_ARGS: &[(&str, &[&str])] = &[("edit", &["edits", "oldText", "newText"]), ("write", &["content"])];
/// The running line and finished durations show from this age on, so quick calls stay quiet.
pub(super) const LIVE_ELAPSED_FROM_MS: u64 = 1000;
pub(super) const TIMEOUT_BAR_CELLS: u64 = 10;
/// The esc hint of a running call: one press interrupts it.
pub(super) const INTERRUPT_HINT: &str = "esc to interrupt";
/// The esc hint once one press has armed the stop (see `App::escape`): the next press stops the run.
pub(super) const STOP_AGAIN_HINT: &str = "esc again to stop";
/// The last lines of streamed output while a call runs (no gutter).
const LIVE_TAIL_LINES: usize = 3;
/// Rows of the output of the user's own command that show without ctrl+o (Pi's `PREVIEW_LINES`).
const OWN_LINES: usize = 20;
/// A running call spins its glyph one frame every this many milliseconds.
pub(super) const PULSE_MS: u64 = 120;

/// One styled piece of a row. `ansi` text keeps its own SGR colours (command output); the tone is the base colour.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Seg {
    pub(super) text: String,
    pub(super) tone: Option<Token>,
    pub(super) bold: bool,
    /// A true colour for colours that are not theme tokens. Wins over the tone.
    pub(super) hex: Option<Color>,
    pub(super) ansi: bool,
}

pub(super) type Row = Vec<Seg>;

pub(super) fn seg(text: impl Into<String>, tone: Token) -> Seg {
    Seg {
        text: text.into(),
        tone: Some(tone),
        bold: false,
        hex: None,
        ansi: false,
    }
}

/// Output text, its colours kept, in `tone` where it sets none.
pub(super) fn out(text: impl Into<String>, tone: Token) -> Seg {
    Seg {
        ansi: true,
        ..seg(text, tone)
    }
}

pub(super) fn plain(text: impl Into<String>) -> Seg {
    Seg {
        text: text.into(),
        tone: None,
        bold: false,
        hex: None,
        ansi: false,
    }
}

impl Seg {
    pub(super) fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
}

/// Where a call stands: running (no result yet), finished, or finished with an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CallState {
    Running,
    Ok,
    Error,
}

/// How a call ended where red and green do not say it: interrupted or refused (yellow), timed out (red), or a check whose
/// failures a pipe hid behind a green exit code (yellow).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Interrupted,
    Timeout,
    NotRun,
    HiddenFailure,
}

impl Outcome {
    /// Whether the call is marked in the warning colour.
    pub(super) fn warns(self) -> bool {
        self != Self::Timeout
    }
}

/// A running call's spinner frame and its time since it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Live {
    pub(super) frame: u64,
    pub(super) elapsed_ms: u64,
    /// One esc press has armed the stop (see [`STOP_AGAIN_HINT`]).
    pub(super) stop_armed: bool,
}

/// The esc hint a running call shows: [`INTERRUPT_HINT`], or [`STOP_AGAIN_HINT`] while the stop is armed.
pub(super) fn interrupt_hint(live: Live) -> &'static str {
    if live.stop_armed {
        STOP_AGAIN_HINT
    } else {
        INTERRUPT_HINT
    }
}

/// What the header shows besides the arguments: how the call ended, how long it took, the edit's line counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct HeaderInfo {
    pub(super) outcome: Option<Outcome>,
    pub(super) duration_ms: Option<u64>,
    pub(super) diff_stat: Option<(usize, usize)>,
}

/// Argument values are JSON for the header (strings quoted, newlines escaped).
pub(super) type ToolArgs = Value;

pub(super) fn seg_text(args: &ToolArgs, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A whole-number argument (an offset, a limit, a timeout in seconds).
fn num(args: &ToolArgs, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

/// `3s`, `1m05s`.
pub(super) fn format_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

/// Finished durations: one decimal under a minute (4.4s), then minutes and seconds.
pub(super) fn format_duration(ms: u64) -> String {
    if ms < 60_000 {
        // Tenths of a second, rounded half up (JavaScript's toFixed(1) on these values).
        let tenths = (ms + 50) / 100;
        format!("{}.{}s", tenths / 10, tenths % 10)
    } else {
        format_elapsed(ms)
    }
}

/// The glyph of a call: a spinner while it runs, green when done, red on error or timeout, yellow when interrupted,
/// indigo for subagent calls. Without a live clock the running glyph pulses between dim and muted.
pub(super) fn glyph(
    state: CallState,
    tool: &str,
    pulse: bool,
    live: Option<Live>,
    outcome: Option<Outcome>,
    icons: IconMode,
) -> Seg {
    let g = glyphs(icons);
    if outcome.is_some_and(Outcome::warns) {
        return seg(g.mark, Token::Warning);
    }
    if state == CallState::Error || outcome == Some(Outcome::Timeout) {
        return seg(g.mark, Token::Error);
    }
    if tool == "subagent" {
        return Seg {
            hex: Some(SUBAGENT_HEX),
            ..plain(g.mark)
        };
    }
    match (state, live) {
        (CallState::Running, Some(l)) => seg(
            g.spinner[usize::try_from(l.frame).unwrap_or(0) % g.spinner.len()],
            Token::Accent,
        ),
        (CallState::Running, None) => seg(g.mark, if pulse { Token::Muted } else { Token::Dim }),
        _ => seg(g.mark, Token::Success),
    }
}

/// `key=value` pairs in the order of the arguments, values as JSON. Body arguments are left out.
pub(super) fn arg_pairs(tool: &str, args: &ToolArgs) -> Vec<(String, String)> {
    let hidden: &[&str] = BODY_ARGS.iter().find(|(t, _)| *t == tool).map_or(&[], |(_, keys)| keys);
    let Some(map) = args.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter(|(key, _)| !hidden.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.to_string()))
        .collect()
}

/// A path relative to the working directory when it is inside it. Slashes and case are compared loosely.
pub(super) fn short_path(path: &str, cwd: Option<&str>) -> String {
    let Some(cwd) = cwd.filter(|c| !c.is_empty()) else {
        return path.to_owned();
    };
    let norm = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_owned();
    let (p, base) = (norm(path), norm(cwd));
    let prefix = format!("{}/", base.to_lowercase());
    if p.to_lowercase().starts_with(&prefix) {
        slice_or_empty(&p, base.len() + 1..).to_owned()
    } else {
        path.to_owned()
    }
}

/// The short summary after the tool name, per tool. None means "no short form": show key=value pairs.
pub(super) fn summary(tool: &str, args: &ToolArgs, info: HeaderInfo) -> Option<Row> {
    let path = seg_text(args, "path").or_else(|| seg_text(args, "file_path"));
    match tool {
        "bash" => {
            let command = seg_text(args, "command")?;
            let lines: Vec<&str> = command.split('\n').collect();
            let mut row: Row = vec![seg("  $ ", Token::Accent)];
            row.extend(
                highlight_shell(lines[0])
                    .into_iter()
                    .map(|(text, tone)| seg(text, tone)),
            );
            if lines.len() > 1 {
                row.push(seg(format!(" (+{} lines)", lines.len() - 1), Token::Muted));
            }
            Some(row)
        }
        "read" => {
            let path = path?;
            let mut row: Row = vec![seg(format!("  {}", short_path(&path, None)), Token::ToolOutput)];
            let offset = num(args, "offset");
            let limit = num(args, "limit");
            if offset.is_some() || limit.is_some() {
                let from = offset.unwrap_or(1);
                let text = match limit {
                    Some(l) => format!(":{from}-{}", (from + l).saturating_sub(1)),
                    None => format!(":{from}-"),
                };
                row.push(seg(text, Token::Dim));
            }
            Some(row)
        }
        "edit" | "write" => {
            let path = path?;
            let mut row: Row = vec![seg(format!("  {}", short_path(&path, None)), Token::ToolOutput)];
            if let Some((added, removed)) = info.diff_stat {
                row.push(seg(format!("  +{added}"), Token::ToolDiffAdded));
                row.push(seg(format!(" -{removed}"), Token::ToolDiffRemoved));
            } else if let Some(content) = seg_text(args, "content").filter(|_| tool == "write") {
                row.push(seg(format!("  {} lines", content.split('\n').count()), Token::Dim));
            }
            Some(row)
        }
        "grep" | "find" => {
            let pattern = seg_text(args, "pattern")?;
            let mut row: Row = vec![seg(format!("  {}", json_string(&pattern)), Token::SyntaxString)];
            if let Some(path) = &path {
                row.push(seg(format!(" in {}", short_path(path, None)), Token::Dim));
            }
            if let Some(glob) = seg_text(args, "glob") {
                row.push(seg(format!(" ({glob})"), Token::Dim));
            }
            Some(row)
        }
        "ls" => Some(vec![seg(
            format!("  {}", path.map_or_else(|| ".".to_owned(), |p| short_path(&p, None))),
            Token::ToolOutput,
        )]),
        _ => None,
    }
}

/// A JSON string literal (quoted, escaped).
fn json_string(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

/// The header of a call: glyph, bold name, the tool's short summary (or every argument as key=value), then how it
/// ended: "interrupted after 2m13s" in yellow, "timed out after 3m00s" in red, or the duration when it took 1s+.
#[expect(
    clippy::too_many_arguments,
    reason = "a header takes the call's name, arguments, state, pulse, live clock, info and icon set, one each"
)]
pub(super) fn header_row(
    tool: &str,
    args: &ToolArgs,
    state: CallState,
    pulse: bool,
    live: Option<Live>,
    info: HeaderInfo,
    icons: IconMode,
) -> Row {
    let mut row: Row = vec![
        glyph(state, tool, pulse, live, info.outcome, icons),
        seg(format!(" {tool}"), Token::ToolTitle).bold(),
    ];
    match summary(tool, args, info) {
        Some(short) => row.extend(short),
        None => {
            for (key, value) in arg_pairs(tool, args) {
                row.push(seg(format!(" {key}={value}"), Token::Muted));
            }
        }
    }
    // A refused call ran for no time, so it says that instead of one.
    if info.outcome == Some(Outcome::NotRun) {
        row.push(seg("  not run", Token::Warning));
        return row;
    }
    if let Some(d) = info.duration_ms.filter(|_| state != CallState::Running) {
        match info.outcome {
            Some(Outcome::Interrupted) => row.push(seg(
                format!("  interrupted after {}", format_elapsed(d)),
                Token::Warning,
            )),
            Some(Outcome::Timeout) => row.push(seg(format!("  timed out after {}", format_elapsed(d)), Token::Error)),
            Some(Outcome::NotRun | Outcome::HiddenFailure) | None if d >= LIVE_ELAPSED_FROM_MS => {
                row.push(seg(format!("  {}", format_duration(d)), Token::Dim));
            }
            Some(Outcome::NotRun | Outcome::HiddenFailure) | None => {}
        }
    }
    row
}

/// A running call's time in words, from 1s on: "running 12s".
pub(super) fn running_text(live: Live) -> Option<String> {
    (live.elapsed_ms >= LIVE_ELAPSED_FROM_MS).then(|| format!("running {}", format_elapsed(live.elapsed_ms)))
}

/// The second row of a running call, from 1s on: "running 12s / 9m40s ▰▱▱▱▱▱▱▱▱▱  · esc to interrupt". The budget
/// and its bar show only when the call has a timeout (bash's `timeout`, in seconds).
pub(super) fn running_row(args: &ToolArgs, live: Live, icons: IconMode) -> Option<Row> {
    let text = running_text(live)?;
    let g = glyphs(icons);
    let mut row: Row = vec![seg(format!("{RESULT_INDENT}{text}"), Token::Accent)];
    if let Some(budget_ms) = num(args, "timeout").filter(|t| *t > 0).map(|t| t.saturating_mul(1000)) {
        let filled = TIMEOUT_BAR_CELLS.min((live.elapsed_ms * TIMEOUT_BAR_CELLS).div_ceil(budget_ms).max(1));
        row.push(seg(format!(" / {} ", format_elapsed(budget_ms)), Token::Dim));
        row.push(seg(
            g.bar_full.repeat(usize::try_from(filled).unwrap_or(0)),
            Token::Accent,
        ));
        row.push(seg(
            g.bar_empty
                .repeat(usize::try_from(TIMEOUT_BAR_CELLS - filled).unwrap_or(0)),
            Token::Dim,
        ));
    }
    row.push(seg(format!("  · {}", interrupt_hint(live)), Token::Dim));
    Some(row)
}

/// The bottom border's live state of a running card, fitted to `avail` columns: the budget's bar and the time against
/// the timeout (a call with one), the esc hint when the call can be interrupted (`esc`), then the expand hint. Narrow,
/// the expand hint goes first, then the budget's "/ budget" text; the bar, the time and the esc hint stay. Nothing shows
/// under a second, as in the call's second row.
pub(super) fn card_running_label(
    args: &ToolArgs,
    live: Live,
    esc: bool,
    expand: &str,
    avail: usize,
    icons: IconMode,
) -> Option<Row> {
    let running = running_text(live)?;
    let g = glyphs(icons);
    let elapsed = format_elapsed(live.elapsed_ms);
    let heads: Vec<Row> = match num(args, "timeout").filter(|t| *t > 0).map(|t| t.saturating_mul(1000)) {
        Some(budget_ms) => {
            let filled = TIMEOUT_BAR_CELLS.min((live.elapsed_ms * TIMEOUT_BAR_CELLS).div_ceil(budget_ms).max(1));
            let bar = vec![
                seg(g.bar_full.repeat(usize::try_from(filled).unwrap_or(0)), Token::Accent),
                seg(
                    g.bar_empty
                        .repeat(usize::try_from(TIMEOUT_BAR_CELLS - filled).unwrap_or(0)),
                    Token::Dim,
                ),
            ];
            let mut full = bar.clone();
            full.push(seg(format!(" {elapsed} / {}", format_elapsed(budget_ms)), Token::Dim));
            let mut short = bar;
            short.push(seg(format!(" {elapsed}"), Token::Dim));
            vec![full, short]
        }
        None => vec![vec![seg(running, Token::Dim)]],
    };
    let esc_hint = esc.then(|| seg(format!(" · {}", interrupt_hint(live)), Token::Dim));
    let mut options: Vec<Row> = Vec::new();
    // Narrowest last: the full head with the expand hint, then without it, then the short head (no budget text).
    for (i, head) in heads.into_iter().enumerate() {
        if i == 0 {
            let mut with_expand = head.clone();
            with_expand.extend(esc_hint.clone());
            with_expand.push(seg(format!(" · {expand}"), Token::Dim));
            options.push(with_expand);
        }
        let mut bare = head;
        bare.extend(esc_hint.clone());
        options.push(bare);
    }
    options
        .iter()
        .find(|row| row.iter().map(|s| text::width(&s.text)).sum::<usize>() <= avail)
        .or(options.last())
        .cloned()
}

/// The last lines of streamed output while a call runs, so a running command shows that it is alive.
pub(super) fn live_tail_rows(output: &str) -> Vec<Row> {
    let lines: Vec<&str> = output.split('\n').filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(LIVE_TAIL_LINES)..]
        .iter()
        .map(|line| vec![out(format!("{RESULT_INDENT}{line}"), Token::Dim)])
        .collect()
}

/// The row that says a piped command has printed nothing yet (its output comes at the end).
pub(super) fn quiet_row() -> Row {
    vec![seg(
        format!("{RESULT_INDENT}(no output yet: piped output arrives at the end)"),
        Token::Dim,
    )]
}

/// "┄ 32 lines hidden · ctrl+o to expand ┄"
pub(super) fn hidden_row(count: usize, hint: &str) -> Row {
    let tail = if hint.is_empty() {
        String::new()
    } else {
        format!(" · {hint}")
    };
    vec![seg(
        format!("{RESULT_INDENT}┄ {count} lines hidden{tail} ┄"),
        Token::Muted,
    )]
}

/// How a finished call ended, from its error text. Pi's bash reports "Command aborted" and "Command timed out".
pub(super) fn outcome_of(is_error: bool, output: &str) -> Option<Outcome> {
    if !is_error {
        return None;
    }
    let lower = output.to_lowercase();
    if lower.contains("command timed out after") {
        return Some(Outcome::Timeout);
    }
    let aborted = lower.contains("command aborted")
        || lower.contains("operation aborted")
        || lower.split('\n').any(|l| l.trim_end_matches('\r') == "aborted");
    aborted.then_some(Outcome::Interrupted)
}

/// Drops trailing blank lines only. Blank lines in the middle of a result are kept.
pub(super) fn trim_end(lines: Vec<String>) -> Vec<String> {
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
    let mut lines = lines;
    lines.truncate(end);
    lines
}

/// The rows an expanded result stops at: none where find widens the block.
pub(super) fn expanded_cap(widened: bool) -> usize {
    if widened { usize::MAX } else { WORK_EXPANDED_LINES }
}

/// The rows of a body, bounded: expanded up to [`WORK_EXPANDED_LINES`]; collapsed, the head and the tail with the
/// hidden count between. A body of up to [`WORK_WHOLE_LINES`] shows whole.
pub(super) fn bounded(body: Vec<Row>, expanded: bool, hint: &str) -> Vec<Row> {
    if expanded {
        let hidden = body.len().saturating_sub(WORK_EXPANDED_LINES);
        let mut rows: Vec<Row> = body.into_iter().take(WORK_EXPANDED_LINES).collect();
        if hidden > 0 {
            rows.push(vec![seg(
                format!("{RESULT_INDENT}┄ {hidden} more lines (output capped at {WORK_EXPANDED_LINES}) ┄"),
                Token::Muted,
            )]);
        }
        return rows;
    }
    if body.len() <= WORK_WHOLE_LINES {
        return body;
    }
    let hidden = body.len() - WORK_HEAD_LINES - WORK_TAIL_LINES;
    let mut rows: Vec<Row> = body[..WORK_HEAD_LINES].to_vec();
    rows.push(hidden_row(hidden, hint));
    rows.extend_from_slice(&body[body.len() - WORK_TAIL_LINES..]);
    rows
}

/// The rows of what the user's own command printed. It was run to be read, so far more of it shows than of a call's result:
/// up to [`OWN_LINES`] rows, the last ones of a longer output, below the count of the hidden ones.
pub(super) fn own_rows(output: &str, expanded: bool, cap: usize, hint: &str) -> Vec<Row> {
    let lines = trim_end(output.split('\n').map(str::to_owned).collect());
    let rows = text_rows(&lines, Token::ToolOutput);
    if rows.len() <= if expanded { cap } else { OWN_LINES } {
        return rows;
    }
    if expanded {
        return bounded(rows, true, hint);
    }
    let hidden = rows.len() - OWN_LINES;
    let mut shown = vec![hidden_row(hidden, hint)];
    shown.extend(rows.into_iter().skip(hidden));
    shown
}

/// Text lines as result rows in `tone`, indented.
pub(super) fn text_rows(lines: &[String], tone: Token) -> Vec<Row> {
    lines
        .iter()
        .map(|line| vec![out(format!("{RESULT_INDENT}{line}"), tone)])
        .collect()
}

/// The result of a finished call, as the tool reported it.
pub(super) struct ResultInput<'a> {
    pub(super) text: &'a str,
    pub(super) is_error: bool,
    /// The call was refused, not run: its message is a warning, not a failure.
    pub(super) refused: bool,
    /// The result carries an image block (read of an image file).
    pub(super) image: bool,
    /// The rows an expanded result stops at (see [`expanded_cap`]).
    pub(super) cap: usize,
}

/// Rows for a finished call's result. A failure is a red ✗ line with its body; an image read and a read of text show
/// nothing unless expanded (the header names the path and the range).
pub(super) fn result_rows(
    tool: &str,
    result: &ResultInput<'_>,
    expanded: bool,
    hint: &str,
    icons: IconMode,
) -> Vec<Row> {
    let g = glyphs(icons);
    let body = trim_end(result.text.split('\n').map(str::to_owned).collect());
    let cut = |rows: Vec<Row>| {
        if expanded && rows.len() <= result.cap {
            rows
        } else {
            bounded(rows, expanded, hint)
        }
    };
    if result.is_error {
        let (mark, tone) = if result.refused {
            ("!", Token::Warning)
        } else {
            (g.failed, Token::Error)
        };
        let Some((first, rest)) = body.split_first() else {
            return vec![vec![seg(format!("{mark} tool failed"), tone).bold()]];
        };
        let mut rows = vec![vec![seg(format!("{mark} {first}"), tone).bold()]];
        rows.extend(cut(text_rows(rest, tone)));
        return rows;
    }
    if tool == "read" && (result.image || !expanded) {
        return Vec::new();
    }
    if body.is_empty() {
        return Vec::new();
    }
    cut(text_rows(&body, Token::Dim))
}

/// The mark of a notice by its level: ✗ error, ! warning, ✓ success, · the rest.
pub(super) fn notice_mark(token: Token, icons: IconMode) -> &'static str {
    let g = glyphs(icons);
    match token {
        Token::Error => g.failed,
        Token::Warning => "!",
        Token::Success => g.done,
        _ => g.dot,
    }
}

/// The user prompt gets its glyph on the first line. Later lines are indented to line up under the text.
pub(super) fn prompt_markdown(markdown: &str, icons: IconMode) -> String {
    markdown
        .split('\n')
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                format!("{} {line}", glyphs(icons).pointer)
            } else {
                format!("{RESULT_INDENT}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const HINT: &str = "ctrl+o to expand";

    /// Plain text of rows, one line per row.
    fn plain_rows(rows: &[Row]) -> String {
        rows.iter()
            .map(|row| row.iter().map(|s| s.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }
    /// One entry per row. Segments without a tone show as "-", and hex segments as "hex".
    fn tones(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                row.iter()
                    .map(|s| match (s.tone, s.hex) {
                        (Some(t), _) => format!("{t:?}").to_lowercase(),
                        (None, Some(_)) => "hex".to_owned(),
                        (None, None) => "-".to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect()
    }
    fn lines(count: usize, prefix: &str) -> String {
        (0..count)
            .map(|i| format!("{prefix} {}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn result(text: &str, is_error: bool) -> ResultInput<'_> {
        ResultInput {
            cap: WORK_EXPANDED_LINES,
            text,
            is_error,
            refused: false,
            image: false,
        }
    }

    // Port of modes.test.ts: "glyph colour: dim while running, muted on the pulse, green when done, red on error,
    // indigo for subagent".
    #[test]
    fn glyph_colour_follows_the_state() {
        assert_eq!(
            glyph(CallState::Running, "bash", false, None, None, IconMode::Nerd),
            seg("●", Token::Dim)
        );
        assert_eq!(
            glyph(CallState::Running, "bash", true, None, None, IconMode::Nerd),
            seg("●", Token::Muted)
        );
        assert_eq!(
            glyph(CallState::Ok, "bash", false, None, None, IconMode::Nerd),
            seg("●", Token::Success)
        );
        assert_eq!(
            glyph(CallState::Error, "bash", false, None, None, IconMode::Nerd),
            seg("●", Token::Error)
        );
        assert_eq!(
            glyph(CallState::Error, "subagent", false, None, None, IconMode::Nerd),
            seg("●", Token::Error),
            "a failed subagent call is red"
        );
        assert_eq!(
            glyph(CallState::Running, "subagent", false, None, None, IconMode::Nerd),
            Seg {
                hex: Some(SUBAGENT_HEX),
                ..plain("●")
            }
        );
        assert_eq!(
            glyph(CallState::Ok, "subagent", false, None, None, IconMode::Nerd).hex,
            Some(Color::Rgb(0x8F, 0x7F, 0xE3))
        );
        assert_eq!(SUBAGENT_HEX, Color::Rgb(0x8F, 0x7F, 0xE3));
    }

    // Port of modes.test.ts: "arguments: key=value in the order the model sent them, JSON values, body text left out of
    // edit and write". Keys come out alphabetical (serde_json keeps no insertion order here).
    #[test]
    fn arguments_are_json_pairs_without_the_body_text() {
        assert_eq!(
            arg_pairs("bash", &json!({ "command": "a\nb", "timeout": 5 })),
            vec![
                ("command".to_owned(), "\"a\\nb\"".to_owned()),
                ("timeout".to_owned(), "5".to_owned())
            ]
        );
        assert_eq!(
            arg_pairs("edit", &json!({ "path": "a", "oldText": "x", "newText": "y" })),
            vec![("path".to_owned(), "\"a\"".to_owned())]
        );
        assert_eq!(
            arg_pairs("write", &json!({ "path": "a", "content": "z" })),
            vec![("path".to_owned(), "\"a\"".to_owned())]
        );
        assert_eq!(
            arg_pairs("subagent", &json!({ "agent": "scout", "task": "x" })),
            vec![
                ("agent".to_owned(), "\"scout\"".to_owned()),
                ("task".to_owned(), "\"x\"".to_owned())
            ]
        );
    }

    // Port of modes.test.ts: "the header holds every argument in full: a long task is never cut". The Rust header holds
    // them in full too; the transcript cuts the collapsed header to one line (its expanded form keeps the whole text).
    #[test]
    fn the_header_holds_every_argument_in_full() {
        let task = "x".repeat(400);
        let row = header_row(
            "subagent",
            &json!({ "task": task }),
            CallState::Ok,
            false,
            None,
            HeaderInfo::default(),
            IconMode::Nerd,
        );
        assert_eq!(plain_rows(&[row]), format!("● subagent task=\"{task}\""));
    }

    // Port of modes.test.ts: "a read shows no content unless expanded (its header has the path and range); errors still
    // show". Work mode only: the full-mode cases are not ported.
    #[test]
    fn a_read_shows_no_content_unless_expanded_and_errors_still_show() {
        assert_eq!(
            result_rows("read", &result("a\nb", false), false, HINT, IconMode::Nerd),
            Vec::<Row>::new()
        );
        assert_eq!(
            plain_rows(&result_rows("read", &result("a\nb", false), true, HINT, IconMode::Nerd)),
            "  a\n  b"
        );
        assert!(
            plain_rows(&result_rows(
                "read",
                &result("ENOENT", true),
                false,
                HINT,
                IconMode::Nerd
            ))
            .contains("ENOENT")
        );
    }

    // Port of modes.test.ts: "results are dim and indented two spaces".
    #[test]
    fn results_are_dim_and_indented_two_spaces() {
        assert_eq!(
            tones(&result_rows(
                "bash",
                &result("a\nb", false),
                false,
                HINT,
                IconMode::Nerd
            )),
            vec!["dim", "dim"]
        );
        assert_eq!(
            plain_rows(&result_rows("bash", &result("a", false), false, HINT, IconMode::Nerd)),
            "  a"
        );
    }

    // Port of modes.test.ts: "work caps at the preview lines, expanded at the expanded cap".
    #[test]
    fn work_caps_at_the_preview_lines_and_expanded_at_the_expanded_cap() {
        let work = result_rows(
            "bash",
            &result(&lines(WORK_HEAD_LINES + WORK_TAIL_LINES + 4, "line"), false),
            false,
            HINT,
            IconMode::Nerd,
        );
        assert_eq!(work.len(), WORK_HEAD_LINES + WORK_TAIL_LINES + 1);
        let big = result_rows(
            "bash",
            &result(&lines(WORK_EXPANDED_LINES + 100, "line"), false),
            true,
            HINT,
            IconMode::Nerd,
        );
        assert_eq!(big.len(), WORK_EXPANDED_LINES + 1);
        assert_eq!(
            plain_rows(&[big.last().cloned().unwrap_or_default()]),
            format!("  ┄ 100 more lines (output capped at {WORK_EXPANDED_LINES}) ┄")
        );
    }

    // Port of modes.test.ts: "a failure is a red ✗ line in work, and the body under it".
    #[test]
    fn a_failure_is_a_red_cross_line_with_its_body() {
        let bad = "trace\nCommand exited with code 1";
        assert_eq!(
            plain_rows(&result_rows("bash", &result(bad, true), false, HINT, IconMode::Nerd)),
            "✗ trace\n  Command exited with code 1"
        );
        assert_eq!(
            plain_rows(&result_rows("bash", &result("", true), false, HINT, IconMode::Nerd)),
            "✗ tool failed"
        );
        assert_eq!(
            tones(&result_rows("bash", &result(bad, true), false, HINT, IconMode::Nerd)),
            vec!["error", "error"]
        );
    }

    // Port of modes.test.ts: "an image read leaves no body in work, because the header names the image".
    #[test]
    fn an_image_read_leaves_no_body() {
        let image = ResultInput {
            cap: WORK_EXPANDED_LINES,
            text: "Read image file [image/png]",
            is_error: false,
            refused: false,
            image: true,
        };
        // Not even expanded: the note about the image file is not a body.
        for expanded in [false, true] {
            assert_eq!(
                result_rows("read", &image, expanded, HINT, IconMode::Nerd),
                Vec::<Row>::new()
            );
        }
    }

    // Port of modes.test.ts: "a complete call waiting for the rest of the message says queued" is not ported: the
    // transcript has no queued state (a call runs as soon as its arguments are complete).

    // Port of modes.test.ts: "the pulse changes the running glyph between dim and muted".
    #[test]
    fn the_pulse_changes_the_running_glyph_between_dim_and_muted() {
        let bash = header_row(
            "bash",
            &json!({ "command": "x" }),
            CallState::Running,
            false,
            None,
            HeaderInfo::default(),
            IconMode::Nerd,
        );
        assert_eq!(bash[0].tone, Some(Token::Dim));
        let bash = header_row(
            "bash",
            &json!({ "command": "x" }),
            CallState::Running,
            true,
            None,
            HeaderInfo::default(),
            IconMode::Nerd,
        );
        assert_eq!(bash[0].tone, Some(Token::Muted));
    }

    // Port of rows.test.ts: "running: second line from 1s with the timeout budget bar and the esc hint".
    #[test]
    fn running_second_line_from_one_second_with_the_budget_bar() {
        assert_eq!(
            running_row(
                &json!({ "timeout": 60 }),
                Live {
                    frame: 0,
                    elapsed_ms: 500,
                    stop_armed: false,
                },
                IconMode::Nerd
            ),
            None
        );
        assert_eq!(
            plain_rows(&[running_row(
                &json!({ "timeout": 580 }),
                Live {
                    frame: 0,
                    elapsed_ms: 12_000,
                    stop_armed: false,
                },
                IconMode::Nerd
            )
            .unwrap_or_default()]),
            "  running 12s / 9m40s ▰▱▱▱▱▱▱▱▱▱  · esc to interrupt"
        );
        assert_eq!(
            plain_rows(&[running_row(
                &json!({}),
                Live {
                    frame: 0,
                    elapsed_ms: 75_000,
                    stop_armed: false,
                },
                IconMode::Nerd
            )
            .unwrap_or_default()]),
            "  running 1m15s  · esc to interrupt"
        );
        let header = header_row(
            "bash",
            &json!({ "command": "go test ./..." }),
            CallState::Running,
            false,
            Some(Live {
                frame: 1,
                elapsed_ms: 3000,
                stop_armed: false,
            }),
            HeaderInfo::default(),
            IconMode::Nerd,
        );
        assert_eq!(header[0].text, "⠙");
    }

    // Port of rows.test.ts: "finished: duration from 1s, interrupted in yellow, timed out in red".
    #[test]
    fn finished_duration_from_one_second_interrupted_in_yellow_timed_out_in_red() {
        let done = |ms| HeaderInfo {
            duration_ms: Some(ms),
            ..HeaderInfo::default()
        };
        assert_eq!(
            plain_rows(&[header_row(
                "bash",
                &json!({ "command": "ls" }),
                CallState::Ok,
                false,
                None,
                done(400),
                IconMode::Nerd
            )]),
            "● bash  $ ls"
        );
        assert_eq!(
            plain_rows(&[header_row(
                "bash",
                &json!({ "command": "go test" }),
                CallState::Ok,
                false,
                None,
                done(4400),
                IconMode::Nerd
            )]),
            "● bash  $ go test  4.4s"
        );
        let intr = HeaderInfo {
            outcome: Some(Outcome::Interrupted),
            ..done(133_000)
        };
        let row = header_row(
            "bash",
            &json!({ "command": "sleep 9" }),
            CallState::Error,
            false,
            None,
            intr,
            IconMode::Nerd,
        );
        assert!(plain_rows(std::slice::from_ref(&row)).ends_with("interrupted after 2m13s"));
        assert_eq!(row[0].tone, Some(Token::Warning));
        assert_eq!(row.last().and_then(|s| s.tone), Some(Token::Warning));
        let to = HeaderInfo {
            outcome: Some(Outcome::Timeout),
            ..done(180_000)
        };
        let row = header_row(
            "bash",
            &json!({ "command": "x" }),
            CallState::Error,
            false,
            None,
            to,
            IconMode::Nerd,
        );
        assert!(plain_rows(std::slice::from_ref(&row)).ends_with("timed out after 3m00s"));
        assert_eq!(row.last().and_then(|s| s.tone), Some(Token::Error));
        assert_eq!(format_duration(65_000), "1m05s");
        assert_eq!(
            outcome_of(true, "partial\n\nCommand aborted"),
            Some(Outcome::Interrupted)
        );
        assert_eq!(
            outcome_of(true, "Command timed out after 30 seconds"),
            Some(Outcome::Timeout)
        );
        assert_eq!(outcome_of(true, "exit 1"), None);
    }

    // Port of rows.test.ts: "short headers for read, edit, grep, find and ls, paths relative to cwd" (the cwd cases use
    // short_path with a cwd; the transcript passes none).
    #[test]
    fn short_headers_for_read_edit_grep_find_and_ls() {
        let cwd = "C:\\Users\\me\\proj";
        assert_eq!(short_path("C:/Users/me/proj/src/a.ts", Some(cwd)), "src/a.ts");
        assert_eq!(short_path("D:/other/a.ts", Some(cwd)), "D:/other/a.ts");
        let read = header_row(
            "read",
            &json!({ "path": "src/a.ts", "offset": 120, "limit": 56 }),
            CallState::Ok,
            false,
            None,
            HeaderInfo::default(),
            IconMode::Nerd,
        );
        assert_eq!(plain_rows(&[read]), "● read  src/a.ts:120-175");
        let edit = HeaderInfo {
            diff_stat: Some((42, 6)),
            ..HeaderInfo::default()
        };
        assert_eq!(
            plain_rows(&[header_row(
                "edit",
                &json!({ "path": "src/a.ts", "edits": [] }),
                CallState::Ok,
                false,
                None,
                edit,
                IconMode::Nerd
            )]),
            "● edit  src/a.ts  +42 -6"
        );
        assert_eq!(
            plain_rows(&[header_row(
                "grep",
                &json!({ "pattern": "alt+q", "path": "extensions/" }),
                CallState::Ok,
                false,
                None,
                HeaderInfo::default(),
                IconMode::Nerd
            )]),
            "● grep  \"alt+q\" in extensions/"
        );
        assert_eq!(
            plain_rows(&[header_row(
                "ls",
                &json!({}),
                CallState::Ok,
                false,
                None,
                HeaderInfo::default(),
                IconMode::Nerd
            )]),
            "● ls  ."
        );
        assert_eq!(
            plain_rows(&[header_row(
                "custom_tool",
                &json!({ "a": 1 }),
                CallState::Ok,
                false,
                None,
                HeaderInfo::default(),
                IconMode::Nerd
            )]),
            "● custom_tool a=1"
        );
    }

    // Port of rows.test.ts: "live tail: last 3 non-empty lines, no gutter".
    #[test]
    fn live_tail_is_the_last_three_non_empty_lines() {
        assert_eq!(plain_rows(&live_tail_rows("a\nb\n\nc\nd\n")), "  b\n  c\n  d");
    }

    // Port of modes.test.ts: "the header holds..." is above; the prompt case follows.
    // Port of modes.test.ts: "prompt: the glyph on the first line, the later lines indented under the text".
    /// A running card in the unicode tier, with its budget bar, a failed result and a prompt: every character is in the
    /// console repertoire.
    #[test]
    fn unicode_running_card_writes_console_characters() {
        let args = json!({ "command": "go test", "timeout": 60 });
        let live = Live {
            frame: 3,
            elapsed_ms: 12_000,
            stop_armed: false,
        };
        let icons = IconMode::Unicode;
        let mut texts: Vec<String> = Vec::new();
        texts.extend(
            plain_rows(&[header_row(
                "bash",
                &args,
                CallState::Running,
                false,
                Some(live),
                HeaderInfo::default(),
                icons,
            )])
            .chars()
            .map(String::from),
        );
        texts.extend(
            plain_rows(&[running_row(&args, live, icons).expect("a second row")])
                .chars()
                .map(String::from),
        );
        texts.extend(
            plain_rows(&[card_running_label(&args, live, true, "ctrl+o", 60, icons).expect("a label")])
                .chars()
                .map(String::from),
        );
        let failed = ResultInput {
            cap: WORK_EXPANDED_LINES,
            text: "boom",
            is_error: true,
            refused: false,
            image: false,
        };
        texts.extend(
            plain_rows(&result_rows("bash", &failed, false, HINT, icons))
                .chars()
                .map(String::from),
        );
        texts.extend(prompt_markdown("do it", icons).chars().map(String::from));
        texts.extend(notice_mark(Token::Error, icons).chars().map(String::from));
        for c in texts.concat().chars() {
            assert!(
                spidair_testkit::repertoire::in_repertoire(c),
                "{c:?} is not in the repertoire"
            );
        }
    }

    #[test]
    fn prompt_has_the_glyph_on_the_first_line_and_later_lines_indented() {
        assert_eq!(prompt_markdown("do it again", IconMode::Nerd), "❯ do it again");
        assert_eq!(prompt_markdown("first\nsecond", IconMode::Nerd), "❯ first\n  second");
    }

    #[test]
    fn notices_mark_their_level() {
        assert_eq!(notice_mark(Token::Error, IconMode::Nerd), "✗");
        assert_eq!(notice_mark(Token::Warning, IconMode::Nerd), "!");
        assert_eq!(notice_mark(Token::Success, IconMode::Nerd), "✓");
        assert_eq!(notice_mark(Token::Muted, IconMode::Nerd), "·");
    }

    #[test]
    fn collapsed_bodies_show_whole_up_to_head_plus_tail_plus_one() {
        let rows = bounded(
            text_rows(
                &["a".into(), "b".into(), "c".into(), "d".into(), "e".into()],
                Token::Dim,
            ),
            false,
            HINT,
        );
        assert_eq!(rows.len(), 5);
        let rows = bounded(
            text_rows(&(1..=9).map(|i| i.to_string()).collect::<Vec<_>>(), Token::Dim),
            false,
            HINT,
        );
        assert_eq!(
            plain_rows(&rows),
            "  1\n  2\n  ┄ 5 lines hidden · ctrl+o to expand ┄\n  8\n  9"
        );
    }
}
