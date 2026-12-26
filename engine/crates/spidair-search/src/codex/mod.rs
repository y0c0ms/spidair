//! `codex_answer`'s wire: `OpenAI`'s `Responses` endpoint on the `ChatGPT` backend, asked with the `openai-codex`
//! login and `OpenAI`'s server-side web search (the request and the event shapes of omp's codex provider,
//! `packages/coding-agent/src/web/search/providers/codex.ts`).
//!
//! The answer streams back as server-sent events: message items carry the answer text and its `url_citation`
//! annotations, `web_search_call` items and events carry the pages the search read. An answer with no
//! `web_search_call` is refused: a model that did not search answered from memory, which is not a search result.

pub(crate) mod auth;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{Value, json};
use spidair_provider::sse::SseDecoder;
use spidair_types::CancelToken;

use crate::SearchError;
use crate::searxng::http_error;

/// The Codex `Responses` endpoint of the `ChatGPT` backend.
const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
/// The Codex app's OAuth token endpoint (the refresh).
const AUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// The model asked. The backend answers a web search with a codex model; omp sends the session's, the engine has no
/// Codex model of its own, so the tool names one.
const MODEL: &str = "gpt-5.2-codex";
/// What the Codex client calls itself in the `originator` header (Pi sends `pi`, omp `omp`).
const ORIGINATOR: &str = "spidair";
/// The User-Agent of the request.
const USER_AGENT: &str = "spidair-codex-answer";
/// The request's instructions, omp's verbatim.
const INSTRUCTIONS: &str = "You are a helpful assistant with web search capabilities. Search the web to answer the \
user's question accurately and cite your sources.";
/// How long one answer may take (a search plus the writing of the answer).
pub(crate) const TIMEOUT: Duration = Duration::from_mins(2);
/// The refusal of an answer that ran no web search, in omp's wording.
const NO_SEARCH: &str = "Codex returned a completion without running web search (no web_search_call event); \
refusing to treat a non-search answer as a search result";

/// Where a Codex answer is asked for; production by default, tests point it at a fixture.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub(crate) responses: String,
    pub(crate) token: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            responses: RESPONSES_URL.to_owned(),
            token: AUTH_TOKEN_URL.to_owned(),
        }
    }
}

/// The settings of one answer.
#[derive(Debug, Clone)]
pub(crate) struct Opts {
    pub(crate) endpoints: Endpoints,
    /// The agent `auth.json` the `openai-codex` login is read from and refreshed into.
    pub(crate) auth_file: PathBuf,
    pub(crate) timeout: Duration,
}

/// A grounded answer and the pages it came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// The answer text (markdown, with the model's citations inline).
    pub(crate) text: String,
    /// The pages the search read and the answer cited, in the order they arrived.
    pub(crate) sources: Vec<Source>,
    /// The model that answered (from the response, which may differ from the one asked).
    pub(crate) model: String,
    /// Seconds the answer took, to a tenth.
    pub(crate) secs: f64,
}

/// One page an answer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) title: String,
    pub(crate) url: String,
}

/// Asks `query` and waits for the grounded answer.
pub(crate) async fn ask(
    client: &reqwest::Client,
    opts: &Opts,
    query: &str,
    cancel: &CancelToken,
) -> Result<Answer, SearchError> {
    let started = Instant::now();
    let token = auth::token(client, &opts.endpoints.token, &opts.auth_file, cancel).await?;
    let request = client
        .post(&opts.endpoints.responses)
        .bearer_auth(&token.access.0)
        .header("chatgpt-account-id", &token.account_id)
        .header("originator", ORIGINATOR)
        .header("User-Agent", USER_AGENT)
        .header("OpenAI-Beta", "responses=experimental")
        .header("Accept", "text/event-stream")
        .timeout(opts.timeout)
        .json(&body(query));
    let sent = tokio::select! {
        () = cancel.cancelled() => return Err(SearchError::Cancelled),
        sent = request.send() => sent,
    };
    let mut response = sent.map_err(|e| http_error(&e))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        return Err(status_error(status, &text));
    }
    let mut collected = Collected::default();
    let mut events = SseDecoder::default();
    loop {
        let chunk = tokio::select! {
            () = cancel.cancelled() => return Err(SearchError::Cancelled),
            chunk = response.chunk() => chunk,
        };
        let Some(chunk) = chunk.map_err(|e| http_error(&e))? else {
            break;
        };
        'chunk: for event in events.push(&chunk) {
            collected.event(&event.data)?;
            if collected.finished() {
                break 'chunk;
            }
        }
        if collected.finished() {
            break;
        }
    }
    if !collected.finished()
        && let Some(event) = events.finish()
    {
        collected.event(&event.data)?;
    }
    collected.finish(started)
}

/// The body of the request: omp's, apart from the model.
fn body(query: &str) -> Value {
    json!({
        "model": MODEL,
        "stream": true,
        "store": false,
        "include": ["web_search_call.action.sources"],
        "parallel_tool_calls": true,
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": query}]}],
        "tools": [{"type": "web_search", "search_context_size": "high"}],
        "tool_choice": {"type": "web_search"},
        "instructions": INSTRUCTIONS,
    })
}

/// A refused request, as the Codex backend reports it: a rejected login and a spent rate limit get their own
/// sentence (the ones a user can act on), any other status its code and an excerpt of the body.
fn status_error(status: StatusCode, body: &str) -> SearchError {
    match status.as_u16() {
        401 | 403 => SearchError::Unavailable(format!(
            "Codex rejected the openai-codex login (HTTP {}); {}",
            status.as_u16(),
            auth::LOGIN_HINT
        )),
        429 => SearchError::Blocked(format!("Codex rate limit (HTTP 429): {}", excerpt(body))),
        code => SearchError::Http(format!("Codex answered HTTP {code}: {}", excerpt(body))),
    }
}

/// What the event stream has said so far.
#[derive(Debug, Default)]
struct Collected {
    /// The text of the finished message items (`response.output_item.done`).
    text: Vec<String>,
    /// The `response.output_text.delta` pieces, joined when no finished item arrived.
    deltas: String,
    /// True once the model ran a web search.
    searched: bool,
    sources: Vec<Source>,
    model: Option<String>,
    /// A final event (`response.completed`, `response.done` or `response.incomplete`) arrived.
    terminal: bool,
    /// Why the response was incomplete, when `response.incomplete` said so.
    incomplete: Option<String>,
}

impl Collected {
    /// One event's `data` payload: a JSON object whose `type` says what it is. A payload that is not one is ignored
    /// (the stream may carry keep-alives); an `error` event and a failed response are errors.
    fn event(&mut self, data: &str) -> Result<(), SearchError> {
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            return Ok(());
        };
        let Some(kind) = event.get("type").and_then(Value::as_str) else {
            return Ok(());
        };
        if kind.starts_with("response.web_search_call") {
            self.searched = true;
        }
        match kind {
            "response.created" => self.answered(event.get("response")),
            "response.completed" | "response.done" => {
                self.answered(event.get("response"));
                self.terminal = true;
            }
            "response.incomplete" => {
                self.answered(event.get("response"));
                self.terminal = true;
                let reason = event
                    .pointer("/response/incomplete_details/reason")
                    .or_else(|| event.pointer("/response/incomplete_details"))
                    .and_then(Value::as_str)
                    .unwrap_or("no reason given");
                self.incomplete = Some(reason.to_owned());
            }
            "response.output_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    self.deltas.push_str(delta);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = event.get("item") {
                    self.item(item);
                }
            }
            "error" => return Err(SearchError::Unavailable(format!("Codex error: {}", failure(&event)))),
            "response.failed" => {
                let response = event.get("response").unwrap_or(&event);
                return Err(SearchError::Unavailable(format!(
                    "Codex request failed: {}",
                    failure(response)
                )));
            }
            _ => {}
        }
        Ok(())
    }

    fn finished(&self) -> bool {
        self.terminal
    }

    /// The model of a response object (`response.created`, `response.completed`).
    fn answered(&mut self, response: Option<&Value>) {
        if let Some(model) = response.and_then(|r| r.get("model")).and_then(Value::as_str) {
            self.model = Some(model.to_owned());
        }
    }

    /// One finished item: a web search's pages, or a message's text and citations.
    fn item(&mut self, item: &Value) {
        match item.get("type").and_then(Value::as_str) {
            Some("web_search_call") => {
                self.searched = true;
                self.search_pages(item);
            }
            Some("message") => self.message(item),
            _ => {}
        }
    }

    /// The pages a search read: `action.sources`, then the item's own `sources` and `results` (omp reads all three).
    fn search_pages(&mut self, item: &Value) {
        let lists = [
            item.pointer("/action/sources"),
            item.get("sources"),
            item.get("results"),
        ];
        for page in lists.iter().filter_map(|list| list.and_then(Value::as_array)).flatten() {
            let Some(url) = page
                .get("url")
                .or_else(|| page.get("source_website_url"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let title = page
                .get("title")
                .or_else(|| page.get("caption"))
                .and_then(Value::as_str)
                .unwrap_or(url);
            add_source(&mut self.sources, title, url);
        }
    }

    /// A message: its `output_text` pieces are the answer, their citations the pages behind it.
    fn message(&mut self, item: &Value) {
        let content = item.get("content").and_then(Value::as_array);
        for block in content.into_iter().flatten() {
            let Some(text) = output_text(block) else {
                continue;
            };
            self.text.push(text.to_owned());
            self.cited_pages(block);
        }
    }

    /// The pages a message block cites.
    fn cited_pages(&mut self, block: &Value) {
        let annotations = block.get("annotations").and_then(Value::as_array);
        for (url, title) in annotations.into_iter().flatten().filter_map(citation_of) {
            add_source(&mut self.sources, title, url);
        }
    }

    /// The answer: the finished items' text (else the deltas), the sources the stream carried (else the links the
    /// answer itself makes). No web search, or nothing at all, is an error.
    fn finish(self, started: Instant) -> Result<Answer, SearchError> {
        if let Some(reason) = self.incomplete {
            return Err(SearchError::Parse(format!(
                "Codex answer is incomplete ({reason}); no complete answer was returned"
            )));
        }
        if !self.terminal {
            return Err(SearchError::Parse(
                "Codex stream ended before response.completed; the answer is incomplete".into(),
            ));
        }
        if !self.searched {
            return Err(SearchError::Unavailable(NO_SEARCH.to_owned()));
        }
        let text = if self.text.is_empty() {
            self.deltas.trim().to_owned()
        } else {
            self.text.join("\n").trim().to_owned()
        };
        let sources = if self.sources.is_empty() {
            links_in(&text)
        } else {
            self.sources
        };
        if text.is_empty() && sources.is_empty() {
            return Err(SearchError::Parse("Codex returned no answer and no sources".to_owned()));
        }
        Ok(Answer {
            text,
            sources,
            model: self.model.unwrap_or_else(|| MODEL.to_owned()),
            secs: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        })
    }
}

/// The text of an `output_text` content block.
fn output_text(block: &Value) -> Option<&str> {
    if block.get("type").and_then(Value::as_str) != Some("output_text") {
        return None;
    }
    block.get("text").and_then(Value::as_str)
}

/// The page of a `url_citation` annotation: its URL and the title it shows (the URL itself when it names none).
fn citation_of(annotation: &Value) -> Option<(&str, &str)> {
    if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
        return None;
    }
    let url = annotation.get("url").and_then(Value::as_str)?;
    let title = annotation.get("title").and_then(Value::as_str).unwrap_or(url);
    Some((url, title))
}

/// The error text of an `error` event or a failed response: its code and its message.
fn failure(value: &Value) -> String {
    let error = value.get("error").unwrap_or(value);
    let code = error.get("code").and_then(Value::as_str).unwrap_or_default();
    let message = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
    if code.is_empty() {
        message.to_owned()
    } else {
        format!("{code}: {message}")
    }
}

/// Adds `url` once: `OpenAI`'s `utm_source=openai` marker is stripped first, and a real title replaces the URL a bare
/// entry showed (omp's rule).
fn add_source(sources: &mut Vec<Source>, title: &str, url: &str) {
    let url = strip_utm(url);
    match sources.iter_mut().find(|source| source.url == url) {
        Some(found) => {
            if found.title == found.url && title != url {
                title.clone_into(&mut found.title);
            }
        }
        None => sources.push(Source {
            title: title.to_owned(),
            url,
        }),
    }
}

/// `url` without its `utm_source=openai` parameter; any other URL is returned as it came.
fn strip_utm(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.to_owned();
    };
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let kept: Vec<(String, String)> = pairs
        .iter()
        .filter(|(name, value)| !(name == "utm_source" && value == "openai"))
        .cloned()
        .collect();
    if kept.len() == pairs.len() {
        return url.to_owned();
    }
    parsed.set_query(None);
    if !kept.is_empty() {
        parsed.query_pairs_mut().extend_pairs(kept);
    }
    parsed.to_string()
}

/// The pages an answer links to: its markdown links (`[title](url)`), then any bare URL, each page once.
fn links_in(text: &str) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("http") {
        let after = &rest[at..];
        if !after.starts_with("http://") && !after.starts_with("https://") {
            rest = &after["http".len()..];
            continue;
        }
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .unwrap_or(after.len());
        let url = after[..end].trim_end_matches(['.', ',', ';', ':']);
        add_source(&mut sources, link_title(&rest[..at]).unwrap_or(url), url);
        rest = &after[end..];
    }
    sources
}

/// The `title` of a markdown link whose `http` starts right after the text before it: ``[title](``.
fn link_title(before: &str) -> Option<&str> {
    let before = before.strip_suffix("](")?;
    let title = before[before.rfind('[')? + 1..].trim();
    (!title.is_empty()).then_some(title)
}

/// `text` shortened for an error message: its first line, at most 200 characters.
pub(super) fn excerpt(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(200) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line.to_owned(),
    }
}
