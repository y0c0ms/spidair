//! omp's `/loop` arguments (`Dat` in `loop-limit.ts`): an optional leading count or duration, an optional
//! `--while` / `--until` condition, and the rest as the inline prompt.
//!
//! Grammar, in this order:
//!
//! 1. Empty (after trimming) asks for nothing: a bare `/loop` is an unbounded loop that submits
//!    [`LOOP_PROMPT`](crate::LOOP_PROMPT).
//! 2. A first token that does not start with `[+-]` and a digit makes the whole argument text the prompt, no limit.
//!    The text still goes on through the flags, so `--until 'cargo test' fix it` starts with a flag, not prose.
//! 3. An all-digit token is a count. If the next word is a time unit it is a duration of `count × unit` and that word
//!    is dropped (`10 minutes`). A zero count, or one past `u32::MAX`, is an error.
//! 4. Any other token shaped `digits+unit+…` (`10m`, `1h30m`) is a duration; an unknown unit is an error, and so is a
//!    zero amount (`0s`).
//! 5. Anything else that began like a limit (`-1`, `+5`, `1.5h`, `10x10`) gets [`USAGE`]: a typo in a limit must
//!    surface, never become prompt text that starts an unbounded loop. A signed token (`-1`, `+5`) is limit-like but
//!    is not a count, exactly as in omp: it gets the usage line, not the count message. Only an all-digit `0`, or an
//!    amount past `u32::MAX`, gives `Loop count must be a positive integer.`
//! 6. Flags while the rest starts with `--`: only `--while` (stop when the command fails) and `--until` (stop when it
//!    succeeds) exist. An unknown flag, or a second condition flag, is an error.
//! 7. The flag's value is an optional `=` then the command: quoted (`'…'` or `"…"`), or the bare first token. A
//!    missing, empty or `-`-leading value is an error; an unterminated quote is one too. A bare single token is
//!    accepted on purpose — omp's own shell-word reader accepts one — and [`USAGE`] still asks for quotes, because
//!    only a quoted command may contain spaces.
//! 8. What is left, trimmed, is the prompt.

use std::str::CharIndices;

use crate::condition::Condition;
use crate::limit::Limit;

/// The message `/loop`'s errors end with: what the command accepts, with one example of each part.
pub const USAGE: &str = "Usage: /loop [count|duration] [--while|--until '<command>'] [prompt]. Examples: /loop 10, \
     /loop 10m, /loop 20 --until 'cargo test' fix the failing tests.";

/// A count that is zero, or past what a bound holds (omp's safe integer, narrowed to `u32`).
const COUNT_ERROR: &str = "Loop count must be a positive integer.";
/// A duration of zero (or one that overflows).
const DURATION_POSITIVE: &str = "Loop duration must be positive.";
/// A duration token with a unit that is not seconds, minutes or hours.
const DURATION_UNIT: &str = "Loop duration unit must be seconds, minutes, or hours.";
/// Both polarities in one command.
const ONE_CONDITION: &str = "Use only one of --while or --until.";

/// What `/loop`'s arguments ask for, all optional: bare `/loop` enables loop mode with no bound and no prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopArgs {
    /// The bound the operator typed, when there was one.
    pub limit: Option<Limit>,
    /// The `--while` / `--until` condition, when there was one.
    pub condition: Option<Condition>,
    /// The inline prompt: the text after the limit and the flags, or the whole argument when neither was given.
    pub prompt: Option<String>,
}

/// Parses `/loop`'s arguments; `Err` is the message the TUI shows as a notice (some end with [`USAGE`]).
pub fn parse(args: &str) -> Result<LoopArgs, String> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Ok(LoopArgs::default());
    }
    let (limit, rest) = take_limit(trimmed)?;
    let (condition, rest) = take_condition(rest)?;
    let prompt = (!rest.is_empty()).then(|| rest.to_owned());
    Ok(LoopArgs {
        limit,
        condition,
        prompt,
    })
}

/// Splits an optional leading limit off the argument text, returning it and the rest.
fn take_limit(input: &str) -> Result<(Option<Limit>, &str), String> {
    let (token, rest) = split_first(input);
    if !limit_like(token) {
        return Ok((None, input));
    }
    let token = token.to_ascii_lowercase();
    if token.bytes().all(|byte| byte.is_ascii_digit()) {
        let (limit, rest) = take_count(&token, rest)?;
        return Ok((Some(limit), rest));
    }
    if let Some(limit) = compound_duration(&token)? {
        return Ok((Some(limit), rest));
    }
    Err(USAGE.to_owned())
}

/// A count token (`10`), with the rest after it: a unit word next to it makes a duration (`10 minutes`).
fn take_count<'a>(token: &str, rest: &'a str) -> Result<(Limit, &'a str), String> {
    let (unit, after) = split_first(rest);
    if let Some(unit_ms) = unit_ms(unit) {
        let ms = amount(token)?
            .checked_mul(unit_ms)
            .ok_or_else(|| DURATION_POSITIVE.to_owned())?;
        return Ok((Limit::Duration { ms }, after));
    }
    Ok((Limit::Iterations(count(token)?), rest))
}

/// `10m`, `1h30m`: segments of digits and a unit, summed (omp's `parseCompoundDuration`). `None` when the token is
/// not duration-shaped at all (then [`USAGE`] is the answer); an `Err` when it is shaped like one but not usable.
fn compound_duration(token: &str) -> Result<Option<Limit>, String> {
    let Some(segments) = duration_segments(token) else {
        return Ok(None);
    };
    let mut total = 0_u64;
    for (amount_text, unit_text) in segments {
        let unit_ms = unit_ms(unit_text).ok_or_else(|| DURATION_UNIT.to_owned())?;
        total = amount(amount_text)?
            .checked_mul(unit_ms)
            .and_then(|ms| total.checked_add(ms))
            .ok_or_else(|| DURATION_POSITIVE.to_owned())?;
    }
    Ok(Some(Limit::Duration { ms: total }))
}

/// The `digits+letters` segments of a token shaped `(digits+letters+)+`, or `None` when it is not shaped like that.
fn duration_segments(token: &str) -> Option<Vec<(&str, &str)>> {
    let mut segments = Vec::new();
    let mut rest = token;
    while !rest.is_empty() {
        let (amount, after_amount) = split_while(rest, |c| c.is_ascii_digit());
        let (unit, after_unit) = split_while(after_amount, |c| c.is_ascii_alphabetic());
        if amount.is_empty() || unit.is_empty() {
            return None;
        }
        segments.push((amount, unit));
        rest = after_unit;
    }
    (!segments.is_empty()).then_some(segments)
}

/// A confirmed count: all digits, and positive.
fn count(token: &str) -> Result<u32, String> {
    match token.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(COUNT_ERROR.to_owned()),
    }
}

/// A confirmed amount of a duration unit: an integer, and positive.
fn amount(token: &str) -> Result<u64, String> {
    match token.parse::<u64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(DURATION_POSITIVE.to_owned()),
    }
}

/// The milliseconds of one time unit word (any case), when the word is one.
fn unit_ms(unit: &str) -> Option<u64> {
    match unit.to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1_000),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60_000),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600_000),
        _ => None,
    }
}

/// Whether a token begins like a limit attempt: `[+-]?` and then a digit.
fn limit_like(token: &str) -> bool {
    let mut chars = token.chars();
    match chars.next() {
        Some('+' | '-') => chars.next().is_some_and(|c| c.is_ascii_digit()),
        Some(c) => c.is_ascii_digit(),
        None => false,
    }
}

/// Splits an optional leading `--while` / `--until` flag off the argument text, returning it and the rest.
fn take_condition(input: &str) -> Result<(Option<Condition>, &str), String> {
    let mut rest = input.trim();
    let mut condition: Option<Condition> = None;
    while rest.starts_with("--") {
        let name = flag_name(rest);
        let Some(until) = polarity(name) else {
            return Err(format!("Unknown /loop flag {name}. {USAGE}"));
        };
        if condition.is_some() {
            return Err(ONE_CONDITION.to_owned());
        }
        let after_name = &rest[name.len()..];
        let value_text = after_name.strip_prefix('=').unwrap_or(after_name);
        let Some((value, after)) = shell_word(value_text) else {
            return Err(format!("{name} has an unterminated quote."));
        };
        let command = value.trim();
        if command.is_empty() || value_text.trim().starts_with('-') {
            return Err(format!(
                "{name} needs a shell command. Quote it when it contains spaces: /loop {name} 'cargo test'."
            ));
        }
        condition = Some(Condition {
            command: command.to_owned(),
            until,
        });
        rest = after;
    }
    Ok((condition, rest))
}

/// Whether a flag name is a known condition flag, and which polarity it is (`--until` is `true`).
fn polarity(name: &str) -> Option<bool> {
    match name {
        "--until" => Some(true),
        "--while" => Some(false),
        _ => None,
    }
}

/// The flag name at the start of `rest` (`--until`), or the whole first token when it is not shaped like a flag: the
/// name is `--` and a lowercase letter, then lowercase letters and dashes, then whitespace, `=` or the end.
fn flag_name(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    let mut end = 2;
    while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'-') {
        end += 1;
    }
    let named = end > 2
        && bytes[2].is_ascii_lowercase()
        && (end == bytes.len() || bytes[end].is_ascii_whitespace() || bytes[end] == b'=');
    if named {
        return &rest[..end];
    }
    rest.split_whitespace().next().unwrap_or(rest)
}

/// The next shell word of `text` (quotes and escapes removed) and the rest after it, trimmed. `None` when a quote is
/// left open. Only a double-quoted word takes escapes, unquoted `\x` loses its backslash, and a quote anywhere opens
/// the word — the same reading omp's `readShellWord` gives.
fn shell_word(text: &str) -> Option<(String, &str)> {
    let Some(start) = text.find(|c: char| !c.is_whitespace()) else {
        return Some((String::new(), ""));
    };
    let inner = &text[start..];
    let mut value = String::new();
    let mut quote: Option<char> = None;
    let mut end = inner.len();
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        if quote == Some(c) {
            quote = None;
            continue;
        }
        match quote {
            Some('\'') => value.push(c),
            Some(_) => quoted_char(c, &mut value, &mut chars),
            None => match c {
                '\'' | '"' => quote = Some(c),
                '\\' => value.push(chars.next().map_or('\\', |(_, next)| next)),
                c if c.is_whitespace() => {
                    end = i;
                    break;
                }
                c => value.push(c),
            },
        }
    }
    if quote.is_some() {
        return None;
    }
    Some((value, inner[end..].trim()))
}

/// One character of a double-quoted word: a backslash keeps only the four characters a shell lets it escape, and any
/// other backslash stays in the command.
fn quoted_char(c: char, value: &mut String, chars: &mut CharIndices<'_>) {
    if c != '\\' {
        value.push(c);
        return;
    }
    match chars.next() {
        Some((_, next)) if matches!(next, '"' | '\\' | '$' | '`') => value.push(next),
        Some((_, next)) => {
            value.push('\\');
            value.push(next);
        }
        None => value.push('\\'),
    }
}

/// Splits `text` into its first whitespace-delimited token and the rest, trimmed.
fn split_first(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.find(char::is_whitespace) {
        Some(end) => (&text[..end], text[end..].trim()),
        None => (text, ""),
    }
}

/// Splits `text` at the first character that fails `keep`: the run it keeps, and the rest.
fn split_while(text: &str, keep: impl Fn(char) -> bool) -> (&str, &str) {
    let end = text.find(|c: char| !keep(c)).unwrap_or(text.len());
    text.split_at(end)
}
