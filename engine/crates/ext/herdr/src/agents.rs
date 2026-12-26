//! Herdr agent listing and percentages (ports of `percentOf`, `parseAgents` and `formatAgents` in `index.ts`).
//! The TypeScript exports them; nothing in the extension calls `parseAgents` or `formatAgents` itself.

use serde_json::{Number, Value};

use crate::reporter::utf16_len;

/// One row of `herdr agent list`: name, state and pane, each `-` when absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    /// The agent name, or `-`.
    pub name: String,
    /// The agent status, or `-`.
    pub state: String,
    /// The pane id, or `-`.
    pub pane: String,
}

/// A bare number, or an object whose first non-null `pct`, `percent` or `value` is a number. Rounded and clamped
/// to 0..=100. Anything else is `None`.
pub fn percent_of(v: &Value) -> Option<f64> {
    let raw = match v {
        Value::Number(_) => v.as_f64(),
        Value::Object(_) => ["pct", "percent", "value"]
            .into_iter()
            .filter_map(|k| v.get(k))
            .find(|x| !x.is_null())
            .and_then(Value::as_f64),
        _ => None,
    }?;
    Some(raw.round().clamp(0.0, 100.0))
}

/// The first value that is not `null` (a missing key counts as null), as the TypeScript `??` chain.
fn first_non_null<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().flatten().copied().find(|v| !v.is_null())
}

/// JavaScript's `String(number)` for the values herdr sends: integers without a fraction, otherwise the usual form.
fn number_text(n: &Number) -> String {
    match n.as_i64() {
        Some(i) => i.to_string(),
        None => n.as_f64().map_or_else(String::new, |f| f.to_string()),
    }
}

/// The first key whose value is a string or a number, as text; `-` when none is.
fn pick(a: &Value, keys: &[&str]) -> String {
    for key in keys {
        match a.get(key) {
            Some(Value::String(s)) => return s.clone(),
            Some(Value::Number(n)) => return number_text(n),
            _ => {}
        }
    }
    "-".to_string()
}

/// Parses the stdout of `herdr agent list`. The shape is not documented, so several keys are tried. Bad JSON gives
/// no rows.
pub fn parse_agents(stdout: &str) -> Vec<AgentRow> {
    let Ok(data) = serde_json::from_str::<Value>(stdout) else {
        return Vec::new();
    };
    let list = match &data {
        Value::Array(items) => Some(items),
        Value::Object(top) => {
            let result = top.get("result").filter(|r| r.is_object());
            let found = first_non_null(&[
                result.and_then(|r| r.get("agents")),
                top.get("agents"),
                result.and_then(|r| r.get("agent_list")),
            ]);
            found.and_then(Value::as_array)
        }
        _ => None,
    };
    list.map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter(|a| a.is_object() || a.is_array())
            .map(|a| AgentRow {
                name: pick(a, &["name", "agent_name", "agent"]),
                state: pick(a, &["agent_status", "state", "status"]),
                pane: pick(a, &["pane_id", "pane"]),
            })
            .collect()
    })
}

/// A column-aligned table with a `NAME STATE PANE` header, or `no herdr agents` when there are no rows.
pub fn format_agents(rows: &[AgentRow]) -> String {
    if rows.is_empty() {
        return "no herdr agents".to_string();
    }
    let mut all: Vec<[String; 3]> = vec![["NAME".into(), "STATE".into(), "PANE".into()]];
    all.extend(rows.iter().map(|r| [r.name.clone(), r.state.clone(), r.pane.clone()]));
    let width: Vec<usize> = (0..3)
        .map(|i| all.iter().map(|cols| utf16_len(&cols[i])).max().unwrap_or(0))
        .collect();
    all.iter()
        .map(|cols| {
            let mut line = String::new();
            for (i, col) in cols.iter().enumerate() {
                if i > 0 {
                    line.push_str("  ");
                }
                line.push_str(col);
                line.push_str(&" ".repeat(width[i].saturating_sub(utf16_len(col))));
            }
            line.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
