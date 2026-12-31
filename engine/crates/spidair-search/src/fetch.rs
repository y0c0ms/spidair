//! Page fetch: the HTTP GET behind the SSRF guard, then either the main content as markdown (`readable`) or the body
//! as it came (`raw`). PDFs are read by [`crate::pdf`].

use std::time::Duration;

use dom_query::{Document, Selection};
use dom_smoothie::Readability;
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;

use crate::searxng::http_error;
use crate::{Cidr, SearchError, pdf, ssrf};

const TIMEOUT: Duration = Duration::from_secs(20);
/// Bytes read at most from a body that is not a PDF; the rest of a larger body is dropped.
pub(crate) const MAX_BODY: usize = 5 * 1024 * 1024;
/// Bytes read at most from a body that may be a PDF (by its type or its magic). A larger PDF is refused, not cut.
pub(crate) const MAX_PDF_BODY: usize = 20 * 1024 * 1024;

/// What `fetch_content` returns for a page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    /// The main content as markdown; PDFs as extracted text.
    #[default]
    Readable,
    /// The body exactly as received, as text. Binary bodies are refused.
    Raw,
}

/// A fetched page: `text` is markdown in readable mode, the body in raw mode.
#[derive(Debug)]
pub(crate) struct Page {
    pub title: String,
    pub url: String,
    pub text: String,
    /// Chars shown inline at most, when the source has a size limit of its own (GitHub files). The store keeps all
    /// of `text`.
    pub inline_limit: Option<usize>,
    /// The response's media type without parameters (`text/html`); empty when the page is not one HTTP body.
    pub mime: String,
    /// Bytes read from the response body; for a GitHub API page, the length of the rendered text instead.
    pub bytes: usize,
    /// The body was larger than the read limit and was cut.
    pub cut: bool,
}

/// Fetches `url` (http or https only, redirects followed) and returns it in `mode`. `client` must be built by
/// [`ssrf::guarded_client`] with the same `allow` ranges: they guard the first URL here, the resolver and every
/// redirect inside the client.
pub(crate) async fn fetch_page(
    client: &reqwest::Client,
    allow: &[Cidr],
    url: &str,
    mode: Mode,
) -> Result<Page, SearchError> {
    let parsed = Url::parse(url).map_err(|e| SearchError::Parse(format!("bad URL {url}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(SearchError::Parse(format!(
            "only http and https URLs can be fetched, not {}:",
            parsed.scheme()
        )));
    }
    ssrf::check_literal(&parsed, allow).map_err(SearchError::Blocked)?;
    let resp = client
        .get(parsed)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| http_error(&e))?;
    if resp.status().is_redirection() && resp.headers().contains_key(reqwest::header::LOCATION) {
        // reqwest hands back a redirect it will not follow (a Location that is not an absolute http or https URL)
        // as the response. That is a refusal, not an empty page.
        return Err(SearchError::Blocked(
            "redirect not followed: the target is not an absolute http or https URL".to_owned(),
        ));
    }
    let mut resp = resp.error_for_status().map_err(|e| http_error(&e))?;
    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let charset = header_charset(&content_type);
    let limit = if pdf::may_be_pdf(&mime) { MAX_PDF_BODY } else { MAX_BODY };
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| http_error(&e))? {
        body.extend_from_slice(&chunk);
        if body.len() >= limit {
            break;
        }
    }
    // Stopped at the limit: the body was cut (a PDF over the limit is then refused by `page_of_body`).
    let mut capped = body.len() >= limit;
    body.truncate(limit);
    let bytes = body.len();
    if !pdf::is_pdf(&mime, &body) {
        capped |= bytes > MAX_BODY;
    }
    let mut page = page_of_body(&mime, charset.as_deref(), body, capped, mode, final_url).await?;
    page.mime = mime;
    page.bytes = bytes;
    page.cut = capped;
    Ok(page)
}

/// The `charset` parameter of a Content-Type header, when one is given.
fn header_charset(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim().eq_ignore_ascii_case("charset").then(|| {
            value
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase()
        })
    })
}

/// A charset named in a `<meta>` tag of the first 1024 bytes of an HTML document.
fn meta_charset(bytes: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
    let mut rest = head.as_str();
    while let Some(at) = rest.find("charset") {
        rest = &rest[at + "charset".len()..];
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start().trim_start_matches(['"', '\'']);
        let label: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        if !label.is_empty() {
            return Some(label);
        }
    }
    None
}

/// Decodes a body: a byte order mark first, then the header charset, then a `<meta>` charset of HTML, then UTF-8.
fn decode_body(bytes: &[u8], charset: Option<&str>, mime: &str) -> String {
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(&bytes[bom_len..]);
        return text.into_owned();
    }
    let of = |label: String| encoding_rs::Encoding::for_label(label.as_bytes());
    let encoding = match charset {
        Some(label) => of(label.to_owned()),
        None => (mime == "text/html" || mime == "application/xhtml+xml" || mime.is_empty())
            .then(|| meta_charset(bytes))
            .flatten()
            .and_then(of)
            // A `<meta>` that could be read as ASCII is not in a UTF-16 document (the HTML standard reads it as UTF-8).
            .map(encoding_rs::Encoding::output_encoding),
    }
    .unwrap_or(encoding_rs::UTF_8);
    let (text, _) = encoding.decode_without_bom_handling(bytes);
    text.into_owned()
}

/// The page for a body of type `mime`: a PDF as its text, a body in raw mode as it is, anything else converted.
async fn page_of_body(
    mime: &str,
    charset: Option<&str>,
    mut body: Vec<u8>,
    capped: bool,
    mode: Mode,
    final_url: String,
) -> Result<Page, SearchError> {
    if pdf::is_pdf(mime, &body) {
        if capped {
            return Err(SearchError::Parse(format!(
                "PDF is larger than {} MiB; not read",
                MAX_PDF_BODY >> 20
            )));
        }
        if mode == Mode::Raw {
            return Err(binary(mime, body.len()));
        }
        let text = pdf::extract_text(body).await?;
        return Ok(plain_page(final_url, text));
    }
    body.truncate(MAX_BODY);
    if capped
        && charset.is_none()
        && let Err(e) = std::str::from_utf8(&body)
        && e.error_len().is_none()
    {
        body.truncate(e.valid_up_to());
    }
    if capped && (mime == "application/json" || mime.ends_with("+json")) && mode == Mode::Readable {
        return Err(SearchError::Parse(format!(
            "JSON body is larger than {} MiB; not read",
            MAX_BODY >> 20
        )));
    }
    match mode {
        Mode::Readable => converted(mime, charset, body, final_url).await,
        Mode::Raw => Ok(plain_page(final_url, raw_text(mime, charset, &body)?)),
    }
}

/// [`convert`] of the decoded body, off the async thread: an HTML page of some megabytes takes seconds, in which no other
/// page of the call would be read and Esc could not stop it.
async fn converted(mime: &str, charset: Option<&str>, body: Vec<u8>, final_url: String) -> Result<Page, SearchError> {
    let (mime, charset) = (mime.to_owned(), charset.map(str::to_owned));
    tokio::task::spawn_blocking(move || convert(&mime, decode_body(&body, charset.as_deref(), &mime), final_url))
        .await
        .map_err(|e| SearchError::Parse(format!("page conversion failed: {e}")))?
}

/// The error for a body that cannot be shown as text.
fn binary(mime: &str, len: usize) -> SearchError {
    let mime = if mime.is_empty() { "unknown type" } else { mime };
    SearchError::Parse(format!(
        "binary body ({mime}, {len} bytes) cannot be returned as text in raw mode; use mode readable for HTML, text, \
         JSON and PDF"
    ))
}

/// The body as text, unchanged. Binary bodies (NUL bytes, or invalid UTF-8 outside text types) are refused.
fn raw_text(mime: &str, charset: Option<&str>, body: &[u8]) -> Result<String, SearchError> {
    let texty = mime.starts_with("text/") || mime.ends_with("json") || mime.ends_with("xml");
    if body.contains(&0) || (!texty && std::str::from_utf8(body).is_err()) {
        return Err(binary(mime, body.len()));
    }
    Ok(decode_body(body, charset, mime))
}

/// A page with no media type of its own (converted or extracted text).
fn page(title: String, url: String, text: String) -> Page {
    Page {
        title,
        url,
        text,
        inline_limit: None,
        mime: String::new(),
        bytes: 0,
        cut: false,
    }
}

/// A page whose title is the last segment of its URL, as for plain text.
fn plain_page(url: String, text: String) -> Page {
    let title = url.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&url).to_owned();
    page(title, url, text)
}

/// Turns a readable body of type `mime` into a page.
fn convert(mime: &str, text: String, url: String) -> Result<Page, SearchError> {
    match mime {
        "text/html" | "application/xhtml+xml" => Ok(html_page(&text, url)),
        "" if text.trim_start().starts_with('<') => Ok(html_page(&text, url)),
        "" | "text/plain" | "text/markdown" | "text/x-markdown" => Ok(plain_page(url, text)),
        m if m == "application/json" || m.ends_with("+json") => {
            let pretty = serde_json::from_str::<Value>(&text)
                .and_then(|value| serde_json::to_string_pretty(&value))
                .map_err(|e| SearchError::Parse(e.to_string()))?;
            Ok(plain_page(url, format!("```json\n{pretty}\n```")))
        }
        other => Err(SearchError::Parse(format!(
            "unsupported content type {other}; fetch_content reads HTML, text, markdown, JSON and PDF (raw mode: \
             text-like bodies)"
        ))),
    }
}

/// The article of an HTML page (the whole body when readability finds none) as markdown.
///
/// Two losses of readability on real pages are undone. The page's no-JavaScript notice (`#nojs`, shown when the scripts
/// did not run) is removed before the article is chosen, so the notice cannot be the article. The tables and lists of
/// three items or more in the page's main element that the article text lacks are kept after the article: python.org's
/// release list and the ECB's rate table are plain HTML, and readability left both out.
fn html_page(html: &str, url: String) -> Page {
    let doc = Document::from(html);
    doc.select("#nojs").remove();
    let source = doc.html().to_string();
    let article = Readability::new(source.as_str(), Some(&url), None)
        .and_then(|mut r| r.parse())
        .ok()
        .filter(|a| !a.text_content.trim().is_empty());
    let (title, content) = article.map_or((String::new(), source), |a| {
        let mut content = a.content.to_string();
        content.push_str(&main_blocks_missing_from(&doc, &a.text_content));
        (a.title.trim().to_owned(), content)
    });
    let title = if title.is_empty() {
        Document::from(html).select("title").first().text().trim().to_owned()
    } else {
        title
    };
    let markdown = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "head", "script", "style", "noscript", "svg", "iframe", "template", "form",
        ])
        .build()
        .convert(&content)
        .unwrap_or_else(|_| Document::from(content.as_str()).text().to_string());
    page(
        if title.is_empty() { url.clone() } else { title },
        url,
        markdown.trim().to_owned(),
    )
}

/// The tables, and the lists of three items or more, of the page's main element (`main`, `[role=main]` or `article`) whose
/// text the article lacks, as HTML in page order. Navigation, headers, footers, asides and forms are not content, and a
/// block inside another table or list is part of that block.
fn main_blocks_missing_from(doc: &Document, article_text: &str) -> String {
    let main = doc.select("main, [role=main], article").first();
    if main.length() == 0 {
        return String::new();
    }
    let article_words = normal_space(article_text);
    let mut kept = String::new();
    for node in main.select("table, ol, ul").nodes() {
        let block = Selection::from(*node);
        if block.is("nav *, header *, footer *, aside *, form *, table *, ol *, ul *") {
            continue;
        }
        if block.is("ol, ul") && block.select("li").length() < 3 {
            continue;
        }
        let words = normal_space(&block.text());
        if !words.is_empty() && !article_words.contains(&words) {
            kept.push_str(&block.html());
        }
    }
    kept
}

/// The text with its runs of white space made single spaces, to compare texts whatever their line breaks.
fn normal_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const LOOPBACK: &str = "127.0.0.1/32";

    /// The fetch client for `allow` ranges, as `Shared::new` builds it.
    fn client(allow: &[&str]) -> reqwest::Client {
        let allow: Vec<Cidr> = allow.iter().map(|s| Cidr::from_str(s).unwrap()).collect();
        ssrf::guarded_client(&allow, |builder| builder).unwrap()
    }

    /// Fetches `url` with the loopback range allowed (the mock servers listen on 127.0.0.1).
    async fn fetch_local(url: &str) -> Result<Page, SearchError> {
        fetch_page(
            &client(&[LOOPBACK]),
            &[Cidr::from_str(LOOPBACK).unwrap()],
            url,
            Mode::Readable,
        )
        .await
    }

    const ARTICLE: &str = r#"<!DOCTYPE html><html><head><title>Fallback title</title></head><body>
        <nav><a href="/">Home</a> <a href="/blog">Blog</a></nav>
        <article><h1>Parsing ANSI escapes</h1>
        <p>Terminals colour text with escape sequences. This article shows how to parse them in Rust with a small
        state machine, which handles CSI, OSC and plain text runs without allocating for every byte.</p>
        <p>The <code>vte</code> crate implements the parser from Paul Williams' state diagram, and it is the parser
        that Alacritty uses. You feed it bytes and it calls your <strong>Perform</strong> implementation.</p>
        <ul><li>CSI sequences</li><li>OSC sequences</li></ul>
        <p>Read <a href="https://docs.rs/vte">the vte docs</a> for more on how the callbacks are named and used.</p>
        </article><footer>Copyright</footer><script>var tracking = 1;</script></body></html>"#;

    async fn serve(server: &MockServer, route: &str, mime: &str, body: impl Into<Vec<u8>>) -> String {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.into(), mime))
            .mount(server)
            .await;
        format!("{}{route}", server.uri())
    }

    #[test]
    fn a_page_is_not_converted_on_the_async_thread() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            // The only blocking thread is held: work handed to it cannot be done at the first poll.
            let (release, held) = std::sync::mpsc::channel::<()>();
            let holder = tokio::task::spawn_blocking(move || held.recv());
            let body = ARTICLE.as_bytes().to_vec();
            let url = "http://example.test/a".to_owned();
            let mut page = Box::pin(page_of_body("text/html", None, body, false, Mode::Readable, url));
            assert!(futures::poll!(&mut page).is_pending());
            release.send(()).unwrap();
            holder.await.unwrap().unwrap();
            assert!(page.await.unwrap().text.contains("escape sequences"));
        });
    }

    #[tokio::test]
    async fn html_article_becomes_markdown() {
        let server = MockServer::start().await;
        let url = serve(&server, "/post", "text/html; charset=utf-8", ARTICLE).await;
        let page = fetch_local(&url).await.unwrap();
        assert_eq!(page.url, url);
        assert!(
            page.title.contains("Parsing ANSI escapes") || page.title == "Fallback title",
            "{}",
            page.title
        );
        assert!(page.text.contains("**Perform**"), "{}", page.text);
        assert!(
            page.text.contains("[the vte docs](https://docs.rs/vte)"),
            "{}",
            page.text
        );
        assert!(page.text.contains("`vte`"), "{}", page.text);
        assert!(!page.text.contains("tracking"), "{}", page.text);
    }

    #[tokio::test]
    async fn redirects_are_followed() {
        let server = MockServer::start().await;
        let target = serve(&server, "/new", "text/plain", "moved here").await;
        Mock::given(method("GET"))
            .and(path("/old"))
            .respond_with(ResponseTemplate::new(301).insert_header("location", target.as_str()))
            .mount(&server)
            .await;
        let page = fetch_local(&format!("{}/old", server.uri())).await.unwrap();
        assert_eq!(
            (page.url.as_str(), page.text.as_str(), page.title.as_str()),
            (target.as_str(), "moved here", "new")
        );
    }

    #[test]
    fn content_types() {
        let url = || "https://x.test/a/readme.md".to_owned();
        let page = convert("text/markdown", "# Hi".into(), url()).unwrap();
        assert_eq!((page.title.as_str(), page.text.as_str()), ("readme.md", "# Hi"));
        let page = convert("application/vnd.api+json", r#"{"a":[1]}"#.into(), url()).unwrap();
        assert_eq!(page.text, "```json\n{\n  \"a\": [\n    1\n  ]\n}\n```");
        assert!(matches!(
            convert("application/json", "{".into(), url()),
            Err(SearchError::Parse(_))
        ));
        let err = convert("image/png", String::new(), url()).unwrap_err();
        assert!(err.to_string().contains("unsupported content type image/png"), "{err}");
        assert_eq!(convert("", "plain".into(), url()).unwrap().text, "plain");
        let page = convert("", "<html><body><p>Hi <b>there</b></p></body></html>".into(), url()).unwrap();
        assert_eq!(page.text, "Hi **there**");
        assert_eq!(page.title, "https://x.test/a/readme.md");
    }

    #[tokio::test]
    async fn bad_urls_and_statuses() {
        let err = fetch_local("file:///etc/passwd").await.unwrap_err();
        assert!(err.to_string().contains("not file:"), "{err}");
        assert!(matches!(fetch_local("not a url").await, Err(SearchError::Parse(_))));
        let server = MockServer::start().await;
        let err = fetch_local(&format!("{}/missing", server.uri())).await.unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
    }

    #[tokio::test]
    async fn loopback_is_blocked_by_default() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("secret"))
            .expect(0)
            .mount(&server)
            .await;
        let url = format!("{}/private", server.uri());
        let err = fetch_page(&client(&[]), &[], &url, Mode::Readable).await.unwrap_err();
        assert!(matches!(err, SearchError::Blocked(_)), "{err}");
        assert_eq!(err.to_string(), "blocked: address blocked: 127.0.0.1 is loopback");
    }

    #[tokio::test]
    async fn loopback_is_allowed_by_its_range() {
        let server = MockServer::start().await;
        let url = serve(&server, "/ok", "text/plain", "reachable").await;
        let page = fetch_local(&url).await.unwrap();
        assert_eq!(page.text, "reachable");
    }

    #[tokio::test]
    async fn redirect_to_a_private_address_is_refused_at_the_hop() {
        for (target, reason) in [
            ("http://10.0.0.1/", "address blocked: 10.0.0.1 is private"),
            (
                "http://169.254.169.254/latest/meta-data/",
                "address blocked: 169.254.169.254 is the cloud metadata address",
            ),
            ("file:///etc/passwd", "redirect not followed"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/old"))
                .respond_with(ResponseTemplate::new(302).insert_header("location", target))
                .expect(1)
                .mount(&server)
                .await;
            let err = fetch_local(&format!("{}/old", server.uri())).await.unwrap_err();
            let text = err.to_string();
            assert!(text.contains(reason), "{target}: {text}");
        }
    }

    #[tokio::test]
    async fn hostname_resolving_to_loopback_is_blocked_by_default() {
        let server = MockServer::start().await;
        serve(&server, "/x", "text/plain", "x").await;
        let url = format!("http://localhost:{}/x", server.address().port());
        let err = fetch_page(&client(&[]), &[], &url, Mode::Readable).await.unwrap_err();
        assert!(err.to_string().contains("address blocked"), "{err}");
        assert!(err.to_string().contains("loopback"), "{err}");
    }

    #[tokio::test]
    async fn hostname_resolving_to_loopback_is_allowed_only_for_the_allowed_address() {
        // `localhost` resolves to ::1 and 127.0.0.1 here. The guard drops ::1 (not covered by 127.0.0.1/32, so it is
        // blocked as loopback) and connects to 127.0.0.1, where the mock server listens.
        let server = MockServer::start().await;
        serve(&server, "/x", "text/plain", "via localhost").await;
        let url = format!("http://localhost:{}/x", server.address().port());
        let page = fetch_local(&url).await.unwrap();
        assert_eq!(page.text, "via localhost");

        // With another loopback address as the only allowed one, 127.0.0.1 is never reached.
        let other = "::1/128";
        let result = fetch_page(
            &client(&[other]),
            &[Cidr::from_str(other).unwrap()],
            &url,
            Mode::Readable,
        )
        .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn big_bodies_are_cut_and_say_so() {
        let server = MockServer::start().await;
        let url = serve(&server, "/big", "text/plain", vec![b'a'; MAX_BODY + 4096]).await;
        let page = fetch_local(&url).await.unwrap();
        assert!(page.cut);
        assert_eq!(page.text.len(), MAX_BODY);
        // A cut inside a multi-byte character keeps the valid text, not a replacement at the end.
        let mut body = vec![b'a'; MAX_BODY - 1];
        body.extend_from_slice("é".as_bytes());
        let url = serve(&server, "/big-utf8", "text/plain", body).await;
        let page = fetch_local(&url).await.unwrap();
        assert!(page.cut);
        assert!(page.text.ends_with('a'), "the incomplete character was dropped");
        // A JSON body that was cut is an error naming the limit, not a parser error about the site.
        let url = serve(&server, "/big.json", "application/json", vec![b' '; MAX_BODY + 1]).await;
        let err = fetch_local(&url).await.unwrap_err();
        assert!(err.to_string().contains("JSON body is larger than 5 MiB"), "{err}");
    }

    #[tokio::test]
    async fn an_untyped_body_over_the_limit_that_is_no_pdf_says_it_was_cut() {
        let server = MockServer::start().await;
        let url = serve(&server, "/blob", "application/octet-stream", vec![b'a'; MAX_BODY + 10]).await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let page = fetch_page(&client(&[LOOPBACK]), &guard, &url, Mode::Raw).await.unwrap();
        assert!(page.cut);
        assert_eq!(page.text.len(), MAX_BODY);
    }

    #[tokio::test]
    async fn an_untyped_body_of_exactly_the_limit_is_whole() {
        let server = MockServer::start().await;
        let url = serve(&server, "/blob", "application/octet-stream", vec![b'a'; MAX_BODY]).await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let page = fetch_page(&client(&[LOOPBACK]), &guard, &url, Mode::Raw).await.unwrap();
        assert!(!page.cut);
    }

    #[test]
    fn a_meta_charset_is_read_in_html_only() {
        let body = b"<meta charset=\"iso-8859-1\"><p>caf\xe9</p>";
        for (mime, read) in [
            ("text/html", true),
            ("application/xhtml+xml", true),
            ("", true),
            ("text/plain", false),
        ] {
            assert_eq!(decode_body(body, None, mime).contains("café"), read, "{mime:?}");
        }
    }

    #[test]
    fn a_meta_tag_naming_utf_16_is_read_as_utf_8() {
        let html = "<meta charset=\"utf-16\"><p>caf\u{e9}</p>";
        assert_eq!(decode_body(html.as_bytes(), None, "text/html"), html);
    }

    #[tokio::test]
    async fn a_non_utf8_page_is_decoded_by_its_header_charset() {
        let server = MockServer::start().await;
        let url = serve(
            &server,
            "/latin",
            "text/html; charset=iso-8859-1",
            b"<p>caf\xe9</p>".to_vec(),
        )
        .await;
        let page = fetch_local(&url).await.unwrap();
        assert!(page.text.contains("café"), "{}", page.text);
        let url = serve(
            &server,
            "/win",
            "text/html; charset=windows-1251",
            b"<p>\xcf\xf0\xe8\xe2\xe5\xf2</p>".to_vec(),
        )
        .await;
        let page = fetch_local(&url).await.unwrap();
        assert!(page.text.contains("Привет"), "{}", page.text);
    }

    #[test]
    fn a_meta_charset_and_a_byte_order_mark_are_read_in_order() {
        let html = b"<html><head><meta charset=\"iso-8859-1\"></head><body>caf\xe9</body></html>";
        assert!(decode_body(html, None, "text/html").contains("café"));
        let bom = b"\xEF\xBB\xBF<p>caf\xc3\xa9</p>";
        assert!(decode_body(bom, Some("iso-8859-1"), "text/html").contains("café"));
        assert_eq!(header_charset("text/html; Charset=\"UTF-8\""), Some("utf-8".to_owned()));
        assert_eq!(header_charset("text/html"), None);
    }

    const HELLO_PDF: &[u8] = include_bytes!("../tests/fixtures/hello.pdf");
    const HELLO: &str = "Hello from the spidair PDF fixture";

    #[tokio::test]
    async fn raw_mode_returns_the_body_exactly() {
        let server = MockServer::start().await;
        let url = serve(&server, "/src", "text/html; charset=utf-8", ARTICLE).await;
        let page = fetch_page(
            &client(&[LOOPBACK]),
            &[Cidr::from_str(LOOPBACK).unwrap()],
            &url,
            Mode::Raw,
        )
        .await
        .unwrap();
        assert_eq!(page.text, ARTICLE);
    }

    #[tokio::test]
    async fn raw_mode_refuses_binary_bodies() {
        let server = MockServer::start().await;
        let png = serve(&server, "/a.png", "image/png", vec![0x89, b'P', b'N', b'G', 0, 1, 2]).await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let err = fetch_page(&client(&[LOOPBACK]), &guard, &png, Mode::Raw)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("binary body (image/png, 7 bytes)"), "{err}");
        assert!(err.to_string().contains("mode readable"), "{err}");
        let pdf = serve(&server, "/a.pdf", "application/pdf", HELLO_PDF).await;
        let err = fetch_page(&client(&[LOOPBACK]), &guard, &pdf, Mode::Raw)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("binary body (application/pdf"), "{err}");
    }

    #[test]
    fn raw_text_accepts_text_types_and_refuses_the_rest() {
        assert_eq!(raw_text("text/plain", None, "héllo".as_bytes()).unwrap(), "héllo");
        assert_eq!(raw_text("text/plain", None, b"ok \xff").unwrap(), "ok \u{fffd}");
        assert_eq!(raw_text("", None, b"plain").unwrap(), "plain");
        assert!(raw_text("text/plain", None, b"nul\0byte").is_err());
        assert!(raw_text("application/octet-stream", None, b"\xff\xfe").is_err());
        assert!(raw_text("", None, b"").is_ok());
    }

    #[tokio::test]
    async fn readable_mode_extracts_pdf_text() {
        let server = MockServer::start().await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let pdf = serve(&server, "/doc", "application/pdf", HELLO_PDF).await;
        let page = fetch_page(&client(&[LOOPBACK]), &guard, &pdf, Mode::Readable)
            .await
            .unwrap();
        assert!(page.text.contains(HELLO), "{}", page.text);
        assert!(page.text.contains("--- page 1 ---"), "{}", page.text);
        assert_eq!(page.title, "doc");
        // A generic type with the PDF magic is sniffed.
        let sniffed = serve(&server, "/blob", "application/octet-stream", HELLO_PDF).await;
        let page = fetch_page(&client(&[LOOPBACK]), &guard, &sniffed, Mode::Readable)
            .await
            .unwrap();
        assert!(page.text.contains(HELLO), "{}", page.text);
    }

    #[tokio::test]
    async fn malformed_pdf_is_a_parse_error() {
        let server = MockServer::start().await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let broken = include_bytes!("../tests/fixtures/broken.pdf");
        let url = serve(&server, "/broken", "application/pdf", broken.as_slice()).await;
        let err = fetch_page(&client(&[LOOPBACK]), &guard, &url, Mode::Readable)
            .await
            .unwrap_err();
        assert!(matches!(err, SearchError::Parse(_)), "{err}");
    }

    #[tokio::test]
    async fn generic_binary_is_not_mistaken_for_pdf() {
        let server = MockServer::start().await;
        let guard = [Cidr::from_str(LOOPBACK).unwrap()];
        let url = serve(&server, "/bin", "application/octet-stream", vec![0, 1, 2, 3]).await;
        let err = fetch_page(&client(&[LOOPBACK]), &guard, &url, Mode::Readable)
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("unsupported content type application/octet-stream"),
            "{err}"
        );
    }

    #[test]
    fn the_body_caps_are_five_and_twenty_mebibytes() {
        assert_eq!(MAX_BODY, 5 * 1024 * 1024);
        assert_eq!(MAX_PDF_BODY, 20 * 1024 * 1024);
    }

    #[test]
    fn a_json_or_xml_body_with_bad_utf8_is_text_and_a_text_body_with_bad_utf8_is_not() {
        assert!(raw_text("application/json", None, b"{\"a\": \"\xff\"}").is_ok());
        assert!(raw_text("application/xml", None, b"<a>\xff</a>").is_ok());
        assert!(raw_text("application/octet-stream", None, b"\xff").is_err());
    }

    #[test]
    fn an_untyped_body_that_is_not_markup_is_a_plain_page_named_by_its_url() {
        let page = convert("", "plain words".to_owned(), "https://e.test/notes.txt".to_owned()).unwrap();
        assert_eq!(page.title, "notes.txt");
        assert_eq!(page.text, "plain words");
    }

    #[tokio::test]
    async fn a_redirect_status_without_a_location_is_a_page_not_a_refusal() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/choose"))
            .respond_with(ResponseTemplate::new(300).set_body_raw("pick one", "text/plain"))
            .mount(&server)
            .await;
        let page = fetch_local(&format!("{}/choose", server.uri())).await.unwrap();
        assert_eq!(page.text, "pick one");
    }

    #[tokio::test]
    async fn an_html_page_without_article_text_keeps_its_own_title() {
        let server = MockServer::start().await;
        let url = serve(
            &server,
            "/empty",
            "text/html",
            "<html><head><title>Only a title</title></head><body></body></html>",
        )
        .await;
        let page = fetch_local(&url).await.unwrap();
        assert_eq!(page.title, "Only a title", "{}", page.text);
    }

    #[test]
    fn the_no_javascript_notice_is_not_the_content() {
        let html = "<html><head><title>Downloads</title></head><body><div id=\"nojs\"><p>Notice: this page displays a \
            fallback because interactive scripts did not run.</p></div><main><p>The release list is here.</p></main></body></html>";
        let page = html_page(html, "https://example.org/downloads".to_owned());
        assert!(!page.text.contains("did not run"), "{}", page.text);
        assert!(page.text.contains("The release list is here."), "{}", page.text);
    }

    #[test]
    fn a_saved_python_downloads_page_keeps_its_release_list() {
        let html = include_str!("../tests/fixtures/web/python-downloads-2026-12-14.html");
        let page = html_page(html, "https://www.python.org/downloads/".to_owned());
        assert!(!page.text.contains("did not run"), "{}", page.text);
        // The 3.15 and 3.16 rows of the "Active Python releases" list (the article alone has neither).
        assert!(page.text.contains("2026-10-09"), "{}", page.text);
        assert!(page.text.contains("2027-10-06 (planned)"), "{}", page.text);
    }

    #[test]
    fn a_saved_ecb_rates_page_keeps_its_rate_table() {
        let html = include_str!("../tests/fixtures/web/ecb-key-rates-2026-12-14.html");
        let page = html_page(
            html,
            "https://www.ecb.europa.eu/stats/policy_and_exchange_rates/key_ecb_interest_rates/html/index.en.html"
                .to_owned(),
        );
        // The rate table's header and its newest row (16 Sep. 2026: deposit facility 2.50, main refinancing 2.65).
        assert!(page.text.contains("Marginal lending facility"), "{}", page.text);
        assert!(page.text.contains("16 Sep."), "{}", page.text);
    }
}
