//! Parallel's free, keyless search through its MCP server (`web_search` tool, `https://mcp.parallel.ai/mcp`).
//!
//! No API key is needed for `web_search`; calls without a key are free at lower rate limits (Parallel MCP quickstart,
//! <https://docs.parallel.ai/integrations/mcp/quickstart>). Under Parallel's standard Customer Terms it may use inputs
//! and outputs, not linked to a person, to train its models, so searches that route through it are not private: see
//! [`WARNING`]. The old `search.parallel.ai/mcp` endpoint still runs, but new integrations use `mcp.parallel.ai`.
//!
//! The call is one JSON-RPC `tools/call` over Streamable HTTP; the answer arrives as server-sent events
//! (`data: {...}`) or as plain JSON, and holds `results[]` with `url`, `title` and `excerpts[]` either in
//! `structuredContent` or as JSON text in `content[0].text`.

use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use serde_json::{Value, json};

use crate::searxng::http_error;
use crate::{Hit, Provider, SearchError};

/// The Parallel MCP server.
pub(crate) const BASE_URL: &str = "https://mcp.parallel.ai/mcp";
/// What the settings row and the first search that uses Parallel say. One spelling for both engines.
pub const WARNING: &str =
    "Parallel is not private: it may use queries and results to train its models, so do not search for sensitive data.";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Parallel's free tier rate-limits unnamed clients: it is told who is calling.
const AGENT: &str = concat!("spidair/", env!("CARGO_PKG_VERSION"));
/// Longest excerpt kept per hit; Parallel's excerpts run to whole pages.
const MAX_SNIPPET: usize = 300;
/// Words dropped from the front of a query: `search_queries` wants keywords, not a question.
const LEADING: [&str; 26] = [
    "how", "what", "why", "when", "where", "who", "which", "is", "are", "was", "were", "do", "does", "did", "can",
    "should", "could", "would", "please", "the", "a", "an", "i", "of", "for", "to",
];
/// The most words one `search_queries` entry may hold (the tool asks for 3 to 6).
const MAX_QUERY_WORDS: usize = 6;

/// Searches `query` at `base_url`, giving up after [`TIMEOUT`]. No results is `Ok(vec![])`.
pub(crate) async fn search(client: &reqwest::Client, base_url: &str, query: &str) -> Result<Vec<Hit>, SearchError> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": "web_search", "arguments": {"objective": query, "search_queries": [search_query(query)]}},
    });
    let resp = client
        .post(base_url)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .header(USER_AGENT, AGENT)
        .timeout(TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            if e.is_connect() {
                SearchError::Unreachable(crate::searxng::causes(&e))
            } else {
                http_error(&e)
            }
        })?;
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(SearchError::Blocked(format!("HTTP {status}")));
    }
    resp.error_for_status_ref().map_err(|e| http_error(&e))?;
    let text = resp.text().await.map_err(|e| http_error(&e))?;
    parse(&text)
}

/// The `search_queries` entry of `query`: its words, without the question words and punctuation, at most six. The
/// tool refuses quoted phrases and prefers keywords to a sentence. A query of question words only keeps them.
pub(crate) fn search_query(query: &str) -> String {
    let words: Vec<&str> = query
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| c.is_ascii_punctuation() || c == '\u{2019}' || c == '\u{2018}'))
        .filter(|word| !word.is_empty())
        .collect();
    if words.is_empty() {
        return String::new();
    }
    let keywords: Vec<&str> = words
        .iter()
        .copied()
        .filter(|word| !LEADING.contains(&word.to_ascii_lowercase().as_str()))
        .collect();
    let kept = if keywords.is_empty() { &words } else { &keywords };
    kept[..kept.len().min(MAX_QUERY_WORDS)].join(" ")
}

/// The hits of a JSON-RPC answer, as server-sent events or as plain JSON.
pub(crate) fn parse(body: &str) -> Result<Vec<Hit>, SearchError> {
    let mut candidates: Vec<&str> = body.lines().filter_map(|line| line.strip_prefix("data:")).collect();
    candidates.push(body);
    let message = candidates
        .iter()
        .filter_map(|text| serde_json::from_str::<Value>(text.trim()).ok())
        .find(|value| value.get("result").is_some() || value.get("error").is_some())
        .ok_or_else(|| SearchError::Parse("no JSON-RPC answer from Parallel".to_owned()))?;
    if let Some(error) = message.get("error") {
        let code = error.get("code").and_then(Value::as_i64);
        let text = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
        return Err(SearchError::Http(match code {
            Some(code) => format!("MCP error {code}: {}", cut(text)),
            None => format!("MCP error: {}", cut(text)),
        }));
    }
    let result = message.get("result").unwrap_or(&Value::Null);
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .map(str::trim)
            .find(|text| !text.is_empty())
            .unwrap_or("the search failed");
        return Err(SearchError::Http(cut(text)));
    }
    // The tool answers with the search payload as its structured content, and repeats it as JSON text.
    let payload: Value = match result.get("structuredContent").filter(|v| v.is_object()) {
        Some(structured) => structured.clone(),
        None => result
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .find_map(|text| serde_json::from_str::<Value>(text).ok())
            .ok_or_else(|| SearchError::Parse("no results in the Parallel answer".to_owned()))?,
    };
    let items = payload
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| SearchError::Parse("no results in the Parallel answer".to_owned()))?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let url = item.get("url").and_then(Value::as_str).filter(|url| !url.is_empty())?;
            let title = item.get("title").and_then(Value::as_str).unwrap_or_default();
            let snippet = item
                .get("excerpts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|excerpt| excerpt.split_whitespace().collect::<Vec<_>>().join(" "))
                .find(|excerpt| !excerpt.is_empty())
                .unwrap_or_default();
            Some(Hit {
                title: title.trim().to_owned(),
                url: url.to_owned(),
                snippet: cut(&snippet),
                engine: Provider::Parallel.id().to_owned(),
                published: None,
            })
        })
        .collect())
}

/// `text` cut to [`MAX_SNIPPET`] characters.
fn cut(text: &str) -> String {
    text.chars().take(MAX_SNIPPET).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A `web_search` answer as the server sends it: one SSE `data:` line, the payload as structured content.
    fn answer(results: &Value) -> String {
        let payload = json!({"search_id": "search_1", "results": results.clone()}).to_string();
        let message = json!({"jsonrpc": "2.0", "id": 1, "result": {
            "content": [{"type": "text", "text": payload}],
            "structuredContent": {"results": results},
            "isError": false,
        }});
        format!("event: message\ndata: {message}\n\n")
    }

    #[tokio::test]
    async fn maps_the_results_of_an_sse_answer() {
        let server = MockServer::start().await;
        let body = answer(&json!([
            {"url": "https://doc.rust-lang.org/std", "title": " std - Rust ", "excerpts": ["The Rust\n  Standard Library", "second"]},
            {"title": "no url"},
        ]));
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let hits = search(&reqwest::Client::new(), &server.uri(), "rust std")
            .await
            .unwrap();
        assert_eq!(
            hits,
            [Hit {
                title: "std - Rust".into(),
                url: "https://doc.rust-lang.org/std".into(),
                snippet: "The Rust Standard Library".into(),
                engine: "parallel-mcp".into(),
                published: None,
            }]
        );
    }

    #[tokio::test]
    async fn sends_the_objective_and_a_keyword_query() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(wiremock::matchers::body_partial_json(json!({
                "method": "tools/call",
                "params": {"name": "web_search", "arguments": {
                    "objective": "How do I reset a git branch to a tag?",
                    "search_queries": ["reset git branch tag"],
                }},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(answer(&json!([]))))
            .expect(1)
            .mount(&server)
            .await;
        let hits = search(
            &reqwest::Client::new(),
            &server.uri(),
            "How do I reset a git branch to a tag?",
        )
        .await
        .unwrap();
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[tokio::test]
    async fn a_rate_limited_answer_is_blocked_and_a_tool_error_is_named() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&server)
            .await;
        let rate_limited = search(&reqwest::Client::new(), &server.uri(), "q").await;
        assert!(matches!(rate_limited, Err(SearchError::Blocked(_))), "{rate_limited:?}");

        let server = MockServer::start().await;
        let error = json!({"jsonrpc": "2.0", "id": 1, "result": {
            "isError": true, "content": [{"type": "text", "text": "search_queries is required"}],
        }});
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(format!("data: {error}\n\n")))
            .expect(1)
            .mount(&server)
            .await;
        let failed = search(&reqwest::Client::new(), &server.uri(), "q").await;
        assert!(
            matches!(&failed, Err(SearchError::Http(text)) if text == "search_queries is required"),
            "{failed:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_connection_is_unreachable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let failed = search(&reqwest::Client::new(), &url, "q").await;
        assert!(matches!(failed, Err(SearchError::Unreachable(_))), "{failed:?}");
    }

    #[test]
    fn a_plain_json_answer_is_read_too() {
        let body = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": json!({
            "results": [{"url": "https://example.com/a", "title": "A", "excerpts": ["text"]}],
        }).to_string()}]}})
        .to_string();
        let hits = parse(&body).unwrap();
        assert_eq!(
            (hits[0].url.as_str(), hits[0].snippet.as_str()),
            ("https://example.com/a", "text")
        );
    }

    #[test]
    fn an_answer_without_results_is_a_parse_error() {
        let failed = parse("event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n");
        assert!(matches!(failed, Err(SearchError::Parse(_))), "{failed:?}");
        let failed = parse("<html>not a json-rpc answer</html>");
        assert!(matches!(failed, Err(SearchError::Parse(_))), "{failed:?}");
    }

    #[test]
    fn a_json_rpc_error_names_its_code() {
        let failed = parse(r#"data: {"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad arguments"}}"#);
        match failed {
            Err(SearchError::Http(text)) => assert_eq!(text, "MCP error -32602: bad arguments"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_long_excerpt_is_cut() {
        let long = "word ".repeat(200);
        let body = answer(&json!([{"url": "https://example.com", "title": "t", "excerpts": [long]}]));
        let hits = parse(&body).unwrap();
        assert_eq!(hits[0].snippet.chars().count(), MAX_SNIPPET);
    }

    #[test]
    fn the_query_drops_question_words_and_punctuation() {
        assert_eq!(search_query("rust md"), "rust md");
        assert_eq!(
            search_query("How do I reset a git branch to a tag?"),
            "reset git branch tag"
        );
        assert_eq!(search_query("what is a nomad job"), "nomad job");
        assert_eq!(search_query("  "), "");
        assert_eq!(
            search_query("one two three four five six seven eight"),
            "one two three four five six"
        );
        // A query of question words only keeps them, rather than losing what was asked.
        assert_eq!(search_query("how to"), "how to");
    }
}
