//! `/usage` in the terminal UI: the host fetches the provider usage report and shows it. Node shows the report as one
//! notification. A notice here is one line, so a report of several lines is a read-only dialog of its lines (Esc
//! closes it). With no connected provider the report is one line: a notice.

use std::sync::Arc;
use std::time::SystemTime;

use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_usage::{ProviderUsage, UsageService, format_report};
use tokio::sync::mpsc::UnboundedSender;

/// The report's first line (Node's `Provider Usage` header), the dialog's title.
const TITLE: &str = "Provider Usage";

/// `/usage`: the report of the connected providers, fetched in a task of its own so the command loop keeps reading. A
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

/// Shows `results` (the report of `format_report`): a notice when no provider is connected, else a dialog of its lines.
fn show(ui: &UnboundedSender<UiRequest>, results: &[ProviderUsage], now: SystemTime) {
    let text = format_report(results, now);
    if results.is_empty() {
        ui.send(UiRequest::Notify {
            text,
            level: Level::Info,
        })
        .ok();
        return;
    }
    let mut lines = text.lines().map(str::to_owned);
    let title = lines.next().unwrap_or_else(|| TITLE.to_owned());
    ui.send(UiRequest::Report {
        title,
        lines: lines.collect(),
    })
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_usage::{Status, UsageWindow, progress_bar};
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

    fn dialog(results: &[ProviderUsage]) -> (String, Vec<String>) {
        match sent(results).as_slice() {
            [UiRequest::Report { title, lines }] => (title.clone(), lines.clone()),
            other => panic!("expected one dialog, got {other:?}"),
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

    #[test]
    fn the_report_is_a_dialog_with_its_lines_in_node_order() {
        let mut anthropic = provider("anthropic", "Anthropic", Status::Ok);
        anthropic.windows = vec![UsageWindow {
            label: "5h window".into(),
            utilization_pct: 42,
            resets_at: Some("2026-11-25T02:00:00Z".into()),
            detail: None,
        }];
        anthropic.balance = Some("Extra usage: $3.50 / $50.00".into());
        let mut go = provider("opencode-go", "OpenCode Go", Status::Error);
        go.error = Some("HTTP 401 (unauthorized / expired token)".into());

        let (title, items) = dialog(&[anthropic, go]);
        assert_eq!(title, "Provider Usage");
        assert_eq!(items[0], "");
        assert_eq!(items[1], "▸ Anthropic");
        assert_eq!(items[2], "  Extra usage: $3.50 / $50.00");
        assert_eq!(
            items[3],
            format!("  5h window   {} · resets in 2h 0m", progress_bar(42))
        );
        assert_eq!(items[4], "");
        assert_eq!(items[5], "▸ OpenCode Go");
        assert_eq!(items[6], "  ✕ HTTP 401 (unauthorized / expired token)");
    }

    #[test]
    fn a_cached_result_says_its_age_and_the_live_failure() {
        let mut cached = provider("anthropic-api", "Anthropic API", Status::Ok);
        cached.note = Some("connected".into());
        cached.cached_at_ms = Some(NOW_MS - 5 * 60_000);
        cached.error = Some("HTTP 503".into());

        let (_, items) = dialog(&[cached]);
        assert_eq!(items[1], "▸ Anthropic API (cached 5m ago)");
        assert_eq!(items[2], "  connected");
        assert_eq!(items[3], "  (live refresh failed: HTTP 503)");
    }
}
