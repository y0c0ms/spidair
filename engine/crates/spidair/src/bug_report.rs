//! `/bug [description]`: Pi's bug report flow (`modes/interactive/bug-report.js`). The user writes what went wrong,
//! says whether the session transcript goes in, and picks the delivery: an upload to the Radius gateway (anonymous),
//! or a zip archive in the working directory. The report is `report.json`, `diagnostics.json`, and the session without the
//! branches the user went back from when the transcript is included.
//!
//! Not ported yet: the summary a model writes in place of the transcript (asking for one is answered with a notice),
//! the Radius sign-in (uploads are anonymous), and the session entry that records the report.

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::Model;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::compact_host::{SharedSession, lock as lock_session};
use crate::config::Env;

/// Pi's disclaimer, shown first.
pub(crate) const DISCLAIMER: &str = "This report goes to the Pi developers (Earendil) and is not shared publicly. It includes your pi version, operating system, the current model and provider configuration (without API keys), loaded extensions, settings, and provider error diagnostics from this session.";
/// Pi's note on the transcript question.
const TRANSCRIPT_NOTE: &str = "The transcript contains your messages, model output, tool calls and their results, including file contents and command output read during this session. Branches you went back from (/tree, /revert) stay out.";
/// Pi's offline notice for an upload.
const OFFLINE: &str = "Uploading bug reports requires online mode. Use Export as Zip instead.";
/// Shown instead of Pi's model-written summary, which is not ported.
const SUMMARY_NOT_PORTED: &str = "Bug report summaries written by the model are not ported yet: include the session transcript, or answer No to send no summary.";
/// The Radius gateway the reports go to (`PI_RADIUS_GATEWAY` overrides it).
const DEFAULT_GATEWAY: &str = "https://radius.pi.dev";
const GATEWAY_VAR: &str = "PI_RADIUS_GATEWAY";
const UPLOAD_TIMEOUT: Duration = Duration::from_mins(1);
const SCHEMA_VERSION: u32 = 1;

/// What the flow needs from the session and the app. The session fields are `None` for an unsaved session.
#[derive(Debug)]
pub(crate) struct BugContext {
    pub(crate) ui: UnboundedSender<UiRequest>,
    /// The session, when its file exists.
    pub(crate) session: Option<SharedSession>,
    pub(crate) session_id: Option<String>,
    /// The working directory: the zip archive goes here, and the report names it.
    pub(crate) cwd: PathBuf,
    pub(crate) model: Model,
    pub(crate) env: Env,
}

/// One file of a report.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    name: &'static str,
    content_type: &'static str,
    data: Vec<u8>,
}

/// A report ready to deliver: its id and its files.
#[derive(Debug)]
struct Bundle {
    id: String,
    files: Vec<File>,
}

/// `/bug`: runs the flow in the background; the dialogs and notices show as they come.
pub(crate) fn spawn(
    ui: UnboundedSender<UiRequest>,
    session: Option<&SharedSession>,
    cwd: &Path,
    model: Model,
    hint: &str,
) {
    let ctx = BugContext {
        ui,
        session: session.filter(|shared| lock_session(shared).path().exists()).cloned(),
        session_id: session.map(|shared| lock_session(shared).id().to_owned()),
        cwd: cwd.to_owned(),
        model,
        env: Env::process(),
    };
    let hint = hint.trim().to_owned();
    tokio::spawn(run(ctx, hint));
}

/// The flow, Pi's `reportBug`. `hint` is the text after `/bug`; empty asks for it.
async fn run(ctx: BugContext, hint: String) {
    let ui = ctx.ui.clone();
    notify(&ui, DISCLAIMER, Level::Info);
    let description = if hint.is_empty() {
        match input(&ui, "Report a bug", "What went wrong? (optional)").await {
            Some(text) => text.trim().to_owned(),
            None => return cancelled(&ui),
        }
    } else {
        hint
    };
    let transcript = match consent(&ctx).await {
        Consent::Transcript => true,
        Consent::NoTranscript => false,
        Consent::Cancelled => return cancelled(&ui),
        Consent::SummaryNotPorted => return notify(&ui, SUMMARY_NOT_PORTED, Level::Error),
    };
    let gateway = gateway(&ctx.env);
    let host = reqwest::Url::parse(&gateway)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| gateway.clone());
    let included = transcript && ctx.session.is_some();
    notify(
        &ui,
        &format!(
            "Description: {}\nTranscript: {}\nSummary: none\n\nUpload sends the report to {host}. Export writes a zip archive to the current directory instead.",
            if description.is_empty() { "none" } else { &description },
            if included { "included" } else { "not included" },
        ),
        Level::Info,
    );
    let upload = match choose(&ui, "Bug report", &["Upload Report", "Export as Zip", "Cancel"]).await {
        Some(0) => true,
        Some(1) => false,
        _ => return cancelled(&ui),
    };
    if upload && ctx.env.get("PI_OFFLINE").is_some() {
        return notify(&ui, OFFLINE, Level::Error);
    }
    let bundle = match build(&ctx, &description, transcript, now_millis()) {
        Ok(bundle) => bundle,
        Err(e) => return notify(&ui, &format!("Failed to build bug report: {e}"), Level::Error),
    };
    if upload {
        notify(&ui, "Uploading bug report...", Level::Info);
        match upload_bundle(&gateway, &bundle).await {
            Ok(id) => return notify(&ui, &format!("Bug report uploaded. Report ID: {id}"), Level::Info),
            Err(failure) => {
                notify(&ui, &failure, Level::Error);
                if choose(&ui, "Upload failed", &["Export as Zip", "Cancel"]).await != Some(0) {
                    return cancelled(&ui);
                }
            }
        }
    }
    export(&ui, &ctx.cwd, &bundle, now_millis());
}

/// What the user agreed to send.
enum Consent {
    /// The session transcript goes in.
    Transcript,
    /// No transcript, and no summary either.
    NoTranscript,
    /// Esc at a question.
    Cancelled,
    /// The user asked for a model-written summary instead of the transcript.
    SummaryNotPorted,
}

/// Asks whether the transcript goes in; without it, whether a model summary is wanted (not ported: that answer stops).
async fn consent(ctx: &BugContext) -> Consent {
    let ui = &ctx.ui;
    notify(ui, TRANSCRIPT_NOTE, Level::Info);
    match choose(
        ui,
        "Include the session transcript?",
        &["Yes, include the transcript", "No"],
    )
    .await
    {
        Some(0) => return Consent::Transcript,
        Some(_) => {}
        None => return Consent::Cancelled,
    }
    let provider = &ctx.model.provider;
    notify(
        ui,
        &format!(
            "The transcript is sent to {provider} with your credentials and tokens. Only the generated summary is attached; the transcript stays on your machine."
        ),
        Level::Info,
    );
    let title = format!("Attach a summary written by {} instead?", ctx.model.name);
    match choose(ui, title, &["Yes, generate a summary", "No"]).await {
        Some(0) => Consent::SummaryNotPorted,
        Some(_) => Consent::NoTranscript,
        None => Consent::Cancelled,
    }
}

/// The report's files: metadata, diagnostics, and the session file when the transcript is included.
fn build(ctx: &BugContext, description: &str, transcript: bool, now_ms: u64) -> Result<Bundle, String> {
    let id = new_id(now_ms);
    let created = rfc3339(secs_of(now_ms));
    let hint = (!description.is_empty()).then_some(description);
    let included = transcript && ctx.session.is_some();
    let session_jsonl = match (&ctx.session, included) {
        (Some(session), true) => Some(transcript_of(session).map_err(|e| format!("cannot read the session: {e}"))?),
        _ => None,
    };
    let metadata = json!({
        "schemaVersion": SCHEMA_VERSION,
        "id": id,
        "createdAt": created,
        "hint": hint,
        "environment": environment(&ctx.env),
        "session": {
            "id": ctx.session_id,
            "included": included,
            "summaryIncluded": false,
            "cwd": included.then(|| ctx.cwd.display().to_string()),
        },
        "model": {
            "provider": ctx.model.provider,
            "id": ctx.model.id,
            "name": ctx.model.name,
            "api": ctx.model.api,
            "baseUrl": redact_url(&ctx.model.base_url),
            "reasoning": ctx.model.reasoning,
        },
    });
    let diagnostics = json!({
        "schemaVersion": SCHEMA_VERSION,
        "sessionId": ctx.session_id,
        "assistant": [],
        "crashes": [],
    });
    let mut files = vec![
        File {
            name: "report.json",
            content_type: "application/json",
            data: pretty(&metadata),
        },
        File {
            name: "diagnostics.json",
            content_type: "application/json",
            data: pretty(&diagnostics),
        },
    ];
    if let Some(data) = session_jsonl {
        files.push(File {
            name: "session.jsonl",
            content_type: "application/x-ndjson",
            data,
        });
    }
    Ok(Bundle { id, files })
}

/// The session as its file has it, without the branches the user went back from: the header and the entries of the path on
/// screen.
fn transcript_of(session: &SharedSession) -> serde_json::Result<Vec<u8>> {
    let (header, path) = {
        let session = lock_session(session);
        (session.header().clone(), session.path_reader())
    };
    let mut out = serde_json::to_vec(&header)?;
    out.push(b'\n');
    for entry in path {
        serde_json::to_writer(&mut out, &entry)?;
        out.push(b'\n');
    }
    Ok(out)
}

fn pretty(value: &Value) -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text.into_bytes()
}

/// What a report says about the environment. Values of the terminal and the shell are shown; secrets never are, and
/// of the environment only the names of the `PI_` and `SPIDAIR_` variables are sent.
fn environment(env: &Env) -> Value {
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| name.starts_with("PI_") || name.starts_with("SPIDAIR_"))
        .collect();
    names.sort();
    let shell = env
        .get("SHELL")
        .map(|s| s.rsplit('/').next().unwrap_or_default().to_owned());
    let ssh = env
        .get("SSH_CONNECTION")
        .or_else(|| env.get("SSH_CLIENT"))
        .or_else(|| env.get("SSH_TTY"));
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "userAgent": format!("spidair/{}", env!("CARGO_PKG_VERSION")),
        "runtime": "rust",
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "shell": shell,
        "terminal": {
            "term": env.get("TERM"),
            "program": env.get("TERM_PROGRAM"),
            "programVersion": env.get("TERM_PROGRAM_VERSION"),
            "colorterm": env.get("COLORTERM"),
            "tmux": env.get("TMUX").is_some(),
            "ssh": ssh.is_some(),
            "ci": env.get("CI").is_some(),
        },
        "piEnvironmentVariables": names,
    })
}

/// Drops the credentials and the query (which may hold secrets) of a URL. Text that is not a URL is kept as it is.
fn redact_url(text: &str) -> String {
    match reqwest::Url::parse(text) {
        Ok(mut url) => {
            // Both calls only fail for URLs that cannot carry credentials; those have none to drop.
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.to_string()
        }
        Err(_) => text.to_owned(),
    }
}

fn gateway(env: &Env) -> String {
    let value = env.get(GATEWAY_VAR).unwrap_or_else(|| DEFAULT_GATEWAY.to_owned());
    let with_scheme = if value.starts_with("http://") || value.starts_with("https://") {
        value
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_owned()
}

/// Posts the report as multipart form data; the id it answers with, or Pi's failure text.
async fn upload_bundle(gateway: &str, bundle: &Bundle) -> Result<String, String> {
    let boundary = format!("----spidair-{}", bundle.id);
    let body = multipart(&bundle.files, &boundary);
    let client = spidair_http::client().map_err(|e| e.to_string())?;
    let response = client
        .post(format!("{gateway}/v1/bug-reports"))
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .timeout(UPLOAD_TIMEOUT)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Bug report upload failed: {e}"))?;
    let status = response.status();
    let json = response.json::<Value>().await.ok();
    upload_result(
        status.is_success(),
        status.canonical_reason().unwrap_or(""),
        status.as_u16(),
        json.as_ref(),
    )
}

/// The id of a successful upload, or the failure: the gateway's description or error, else the status text.
fn upload_result(ok: bool, status_text: &str, status: u16, json: Option<&Value>) -> Result<String, String> {
    let flag = |value: &Value| value.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let id = json
        .filter(|j| ok && j.get("ok") == Some(&Value::Bool(true)))
        .and_then(|j| j.pointer("/bug_report/id"))
        .and_then(Value::as_str);
    if let Some(id) = id {
        return Ok(id.to_owned());
    }
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let detail = json
        .filter(|j| !flag(j))
        .and_then(|j| text(j.get("description")).or_else(|| text(j.get("error"))))
        .or_else(|| (!status_text.is_empty()).then(|| status_text.to_owned()))
        .unwrap_or_else(|| status.to_string());
    Err(format!("Bug report upload failed: {detail}"))
}

/// `multipart/form-data` with one part per file, named and named as the file.
fn multipart(files: &[File], boundary: &str) -> Vec<u8> {
    let mut body = Vec::new();
    for file in files {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{0}\"; filename=\"{0}\"\r\nContent-Type: {1}\r\n\r\n",
                file.name, file.content_type
            )
            .as_bytes(),
        );
        body.extend_from_slice(&file.data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

/// Writes the zip archive into `cwd` and says where it is; a failure is a notice.
fn export(ui: &UnboundedSender<UiRequest>, cwd: &Path, bundle: &Bundle, now_ms: u64) {
    let path = cwd.join(format!("pi-bug-report-{}.zip", bundle.id));
    let (time, date) = dos_time(secs_of(now_ms));
    match fs::write(&path, zip_archive(&bundle.files, time, date)) {
        Ok(()) => notify(
            ui,
            &format!("Bug report exported to: {}\nReport ID: {}", path.display(), bundle.id),
            Level::Info,
        ),
        Err(e) => notify(ui, &format!("Failed to write bug report: {e}"), Level::Error),
    }
}

/// A classic zip archive of `files` (deflated, UTF-8 names): local headers, central directory, end record.
fn zip_archive(files: &[File], time: u16, date: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for file in files {
        let name = file.name.as_bytes();
        let packed = deflate(&file.data);
        let crc = {
            let mut crc = flate2::Crc::new();
            crc.update(&file.data);
            crc.sum()
        };
        let offset = len32(out.len());
        let (size, packed_size) = (len32(file.data.len()), len32(packed.len()));
        // Local file header.
        put_u32(&mut out, 0x0403_4b50);
        put_u16(&mut out, 20);
        put_u16(&mut out, 0x0800);
        put_u16(&mut out, 8);
        put_u16(&mut out, time);
        put_u16(&mut out, date);
        put_u32(&mut out, crc);
        put_u32(&mut out, packed_size);
        put_u32(&mut out, size);
        put_u16(&mut out, len16(name.len()));
        put_u16(&mut out, 0);
        out.extend_from_slice(name);
        out.extend_from_slice(&packed);
        // Central directory entry.
        put_u32(&mut central, 0x0201_4b50);
        put_u16(&mut central, 20);
        put_u16(&mut central, 20);
        put_u16(&mut central, 0x0800);
        put_u16(&mut central, 8);
        put_u16(&mut central, time);
        put_u16(&mut central, date);
        put_u32(&mut central, crc);
        put_u32(&mut central, packed_size);
        put_u32(&mut central, size);
        put_u16(&mut central, len16(name.len()));
        for _ in 0..4 {
            put_u16(&mut central, 0); // extra length, comment length, disk, internal attributes
        }
        put_u32(&mut central, 0); // external attributes
        put_u32(&mut central, offset);
        central.extend_from_slice(name);
    }
    let directory_offset = len32(out.len());
    let count = len16(files.len());
    let directory_size = len32(central.len());
    out.extend_from_slice(&central);
    // End of central directory.
    put_u32(&mut out, 0x0605_4b50);
    put_u16(&mut out, 0);
    put_u16(&mut out, 0);
    put_u16(&mut out, count);
    put_u16(&mut out, count);
    put_u32(&mut out, directory_size);
    put_u32(&mut out, directory_offset);
    put_u16(&mut out, 0);
    out
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing to a Vec does not fail; an empty result would show up as a short archive in the check.
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

/// A length as a zip field: a value that does not fit is clamped (no file in a report is that big).
fn len16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// MS-DOS time and date of a Unix time (UTC), as zip headers keep them.
fn dos_time(secs: i64) -> (u16, u16) {
    let (year, month, day, hour, minute, second) = civil(secs);
    let time = u16::try_from((hour << 11) | (minute << 5) | (second / 2)).unwrap_or(0);
    let date = u16::try_from(((year.max(1980) - 1980) << 9) | (month << 5) | day).unwrap_or(0);
    (time, date)
}

/// Year, month, day, hour, minute and second of a Unix time (UTC).
fn civil(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day, rest / 3600, rest % 3600 / 60, rest % 60)
}

/// An RFC 3339 UTC time, as the report's `createdAt`.
fn rfc3339(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn now_millis() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// The Unix seconds of a time in milliseconds.
fn secs_of(now_ms: u64) -> i64 {
    i64::try_from(now_ms / 1000).unwrap_or(i64::MAX)
}

/// A time-ordered id in UUID form (version 7: the millisecond clock, then random bits); the random bits come from a
/// hash of the clock, the process and a counter.
fn new_id(now_ms: u64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut hasher = Sha256::new();
    hasher.update(now_ms.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    hasher.update(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
            .to_be_bytes(),
    );
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    bytes[6] = 0x70 | (bytes[6] & 0x0f);
    bytes[8] = 0x80 | (bytes[8] & 0x3f);
    let hex = bytes.iter().fold(String::with_capacity(32), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn notify(ui: &UnboundedSender<UiRequest>, text: &str, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

fn cancelled(ui: &UnboundedSender<UiRequest>) {
    notify(ui, "Bug report cancelled", Level::Info);
}

/// Asks for one line; `None` when cancelled (or the app is gone).
async fn input(ui: &UnboundedSender<UiRequest>, title: &str, placeholder: &str) -> Option<String> {
    let (reply, answer) = oneshot::channel();
    ui.send(UiRequest::Input {
        title: title.into(),
        placeholder: Some(placeholder.into()),
        masked: false,
        reply,
    })
    .ok()?;
    answer.await.ok().flatten()
}

/// Asks to pick one of `items`; the index, `None` when cancelled.
async fn choose(ui: &UnboundedSender<UiRequest>, title: impl Into<String>, items: &[&str]) -> Option<usize> {
    let (reply, answer) = oneshot::channel();
    ui.send(UiRequest::Select {
        title: title.into(),
        items: items.iter().map(|s| (*s).to_owned()).collect(),
        reply,
    })
    .ok()?;
    answer.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    fn model() -> Model {
        Model {
            id: "claude-test".into(),
            name: "Claude Test".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.example.com/v1?key=secret".into(),
            ..Model::default()
        }
    }

    fn make_ctx(
        ui: UnboundedSender<UiRequest>,
        cwd: &Path,
        session: Option<SharedSession>,
        env: &[(&str, &str)],
    ) -> BugContext {
        BugContext {
            ui,
            session,
            session_id: Some("sess-1".into()),
            cwd: cwd.to_owned(),
            model: model(),
            env: Env::fixed(env.iter().map(|(k, v)| (*k, *v))),
        }
    }

    /// The user's picks, in the order the selects come.
    fn picks(choices: &[Option<usize>]) -> VecDeque<Option<usize>> {
        choices.iter().copied().collect()
    }

    /// Plays the user: picks from `choices`, and answers the description question with `description` (`""` cancels).
    /// Returns the notices in order.
    async fn play(
        mut rx: tokio::sync::mpsc::UnboundedReceiver<UiRequest>,
        mut choices: VecDeque<Option<usize>>,
        description: &str,
    ) -> Vec<(String, Level)> {
        let mut notices = Vec::new();
        while let Some(request) = rx.recv().await {
            match request {
                UiRequest::Notify { text, level } => notices.push((text, level)),
                UiRequest::Input { reply, .. } => {
                    let _ = reply.send((!description.is_empty()).then(|| description.to_owned()));
                }
                UiRequest::Select { reply, .. } => {
                    let choice = choices.pop_front().expect("a choice for every select");
                    let _ = reply.send(choice);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        notices
    }

    fn zip_names(bytes: &[u8]) -> Vec<String> {
        let mut names = Vec::new();
        let mut at = 0;
        while bytes[at..at + 4] == 0x0403_4b50u32.to_le_bytes() {
            let size = u16::from_le_bytes([bytes[at + 26], bytes[at + 27]]) as usize;
            let extra = u16::from_le_bytes([bytes[at + 28], bytes[at + 29]]) as usize;
            let packed = u32::from_le_bytes(bytes[at + 18..at + 22].try_into().unwrap()) as usize;
            let start = at + 30;
            names.push(String::from_utf8(bytes[start..start + size].to_vec()).unwrap());
            at = start + size + extra + packed;
        }
        names
    }

    #[test]
    fn zip_entries_inflate_back_to_their_data() {
        let files = vec![
            File {
                name: "a.json",
                content_type: "application/json",
                data: br#"{"x":1}"#.repeat(40),
            },
            File {
                name: "empty.txt",
                content_type: "text/plain",
                data: Vec::new(),
            },
        ];
        let zip = zip_archive(&files, 0, (45 << 9) | (1 << 5) | 1);
        assert_eq!(zip_names(&zip), ["a.json", "empty.txt"]);
        let eocd = zip.len() - 22;
        assert_eq!(&zip[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([zip[eocd + 8], zip[eocd + 9]]), 2, "entries");
        let mut inflated = Vec::new();
        let mut decoder = flate2::read::DeflateDecoder::new(&zip[30 + files[0].name.len()..]);
        std::io::Read::read_to_end(&mut decoder, &mut inflated).unwrap();
        assert_eq!(inflated, files[0].data);
        // Unzip tools reject an entry whose CRC-32 is wrong, in the local header or in the directory.
        let word = |at: usize| u32::from_le_bytes(zip[at..at + 4].try_into().unwrap());
        let mut entry = word(eocd + 16) as usize;
        for expected in [0xa053_7b49, 0] {
            assert_eq!(word(entry), 0x0201_4b50);
            assert_eq!(word(entry + 16), expected, "directory CRC-32");
            assert_eq!(word(word(entry + 42) as usize + 14), expected, "local CRC-32");
            entry += 46 + usize::from(u16::from_le_bytes([zip[entry + 28], zip[entry + 29]]));
        }
    }

    #[test]
    fn multipart_has_one_named_part_per_file() {
        let files = [File {
            name: "report.json",
            content_type: "application/json",
            data: b"{}".to_vec(),
        }];
        let body = String::from_utf8(multipart(&files, "B")).unwrap();
        assert_eq!(
            body,
            "--B\r\nContent-Disposition: form-data; name=\"report.json\"; filename=\"report.json\"\r\nContent-Type: application/json\r\n\r\n{}\r\n--B--\r\n"
        );
    }

    #[test]
    fn upload_answers_with_the_id_or_the_gateways_words() {
        let good = json!({"ok": true, "bug_report": {"id": "r-9"}});
        assert_eq!(upload_result(true, "OK", 200, Some(&good)), Ok("r-9".into()));
        let refused = json!({"ok": false, "description": "too big", "error": "x"});
        assert_eq!(
            upload_result(false, "Payload Too Large", 413, Some(&refused)),
            Err("Bug report upload failed: too big".into())
        );
        let no_body = upload_result(false, "Bad Gateway", 502, None);
        assert_eq!(no_body, Err("Bug report upload failed: Bad Gateway".into()));
        let bare = upload_result(false, "", 500, None);
        assert_eq!(bare, Err("Bug report upload failed: 500".into()));
    }

    #[test]
    fn gateway_defaults_and_honours_the_override() {
        assert_eq!(gateway(&Env::fixed::<&str, &str>([])), DEFAULT_GATEWAY);
        let env = Env::fixed([(GATEWAY_VAR, "gw.test:8443/")]);
        assert_eq!(gateway(&env), "https://gw.test:8443");
    }

    #[test]
    fn urls_lose_credentials_and_query() {
        let with_login = ["https://", "u", ":", "p", "@api.example.com/v1?key=secret"].concat();
        assert_eq!(redact_url(&with_login), "https://api.example.com/v1");
        assert_eq!(
            redact_url("https://api.example.com/v1?key=secret"),
            "https://api.example.com/v1"
        );
        assert_eq!(redact_url("not a url"), "not a url");
    }

    #[test]
    fn civil_time_matches_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        // 22:13:20 is 22 << 11 | 13 << 5 | 10; 2023-11-14 is 43 << 9 | 11 << 5 | 14.
        assert_eq!(dos_time(1_700_000_000), (45_482, 22_382));
    }

    #[test]
    fn ids_are_uuid_shaped_version_seven() {
        let id = new_id(1_700_000_000_123);
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'7', "{id}");
        assert!(id.starts_with("018bcfe5"), "the millisecond clock leads: {id}");
        assert_ne!(new_id(1_700_000_000_123), id, "the counter makes ids distinct");
    }

    #[test]
    fn the_disclaimer_is_pis_text() {
        assert!(DISCLAIMER.starts_with("This report goes to the Pi developers (Earendil)"));
    }

    #[tokio::test]
    async fn offline_upload_says_to_export_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = make_ctx(tx, dir.path(), None, &[("PI_OFFLINE", "1")]);
        // Hint given: no description question. Transcript No, no summary, upload.
        let flow = tokio::spawn(run(ctx, "it broke".into()));
        let notices = play(rx, picks(&[Some(1), Some(1), Some(0)]), "").await;
        flow.await.unwrap();
        let last = notices.last().unwrap();
        assert_eq!(last.0, OFFLINE);
        assert_eq!(last.1, Level::Error);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "nothing is written");
    }

    #[tokio::test]
    async fn export_writes_the_zip_with_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let user = |text: &str| spidair_types::Message::User(spidair_types::UserMessage::new(text));
        let mut session = spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        let first = session.append_message(user("the start")).unwrap();
        session.append_message(user("taken-back-text")).unwrap();
        session.branch(&first).unwrap();
        session.append_message(user("what stays")).unwrap();
        let session: SharedSession = std::sync::Arc::new(std::sync::Mutex::new(session));
        let sent = String::from_utf8(transcript_of(&session).unwrap()).unwrap();
        assert!(sent.starts_with("{\"type\":\"session\""), "{sent}");
        assert!(sent.contains("the start") && sent.contains("what stays"), "{sent}");
        assert!(!sent.contains("taken-back-text"), "{sent}");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = make_ctx(tx, dir.path(), Some(session), &[]);
        // The description is asked for first when `/bug` has none; then transcript yes, export.
        let flow = tokio::spawn(run(ctx, String::new()));
        let notices = play(rx, picks(&[Some(0), Some(1)]), "the save button").await;
        flow.await.unwrap();
        let exported = notices
            .iter()
            .find(|(t, _)| t.starts_with("Bug report exported to: "))
            .expect("exported");
        assert_eq!(exported.1, Level::Info);
        let zips: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "zip"))
            .collect();
        assert_eq!(zips.len(), 1);
        let bytes = fs::read(&zips[0]).unwrap();
        assert_eq!(zip_names(&bytes), ["report.json", "diagnostics.json", "session.jsonl"]);
    }

    #[tokio::test]
    async fn asking_for_a_model_summary_says_it_is_not_ported() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = make_ctx(tx, dir.path(), None, &[]);
        let flow = tokio::spawn(run(ctx, "x".into()));
        let notices = play(rx, picks(&[Some(1), Some(0)]), "").await;
        flow.await.unwrap();
        assert_eq!(notices.last().unwrap().0, SUMMARY_NOT_PORTED);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn cancelling_the_description_cancels_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = make_ctx(tx, dir.path(), None, &[]);
        let flow = tokio::spawn(run(ctx, String::new()));
        let notices = play(rx, VecDeque::new(), "").await;
        flow.await.unwrap();
        assert_eq!(notices.last().unwrap().0, "Bug report cancelled");
    }

    /// "No" to the transcript question keeps the session out of the report, also when there is one, and the report says so.
    #[tokio::test]
    async fn a_no_to_the_transcript_keeps_the_session_out_of_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_message(spidair_types::Message::User(spidair_types::UserMessage::new(
                "private words",
            )))
            .unwrap();
        let session: SharedSession = std::sync::Arc::new(std::sync::Mutex::new(session));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = make_ctx(tx, dir.path(), Some(session), &[]);
        let bundle = build(&ctx, "it broke", false, 1_700_000_000_123).unwrap();
        let names: Vec<_> = bundle.files.iter().map(|file| file.name).collect();
        assert_eq!(names, ["report.json", "diagnostics.json"]);
        let report: Value = serde_json::from_slice(&bundle.files[0].data).unwrap();
        assert_eq!(report["session"]["included"], false);
        assert_eq!(report["hint"], "it broke");
        // Transcript no, no summary, then cancel at the last question.
        let flow = tokio::spawn(run(ctx, "it broke".into()));
        let notices = play(rx, picks(&[Some(1), Some(1), Some(2)]), "").await;
        flow.await.unwrap();
        assert!(
            notices
                .iter()
                .any(|(text, _)| text.contains("Transcript: not included")),
            "{notices:?}"
        );
    }
}
