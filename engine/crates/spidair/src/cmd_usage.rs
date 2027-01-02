//! `/usage` in the terminal UI: the host fetches the provider usage and hands it to the popup over the chat (a section per
//! provider, see `spidair_tui::overlay::usage`). It says what `format_report` says for the `usage` tool, in the popup's
//! own shape. With no connected provider the report is one line: a notice.

use std::sync::Arc;
use std::time::SystemTime;

use spidair_tui::app::UiRequest;
use spidair_tui::overlay::usage::{UsageProvider, UsageRow};
use spidair_tui::widgets::Level;
use spidair_usage::{ProviderUsage, Status, UsageService, cached_age, format_report, reset_countdown};
use tokio::sync::mpsc::UnboundedSender;

/// `/usage`: the usage of the connected providers, fetched in a task of its own so the command loop keeps reading. A
/// service that could not be built (no HTTP client) is a notice that says why.
pub(crate) fn spawn(ui: UnboundedSender<UiRequest>, service: Result<Arc<UsageService>, reqwest::Error>) {
    let service = match service {
        Ok(service) => service,
        Err(e) => {
            ui.send(UiRequest::Notify {
                text: format!("Usage is unavailable: {e}"),
                level: Level::Error,
            })
            .ok();
            return;
        }
    };
    tokio::spawn(async move {
        let results = service.report().await;
        show(&ui, &results, SystemTime::now());
    });
}

/// Shows `results`: a notice when no provider is connected, else the popup.
fn show(ui: &UnboundedSender<UiRequest>, results: &[ProviderUsage], now: SystemTime) {
    let request = if results.is_empty() {
        UiRequest::Notify {
            text: format_report(results, now),
            level: Level::Info,
        }
    } else {
        UiRequest::Usage(results.iter().map(|result| provider_view(result, now)).collect())
    };
    ui.send(request).ok();
}

/// One provider as the popup shows it. A failed one has its error and nothing else, as in the report.
fn provider_view(result: &ProviderUsage, now: SystemTime) -> UsageProvider {
    let view = UsageProvider {
        label: result.label.clone(),
        cached: cached_age(result, now),
        ..UsageProvider::default()
    };
    if result.status == Status::Error {
        let error = result.error.clone().unwrap_or_else(|| "unavailable".to_owned());
        return UsageProvider {
            error: Some(error),
            ..view
        };
    }
    let windows = result.windows.iter().map(|window| UsageRow {
        label: window.label.clone(),
        percent: window.utilization_pct,
        reset: window
            .resets_at
            .as_deref()
            .and_then(|at| reset_countdown(at, now))
            .map(|text| {
                let text = text.strip_prefix("resets ").unwrap_or(&text);
                text.strip_prefix("in ").unwrap_or(text).to_owned()
            }),
        detail: window.detail.clone(),
    });
    UsageProvider {
        balance: result.balance.clone(),
        windows: windows.collect(),
        note: result.note.clone(),
        refresh_error: result.cached_at_ms.and(result.error.clone()),
        ..view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_usage::UsageWindow;
    use tokio::sync::mpsc::unbounded_channel;

    /// 2026-11-25T00:00:00Z.
    const NOW_MS: u64 = 1_795_564_800_000;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(NOW_MS)
    }

    fn provider(id: &str, label: &str, status: Status) -> ProviderUsage {
        ProviderUsage {
            id: id.into(),
            label: label.into(),
            status,
            windows: Vec::new(),
            balance: None,
            note: None,
            error: None,
            cached_at_ms: None,
        }
    }

    /// What the host sent, as (title, items) for a dialog or (text, level) for a notice.
    fn sent(results: &[ProviderUsage]) -> Vec<UiRequest> {
        let (tx, mut rx) = unbounded_channel();
        show(&tx, results, now());
        let mut out = Vec::new();
        while let Ok(request) = rx.try_recv() {
            out.push(request);
        }
        out
    }

    fn popup(results: &[ProviderUsage]) -> Vec<UsageProvider> {
        match sent(results).as_slice() {
            [UiRequest::Usage(providers)] => providers.clone(),
            other => panic!("expected one popup, got {other:?}"),
        }
    }

    #[test]
    fn no_connected_provider_is_the_one_line_notice() {
        let requests = sent(&[]);
        match requests.as_slice() {
            [UiRequest::Notify { text, level }] => {
                assert_eq!(
                    text,
                    "Usage: no connected providers found (Anthropic, Anthropic API, OpenCode Go, Google Antigravity). Run /login to connect one."
                );
                assert_eq!(*level, Level::Info);
            }
            other => panic!("expected one notice, got {other:?}"),
        }
    }

    /// Everything the text report says is in the popup: windows in order (Antigravity's per-model rows are windows too),
    /// their details, the reset times, balance, note and error, and no request but the one report.
    #[test]
    fn the_popup_has_everything_the_report_says() {
        let window = |label: &str, pct, resets_at: Option<&str>, detail: Option<&str>| UsageWindow {
            label: label.into(),
            utilization_pct: pct,
            resets_at: resets_at.map(Into::into),
            detail: detail.map(Into::into),
        };
        let mut google = provider("google-antigravity", "Google Antigravity", Status::Ok);
        google.windows = vec![
            window("Gemini", 80, Some("2026-11-25T02:00:00Z"), None),
            window("gemini-3-pro-high", 80, Some("2026-11-27T01:00:00Z"), None),
            window("gemini-3-flash", 3, Some("2026-11-24T00:00:00Z"), Some("rate-limited")),
            window("Claude", 0, None, None),
        ];
        google.balance = Some("Extra usage: $3.50 / $50.00".into());
        google.note = Some("connected".into());
        let mut go = provider("opencode-go", "OpenCode Go", Status::Error);
        go.error = Some("HTTP 401 (unauthorized / expired token)".into());

        let shown = popup(&[google.clone(), go]);
        let row = |label: &str, percent, reset: Option<&str>, detail: Option<&str>| UsageRow {
            label: label.into(),
            percent,
            reset: reset.map(Into::into),
            detail: detail.map(Into::into),
        };
        assert_eq!(
            shown[0].windows,
            [
                row("Gemini", 80, Some("2h 0m"), None),
                row("gemini-3-pro-high", 80, Some("2d 1h"), None),
                row("gemini-3-flash", 3, Some("<1m"), Some("rate-limited")),
                row("Claude", 0, None, None),
            ]
        );
        assert_eq!(shown[0].balance, google.balance);
        assert_eq!(shown[0].note, google.note);
        assert_eq!(
            (&shown[0].cached, &shown[0].error, &shown[0].refresh_error),
            (&None, &None, &None)
        );
        assert_eq!(
            shown[1],
            UsageProvider {
                label: "OpenCode Go".into(),
                error: Some("HTTP 401 (unauthorized / expired token)".into()),
                ..UsageProvider::default()
            }
        );
    }

    #[test]
    fn a_cached_result_says_its_age_and_the_live_failure() {
        let mut cached = provider("anthropic-api", "Anthropic API", Status::Ok);
        cached.note = Some("connected".into());
        cached.cached_at_ms = Some(NOW_MS - 5 * 60_000);
        cached.error = Some("HTTP 503".into());

        let shown = popup(&[cached]);
        assert_eq!(shown[0].cached.as_deref(), Some("5m ago"));
        assert_eq!(shown[0].note.as_deref(), Some("connected"));
        assert_eq!(shown[0].refresh_error.as_deref(), Some("HTTP 503"));
        assert_eq!(shown[0].error, None);
    }
}
