//! The Anthropic fetchers: the Claude subscription's OAuth usage, and the API key's rate-limit windows and balance.

use reqwest::header::HeaderMap;
use serde_json::Value;

use crate::auth::Connected;
use crate::fetch::{Fetched, get};
use crate::format::{format_usd, js_number};
use crate::types::UsageWindow;
use crate::util::{clamp_pct, js_to_number, number, text, truthy};

const OAUTH_BETAS: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,redact-thinking-2026-02-12,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advanced-tool-use-2025-11-20,effort-2025-11-24,extended-cache-ttl-2025-04-11";
const CLAUDE_CODE_UA: &str = "claude-code/2.1.0";

/// The Claude subscription's usage: the 5 h and 7 d windows, and extra usage.
pub(crate) async fn oauth(client: &reqwest::Client, base: &str, p: &Connected) -> Result<Fetched, String> {
    let auth = format!("Bearer {}", p.credential.0);
    let headers = [
        ("accept", "application/json, text/plain, */*"),
        ("content-type", "application/json"),
        ("Authorization", auth.as_str()),
        ("anthropic-beta", OAUTH_BETAS),
        ("User-Agent", CLAUDE_CODE_UA),
    ];
    let reply = get(client, &format!("{base}/api/oauth/usage"), &headers, &p.credential).await?;
    let data: Value = serde_json::from_str(&reply.body).map_err(|_| "invalid JSON response".to_owned())?;
    if data.is_null() {
        // Node reads `data[key]` on the parsed value, which throws for `null`.
        return Err("Cannot read properties of null (reading 'five_hour')".to_owned());
    }

    let mut windows = Vec::new();
    for (key, label) in [
        ("five_hour", "5h window"),
        ("seven_day", "7d window"),
        ("seven_day_sonnet", "7d Sonnet"),
        ("seven_day_opus", "7d Opus"),
    ] {
        let w = data.get(key);
        if let Some(utilization) = w.and_then(|w| number(w.get("utilization"))).map(clamp_pct) {
            windows.push(UsageWindow {
                label: label.to_owned(),
                utilization_pct: utilization,
                resets_at: w.and_then(|w| text(w.get("resets_at"))),
                detail: None,
            });
        }
    }

    let extra = data.get("extra_usage");
    let enabled = truthy(extra.and_then(|e| e.get("is_enabled")));
    let balance = match (enabled, number(extra.and_then(|e| e.get("used_credits")))) {
        (true, Some(used)) => {
            let used = format_usd(used / 100.0);
            Some(match number(extra.and_then(|e| e.get("monthly_limit"))) {
                Some(limit) => format!("Extra usage: {used} / {}", format_usd(limit / 100.0)),
                None => format!("Extra usage: {used}"),
            })
        }
        _ => None,
    };

    let note = (windows.is_empty() && balance.is_none()).then(|| "connected (no window data returned)".to_owned());
    Ok(Fetched { windows, balance, note })
}

/// The API key's usage. An admin key (or one starting `sk-ant-admin`) reads the org cost report and its balance;
/// any other key reads the rate-limit headers of `/v1/models`.
pub(crate) async fn api(client: &reqwest::Client, base: &str, p: &Connected) -> Result<Fetched, String> {
    let is_admin = p.admin_key.is_some() || p.credential.0.starts_with("sk-ant-admin");
    let key = p.admin_key.as_ref().unwrap_or(&p.credential);
    let path = if is_admin {
        "/v1/organizations/cost_report?limit=1"
    } else {
        "/v1/models?limit=1"
    };
    let headers = [("x-api-key", key.0.as_str()), ("anthropic-version", "2023-06-01")];
    let reply = get(client, &format!("{base}{path}"), &headers, &p.credential).await?;

    let mut windows = Vec::new();
    windows.extend(rate_window(&reply.headers, "requests", "Req limit"));
    windows.extend(rate_window(&reply.headers, "tokens", "Tok limit"));

    let header_balance = header(&reply.headers, "anthropic-organization-credit-balance")
        .or_else(|| header(&reply.headers, "x-credit-balance"));
    let mut balance = header_balance
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| format!("Balance: {}", format_usd(v)));
    if balance.is_none() && is_admin {
        balance = admin_balance(&reply.body);
    }

    let note = (balance.is_none() && windows.is_empty())
        .then(|| "API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)".to_owned());
    Ok(Fetched { windows, balance, note })
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

/// One rate-limit window from the `anthropic-ratelimit-<kind>-*` headers: the used share, and "rem/limit" detail.
///
/// Divergence from Node, on purpose: Node reads a missing or empty header as 0 (`Number("")`), so a missing
/// `remaining` header reports the window as 100 % used. Here a window whose limit or remaining header is missing or
/// not a number is left out; a false "exhausted" would make usage-wait pause the agent for nothing.
fn rate_window(headers: &HeaderMap, kind: &str, label: &str) -> Option<UsageWindow> {
    let num = |suffix: &str| {
        header(headers, &format!("anthropic-ratelimit-{kind}-{suffix}"))?
            .trim()
            .parse::<f64>()
            .ok()
    };
    let limit = num("limit").filter(|l| *l > 0.0)?;
    let remaining = num("remaining").filter(|r| r.is_finite())?;
    Some(UsageWindow {
        label: label.to_owned(),
        utilization_pct: clamp_pct((limit - remaining) / limit * 100.0),
        resets_at: header(headers, &format!("anthropic-ratelimit-{kind}-reset")),
        detail: Some(format!("{}/{} rem", js_number(remaining), js_number(limit))),
    })
}

/// The admin balance from the cost report body: a remaining/balance amount, else the latest spend.
fn admin_balance(body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(body).ok()?;
    if let Some(remaining) = number(json.get("remaining_balance_usd")) {
        return Some(format!("Balance: {}", format_usd(remaining)));
    }
    if let Some(balance) = number(json.get("balance_usd")) {
        return Some(format!("Balance: {}", format_usd(balance)));
    }
    // Node: `amount !== undefined && Number.isFinite(Number(amount))`, so `null` counts as 0.
    let amount = json.pointer("/data/0/results/0/amount")?;
    let cents = js_to_number(amount);
    cents
        .is_finite()
        .then(|| format!("Recent spend: {}", format_usd(cents / 100.0)))
}
