//! The report record and the texts built from it: the Forgejo issue and comment, the `/feedback` list, the scrub and the
//! timestamp. Port of the pure parts of `feedback/index.ts`.

use serde::Serialize;
use spidair_guard::Redactor;

/// Reports the model may file per session (`RATE_LIMIT`).
pub(crate) const RATE_LIMIT: usize = 3;
/// Reports `/feedback` lists (`LIST_SIZE`).
pub(crate) const LIST_SIZE: usize = 20;
/// The allowed `cost` values (`COSTS`).
pub(crate) const COSTS: [&str; 3] = ["tokens", "time", "both"];
/// Label on the Forgejo issues and comments this extension files (`FORGEJO_LABEL`).
pub(crate) const FORGEJO_LABEL: &str = "feedback";
/// Colour of the label, used when the host creates it (`FORGEJO_LABEL_COLOR`).
pub(crate) const FORGEJO_LABEL_COLOR: &str = "#ca8a04";
/// The report file name in the agent directory (`FEEDBACK_FILE`).
pub(crate) const FEEDBACK_FILE: &str = "feedback.jsonl";

/// The `feedback` config namespace, as the host resolves it (`FeedbackConfig` and `FEEDBACK_DEFAULTS` in TypeScript).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackConfig {
    /// Forgejo base URL, without the `/api/v1` part; empty when no Forgejo is configured (reports then stay in the
    /// local file).
    pub forgejo_url: String,
    /// Repository as `owner/name`.
    pub forgejo_repo: String,
    /// File that holds the API token; a leading `~/` is the home directory. The host reads it, not this crate.
    pub forgejo_token_file: String,
}

impl Default for FeedbackConfig {
    fn default() -> Self {
        Self {
            forgejo_url: String::new(),
            forgejo_repo: "y0c0ms/spidair".to_string(),
            forgejo_token_file: "~/.config/spidair/forgejo-issues.token".to_string(),
        }
    }
}

/// One report line in the feedback file (`FeedbackEntry`). Field order is the order of the JSON keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct FeedbackEntry {
    pub(crate) ts: String,
    pub(crate) session: String,
    pub(crate) model: String,
    pub(crate) cwd: String,
    pub(crate) target: String,
    pub(crate) cost: String,
    pub(crate) note: String,
    #[serde(rename = "lastToolCallId", skip_serializing_if = "Option::is_none")]
    pub(crate) last_tool_call_id: Option<String>,
}

/// What `/feedback` needs from one stored line: the target, and the cost (`"undefined"` when the line has none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListedReport {
    pub(crate) target: String,
    pub(crate) cost: String,
}

/// Secrets in text become `[REDACTED:<name>]` before anything is written (`scrub` in TypeScript). Uses spidair-guard's
/// redactor with no known values: its credential shapes, and the value after a secret field key. That is wider than
/// the TypeScript's token list, which had the credential shapes only.
pub(crate) fn scrub(text: &str) -> String {
    Redactor::new(std::iter::empty::<(String, String)>())
        .redact(text)
        .into_owned()
}

/// The title every report for one target shares: "feedback: `<target>`", target trimmed and lowercased.
pub(crate) fn issue_title(target: &str) -> String {
    format!("feedback: {}", target.trim().to_lowercase())
}

fn report_details(entry: &FeedbackEntry) -> String {
    format!(
        "- model: {}\n- session: {}\n- cwd: {}\n- ts: {}",
        entry.model, entry.session, entry.cwd, entry.ts
    )
}

/// The body of a new issue (`issueBody`).
pub(crate) fn issue_body(entry: &FeedbackEntry) -> String {
    format!(
        "**Target:** {}\n**Cost:** {}\n\n{}\n\n{}",
        entry.target,
        entry.cost,
        entry.note,
        report_details(entry)
    )
}

/// The body of a comment on an open issue with the same title (`commentBody`).
pub(crate) fn comment_body(entry: &FeedbackEntry) -> String {
    format!(
        "**Cost:** {}\n\n{}\n\n{}",
        entry.cost,
        entry.note,
        report_details(entry)
    )
}

/// `/feedback`'s text: the reports grouped by target, most reports first, then by target name. Each group lists its
/// costs in first-seen order.
pub(crate) fn list_text(reports: &[ListedReport]) -> String {
    if reports.is_empty() {
        return "No feedback yet.".to_string();
    }
    let mut groups: Vec<Group> = Vec::new();
    for report in reports {
        let index = if let Some(index) = groups.iter().position(|g| g.target == report.target) {
            index
        } else {
            groups.push(Group {
                target: report.target.clone(),
                count: 0,
                costs: Vec::new(),
            });
            groups.len() - 1
        };
        groups[index].add(&report.cost);
    }
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.target.cmp(&b.target)));
    let mut lines = vec![format!("Feedback: last {} report(s), by target", reports.len())];
    for group in &groups {
        let costs = group
            .costs
            .iter()
            .map(|(cost, n)| format!("{cost} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("{}× {} ({costs})", group.count, group.target));
    }
    lines.join("\n")
}

/// One target's row in `list_text`.
struct Group {
    target: String,
    count: usize,
    costs: Vec<(String, usize)>,
}

impl Group {
    fn add(&mut self, cost: &str) {
        self.count += 1;
        if let Some((_, n)) = self.costs.iter_mut().find(|(c, _)| c == cost) {
            *n += 1;
        } else {
            self.costs.push((cost.to_string(), 1));
        }
    }
}

/// `new Date().toISOString()` for `ms` milliseconds since the epoch: `YYYY-MM-DDTHH:MM:SS.sssZ`, UTC.
pub(crate) fn iso_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
