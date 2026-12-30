//! Number and time formatting of the prompt frame, and the timing of one response.
//!
//! Port of the Node `format.ts`. Negative, NaN and infinite inputs count as zero, as `num()` there does.

use super::Timing;
use crate::theme::Token;

/// The decode rate needs at least this many output tokens ...
const MIN_RATE_TOKENS: u64 = 200;
/// ... and at least this much time after the first token.
const MIN_RATE_WINDOW_MS: i128 = 1000;

/// Non-negative finite number, anything else is zero.
pub(super) fn num(n: f64) -> f64 {
    if n.is_finite() && n > 0.0 { n } else { 0.0 }
}

/// JavaScript `Math.round` for the non-negative values used here (halves go up).
pub(super) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// JavaScript `toFixed(digits)` for a non-negative finite number: the decimal rounded half up on the exact value.
/// Rust's own formatting rounds exact halves to even, which would print `1.25` as `1.2` where Node prints `1.3`.
fn to_fixed(x: f64, digits: usize) -> String {
    let exact = format!("{:.*}", digits + 30, x);
    let (int, frac) = exact.split_once('.').unwrap_or((&exact, ""));
    let mut all: Vec<u8> = int.bytes().chain(frac.bytes().take(digits)).map(|b| b - b'0').collect();
    if frac.as_bytes().get(digits).is_some_and(|&b| b >= b'5') {
        let mut i = all.len();
        loop {
            if i == 0 {
                all.insert(0, 1);
                break;
            }
            i -= 1;
            if all[i] == 9 {
                all[i] = 0;
            } else {
                all[i] += 1;
                break;
            }
        }
    }
    let int_len = all.len() - digits;
    let mut out: String = all[..int_len].iter().map(|d| char::from(d + b'0')).collect();
    if digits > 0 {
        out.push('.');
        out.extend(all[int_len..].iter().map(|d| char::from(d + b'0')));
    }
    out
}

/// Drops a trailing `.0`.
fn trim_zero(s: String) -> String {
    match s.strip_suffix(".0") {
        Some(head) => head.to_owned(),
        None => s,
    }
}

/// Token counts: `999`, `1.2k`, `123k`, `1.2M`. Rounding never prints `1000k`.
pub fn fmt_tokens(value: f64) -> String {
    let n = js_round(num(value));
    if n < 1000.0 {
        format!("{n:.0}")
    } else if n < 10_000.0 {
        format!("{}k", trim_zero(to_fixed(n / 1000.0, 1)))
    } else if n < 999_500.0 {
        format!("{:.0}k", js_round(n / 1000.0))
    } else if n < 9_950_000.0 {
        format!("{}M", trim_zero(to_fixed(n / 1_000_000.0, 1)))
    } else {
        format!("{:.0}M", js_round(n / 1_000_000.0))
    }
}

/// Elapsed time: `42s`, `33m`, `1h05m`.
pub fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        return format!("{s}s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m");
    }
    format!("{}h{:02}m", m / 60, m % 60)
}

/// Time to first token: `80ms`, `0.6s`.
pub fn fmt_ttft(ms: f64) -> String {
    let n = num(ms);
    if n < 100.0 {
        format!("{:.0}ms", js_round(n))
    } else {
        format!("{}s", to_fixed(n / 1000.0, 1))
    }
}

/// Decode rate as a bare number: `52`, `38.5`.
pub fn fmt_rate(tokens_per_second: f64) -> String {
    let n = num(tokens_per_second);
    if n >= 100.0 {
        format!("{:.0}", js_round(n))
    } else {
        trim_zero(to_fixed(n, 1))
    }
}

/// Dollars with no icon: `$0.001`.
pub fn fmt_cost(dollars: f64) -> String {
    format!("${}", to_fixed(num(dollars), 3))
}

/// Colour of the context percent (already rounded for the screen): dim when unknown, red above 90, amber otherwise.
pub fn context_color(percent: Option<f64>) -> Token {
    match percent {
        None => Token::Dim,
        Some(p) if p > 90.0 => Token::Error,
        Some(_) => Token::Warning,
    }
}

/// Time to first token and decode speed of one response. The decode speed is output tokens over the time after the
/// first token, and only when both are large enough to mean something.
#[expect(
    clippy::cast_precision_loss,
    reason = "milliseconds and token counts stay far below 2^52"
)]
pub fn compute_timing(start_ms: Option<u64>, first_token_ms: Option<u64>, end_ms: u64, output_tokens: u64) -> Timing {
    let mut timing = Timing::default();
    if let (Some(start), Some(first)) = (start_ms, first_token_ms)
        && first >= start
    {
        timing.ttft_ms = Some((first - start) as f64);
    }
    let window = first_token_ms.map_or(0, |first| i128::from(end_ms) - i128::from(first));
    if output_tokens >= MIN_RATE_TOKENS && window >= MIN_RATE_WINDOW_MS {
        timing.decode_tps = Some(output_tokens as f64 / (window as f64 / 1000.0));
    }
    timing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_switch_units_without_printing_1000k() {
        assert_eq!(fmt_tokens(0.0), "0");
        assert_eq!(fmt_tokens(999.0), "999");
        assert_eq!(fmt_tokens(1000.0), "1k");
        assert_eq!(fmt_tokens(1234.0), "1.2k");
        assert_eq!(fmt_tokens(1250.0), "1.3k");
        assert_eq!(fmt_tokens(9999.0), "10k");
        assert_eq!(fmt_tokens(123_000.0), "123k");
        assert_eq!(fmt_tokens(999_499.0), "999k");
        assert_eq!(fmt_tokens(999_500.0), "1M");
        assert_eq!(fmt_tokens(1_234_567.0), "1.2M");
        assert_eq!(fmt_tokens(12_000_000.0), "12M");
        assert_eq!(fmt_tokens(-5.0), "0");
        assert_eq!(fmt_tokens(f64::NAN), "0");
    }

    #[test]
    fn elapsed_rate_ttft_and_cost_formats() {
        assert_eq!(fmt_elapsed(42_000), "42s");
        assert_eq!(fmt_elapsed(33 * 60_000), "33m");
        assert_eq!(fmt_elapsed(65 * 60_000), "1h05m");
        assert_eq!(fmt_ttft(600.0), "0.6s");
        assert_eq!(fmt_ttft(80.0), "80ms");
        assert_eq!(fmt_rate(38.46), "38.5");
        assert_eq!(fmt_rate(120.4), "120");
        assert_eq!(fmt_rate(52.0), "52");
        assert_eq!(fmt_cost(0.001), "$0.001");
        assert_eq!(fmt_cost(0.0), "$0.000");
    }

    #[test]
    fn each_format_changes_its_unit_at_the_unit() {
        assert_eq!(fmt_tokens(9_949_999.0), "9.9M");
        assert_eq!(fmt_tokens(9_950_000.0), "10M");
        assert_eq!(
            [fmt_elapsed(59_999), fmt_elapsed(60_000), fmt_elapsed(60 * 60_000)],
            ["59s", "1m", "1h00m"]
        );
        assert_eq!(fmt_ttft(100.0), "0.1s");
        // The sum of no costs is `-0.0` in Rust.
        assert_eq!(fmt_cost(-0.0), "$0.000");
    }

    #[test]
    fn context_colour_thresholds() {
        assert_eq!(context_color(Some(71.0)), Token::Warning);
        assert_eq!(context_color(Some(90.0)), Token::Warning);
        assert_eq!(context_color(Some(91.0)), Token::Error);
        assert_eq!(context_color(None), Token::Dim);
    }

    #[test]
    fn timing_needs_a_real_reply_for_decode_speed() {
        let t = compute_timing(Some(1000), Some(1400), 2400, 300);
        assert_eq!(t.ttft_ms, Some(400.0));
        assert_eq!(t.decode_tps, Some(300.0));
        let two_seconds = compute_timing(Some(0), Some(100), 2100, 300);
        assert_eq!(two_seconds.decode_tps, Some(150.0));
        let short = compute_timing(Some(0), Some(100), 140, 4);
        assert_eq!(
            short,
            Timing {
                ttft_ms: Some(100.0),
                decode_tps: None
            }
        );
        let window = compute_timing(Some(0), Some(100), 600, 300);
        assert_eq!(
            window,
            Timing {
                ttft_ms: Some(100.0),
                decode_tps: None
            }
        );
        // Long enough, but one token short of a real reply.
        assert_eq!(compute_timing(Some(0), Some(100), 5000, 199).decode_tps, None);
        assert_eq!(compute_timing(Some(1000), None, 2000, 50), Timing::default());
        assert_eq!(
            compute_timing(Some(0), Some(100), 500, 0),
            Timing {
                ttft_ms: Some(100.0),
                decode_tps: None
            }
        );
        // A first token before the start is not a time to first token.
        assert_eq!(compute_timing(Some(500), Some(100), 2000, 300).ttft_ms, None);
    }
}
