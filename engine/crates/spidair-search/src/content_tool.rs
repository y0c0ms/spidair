//! `get_search_content`: page through, or find text in, a result stored by `web_search` or `fetch_content`.
//! Inline and instant: it reads memory only.

use std::fmt::{Display, Write as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::find::{self, Mode};
use crate::log;
use crate::store::{Store, Stored};
use crate::tool_common::{self, def, parse_args};

const NAME: &str = "get_search_content";
/// The most chars one call returns; also the default `limit`.
const MAX_INLINE_CHARS: usize = 20_000;
/// Find takes 1 to this many texts.
const MAX_FIND_TEXTS: usize = 10;
/// Each find text is 1 to this many chars.
const MAX_FIND_CHARS: usize = 500;

/// `findText`: one string or a list.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FindText {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Args {
    response_id: String,
    offset: Option<usize>,
    limit: Option<usize>,
    find_text: Option<FindText>,
    find_mode: Option<Mode>,
}

/// The tool, reading from the store that `web_search` and `fetch_content` write to. `log_dir` is the agent dir of
/// the search log (`None` skips logging).
pub(crate) fn get_search_content(store: Arc<Store>, log_dir: Option<PathBuf>) -> Arc<dyn Tool> {
    Arc::new(GetSearchContent { store, log_dir })
}

#[derive(Clone)]
struct GetSearchContent {
    store: Arc<Store>,
    log_dir: Option<PathBuf>,
}

impl GetSearchContent {
    fn run(&self, args: Value) -> ToolOutcome {
        let started = Instant::now();
        let args: Args = match parse_args(NAME, args) {
            Ok(args) => args,
            Err(out) => return ToolOutcome::Done(out),
        };
        // The store id is logged only when it names a stored result; an unknown id is whatever the model typed.
        let id = self.store.get(&args.response_id).map(|_| args.response_id.clone());
        let request = if args.find_text.is_some() { "find" } else { "read" };
        let out = read(&self.store, args);
        let outcome = if out.is_error { "error" } else { "ok" };
        let fields = json!({"response_id": id, "request": request});
        log::write(self.log_dir.as_deref(), NAME, "none", outcome, started, fields);
        ToolOutcome::Done(out)
    }
}

/// The output for one call: the find matches, or the requested slice.
fn read(store: &Store, args: Args) -> ToolOutput {
    if args.find_mode.is_some() && args.find_text.is_none() {
        return error("findMode requires findText; provide findText or omit findMode.");
    }
    let Some(stored) = store.get(&args.response_id) else {
        return error(format!(
            "No stored results for responseId \"{}\". Use a responseId returned by web_search or fetch_content.",
            args.response_id
        ));
    };
    match args.find_text {
        Some(texts) => find_output(&args.response_id, &stored, texts, args.find_mode.unwrap_or_default()),
        None => page_output(
            &args.response_id,
            &stored,
            args.offset.unwrap_or(0),
            args.limit.unwrap_or(MAX_INLINE_CHARS),
        ),
    }
}

fn error(text: impl Display) -> ToolOutput {
    tool_common::error(NAME, text)
}

/// The find texts, trimmed, without duplicates. Each must be 1 to 500 chars and not blank.
fn find_queries(texts: FindText) -> Result<Vec<String>, String> {
    let list = match texts {
        FindText::One(text) => vec![text],
        FindText::Many(list) => list,
    };
    if list.is_empty() || list.len() > MAX_FIND_TEXTS {
        return Err(format!(
            "findText takes 1 to {MAX_FIND_TEXTS} strings; got {}",
            list.len()
        ));
    }
    let mut queries: Vec<String> = Vec::new();
    for text in list {
        let chars = text.chars().count();
        let trimmed = text.trim();
        if !(1..=MAX_FIND_CHARS).contains(&chars) || trimmed.is_empty() {
            return Err(format!(
                "each findText must be 1 to {MAX_FIND_CHARS} chars and not blank; got {chars} chars"
            ));
        }
        if !queries.iter().any(|q| q == trimmed) {
            queries.push(trimmed.to_owned());
        }
    }
    Ok(queries)
}

fn find_output(id: &str, stored: &Stored, texts: FindText, mode: Mode) -> ToolOutput {
    let queries = match find_queries(texts) {
        Ok(queries) => queries,
        Err(e) => return error(e),
    };
    let found = find::find(&stored.text, &queries, mode);
    let matches: usize = found.counts.iter().sum();
    let per_query: Vec<Value> = queries
        .iter()
        .zip(&found.counts)
        .map(|(query, n)| json!({"query": query, "matches": n}))
        .collect();
    let text = format!("# {}\n{}", stored.title, found.text);
    ToolOutput::text(text).with_details(json!({
        "responseId": id, "kind": stored.kind.name(), "url": stored.url, "contentLength": stored.text.chars().count(),
        "findMode": mode.name(), "matches": matches, "queries": per_query,
    }))
}

/// The byte index of char `index` in `text` (the end of the text if `index` is past it).
fn byte_at(text: &str, index: usize) -> usize {
    text.char_indices().nth(index).map_or(text.len(), |(byte, _)| byte)
}

/// The chars `offset..offset + limit` of the stored text, then a note with the range and the next offset when more
/// follows. Offsets count chars. The note comes after the slice, so the output can run a little past `limit`.
fn page_output(id: &str, stored: &Stored, offset: usize, limit: usize) -> ToolOutput {
    let total = stored.text.chars().count();
    if !(1..=MAX_INLINE_CHARS).contains(&limit) {
        return error(format!("limit must be 1 to {MAX_INLINE_CHARS}; got {limit}"));
    }
    if offset > total {
        return error(format!(
            "offset {offset} is past the end; the text has {total} chars (valid offsets 0 to {total})"
        ));
    }
    let end = offset + limit.min(total - offset);
    let mut text = stored.text[byte_at(&stored.text, offset)..byte_at(&stored.text, end)].to_owned();
    let more = end < total;
    if more || offset > 0 {
        let _ = write!(text, "\n\n---\nShowing chars {offset}-{end} of {total}.");
        if more {
            let _ = write!(
                text,
                " Next: get_search_content with responseId \"{id}\" and offset {end}."
            );
        }
    }
    ToolOutput::text(text).with_details(json!({
        "responseId": id, "kind": stored.kind.name(), "url": stored.url, "contentLength": total,
        "offset": offset, "limit": limit, "returnedChars": end - offset,
        "nextOffset": more.then_some(end), "truncated": more,
    }))
}

impl Tool for GetSearchContent {
    fn definition(&self) -> ToolDef {
        def(
            NAME,
            "Read a result stored by web_search or fetch_content, by its responseId. Without findText it returns the \
                text from offset (chars, default 0) up to limit chars (default and maximum 20000) and says where to \
                continue. With findText (one string or up to 10) it returns the matching excerpts: exact or \
                case-insensitive (default) substrings, or fuzzy word matches.",
            json!({
                "type": "object",
                "properties": {
                    "responseId": {"type": "string", "description": "From web_search or fetch_content."},
                    "offset": {"type": "integer", "minimum": 0, "description": "Default 0."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_INLINE_CHARS, "description": "Default 20000."},
                    "findText": {
                        "description": "Text to find: one string or up to 10 strings, each 1 to 500 chars.",
                        "oneOf": [
                            {"type": "string", "minLength": 1, "maxLength": MAX_FIND_CHARS},
                            {"type": "array", "minItems": 1, "maxItems": MAX_FIND_TEXTS,
                             "items": {"type": "string", "minLength": 1, "maxLength": MAX_FIND_CHARS}}
                        ]
                    },
                    "findMode": {"type": "string", "enum": ["exact", "case-insensitive", "fuzzy"], "description": "Default case-insensitive. Needs findText."}
                },
                "required": ["responseId"],
                "additionalProperties": false
            }),
        )
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        _ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        let tool = self.clone();
        // A fuzzy find over a large page takes seconds: not on the async thread, where Esc could not stop the call.
        Box::pin(async move {
            let out = tokio::task::spawn_blocking(move || tool.run(args)).await;
            Ok(out.unwrap_or_else(|e| ToolOutcome::Done(error(format!("the search failed: {e}")))))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Kind;

    fn stored(text: &str) -> Stored {
        Stored {
            kind: Kind::Fetch,
            title: "page.md".into(),
            url: Some("https://example.test/page".into()),
            text: text.into(),
        }
    }

    fn call(store: &Store, args: Value) -> ToolOutput {
        let args: Args = serde_json::from_value(args).unwrap();
        read(store, args)
    }

    fn text(out: &ToolOutput) -> String {
        spidair_types::blocks_text(&out.content)
    }

    #[test]
    fn pages_with_a_next_offset_until_the_end() {
        let store = Store::default();
        let id = store.insert(stored("abcdefghij"));
        let out = call(&store, json!({"responseId": id, "limit": 4}));
        assert!(!out.is_error);
        assert!(
            text(&out).starts_with("abcd\n\n---\nShowing chars 0-4 of 10."),
            "{}",
            text(&out)
        );
        assert!(text(&out).ends_with("and offset 4."), "{}", text(&out));
        let details = out.details.unwrap();
        assert_eq!(
            (details["nextOffset"].as_u64(), details["truncated"].as_bool()),
            (Some(4), Some(true))
        );

        let out = call(&store, json!({"responseId": id, "offset": 8, "limit": 4}));
        assert_eq!(text(&out), "ij\n\n---\nShowing chars 8-10 of 10.");
        assert!(out.details.unwrap()["nextOffset"].is_null());
    }

    #[test]
    fn a_whole_short_text_has_no_note_and_offsets_count_chars() {
        let store = Store::default();
        let id = store.insert(stored("héllo"));
        let out = call(&store, json!({"responseId": id}));
        assert_eq!(text(&out), "héllo");
        let out = call(&store, json!({"responseId": id, "offset": 1, "limit": 2}));
        let expected = format!(
            "él\n\n---\nShowing chars 1-3 of 5. Next: get_search_content with responseId \"{id}\" and offset 3."
        );
        assert_eq!(text(&out), expected);
    }

    #[test]
    fn offset_at_the_end_is_empty_and_past_it_is_an_error() {
        let store = Store::default();
        let id = store.insert(stored("abc"));
        let out = call(&store, json!({"responseId": id, "offset": 3}));
        assert!(!out.is_error);
        assert_eq!(text(&out), "\n\n---\nShowing chars 3-3 of 3.");
        let out = call(&store, json!({"responseId": id, "offset": 4}));
        assert!(
            out.is_error && text(&out).contains("offset 4 is past the end"),
            "{}",
            text(&out)
        );
    }

    #[test]
    fn invalid_limits_and_unknown_ids_are_errors() {
        let store = Store::default();
        let id = store.insert(stored("abc"));
        for limit in [0, MAX_INLINE_CHARS + 1] {
            let out = call(&store, json!({"responseId": id, "limit": limit}));
            assert!(
                out.is_error && text(&out).contains("limit must be 1 to 20000"),
                "{}",
                text(&out)
            );
        }
        let out = call(&store, json!({"responseId": "missing"}));
        assert!(out.is_error && text(&out).contains("No stored results for responseId \"missing\""));
    }

    #[test]
    fn find_mode_needs_find_text_and_find_text_bounds_are_checked() {
        let store = Store::default();
        let id = store.insert(stored("abc"));
        let out = call(&store, json!({"responseId": id, "findMode": "fuzzy"}));
        assert!(
            out.is_error && text(&out).contains("findMode requires findText"),
            "{}",
            text(&out)
        );
        let out = call(&store, json!({"responseId": id, "findText": []}));
        assert!(
            out.is_error && text(&out).contains("takes 1 to 10 strings"),
            "{}",
            text(&out)
        );
        let many = vec!["a"; 11];
        let out = call(&store, json!({"responseId": id, "findText": many}));
        assert!(out.is_error && text(&out).contains("got 11"), "{}", text(&out));
        let long = "x".repeat(501);
        let out = call(&store, json!({"responseId": id, "findText": long}));
        assert!(out.is_error && text(&out).contains("got 501 chars"), "{}", text(&out));
        let out = call(&store, json!({"responseId": id, "findText": "   "}));
        assert!(out.is_error && text(&out).contains("not blank"), "{}", text(&out));
    }

    #[test]
    fn find_reports_matches_per_text_and_dedupes() {
        let store = Store::default();
        let id = store.insert(stored("The Cat sat. A dog. cat again."));
        let out = call(&store, json!({"responseId": id, "findText": ["cat", " cat ", "bird"]}));
        assert!(!out.is_error);
        let body = text(&out);
        assert!(
            body.starts_with("# page.md\nText matches (case-insensitive): 2 matches."),
            "{body}"
        );
        assert!(body.contains("No matches for: \"bird\"."), "{body}");
        let details = out.details.unwrap();
        assert_eq!(details["matches"], 2);
        assert_eq!(details["queries"].as_array().unwrap().len(), 2);
        assert_eq!(details["findMode"], "case-insensitive");
    }

    #[test]
    fn find_modes_differ_as_documented() {
        let store = Store::default();
        let id = store.insert(stored("Parser tokens here."));
        let exact = call(
            &store,
            json!({"responseId": id, "findText": "parser", "findMode": "exact"}),
        );
        assert!(text(&exact).contains("no matches."), "{}", text(&exact));
        let fuzzy = call(
            &store,
            json!({"responseId": id, "findText": "parsr", "findMode": "fuzzy"}),
        );
        assert!(
            text(&fuzzy).contains("Text matches (fuzzy): 1 matches."),
            "{}",
            text(&fuzzy)
        );
    }

    #[test]
    fn bad_arguments_are_reported_before_the_lookup() {
        let tool = GetSearchContent {
            store: Arc::new(Store::default()),
            log_dir: None,
        };
        let ToolOutcome::Done(out) = tool.run(json!({"responseId": "x", "findMode": "regex", "findText": "a"})) else {
            panic!("expected a result")
        };
        assert!(out.is_error && text(&out).contains("bad arguments"), "{}", text(&out));
        let ToolOutcome::Done(out) = tool.run(json!({"responseId": "x", "limit": -1})) else {
            panic!("expected a result")
        };
        assert!(out.is_error && text(&out).contains("bad arguments"), "{}", text(&out));
    }

    #[test]
    fn find_queries_are_trimmed_and_checked() {
        assert_eq!(find_queries(FindText::One(" a ".into())).unwrap(), ["a"]);
        assert_eq!(
            find_queries(FindText::Many(vec!["a".into(), "a".into()])).unwrap(),
            ["a"]
        );
        assert!(find_queries(FindText::One(String::new())).is_err());
    }

    #[test]
    fn definition_names_the_tool_and_requires_response_id() {
        let tool = GetSearchContent {
            store: Arc::new(Store::default()),
            log_dir: None,
        };
        let def = tool.definition();
        assert_eq!(def.name, "get_search_content");
        assert_eq!(def.parameters["required"], json!(["responseId"]));
    }

    #[tokio::test]
    async fn execute_returns_the_outcome_without_waiting() {
        let store = Arc::new(Store::default());
        let id = store.insert(stored("abc"));
        let tool = get_search_content(store, None);
        let outcome = tool
            .execute("c".into(), json!({"responseId": id}), ToolContext::default())
            .await
            .unwrap();
        let ToolOutcome::Done(out) = outcome else {
            panic!("expected a result")
        };
        assert_eq!(text(&out), "abc");
    }

    #[test]
    fn a_find_does_not_run_on_the_async_thread() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            // The only blocking thread is held: work handed to it cannot be done at the first poll.
            let (release, held) = std::sync::mpsc::channel::<()>();
            let holder = tokio::task::spawn_blocking(move || held.recv());
            let store = Arc::new(Store::default());
            let id = store.insert(stored("abc"));
            let tool = get_search_content(store, None);
            let args = json!({"responseId": id, "findText": "abc"});
            let mut call = tool.execute("c".into(), args, ToolContext::default());
            assert!(futures::poll!(&mut call).is_pending());
            release.send(()).unwrap();
            holder.await.unwrap().unwrap();
            let ToolOutcome::Done(out) = call.await.unwrap() else {
                panic!("expected a result")
            };
            assert!(text(&out).contains("abc"), "{}", text(&out));
        });
    }

    #[test]
    fn the_maximum_number_of_find_texts_is_accepted() {
        let texts: Vec<String> = (0..MAX_FIND_TEXTS).map(|i| format!("text {i}")).collect();
        assert_eq!(find_queries(FindText::Many(texts.clone())).unwrap(), texts);
    }
}
