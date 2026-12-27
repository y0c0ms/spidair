//! Herdr reporting helpers (port of `reporter.ts`): the environment gate, the argv of each herdr command, the
//! single-line text cleaning and the pane record. No I/O here; the pane files are written by `platform.rs`.
//! herdr contract: ~/projects/herdr-build/docs/next/website/src/content/docs/add-herdr-support.mdx

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

/// The state reported to herdr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentState {
    Idle,
    Working,
    Blocked,
}

impl AgentState {
    /// The word herdr expects for `--state`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AgentState::Idle => "idle",
            AgentState::Working => "working",
            AgentState::Blocked => "blocked",
        }
    }
}

/// The herdr binary and this pane's id, and the environment every herdr command gets: the pane's own socket
/// (`HERDR_SOCKET_PATH`, which herdr injects into the pane) and the named session (`HERDR_SESSION`), when set. Present
/// only inside herdr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HerdrEnv {
    pub(crate) bin: String,
    pub(crate) pane: String,
    pub(crate) env: BTreeMap<String, String>,
}

/// Reads one environment variable; an empty value counts as unset (as the TypeScript truthiness test does).
pub(crate) type EnvGet<'a> = &'a dyn Fn(&str) -> Option<String>;

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

/// `undefined` outside herdr: every herdr feature is then a no-op.
pub(crate) fn herdr_env(get: EnvGet<'_>) -> Option<HerdrEnv> {
    if get("HERDR_ENV").as_deref() != Some("1") {
        return None;
    }
    let bin = non_empty(get("HERDR_BIN_PATH"))?;
    let pane = non_empty(get("HERDR_PANE_ID"))?;
    let env = ["HERDR_SOCKET_PATH", "HERDR_SESSION"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), non_empty(get(key))?)))
        .collect();
    Some(HerdrEnv { bin, pane, env })
}

/// The pane directory: `$XDG_STATE_HOME/spidair/herdr-panes`, else `$HOME/.local/state/spidair/herdr-panes`.
pub(crate) fn pane_dir_for(get: EnvGet<'_>) -> Option<PathBuf> {
    state_dir(get).map(|dir| dir.join("herdr-panes"))
}

/// The directory of the spoken lines, beside the pane directory.
pub(crate) fn spoken_dir_for(get: EnvGet<'_>) -> Option<PathBuf> {
    state_dir(get).map(|dir| dir.join("herdr-spoken"))
}

fn state_dir(get: EnvGet<'_>) -> Option<PathBuf> {
    let state = match non_empty(get("XDG_STATE_HOME")) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(non_empty(get("HOME"))?).join(".local").join("state"),
    };
    Some(state.join("spidair"))
}

/// The UTF-16 length of `text`, which is what JavaScript's `.length` counts.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Whether `c` is one of the control characters the TypeScript regex `[\x00-\x1f\x7f]` removes.
fn is_control(c: char) -> bool {
    c <= '\u{1f}' || c == '\u{7f}'
}

/// Single-line text for titles, messages and tokens: control characters and runs of whitespace become one space,
/// the ends are trimmed, and a text longer than `max` UTF-16 units is cut to `max - 1` units plus `…`.
pub(crate) fn clean(text: &str, max: usize) -> String {
    let flat = text
        .split(|c: char| is_control(c) || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&flat) <= max {
        return flat;
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut units = 0;
    for c in flat.chars() {
        if units + c.len_utf16() > budget {
            break;
        }
        units += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

/// The resume command after `--`. `None` when a rule of the herdr contract would break: plain command name, no
/// apostrophe or control character, at most 64 arguments. Pi resumes by id with `--session <id>`; `--resume`
/// opens the session picker instead.
pub(crate) fn resume_argv(session_id: &str, model: Option<&str>) -> Option<Vec<String>> {
    let mut argv = vec!["spidair".to_string(), "--session".to_string(), session_id.to_string()];
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        argv.push("--model".to_string());
        argv.push(model.to_string());
    }
    if argv.len() > 64 {
        return None;
    }
    let bad = argv.iter().any(|a| a.contains('\'') || a.chars().any(is_control));
    if bad { None } else { Some(argv) }
}

/// Argv of `herdr pane report-agent`. `message` and `resume` are optional, as in the TypeScript.
pub(crate) fn state_args(
    pane: &str,
    state: AgentState,
    seq: u64,
    message: Option<&str>,
    resume: Option<&[String]>,
) -> Vec<String> {
    let mut args = vec![
        "pane".to_string(),
        "report-agent".to_string(),
        pane.to_string(),
        "--source".to_string(),
        "spidair".to_string(),
        "--agent".to_string(),
        "spidair".to_string(),
        "--state".to_string(),
        state.as_str().to_string(),
        "--seq".to_string(),
        seq.to_string(),
    ];
    if let Some(message) = message.filter(|m| !m.is_empty()) {
        args.push("--message".to_string());
        args.push(clean(message, 80));
    }
    if let Some(resume) = resume {
        args.push("--".to_string());
        args.extend(resume.iter().cloned());
    }
    args
}

/// Argv of `herdr pane report-agent-session`: the session id and file herdr keeps for the pane, with the resume command
/// after `--`. The file is optional, as in the herdr contract.
pub(crate) fn session_args(
    pane: &str,
    seq: u64,
    session_id: &str,
    session_file: Option<&str>,
    resume: Option<&[String]>,
) -> Vec<String> {
    let mut args = vec![
        "pane".to_string(),
        "report-agent-session".to_string(),
        pane.to_string(),
        "--source".to_string(),
        "spidair".to_string(),
        "--agent".to_string(),
        "spidair".to_string(),
        "--seq".to_string(),
        seq.to_string(),
        "--agent-session-id".to_string(),
        session_id.to_string(),
    ];
    if let Some(file) = session_file.filter(|f| !f.is_empty()) {
        args.push("--agent-session-path".to_string());
        args.push(file.to_string());
    }
    if let Some(resume) = resume {
        args.push("--".to_string());
        args.extend(resume.iter().cloned());
    }
    args
}

/// Argv of `herdr pane release-agent`, sent on quit only.
pub(crate) fn release_args(pane: &str, seq: u64) -> Vec<String> {
    [
        "pane",
        "release-agent",
        pane,
        "--source",
        "spidair",
        "--agent",
        "spidair",
        "--seq",
    ]
    .into_iter()
    .map(str::to_string)
    .chain([seq.to_string()])
    .collect()
}

/// One pane's presentation fields for `herdr pane report-metadata`.
pub(crate) struct Metadata<'a> {
    pub(crate) pane: &'a str,
    pub(crate) seq: u64,
    pub(crate) title: Option<&'a str>,
    pub(crate) display_agent: &'a str,
    pub(crate) ctx_pct: Option<f64>,
    pub(crate) cache_pct: Option<f64>,
}

/// Argv of `herdr pane report-metadata`: title, display name, tokens, a ten-minute ttl and the seq.
pub(crate) fn metadata_args(m: &Metadata<'_>) -> Vec<String> {
    let mut args: Vec<String> = [
        "pane",
        "report-metadata",
        m.pane,
        "--source",
        "user:spidair",
        "--agent",
        "spidair",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    if let Some(title) = m.title.filter(|t| !t.is_empty()) {
        args.push("--title".to_string());
        args.push(clean(title, 60));
    }
    args.push("--display-agent".to_string());
    args.push(clean(m.display_agent, 80));
    if let Some(pct) = m.ctx_pct {
        args.push("--token".to_string());
        args.push(format!("ctx={pct}%"));
    }
    if let Some(pct) = m.cache_pct {
        args.push("--token".to_string());
        args.push(format!("cache={pct}%"));
    }
    args.extend(["--ttl-ms", "600000", "--seq"].into_iter().map(str::to_string));
    args.push(m.seq.to_string());
    args
}

/// One file per pane. Each character outside `[A-Za-z0-9._-]` becomes `_` per UTF-16 unit, as the TypeScript
/// does (herdr ids look like `w5:p1M`).
pub(crate) fn pane_file_name(pane: &str) -> String {
    let mut name = String::with_capacity(pane.len() + 5);
    for c in pane.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                name.push('_');
            }
        }
    }
    name.push_str(".json");
    name
}

/// The record the sesync bridge reads from a pane file. Field names as in the TypeScript (`sessionId`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PaneRecord<'a> {
    pub(crate) pane: &'a str,
    pub(crate) pid: u32,
    pub(crate) session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_file: Option<&'a str>,
}

/// The JSON text of a pane's record with its trailing newline.
pub(crate) fn record_json(record: &impl Serialize) -> String {
    let mut text = serde_json::to_string(record).unwrap_or_default();
    text.push('\n');
    text
}
