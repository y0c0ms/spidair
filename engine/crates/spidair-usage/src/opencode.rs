//! The `OpenCode Go` fetcher: two usage URLs tried in turn; the reply is `{ usage: { rolling, weekly, monthly } }`, or
//! older shapes with the windows at the top level.

use serde_json::{Map, Value};

use crate::auth::Connected;
use crate::fetch::{Fetched, get};
use crate::format::{format_usd, js_number};
use crate::types::UsageWindow;
use crate::util::{clamp_pct, number, text};

const CLAUDE_CODE_UA: &str = "claude-code/2.1.0";

/// The `OpenCode Go` usage. A 403 from a proxy or firewall ends the search at once; other failures try the next URL.
pub(crate) async fn fetch(client: &reqwest::Client, base: &str, p: &Connected) -> Result<Fetched, String> {
    let auth = format!("Bearer {}", p.credential.0);
    let headers = [
        ("accept", "application/json"),
        ("Authorization", auth.as_str()),
        ("User-Agent", CLAUDE_CODE_UA),
        ("x-opencode-session", "spidair-cli"),
    ];
    let mut last_error = "no response".to_owned();
    for path in ["/zen/go/v1/usage", "/api/usage"] {
        match get(client, &format!("{base}{path}"), &headers, &p.credential).await {
            Ok(reply) => match parse(&reply.body) {
                Ok(read) => return Ok(read),
                Err(e) => last_error = e,
            },
            Err(e) => {
                let blocked = e.starts_with("HTTP 403") && ["proxy", "firewall"].iter().any(|w| e.contains(w));
                last_error = e;
                if blocked {
                    break;
                }
            }
        }
    }
    Err(last_error)
}

/// The first value of `keys` that is set and not null (JS `??`).
fn first<'a>(data: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| data.get(*k)).find(|v| !v.is_null())
}

/// The windows and balance of one usage reply.
fn parse(body: &str) -> Result<Fetched, String> {
    let parsed: Value = serde_json::from_str(body).map_err(|_| "invalid JSON response".to_owned())?;
    // Node: `parsed.usage` throws on `null`; any other non-object body has no windows and no balance.
    let empty = Map::new();
    let data = match &parsed {
        Value::Null => return Err("Cannot read properties of null (reading 'usage')".to_owned()),
        Value::Object(root) => match root.get("usage") {
            Some(Value::Object(usage)) => usage,
            Some(Value::Array(_)) => &empty,
            _ => root,
        },
        _ => &empty,
    };

    let groups: [(&[&str], &str); 3] = [
        (&["rolling", "five_hour", "rolling_5h", "window_5h"], "5h quota"),
        (&["weekly", "seven_day", "window_7d"], "Weekly"),
        (&["monthly", "window_30d"], "Monthly"),
    ];
    let mut windows: Vec<UsageWindow> = groups
        .iter()
        .filter_map(|(keys, label)| window(first(data, keys)?.as_object()?, label))
        .collect();
    if windows.is_empty() {
        // Older shape: the object itself is the one window.
        windows.extend(window(data, "Quota"));
    }

    let balance = number(first(data, &["balance", "credits_remaining", "remaining_balance"]))
        .map(|b| format!("Balance: {}", format_usd(b)));
    let note = (windows.is_empty() && balance.is_none()).then(|| "connected".to_owned());
    Ok(Fetched { windows, balance, note })
}

/// One window from its object: a percentage, a percentage of a limit, or the used and limit counts.
fn window(w: &Map<String, Value>, label: &str) -> Option<UsageWindow> {
    let resets_at = first(w, &["resets_at", "resetsAt", "resetAt"]).and_then(|v| v.as_str().map(str::to_owned));
    let rate_limited = text(w.get("status")).as_deref() == Some("rate-limited");
    let detail = rate_limited.then(|| "rate-limited".to_owned());
    let pct = |key: &str| number(w.get(key)).map(clamp_pct);
    if let Some(utilization_pct) = pct("utilization").or_else(|| pct("percent")) {
        return Some(UsageWindow {
            label: label.to_owned(),
            utilization_pct,
            resets_at,
            detail,
        });
    }
    let used = number(w.get("used"))?;
    let limit = number(w.get("limit")).filter(|l| *l > 0.0)?;
    Some(UsageWindow {
        label: label.to_owned(),
        utilization_pct: clamp_pct(used / limit * 100.0),
        resets_at,
        detail: detail.or_else(|| Some(format!("{}/{}", js_number(used), js_number(limit)))),
    })
}
