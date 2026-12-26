//! The report text, the progress bar, the reset countdown, the footer line, and the usage-wait reset rule.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use spidair_usage::{
    ProviderUsage, Status, UsageWindow, footer_text, format_report, latest_exhausted_reset, progress_bar,
    reset_countdown,
};
/// 2026-05-01T12:00:00Z.
const NOW_SECS: u64 = 1_777_636_800;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECS)
}

fn window(label: &str, pct: u8, resets_at: Option<&str>, detail: Option<&str>) -> UsageWindow {
    UsageWindow {
        label: label.to_owned(),
        utilization_pct: pct,
        resets_at: resets_at.map(str::to_owned),
        detail: detail.map(str::to_owned),
    }
}

fn ok(id: &str, label: &str, windows: Vec<UsageWindow>) -> ProviderUsage {
    ProviderUsage {
        id: id.to_owned(),
        label: label.to_owned(),
        status: Status::Ok,
        windows,
        balance: None,
        note: None,
        error: None,
        cached_at_ms: None,
    }
}

fn failed(id: &str, label: &str, error: &str) -> ProviderUsage {
    ProviderUsage {
        status: Status::Error,
        error: Some(error.to_owned()),
        ..ok(id, label, Vec::new())
    }
}

#[test]
fn progress_bar_has_sixteen_cells_and_a_padded_percentage() {
    assert_eq!(progress_bar(0), format!("{} {:>3}%", "░".repeat(16), 0));
    assert_eq!(
        progress_bar(50),
        format!("{}{} {:>3}%", "█".repeat(8), "░".repeat(8), 50)
    );
    assert_eq!(progress_bar(100), format!("{} {:>3}%", "█".repeat(16), 100));
    // 7 % of 16 cells is 1.12 cells, which rounds to one.
    assert!(progress_bar(7).starts_with("█░"));
    assert!(progress_bar(7).ends_with("  7%"));
}

#[test]
fn countdown_formats_days_hours_and_minutes() {
    let now = now();
    assert_eq!(
        reset_countdown("2026-05-01T12:00:30Z", now).as_deref(),
        Some("resets <1m")
    );
    assert_eq!(
        reset_countdown("2026-05-01T11:00:00Z", now).as_deref(),
        Some("resets <1m"),
        "past resets read as now"
    );
    assert_eq!(
        reset_countdown("2026-05-01T12:05:00Z", now).as_deref(),
        Some("resets in 5m")
    );
    assert_eq!(
        reset_countdown("2026-05-01T14:05:00Z", now).as_deref(),
        Some("resets in 2h 5m")
    );
    assert_eq!(
        reset_countdown("2026-05-03T15:00:00Z", now).as_deref(),
        Some("resets in 2d 3h")
    );
}

#[test]
fn countdown_reads_numeric_offsets_as_the_same_instant() {
    let now = now();
    // 14:05 at +02:00 is 12:05 UTC; 07:05 at -05:00 is also 12:05 UTC.
    assert_eq!(
        reset_countdown("2026-05-01T14:05:00+02:00", now).as_deref(),
        Some("resets in 5m")
    );
    assert_eq!(
        reset_countdown("2026-05-01T07:05:00-05:00", now).as_deref(),
        Some("resets in 5m")
    );
    assert_eq!(
        reset_countdown("2026-05-01T16:05:00.250+04:00", now).as_deref(),
        Some("resets in 5m")
    );
    assert_eq!(
        reset_countdown("2026-05-01T14:05:00+00:00", now).as_deref(),
        Some("resets in 2h 5m")
    );
    // 18:05 at +05:30 is 12:35 UTC.
    assert_eq!(
        reset_countdown("2026-05-01T18:05:00+05:30", now).as_deref(),
        Some("resets in 35m")
    );
}

#[test]
fn unusable_reset_times_have_no_countdown() {
    let now = now();
    assert_eq!(reset_countdown("tomorrow", now), None);
    assert_eq!(reset_countdown("2026-05-01T14:05:00", now), None, "no offset");
    assert_eq!(reset_countdown("2026-05-01T14:05:00+25:00", now), None);
    assert_eq!(reset_countdown("2026-05-01T14:05:00+0200", now), None);
}

#[test]
fn empty_results_name_the_connectable_providers() {
    assert_eq!(
        format_report(&[], now()),
        "Usage: no connected providers found (Anthropic, Anthropic API, OpenCode Go, Google Antigravity). Run /login to connect one."
    );
}

#[test]
fn report_lists_balance_windows_notes_and_errors() {
    let mut anthropic = ok(
        "anthropic",
        "Anthropic",
        vec![
            window("5h window", 42, Some("2026-05-01T14:05:00+02:00"), None),
            window("7d Opus", 100, None, Some("rate-limited")),
        ],
    );
    anthropic.balance = Some("Extra usage: $12.34 / $50.00".to_owned());
    let mut api = ok("anthropic-api", "Anthropic API", Vec::new());
    api.note = Some("API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)".to_owned());
    let mut oc = ok(
        "opencode-go",
        "OpenCode Go",
        vec![window("Weekly", 30, Some("2026-05-01T12:00:10Z"), None)],
    );
    oc.cached_at_ms = Some(NOW_SECS * 1000 - 3 * 3_600_000);
    oc.error = Some("HTTP 503".to_owned());

    let text = format_report(
        &[
            anthropic,
            api,
            oc,
            failed("x", "Broken", "HTTP 401 (unauthorized / expired token)"),
        ],
        now(),
    );
    let expected = [
        "Provider Usage",
        "",
        "▸ Anthropic",
        "  Extra usage: $12.34 / $50.00",
        "  5h window   ███████░░░░░░░░░  42% · resets in 5m",
        "  7d Opus     ████████████████ 100% (rate-limited)",
        "",
        "▸ Anthropic API",
        "  API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)",
        "",
        "▸ OpenCode Go (cached 3h ago)",
        "  Weekly      █████░░░░░░░░░░░  30% · resets <1m",
        "  (live refresh failed: HTTP 503)",
        "",
        "▸ Broken",
        "  ✕ HTTP 401 (unauthorized / expired token)",
    ]
    .join("\n");
    assert_eq!(text, expected);
}

/// The footer names the window that resets soonest, not the one with the biggest number: the account captured on
/// 2026-12-01 was 1 % on the 5-hour quota, 11 % weekly, 5 % monthly, and it is the 5-hour one that stops the next
/// request ("`OpenCode` Go Weekly 11 %" was what the footer said before this).
#[test]
fn footer_names_the_window_that_resets_soonest() {
    let reset = |at: &str| Some(at.to_owned());
    let go = ok(
        "opencode-go",
        "OpenCode Go",
        vec![
            window("5h quota", 1, reset("2026-12-01T15:12:15Z").as_deref(), None),
            window("Weekly", 11, reset("2026-12-07T00:00:00Z").as_deref(), None),
            window("Monthly", 5, reset("2026-12-30T20:33:02Z").as_deref(), None),
        ],
    );
    assert_eq!(
        footer_text(&[go], &["opencode-go".to_owned()]).as_deref(),
        Some("OpenCode Go 5h quota 1%")
    );
}

/// The report line of a provider whose cached result is `ago_ms` old.
fn cached_line(ago_ms: u64) -> String {
    let mut r = ok("anthropic", "Anthropic", Vec::new());
    r.note = Some("n".to_owned());
    r.cached_at_ms = Some(NOW_SECS * 1000 - ago_ms);
    format_report(&[r], now()).lines().nth(2).unwrap_or_default().to_owned()
}

#[test]
fn footer_names_the_most_used_antigravity_family() {
    let reset = |at: &str| Some(at.to_owned());
    let antigravity = ok(
        "google-antigravity",
        "Google Antigravity",
        vec![
            window("Gemini", 60, reset("2026-12-16T20:34:29Z").as_deref(), None),
            window("Claude", 25, reset("2026-12-10T04:00:00Z").as_deref(), None),
            window("Other models", 0, reset("2026-12-10T06:00:00Z").as_deref(), None),
        ],
    );
    assert_eq!(
        footer_text(&[antigravity], &["google-antigravity".to_owned()]).as_deref(),
        Some("Google Antigravity Gemini 60%")
    );
}

#[test]
fn cached_ages_read_in_minutes_hours_and_days() {
    assert!(cached_line(10_000).ends_with("(cached just now)"));
    assert!(cached_line(5 * 60_000).ends_with("(cached 5m ago)"));
    assert!(cached_line(3 * 3_600_000).ends_with("(cached 3h ago)"));
    assert!(cached_line(2 * 86_400_000).ends_with("(cached 2d ago)"));
}

#[test]
fn footer_shows_only_the_providers_in_use_in_that_order() {
    let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    let results = [
        ok(
            "anthropic",
            "Anthropic",
            vec![window("5h window", 42, None, None), window("7d window", 82, None, None)],
        ),
        ok("anthropic-api", "Anthropic API", Vec::new()),
        ok("opencode-go", "OpenCode Go", vec![window("5h quota", 2, None, None)]),
        failed("broken", "Broken", "HTTP 500"),
    ];
    assert_eq!(
        footer_text(&results, &ids(&["anthropic", "opencode-go"])).as_deref(),
        Some("Anthropic 7d window 82% · OpenCode Go 5h quota 2%"),
        "the highest window per provider, highest first"
    );
    assert_eq!(
        footer_text(&results, &ids(&["opencode-go", "anthropic"])).as_deref(),
        Some("OpenCode Go 5h quota 2% · Anthropic 7d window 82%"),
        "the in-use order decides, not the report's"
    );
    assert_eq!(
        footer_text(&results, &ids(&["anthropic", "anthropic-api", "opencode-go"])).as_deref(),
        Some("Anthropic 7d window 82% · OpenCode Go 5h quota 2%"),
        "a connected provider without data shows nothing (the others keep their order)"
    );
    assert_eq!(
        footer_text(&results, &ids(&["broken", "nobody"])).as_deref(),
        Some("Broken unavailable"),
        "a failed fetch says so; an unknown id has no result and is skipped"
    );
    assert_eq!(
        footer_text(&results, &ids(&["nobody"])),
        None,
        "a provider not in use is absent"
    );
    assert_eq!(footer_text(&results, &[]), None, "no provider in use, no text");
    assert_eq!(footer_text(&[], &[]), None);
}

#[test]
fn footer_names_at_most_three_providers() {
    let many: Vec<ProviderUsage> = ["a", "b", "c", "d"]
        .iter()
        .map(|p| ok(p, &p.to_uppercase(), vec![window("5h window", 10, None, None)]))
        .collect();
    let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|p| (*p).to_owned()).collect();
    assert_eq!(
        footer_text(&many, &ids).as_deref(),
        Some("A 5h window 10% · B 5h window 10% · C 5h window 10%"),
        "the fourth provider is dropped"
    );
}

#[test]
fn latest_exhausted_reset_is_the_latest_reset_of_an_exhausted_window() {
    let windows = [
        window("5h window", 100, Some("2026-05-01T14:00:00Z"), None),
        // At 98 % it is not exhausted, so its later reset does not count.
        window("7d window", 98, Some("2026-05-09T00:00:00Z"), None),
        // Rate-limited counts at any percentage; with the offset it is 2026-05-01T16:30:00Z, the latest.
        window("Req limit", 10, Some("2026-05-01T18:30:00+02:00"), Some("rate-limited")),
        // Exhausted without a reset: skipped.
        window("Monthly", 100, None, None),
        // Exhausted with an unreadable reset: skipped.
        window("Other", 100, Some("soon"), None),
    ];
    let at = latest_exhausted_reset(&windows).unwrap();
    assert_eq!(at, UNIX_EPOCH + Duration::from_mins(29_627_550)); // 16:30Z
}

#[test]
fn latest_exhausted_reset_needs_an_exhausted_window_with_a_reset() {
    assert_eq!(latest_exhausted_reset(&[]), None);
    assert_eq!(latest_exhausted_reset(&[window("5h", 99, None, None)]), None);
    assert_eq!(
        latest_exhausted_reset(&[window("5h", 80, Some("2026-05-01T14:00:00Z"), None)]),
        None
    );
}

#[test]
fn countdown_reads_exactly_one_minute_as_one_minute() {
    assert_eq!(
        reset_countdown("2026-05-01T12:01:00Z", now()).as_deref(),
        Some("resets in 1m")
    );
}

#[test]
fn countdown_counts_from_a_time_before_the_epoch() {
    let before_epoch = UNIX_EPOCH - Duration::from_secs(3600);
    assert_eq!(
        reset_countdown("1970-01-01T00:00:00Z", before_epoch).as_deref(),
        Some("resets in 1h 0m")
    );
}

#[test]
fn cached_ages_change_unit_exactly_at_each_boundary() {
    assert!(cached_line(59_999).ends_with("(cached just now)"));
    assert!(cached_line(60_000).ends_with("(cached 1m ago)"));
    assert!(cached_line(59 * 60_000).ends_with("(cached 59m ago)"));
    assert!(cached_line(60 * 60_000).ends_with("(cached 1h ago)"));
    assert!(cached_line(23 * 3_600_000).ends_with("(cached 23h ago)"));
    assert!(cached_line(24 * 3_600_000).ends_with("(cached 1d ago)"));
}
