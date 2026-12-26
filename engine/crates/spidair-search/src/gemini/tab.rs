//! One question on one Gemini tab: reset to a new chat, insert, send, poll for the answer, extract it and the sources
//! it cites.

use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::input::InsertTextParams;
use chromiumoxide::cdp::browser_protocol::page::NavigateParams;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::error::CdpError;
use serde::Deserialize;
use serde_json::Value;
use spidair_types::CancelToken;

use crate::Source;

/// Poll interval while waiting for the page.
const STEP: Duration = Duration::from_millis(100);
/// How long the Send button may take to become ready after the question is inserted.
const SEND_WAIT: Duration = Duration::from_millis(1500);
/// Failed evaluations in a row (one per step) after which the tab counts as dead.
const MAX_ERRORS: u32 = 30;
/// Sentences Gemini shows when it refuses more questions.
const LIMIT_PHRASES: [&str; 7] = [
    "you've reached your limit",
    "reached your limit",
    "limit for now",
    "try again later",
    "something went wrong",
    "our systems have detected unusual traffic",
    "unusual traffic",
];

/// Why a question on a tab failed.
#[derive(Debug, PartialEq)]
pub(crate) enum TabError {
    /// The tab or browser stopped answering CDP.
    Dead(String),
    Timeout,
    Cancelled,
    /// Gemini showed a limit or unusual-traffic message.
    Blocked(String),
    /// The page did not behave as expected.
    Failed(String),
}

/// A finished answer with its timings.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) text: String,
    /// The pages the answer cites, in page order, without duplicates.
    pub(crate) sources: Vec<Source>,
    /// Seconds to get a fresh chat with the input ready.
    pub(crate) reset_secs: f64,
    /// Seconds from send to the extracted answer.
    pub(crate) gemini_secs: f64,
}

/// Starts loading `url` in `page` without waiting; marks the old document so readiness checks skip it.
pub(crate) async fn navigate(page: &Page, url: &str) -> Result<(), CdpError> {
    let _ = eval(page, "window.__old = 1").await;
    page.execute(NavigateParams::new(url)).await?;
    Ok(())
}

/// Asks `question` on `page`; `fresh` means the tab already shows an empty chat at `app_url`.
pub(crate) async fn ask(
    page: &Page,
    app_url: &str,
    question: &str,
    fresh: bool,
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<Outcome, TabError> {
    let start = Instant::now();
    if !fresh {
        let clicked = eval(page, NEW_CHAT).await.map_err(dead)? == true;
        if !clicked {
            navigate(page, app_url).await.map_err(dead)?;
        }
    }
    poll(page, READY, deadline, cancel, |v| v == "input").await?;
    let reset_secs = start.elapsed().as_secs_f64();
    send(page, question, deadline, cancel).await?;
    let sent = Instant::now();
    let poll_js = POLL.replace("QUESTION", &js_string(question));
    let status = poll(page, &poll_js, deadline, cancel, |v| {
        v.as_str().is_some_and(|s| !s.is_empty())
    })
    .await?;
    let status = status.as_str().unwrap_or_default();
    if let Some(limit) = status.strip_prefix("limit:") {
        return Err(TabError::Blocked(limit.trim().to_owned()));
    }
    // The sources are read first: reading the answer's text takes the citation chips out of it.
    let sources = sources(page).await?;
    let text = extract(page, deadline, cancel).await?;
    if sources.is_empty() && text.len() < 300 && is_limit(&text) {
        return Err(TabError::Blocked(text));
    }
    Ok(Outcome {
        text,
        sources,
        reset_secs,
        gemini_secs: sent.elapsed().as_secs_f64(),
    })
}

/// True when `text` starts with Gemini's limit or unusual-traffic message.
fn is_limit(text: &str) -> bool {
    let lower = text.trim().to_lowercase().replace('\u{2019}', "'");
    let lower = lower.strip_prefix("sorry, ").unwrap_or(&lower);
    LIMIT_PHRASES.iter().any(|p| lower.starts_with(p))
}

/// Inserts `question` and sends it; falls back to CDP text input when the page ignored the first insert.
async fn send(page: &Page, question: &str, deadline: Instant, cancel: &CancelToken) -> Result<(), TabError> {
    let insert = INSERT.replace("QUESTION", &js_string(question));
    eval(page, &insert).await.map_err(dead)?;
    if click_send(page, deadline, cancel).await? {
        return Ok(());
    }
    eval(page, CLEAR).await.map_err(dead)?;
    page.execute(InsertTextParams::new(question)).await.map_err(dead)?;
    if click_send(page, deadline, cancel).await? {
        return Ok(());
    }
    Err(TabError::Failed("the question could not be sent".into()))
}

/// Clicks Send once it is enabled and waits for the input to empty, twice at most; false when it never worked.
async fn click_send(page: &Page, deadline: Instant, cancel: &CancelToken) -> Result<bool, TabError> {
    for _ in 0..2 {
        if !wait_true(page, SEND, deadline, cancel).await? {
            return Ok(false);
        }
        if wait_true(page, SENT, deadline, cancel).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Polls `js` for up to `SEND_WAIT` until it returns true; false when it did not (and `deadline` is not reached).
async fn wait_true(page: &Page, js: &str, deadline: Instant, cancel: &CancelToken) -> Result<bool, TabError> {
    let short = deadline.min(Instant::now() + SEND_WAIT);
    match poll(page, js, short, cancel, |v| v == true).await {
        Ok(_) => Ok(true),
        Err(TabError::Timeout) if Instant::now() < deadline => Ok(false),
        Err(e) => Err(e),
    }
}

/// The last response's text, else what its Copy button puts on the clipboard.
async fn extract(page: &Page, deadline: Instant, cancel: &CancelToken) -> Result<String, TabError> {
    let text = eval(page, EXTRACT).await.map_err(dead)?;
    if let Some(t) = text.as_str().filter(|t| !t.is_empty()) {
        return Ok(t.to_owned());
    }
    eval(page, COPY).await.map_err(dead)?;
    let short = deadline.min(Instant::now() + Duration::from_secs(2));
    let copied = poll(page, COPIED, short, cancel, |v| {
        v.as_str().is_some_and(|s| !s.is_empty())
    })
    .await;
    match copied {
        Ok(v) => Ok(v.as_str().unwrap_or_default().trim().to_owned()),
        Err(TabError::Timeout) => Err(TabError::Failed("answer finished but no text found".into())),
        Err(e) => Err(e),
    }
}

/// The pages the last response cites, without duplicates.
///
/// The page offers them two ways, and which one shows depends on the answer and the layout: a source list under the
/// response with one link per page, and one citation chip per cited page inline in the answer. The chip carries its
/// page title as text and its URL only in the base64 `jslog` metadata, which [`chip_url`] reads.
async fn sources(page: &Page) -> Result<Vec<Source>, TabError> {
    let found = eval(page, SOURCES).await.map_err(dead)?;
    let raw: Vec<RawSource> = serde_json::from_value(found).unwrap_or_default();
    let mut sources: Vec<Source> = Vec::new();
    for source in raw {
        let url = if source.url.is_empty() {
            chip_url(&source.meta).unwrap_or_default()
        } else {
            source.url
        };
        if url.is_empty() || sources.iter().any(|s| s.url == url) {
            continue;
        }
        sources.push(Source {
            title: source.title,
            url,
        });
    }
    sources.truncate(MAX_SOURCES);
    Ok(sources)
}

/// One page as the page's DOM names it: the `a[href]` of a source list, or a citation chip whose URL is inside its
/// `jslog` metadata (`meta`).
#[derive(Debug, Default, Deserialize)]
struct RawSource {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    meta: String,
}

/// The most pages one answer reports.
const MAX_SOURCES: usize = 12;

/// The URL a citation chip points at: `meta` is the chip button's `jslog`, which carries
/// `BardVeMetadataKey:<base64 of a JSON array>`, and the cited page's URL is a string inside that array (with a
/// `#:~:text=` fragment pointing at the cited words). `None` when there is no such URL.
///
/// ```text
/// jslog="262206;track:generic_click,impression,attention;BardVeMetadataKey:<base64>;mutable:true"
/// ```
fn chip_url(meta: &str) -> Option<String> {
    let encoded = meta.split("BardVeMetadataKey:").nth(1)?.split(';').next()?;
    let decoded = BASE64.decode(encoded).ok()?;
    let json: Value = serde_json::from_slice(&decoded).ok()?;
    let mut found = String::new();
    collect_urls(&json, &mut found);
    (!found.is_empty()).then_some(found)
}

/// The first `http(s)` string in `value`, depth first, with the `#:~:text=` fragment Gemini appends removed.
fn collect_urls(value: &Value, found: &mut String) {
    if !found.is_empty() {
        return;
    }
    match value {
        Value::String(text) if text.starts_with("http://") || text.starts_with("https://") => {
            text.split("#:~:text=").next().unwrap_or(text).clone_into(found);
        }
        Value::Array(items) => items.iter().for_each(|item| collect_urls(item, found)),
        Value::Object(map) => map.values().for_each(|item| collect_urls(item, found)),
        _ => {}
    }
}

/// Evaluates `js` every step until `done` accepts its value; stops at `deadline` or on `cancel`.
async fn poll(
    page: &Page,
    js: &str,
    deadline: Instant,
    cancel: &CancelToken,
    done: impl Fn(&Value) -> bool,
) -> Result<Value, TabError> {
    let mut errors = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(TabError::Cancelled);
        }
        match eval(page, js).await {
            Ok(v) if done(&v) => return Ok(v),
            Ok(_) => errors = 0,
            Err(e) if is_dead(&e) => return Err(dead(e)),
            Err(e) => {
                errors += 1;
                if errors >= MAX_ERRORS {
                    return Err(dead(e));
                }
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(TabError::Timeout);
        }
        tokio::select! {
            () = cancel.cancelled() => return Err(TabError::Cancelled),
            () = tokio::time::sleep(STEP.min(left)) => {}
        }
    }
}

/// Runs `js` in the page's main world and returns its value (promises awaited).
async fn eval(page: &Page, js: &str) -> Result<Value, CdpError> {
    let params = EvaluateParams::builder()
        .expression(js)
        .return_by_value(true)
        .await_promise(true)
        .build()
        .map_err(CdpError::ChromeMessage)?;
    let reply = page.execute(params).await?.result;
    if let Some(ex) = reply.exception_details {
        return Err(CdpError::ChromeMessage(ex.text));
    }
    Ok(reply.result.value.unwrap_or(Value::Null))
}

/// Connection-level errors: the browser or tab is gone.
fn is_dead(e: &CdpError) -> bool {
    matches!(
        e,
        CdpError::Ws(_) | CdpError::ChannelSendError(_) | CdpError::NoResponse | CdpError::Io(_) | CdpError::Timeout
    )
}

#[expect(clippy::needless_pass_by_value, reason = "a map_err callback")]
fn dead(e: CdpError) -> TabError {
    TabError::Dead(e.to_string())
}

/// `s` as a JavaScript string literal.
fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Defines `notNow()`: clicks a visible "Not now" button (Gemini's sign-in promo); true when it did.
macro_rules! not_now_js {
    () => {
        r#"const notNow = () => {
    const n = [...document.querySelectorAll("button")]
      .find(x => /^\s*not now\s*$/i.test(x.textContent || "") && x.offsetParent !== null);
    if (n) n.click();
    return !!n;
  };"#
    };
}

/// "input" once a new document shows an empty chat with its input; clicks "Reject all" if a consent dialog shows.
const READY: &str = concat!(
    "(() => {",
    not_now_js!(),
    r#"
  if (window.__old) return "old";
  const b = [...document.querySelectorAll("button")]
    .find(x => /^\s*reject all\s*$/i.test(x.textContent || "") && x.offsetParent !== null);
  if (b) { b.click(); return "consent"; }
  const d = [...document.querySelectorAll('mat-dialog-container button, [role="dialog"] button')]
    .find(x => /^\s*new chat\s*$/i.test(x.textContent || ""));
  if (d) { d.click(); return "confirm"; }
  if (notNow()) return "promo";
  if (document.querySelector("message-content, .model-response-text")) return "wait";
  const el = document.querySelector('div[contenteditable="true"]');
  return el && !el.textContent.trim() ? "input" : "wait";
})()"#
);

/// Clicks "New chat" (a page-internal reset, no reload); false when there is none.
const NEW_CHAT: &str = r#"(() => {
  const a = document.querySelector('a[aria-label="New chat"], button[aria-label="New chat"]');
  if (!a || a.offsetParent === null) return false;
  a.click(); return true;
})()"#;

const INSERT: &str = r#"(() => {
  const el = document.querySelector('div[contenteditable="true"]');
  el.focus();
  document.execCommand("insertText", false, QUESTION);
  return true;
})()"#;

const CLEAR: &str = r#"(() => {
  const el = document.querySelector('div[contenteditable="true"]');
  el.textContent = ""; el.focus(); return true;
})()"#;

/// Clicks Send when it is enabled; true once clicked. A "Log in ... Not now" promo blocks sending: dismiss it first.
const SEND: &str = concat!(
    "(() => {",
    not_now_js!(),
    r#"
  if (notNow()) return false;
  const b = document.querySelector('button[aria-label="Send message"]');
  if (!b || b.disabled || b.getAttribute("aria-disabled") === "true") return false;
  b.click(); return true;
})()"#
);

/// True once the input is empty again (the page took the question).
const SENT: &str = r#"(() => {
  const el = document.querySelector('div[contenteditable="true"]');
  return !el || !el.textContent.trim();
})()"#;

/// "limit:<text>" when a limit message shows outside the answers, "ok" once the answer has its Copy button.
const POLL: &str = r#"(() => {
  const norm = (s) => s.replace(/\s+/g, " ").trim();
  let t = document.body ? document.body.innerText : "";
  for (const e of document.querySelectorAll("user-query, .user-query, message-content, .model-response-text")) {
    if (e.innerText) t = t.split(e.innerText).join(" ");
  }
  t = t.split(QUESTION).join(" ");
  t = norm(t);
  t = t.split(norm(QUESTION)).join(" ");
  const m = t.match(/.{0,60}(reached your limit|limit for now|try again later|something went wrong|unusual traffic).{0,60}/i);
  if (m) return "limit:" + m[0];
  return document.querySelector('button[aria-label="Copy"]') ? "ok" : "";
})()"#;

/// The answer's text without its citation chips: a chip is a button whose label is the page's title, and `innerText`
/// read it as a stray line of the answer ("`MojoAuth`" between two paragraphs). The chips (their containers too: the
/// label sits in one, and a container may be hoisted out of the chip element) were read for their pages by then, and
/// the tab is reset before its next question, so removing them costs nothing.
const EXTRACT: &str = r#"(() => {
  const els = document.querySelectorAll("message-content, .model-response-text");
  const last = els[els.length - 1];
  if (!last) return "";
  last.querySelectorAll("sources-carousel-inline, source-inline-chip, .source-inline-chip-container, source-footnote")
    .forEach(e => e.remove());
  return last.innerText.trim();
})()"#;

const COPY: &str = r#"(() => {
  const bs = document.querySelectorAll('button[aria-label="Copy"]');
  if (bs.length) bs[bs.length - 1].click();
  return true;
})()"#;

const COPIED: &str = r#"(window.__copied || []).slice(-1)[0] || """#;

/// The pages the last answer cites, as `{url, title}` for a source-list link and `{title, meta}` for a citation chip:
/// the sources list, the answer's own links, and the chips (whose URL is in the chip button's `jslog`, see
/// `chip_url`). Chips are read from the whole response, since they sit in the answer and, consolidated, in it too.
const SOURCES: &str = r#"(() => {
  const els = document.querySelectorAll("message-content, .model-response-text");
  const last = els[els.length - 1];
  if (!last) return [];
  const row = last.closest("model-response") || last.parentElement;
  if (!row) return [];
  const out = [];
  const clean = (t) => (t || "").replace(/\s+/g, " ").trim();
  row.querySelectorAll("a[href]").forEach(a => {
    const url = a.href || "";
    if (!/^https?:/.test(url) || url.includes("gemini.google.com")) return;
    out.push({ url, title: clean(a.getAttribute("aria-label") || a.title || a.textContent), meta: "" });
  });
  row.querySelectorAll("source-inline-chip button, .source-inline-chip-container button").forEach(b => {
    const label = b.querySelector(".source-title");
    const aria = (b.getAttribute("aria-label") || "")
      .replace(/^View source details for citation from /, "")
      .replace(/\. Press Enter.*$/, "");
    out.push({ url: "", title: clean(label ? label.textContent : aria), meta: b.getAttribute("jslog") || "" });
  });
  return out;
})()"#;

#[cfg(test)]
mod tests {
    #[test]
    fn a_limit_message_is_known_with_a_curly_apostrophe_and_an_apology() {
        assert!(is_limit("You\u{2019}ve reached your limit. Come back later."));
        assert!(is_limit("Sorry, something went wrong."));
        assert!(!is_limit("HTTP 503 means the server is overloaded; try again later."));
    }

    use super::*;

    #[test]
    fn limit_phrases_are_found_case_blind() {
        assert!(is_limit("You've reached your LIMIT for now."));
        assert!(is_limit("Our systems have detected unusual traffic"));
        assert!(!is_limit("ripgrep: https://github.com/BurntSushi/ripgrep"));
    }

    #[test]
    fn questions_become_safe_js_literals() {
        assert_eq!(js_string("a \"b\"\n</script>"), r#""a \"b\"\n</script>""#);
        assert!(POLL.contains("QUESTION") && INSERT.contains("QUESTION"));
    }

    /// The `jslog` of the fixture's first citation chip: a live chip's metadata with an invented URL.
    const CHIP_JSLOG: &str = "262206;track:generic_click,impression,attention;BardVeMetadataKey:W1sicl9maXh0dXJlMSIsImNfZml4dHVyZTEiLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLDEsbnVsbCxudWxsLG51bGwsMF0sbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxbImh0dHBzOi8vZXhhbXBsZS50ZXN0L3J1c3QvcmVsZWFzZXMjOn46dGV4dD1WZXJzaW9uJTIwMS4xMDAuMSUyMHdhcyUyMHJlbGVhc2VkJTIwb24lMjBOb3ZlbWJlciUyMDI3LiJdXQ==;mutable:true"; // gitleaks:allow: a recorded jslog attribute, not a credential

    #[test]
    fn a_citation_chip_s_url_is_in_its_metadata() {
        assert_eq!(
            chip_url(CHIP_JSLOG).as_deref(),
            Some("https://example.test/rust/releases"),
            "the #:~:text= fragment points at the cited words, not at another page"
        );
    }

    #[test]
    fn metadata_without_a_page_is_no_page() {
        // The response container's own jslog: ids only, no URL.
        assert_eq!(
            chip_url(
                "188576;track:impression,attention;BardVeMetadataKey:W1sicl9maXh0dXJlMSIsImNfZml4dHVyZTEiLG51bGwsbnVsbCxudWxsLG51bGwsbnVsbCxudWxsLDEsbnVsbCxudWxsLG51bGwsMF0=;mutable:true" // gitleaks:allow: a recorded jslog attribute, not a credential
            ),
            None
        );
        assert_eq!(chip_url(""), None);
        assert_eq!(chip_url("262206;track:generic_click"), None, "no metadata key");
        assert_eq!(chip_url("x;BardVeMetadataKey:not-base64!;"), None);
        assert_eq!(
            chip_url("x;BardVeMetadataKey:bm90IGpzb24=;"),
            None,
            "base64 of non-JSON"
        );
    }

    #[test]
    fn the_first_page_in_nested_metadata_wins() {
        let nested = serde_json::json!([[1, ["https://example.test/b"]], {"urls": ["https://example.test/a"]}]);
        let encoded = BASE64.encode(nested.to_string());
        assert_eq!(
            chip_url(&format!("x;BardVeMetadataKey:{encoded};")),
            Some("https://example.test/b".to_owned())
        );
        let mut found = String::new();
        collect_urls(&serde_json::json!({"a": ["ftp://x", "not a url"]}), &mut found);
        assert_eq!(found, "", "only http(s) strings are pages");
    }

    #[test]
    fn connection_errors_mean_dead() {
        assert!(is_dead(&CdpError::NoResponse));
        assert!(is_dead(&CdpError::Timeout));
        assert!(!is_dead(&CdpError::NotFound));
        assert_eq!(
            dead(CdpError::NoResponse),
            TabError::Dead(CdpError::NoResponse.to_string())
        );
    }
}
