//! JavaScript number and string semantics the TypeScript source relies on: `Math.round`, `Number` text, and
//! `String.length` (UTF-16 code units).

use serde_json::{Value, json};

/// Length in UTF-16 code units, like JavaScript `String.length`.
pub(crate) fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

/// JavaScript `Math.round` for the values used here (positive numbers round half up).
pub(crate) fn round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// A JSON number the way `JSON.stringify` writes it: integral values have no fraction part.
#[expect(
    clippy::cast_possible_truncation,
    reason = "integral and below 9e15, so the i64 holds it exactly"
)]
pub(crate) fn number_value(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// A number as JavaScript prints it in a template string.
#[expect(
    clippy::cast_possible_truncation,
    reason = "integral and below 1e21 (JavaScript prints these in full), so the i128 holds it"
)]
pub(crate) fn number_text(x: f64) -> String {
    if x.is_nan() {
        "NaN".into()
    } else if x.is_infinite() {
        if x > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else if x.fract() == 0.0 && x.abs() < 1e21 {
        format!("{}", x as i128)
    } else if x != 0.0 && (x.abs() >= 1e21 || x.abs() < 1e-6) {
        // JavaScript prints exponent form outside [1e-6, 1e21): `1e+21`, `1.5e-7` (Rust's `{:e}` has the same digits).
        let text = format!("{x:e}");
        let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
        let sign = if exp.starts_with('-') { "" } else { "+" };
        format!("{mantissa}e{sign}{exp}")
    } else {
        format!("{x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_number_prints_like_javascript() {
        assert_eq!(number_text(3.0), "3");
        assert_eq!(number_text(0.5), "0.5");
        assert_eq!(number_text(-0.0), "0");
        assert_eq!(
            number_text(1e20),
            "100000000000000000000",
            "JS prints integers in full below 1e21"
        );
        assert_eq!(number_text(1e21), "1e+21");
        assert_eq!(number_text(1.5e-7), "1.5e-7");
        assert_eq!(number_text(1e-6), "0.000001");
        assert_eq!(number_text(f64::INFINITY), "Infinity");
        assert_eq!(number_text(f64::NAN), "NaN");
    }

    #[test]
    fn a_json_number_is_an_integer_below_9e15_and_a_float_above() {
        assert_eq!(number_value(5.0), json!(5));
        assert_eq!(number_value(0.5), json!(0.5));
        assert_eq!(number_value(9.0e15), json!(9.0e15));
    }
}
