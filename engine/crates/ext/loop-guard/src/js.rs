//! JavaScript semantics the TypeScript source relies on: UTF-16 lengths and slices, `\s` and `trim`, `String()`,
//! `JSON.stringify` (with sorted keys, the canonical form the source builds by hand), and `Number` text.

use serde_json::{Map, Value};

/// Length in UTF-16 code units, like JavaScript `String.length`.
pub(crate) fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Text from UTF-16 code units. A lone surrogate (a cut inside a pair) becomes U+FFFD: Rust strings cannot hold it.
pub(crate) fn from_units(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `short(s, max)` of the source: at most `max` UTF-16 units, the last three replaced by "..." when cut.
pub(crate) fn short(text: &str, max: usize) -> String {
    if len16(text) <= max {
        return text.to_string();
    }
    let units: Vec<u16> = text.encode_utf16().take(max.saturating_sub(3)).collect();
    format!("{}...", from_units(&units))
}

/// The characters JavaScript `\s` matches (`WhiteSpace` and `LineTerminator`, including U+FEFF).
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// `s.trim()` in JavaScript.
pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `s.trimStart()` in JavaScript.
pub(crate) fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// `s.replace(/\s+/g, " ").trim()`: runs of whitespace become one space and the ends are dropped.
pub(crate) fn collapse_spaces(text: &str) -> String {
    text.split(is_js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `String(value)` for a JSON-derived value. `None` is `undefined`.
pub(crate) fn string_of(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    string_of(Some(item))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_string(),
    }
}

/// `String(value ?? "")`: `undefined` and `null` give the empty string.
pub(crate) fn string_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        other => string_of(other),
    }
}

/// A JavaScript number as `String(n)` prints it: integral values have no fraction part.
fn number_text(x: f64) -> String {
    if x == 0.0 {
        "0".to_string()
    } else if x.is_finite() && x.fract() == 0.0 && x.abs() < 1e21 {
        format!("{x:.0}")
    } else {
        format!("{x}")
    }
}

/// `JSON.stringify(value)` for a JSON value, with object keys in sorted (UTF-16) order. The source's `canonicalJson`
/// has the same output for values without `undefined`, which JSON data never has.
pub(crate) fn json_text(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_text(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(items) => format!("[{}]", items.iter().map(json_text).collect::<Vec<_>>().join(",")),
        Value::Object(map) => format!("{{{}}}", members(map).join(",")),
    }
}

fn members(map: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    keys.into_iter()
        .map(|key| {
            let value = json_text(&map[key]);
            format!("{}:{value}", json_text(&Value::String(key.clone())))
        })
        .collect()
}

/// The duration pattern of `normalizeVolatile`, matched by hand (the regex crate has no lookahead):
/// `\b\d+(?:\.\d+)?\s?UNIT(?![A-Za-z])(?:\s?\d+(?:\.\d+)?(?:ms|s|m|h)(?![A-Za-z]))*`, with the units in the source's order.
pub(crate) fn replace_durations(text: &str) -> String {
    const FIRST_UNITS: [&str; 17] = [
        "milliseconds",
        "ms",
        "seconds",
        "second",
        "secs",
        "sec",
        "s",
        "minutes",
        "minute",
        "mins",
        "min",
        "m",
        "hours",
        "hour",
        "hrs",
        "hr",
        "h",
    ];
    const MORE_UNITS: [&str; 4] = ["ms", "s", "m", "h"];
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = duration_end(bytes, i, &FIRST_UNITS, &MORE_UNITS) {
            out.extend_from_slice(b"<duration>");
            i = end;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    // Only ASCII is replaced and the other bytes are copied in order, so the output is valid UTF-8.
    String::from_utf8_lossy(&out).into_owned()
}

/// The end of one duration starting at `i`, if one starts there.
fn duration_end(b: &[u8], i: usize, first: &[&str], more: &[&str]) -> Option<usize> {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    if !b.get(i)?.is_ascii_digit() || (i > 0 && word(b[i - 1])) {
        return None;
    }
    let mut j = number_end(b, i);
    j = skip_space(b, j);
    let unit_end = unit_at(b, j, first)?;
    let mut end = unit_end;
    loop {
        let mut k = skip_space(b, end);
        if !b.get(k).is_some_and(u8::is_ascii_digit) {
            break;
        }
        k = number_end(b, k);
        match unit_at(b, k, more) {
            Some(next) => end = next,
            None => break,
        }
    }
    Some(end)
}

/// The end of the digits (and an optional fraction) starting at `i`.
fn number_end(b: &[u8], i: usize) -> usize {
    let mut j = digits_end(b, i);
    if b.get(j) == Some(&b'.') && b.get(j + 1).is_some_and(u8::is_ascii_digit) {
        j = digits_end(b, j + 1);
    }
    j
}

fn digits_end(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    i
}

/// `\s?`: one optional whitespace byte.
fn skip_space(b: &[u8], i: usize) -> usize {
    if b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i + 1
    } else {
        i
    }
}

/// The first unit in `units` that starts at `i` and is not followed by an ASCII letter.
fn unit_at(b: &[u8], i: usize, units: &[&str]) -> Option<usize> {
    units.iter().find_map(|unit| {
        let end = i + unit.len();
        let matches = b.get(i..end) == Some(unit.as_bytes());
        let followed_by_letter = b.get(end).is_some_and(u8::is_ascii_alphabetic);
        (matches && !followed_by_letter).then_some(end)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lengths_and_slices_count_utf16_units() {
        assert_eq!(len16("a\u{1F600}"), 3);
        assert_eq!(short("abcdef", 6), "abcdef");
        assert_eq!(short("abcdefgh", 6), "abc...");
        // The cut lands inside the surrogate pair of the emoji: the lone half becomes U+FFFD.
        assert_eq!(short("a\u{1F600}bcd", 5), "a\u{FFFD}...");
        assert_eq!(from_units(&[0x61, 0x62]), "ab");
    }

    #[test]
    fn js_whitespace_and_trim_follow_the_source() {
        assert!(is_js_space('\u{FEFF}'));
        assert!(!is_js_space('\u{85}'));
        assert_eq!(trim("\u{FEFF} x \t"), "x");
        assert_eq!(trim_start("  x "), "x ");
        assert_eq!(collapse_spaces(" a \n\t b  "), "a b");
        assert_eq!(collapse_spaces("   "), "");
    }

    #[test]
    fn string_of_matches_js_string_conversion() {
        assert_eq!(string_of(None), "undefined");
        assert_eq!(string_of(Some(&Value::Null)), "null");
        assert_eq!(string_of(Some(&json!(true))), "true");
        assert_eq!(string_of(Some(&json!(3))), "3");
        assert_eq!(string_of(Some(&json!(2.5))), "2.5");
        assert_eq!(string_of(Some(&json!([1, null, "x"]))), "1,,x");
        assert_eq!(string_of(Some(&json!({"a": 1}))), "[object Object]");
        assert_eq!(string_or_empty(None), "");
        assert_eq!(string_or_empty(Some(&Value::Null)), "");
        assert_eq!(string_or_empty(Some(&json!("t"))), "t");
    }

    #[test]
    fn json_text_sorts_keys_and_drops_fractions_of_whole_numbers() {
        assert_eq!(
            json_text(&json!({"b": 1.0, "a": [true, null, "q\"\n"]})),
            r#"{"a":[true,null,"q\"\n"],"b":1}"#
        );
        assert_eq!(json_text(&json!(-0.0)), "0");
        assert_eq!(
            json_text(&json!({"\u{E000}": 0, "\u{1F600}": 1})),
            "{\"\u{1F600}\":1,\"\u{E000}\":0}"
        );
    }
}
