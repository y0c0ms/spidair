//! Small conversions shared by the fetchers. Each one follows the JavaScript rule the Node extension relies on
//! (truthiness, `Number()` coercion, `toFixed`), so the Rust port reads and prints the same values.

use serde_json::Value;

/// A JSON number, if the value is one (Node's `typeof x === "number"`).
pub(crate) fn number(v: Option<&Value>) -> Option<f64> {
    v?.as_f64()
}

/// A JSON string, if the value is one.
pub(crate) fn text(v: Option<&Value>) -> Option<String> {
    v?.as_str().map(str::to_owned)
}

/// JavaScript truthiness: `false`, `0`, `""`, `null` and a missing value are false; any other value is true.
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// JavaScript `Number(v)`: numbers as they are, `null` and `false` as 0, `true` as 1, strings trimmed (empty is 0),
/// anything else NaN.
pub(crate) fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// A used share as a whole percentage, 0..=100. Node's `clampPct`: a fraction in (0, 1] counts as a share of 1,
/// NaN and infinities count as 0.
/// A percentage, rounded and held to 0..=100. The value is taken as PERCENT, never rescaled: an API that reports
/// `1` means one percent, and guessing "<= 1 must be a fraction, so 100" turned `OpenCode`'s 1 % into 100 % (the same
/// guess exists in Node's `clampPct`, and it was wrong there too). A source whose field really is a 0..1 fraction
/// (Anthropic's `utilization`) scales it at the call site, where the unit is known.
pub(crate) fn clamp_pct(v: f64) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    let rounded = v.round().clamp(0.0, 100.0);
    // `rounded` is a whole number in 0..=100, so exactly one u8 matches.
    (0..=100u8).find(|i| (f64::from(*i) - rounded).abs() < 0.5).unwrap_or(0)
}

/// JavaScript `x.toFixed(2)`. The exact binary value is rounded to two places, and an exact tie rounds away from
/// zero (JS), where Rust's `{:.2}` would round it to even (`0.125` gives `0.13` in JS, `0.12` in Rust).
pub(crate) fn to_fixed2(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_owned();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-Infinity" } else { "Infinity" }.to_owned();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // 40 decimals show the exact expansion of any amount this code sees (a tie is exactly `..5` then zeros).
    let exact = format!("{:.40}", x.abs());
    let (int, frac) = exact.split_once('.').unwrap_or((&exact, ""));
    let (keep, rest) = frac.split_at(2);
    let tie = rest.starts_with('5') && rest[1..].bytes().all(|b| b == b'0');
    if !tie {
        return format!("{sign}{:.2}", x.abs());
    }
    let cents = int.parse::<u128>().unwrap_or(0) * 100 + keep.parse::<u128>().unwrap_or(0) + 1;
    format!("{sign}{}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn to_fixed2_rounds_exact_ties_away_from_zero_like_js() {
        assert_eq!(to_fixed2(0.125), "0.13");
        assert_eq!(to_fixed2(-0.125), "-0.13");
        assert_eq!(to_fixed2(2.5), "2.50");
        assert_eq!(to_fixed2(0.5), "0.50");
        assert_eq!(to_fixed2(0.0), "0.00");
        // Not exact ties: the binary value decides, as in JS.
        assert_eq!(to_fixed2(1.005), "1.00");
        assert_eq!(to_fixed2(1.115), "1.11");
        assert_eq!(to_fixed2(27.5), "27.50");
        assert_eq!(to_fixed2(f64::NAN), "NaN");
        assert_eq!(to_fixed2(f64::INFINITY), "Infinity");
    }

    #[test]
    fn truthy_follows_javascript() {
        let t = |v: Value| truthy(Some(&v));
        assert!(t(json!(true)) && t(json!(1)) && t(json!("x")) && t(json!([])) && t(json!({})));
        assert!(!t(json!(false)) && !t(json!(0)) && !t(json!("")) && !t(json!(null)));
        assert!(!truthy(None));
    }

    #[test]
    fn js_to_number_coerces_like_number() {
        assert_eq!(js_to_number(&json!(null)), 0.0);
        assert_eq!(js_to_number(&json!(true)), 1.0);
        assert_eq!(js_to_number(&json!(" 42 ")), 42.0);
        assert_eq!(js_to_number(&json!("")), 0.0);
        assert!(js_to_number(&json!("abc")).is_nan());
        assert!(js_to_number(&json!([1])).is_nan());
    }

    #[test]
    fn to_fixed2_rounds_ties_above_one_and_keeps_the_sign_of_negative_infinity() {
        assert_eq!(to_fixed2(1.125), "1.13");
        assert_eq!(to_fixed2(-2.375), "-2.38");
        assert_eq!(to_fixed2(f64::NEG_INFINITY), "-Infinity");
    }
}
