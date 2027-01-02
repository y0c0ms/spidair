//! The `/usage` report text (Node's `format.ts`) and the one-line status footer.

use std::time::SystemTime;

use crate::time::{epoch_ms, parse_ms};
use crate::types::{ProviderId, ProviderUsage, Status, UsageWindow};
use crate::util::to_fixed2;

const BAR_CELLS: i64 = 16;
/// How many providers the status footer names: the session's current one, then those of its live subagent runs.
const MAX_FOOTER_PROVIDERS: usize = 3;
const NO_PROVIDERS: &str = "Usage: no connected providers found (Anthropic, Anthropic API, OpenCode Go, Google Antigravity). Run /login to connect one.";

/// A dollar amount, two decimals: `$1.20` (Node's `formatUsd`, `toFixed(2)`).
pub(crate) fn format_usd(dollars: f64) -> String {
    format!("${}", to_fixed2(dollars))
}

/// A number as JavaScript prints it: `3`, not `3.0`.
pub(crate) fn js_number(v: f64) -> String {
    v.to_string()
}

/// A 16-cell bar and the percentage: `████████░░░░░░░░  50%`.
pub fn progress_bar(pct: u8) -> String {
    let filled = (i64::from(pct) * BAR_CELLS + 50) / 100;
    let cells = usize::try_from(filled).unwrap_or(0);
    let empty = usize::try_from(BAR_CELLS).unwrap_or(16) - cells;
    format!("{}{} {pct:>3}%", "█".repeat(cells), "░".repeat(empty))
}

/// The time until a reset, from `now`: "resets in 2d 3h", "resets in 1h 5m", "resets in 7m", "resets <1m" (also when the
/// reset is past). `None` when `resets_at` is not an RFC 3339 time with an offset.
pub fn reset_countdown(resets_at: &str, now: SystemTime) -> Option<String> {
    let reset = parse_ms(resets_at)?;
    let secs = (reset - epoch_ms(now)).max(0) / 1000;
    if secs < 60 {
        return Some("resets <1m".to_owned());
    }
    let mins = secs / 60;
    let hours = mins / 60;
    let days = hours / 24;
    Some(if days > 0 {
        format!("resets in {days}d {}h", hours % 24)
    } else if hours > 0 {
        format!("resets in {hours}h {}m", mins % 60)
    } else {
        format!("resets in {mins}m")
    })
}

/// "just now", "5m ago", "3h ago", "2d ago" for a cache fetch at `at_ms`.
fn format_age(at_ms: i64, now: i64) -> String {
    let mins = ((now - at_ms) / 60_000).max(0);
    if mins < 1 {
        "just now".to_owned()
    } else if mins < 60 {
        format!("{mins}m ago")
    } else if mins < 24 * 60 {
        format!("{}h ago", mins / 60)
    } else {
        format!("{}d ago", mins / (24 * 60))
    }
}

/// "5m ago" when this result is served from the cache.
pub fn cached_age(result: &ProviderUsage, now: SystemTime) -> Option<String> {
    let at = i64::try_from(result.cached_at_ms?).ok()?;
    Some(format_age(at, epoch_ms(now)))
}

fn window_line(w: &UsageWindow, now: SystemTime) -> String {
    let detail = w.detail.as_ref().map(|d| format!(" ({d})")).unwrap_or_default();
    let reset = w
        .resets_at
        .as_deref()
        .and_then(|r| reset_countdown(r, now))
        .map(|r| format!(" · {r}"))
        .unwrap_or_default();
    format!("  {:<11} {}{detail}{reset}", w.label, progress_bar(w.utilization_pct))
}

/// The `/usage` report: a header, then one block per provider. Unconnected providers never appear.
pub fn format_report(results: &[ProviderUsage], now: SystemTime) -> String {
    if results.is_empty() {
        return NO_PROVIDERS.to_owned();
    }
    let mut lines = vec!["Provider Usage".to_owned()];
    for r in results {
        lines.push(String::new());
        let cached = cached_age(r, now)
            .map(|age| format!(" (cached {age})"))
            .unwrap_or_default();
        lines.push(format!("▸ {}{cached}", r.label));
        if r.status == Status::Error {
            lines.push(format!("  ✕ {}", r.error.as_deref().unwrap_or("unavailable")));
            continue;
        }
        if let Some(balance) = &r.balance {
            lines.push(format!("  {balance}"));
        }
        lines.extend(r.windows.iter().map(|w| window_line(w, now)));
        if let Some(note) = &r.note {
            lines.push(format!("  {note}"));
        }
        if let (Some(_), Some(error)) = (r.cached_at_ms, &r.error) {
            lines.push(format!("  (live refresh failed: {error})"));
        }
    }
    lines.join("\n")
}

/// One short status-footer line: for each provider in `providers` (in that order) its most binding window
/// ("Anthropic 5h window 82%"), or "`<label>` unavailable" when its live fetch failed with nothing cached. Only the
/// providers the session uses are shown, at most [`MAX_FOOTER_PROVIDERS`]: a provider without a result is simply
/// absent. `None` when there is nothing to show.
///
/// "Most binding" is the window that resets SOONEST, not the one with the highest percentage: `OpenCode` Go reports
/// 1 % on the 5-hour quota, 11 % weekly and 5 % monthly, and the 5-hour one is what stops the next request. Windows
/// without a reset, or all of them, fall back to the highest percentage. Google Antigravity is the exception: its model
/// families are separate quotas, so the most used one is named (see [`binding_window`]).
pub fn footer_text(results: &[ProviderUsage], providers: &[String]) -> Option<String> {
    let parts: Vec<String> = providers
        .iter()
        .take(MAX_FOOTER_PROVIDERS)
        .filter_map(|id| results.iter().find(|r| &r.id == id))
        .filter_map(|r| match (r.status, binding_window(&r.id, &r.windows)) {
            (_, Some(w)) => Some(format!("{} {} {}%", r.label, w.label, w.utilization_pct)),
            (Status::Error, None) => Some(format!("{} unavailable", r.label)),
            (Status::Ok, None) => None,
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The window the footer names: the one that resets soonest, else the highest percentage. For Google Antigravity the
/// highest percentage comes first, since its families are separate quotas and a family with plenty left can reset
/// sooner than the one that stops the next request. See [`footer_text`].
fn binding_window<'a>(id: &str, windows: &'a [UsageWindow]) -> Option<&'a UsageWindow> {
    if id == ProviderId::GoogleAntigravity.as_str() {
        return windows.iter().max_by_key(|w| w.utilization_pct);
    }
    let soonest = windows
        .iter()
        .filter_map(|w| parse_ms(w.resets_at.as_deref()?).map(|at| (at, w)))
        .min_by_key(|(at, _)| *at)
        .map(|(_, w)| w);
    soonest.or_else(|| windows.iter().max_by_key(|w| w.utilization_pct))
}
