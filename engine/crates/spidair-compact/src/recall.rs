//! The `recall` tool: lets the model search the session and read entries by `#N` ref.

use std::fmt::Write as _;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::index::{RecallIndex, clip_marked};

/// Longest tool output.
const OUTPUT_CAP: usize = 50 * 1024;
const PAGE_SIZE: usize = 5;
const MAX_PAGE: u64 = 20;
const MAX_EXPAND: usize = 10;
const MAX_RANGE: u64 = 50;
/// Per entry in a range listing.
const RANGE_ENTRY_CAP: usize = 1500;
/// Per tool result shown with an expanded call.
const PAIRED_CAP: usize = 4000;

const DESCRIPTION: &str = "Search the full history of this session, including everything compaction dropped, \
or read entries by their #N ref. Use it before re-reading files or re-running lookups you already did, and to \
find earlier decisions and user instructions.\n\
Pass exactly one of:\n\
- query: words (any may match, best first, 5 per page; `page` for more). Narrow with fields: path:<file> \
(e.g. path:src/main.rs), cmd:<program> (cmd:cargo), tool:<name>, role:<user|assistant|toolresult|bash|compaction>.\n\
- expand: [N, ...] (up to 10): full text of the entries the compaction summary cites as (#N), with the results \
of their tool calls.\n\
- range: [a, b]: entries #a..#b in order (at most 50).";

const BAD_QUERY: &str = "`query` must be a non-empty string.";
const BAD_PAGE: &str = "`page` is 1..20.";
const BAD_EXPAND: &str = "`expand` is a list of 1 to 10 entry numbers, e.g. [12, 40].";
const BAD_RANGE: &str = "`range` is [a, b] with a <= b and at most 50 entries, e.g. [120, 140].";

/// What one call asks for.
#[derive(Debug, PartialEq)]
enum Request {
    Query(String, u64),
    Expand(Vec<u64>),
    Range(u64, u64),
}

/// Where the session file is now. The tool asks at each call, so a session switched in the process is the one recalled.
pub type SessionFile = Arc<dyn Fn() -> PathBuf + Send + Sync>;

/// The `recall` tool for the session file it is given (see [`SessionFile`]).
#[derive(Clone)]
pub struct RecallTool {
    session: SessionFile,
    /// The file the index was opened for and the index: caught up on every call, reopened when the file changes.
    index: Arc<Mutex<Option<(PathBuf, RecallIndex)>>>,
}

impl RecallTool {
    /// A recall tool over the session JSONL at `session`.
    pub fn new(session: PathBuf) -> Self {
        Self::following(Arc::new(move || session.clone()))
    }

    /// A recall tool over the session file `session` names at each call.
    pub fn following(session: SessionFile) -> Self {
        let index = Arc::default();
        Self { session, index }
    }

    fn run(&self, args: &Value) -> ToolOutput {
        let request = match parse(args) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(format!("{e}\n\n{DESCRIPTION}")),
        };
        let file = (self.session)();
        let mut guard = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let index = match guard.take() {
            Some((path, mut i)) if path == file => i.refresh().map(|()| i),
            _ => RecallIndex::open(&file),
        };
        let shown = file.display();
        match index.and_then(|i| answer(&guard.insert((file.clone(), i)).1, &request)) {
            Ok(text) => ToolOutput::text(clip_marked(text, OUTPUT_CAP)),
            Err(e) => ToolOutput::error(format!("recall cannot read the session {shown}: {e}")),
        }
    }
}

impl std::fmt::Debug for RecallTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecallTool").finish_non_exhaustive()
    }
}

impl Tool for RecallTool {
    fn definition(&self) -> ToolDef {
        let ns = |what: &str| json!({"type": "array", "items": {"type": "integer", "minimum": 0}, "description": what});
        let parameters = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "Words and path:/cmd:/tool:/role: filters."},
                "page": {"type": "integer", "minimum": 1, "maximum": MAX_PAGE, "description": "Page of query results."},
                "expand": ns("#N refs to show in full (up to 10)."),
                "range": ns("[a, b]: entries #a..#b (at most 50)."),
            },
            "additionalProperties": false,
        });
        ToolDef {
            name: "recall".into(),
            description: DESCRIPTION.into(),
            parameters,
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(ToolOutcome::Done(self.run(&args))) })
    }
}

/// Validates the arguments: exactly one of `query` (with optional `page`), `expand` or `range`.
fn parse(args: &Value) -> std::result::Result<Request, String> {
    let obj = args.as_object().ok_or("recall arguments must be a JSON object.")?;
    let known = ["query", "page", "expand", "range"];
    if let Some(k) = obj.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!("Unknown argument `{k}`."));
    }
    let set = |k: &str| obj.get(k).filter(|v| !v.is_null());
    let page = set("page").map(|p| p.as_u64().filter(|p| (1..=MAX_PAGE).contains(p)));
    match (set("query"), set("expand"), set("range")) {
        (Some(_), None, None) | (None, Some(_), None) | (None, None, Some(_)) => {}
        _ => return Err("Pass exactly one of query, expand or range.".into()),
    }
    if let Some(q) = set("query") {
        let q = q.as_str().filter(|q| !q.trim().is_empty()).ok_or(BAD_QUERY)?;
        Ok(Request::Query(q.to_owned(), page.unwrap_or(Some(1)).ok_or(BAD_PAGE)?))
    } else if page.is_some() {
        Err("`page` only goes with query.".into())
    } else if let Some(e) = set("expand") {
        let ns = indices(e).filter(|ns| (1..=MAX_EXPAND).contains(&ns.len()));
        Ok(Request::Expand(ns.ok_or(BAD_EXPAND)?))
    } else {
        match set("range").and_then(indices).as_deref() {
            Some(&[a]) => Ok(Request::Range(a, a)),
            Some(&[a, b]) if a <= b && b - a < MAX_RANGE => Ok(Request::Range(a, b)),
            _ => Err(BAD_RANGE.into()),
        }
    }
}

/// The entry numbers of an argument, as the model writes them: a JSON array whose items are numbers or numeric strings
/// (`12`, `"12"`, `"#12"`), or a string holding such numbers separated by commas or spaces, optionally in brackets
/// (`"[18542, 2312]"`, `"18542,2312"`, `"#18542"`). Anything else is `None`.
fn indices(v: &Value) -> Option<Vec<u64>> {
    match v {
        Value::Array(items) => items.iter().map(index).collect(),
        Value::String(s) => {
            let s = s.trim();
            let inner = s.strip_prefix('[').and_then(|t| t.strip_suffix(']')).unwrap_or(s);
            inner
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|t| !t.is_empty())
                .map(|t| digits(t.strip_prefix('#').unwrap_or(t)))
                .collect()
        }
        _ => None,
    }
}

/// One entry number in an array item: a JSON number, or a string of digits with an optional leading `#`.
fn index(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => digits(s.trim().strip_prefix('#').unwrap_or(s.trim())),
        _ => None,
    }
}

/// `s` as a number when it is one or more ASCII digits.
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn answer(index: &RecallIndex, request: &Request) -> io::Result<String> {
    let mut out = String::new();
    let last = index.ref_count().saturating_sub(1);
    match *request {
        Request::Query(ref q, page) => return Ok(query(index, q, page)),
        Request::Expand(ref ns) => {
            for &n in ns {
                let known = n < index.ref_count();
                let _ = match index.entry(n)? {
                    Some(text) => writeln!(out, "#{n} {text}\n"),
                    None if known => writeln!(out, "#{n}: no message content (session metadata).\n"),
                    None => writeln!(out, "#{n}: no such entry (the session has #0..#{last}).\n"),
                };
                for (m, result) in index.tool_results(n, PAIRED_CAP)? {
                    let _ = writeln!(out, "#{m} (result of #{n}) {result}\n");
                }
            }
        }
        Request::Range(a, b) => {
            for n in a..=b.min(last) {
                if let Some(text) = index.entry(n)? {
                    let _ = writeln!(out, "#{n} {}\n", clip_marked(text, RANGE_ENTRY_CAP));
                }
            }
            if out.is_empty() {
                let _ = write!(out, "No messages in #{a}..#{b} (the session has #0..#{last}).");
            }
        }
    }
    Ok(out)
}

fn query(index: &RecallIndex, q: &str, page: u64) -> String {
    let skip = usize::try_from(page - 1).unwrap_or_default() * PAGE_SIZE;
    let hits = index.search(q, skip + PAGE_SIZE + 1);
    let more = hits.len() > skip + PAGE_SIZE;
    let hits: Vec<_> = hits.into_iter().skip(skip).take(PAGE_SIZE).collect();
    if hits.is_empty() {
        return format!("No matches for \"{q}\" on page {page}. Try other words or fewer filters.");
    }
    let mut out = format!("Matches for \"{q}\", page {page}:\n");
    for h in &hits {
        // An entry outside the ref space (a custom message, a compaction summary) has no `#N`: search finds it, but
        // the model can only read the excerpt.
        let ref_n = h.n.map_or_else(|| "(no ref)".to_owned(), |n| format!("#{n}"));
        let _ = write!(out, "\n{ref_n} {}\n", h.snippet);
    }
    let Some(n) = hits.iter().find_map(|h| h.n) else {
        return out;
    };
    let (from, to, next) = (n.saturating_sub(3), n + 3, page + 1);
    let _ = write!(out, "\n--- Full text: expand:[{n}]; around it: range:[{from}, {to}]");
    let _ = write!(
        out,
        "{} ---",
        if more {
            format!("; more: page:{next}")
        } else {
            String::new()
        }
    );
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::task::{Context, Poll, Waker};

    use spidair_types::ContentBlock;

    use super::*;
    use crate::index::tests::{call, header, jsonl, result, sample, temp_dir, user};

    /// Runs the tool; `execute` never awaits, so one poll finishes it.
    fn run(tool: &RecallTool, args: &Value) -> (bool, String) {
        let mut fut = tool.execute("c".into(), args.clone(), ToolContext::default());
        let Poll::Ready(Ok(ToolOutcome::Done(out))) = fut.as_mut().poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("recall did not finish at once")
        };
        let [ContentBlock::Text(t)] = out.content.as_slice() else {
            panic!("one text block")
        };
        (out.is_error, t.text.clone())
    }

    #[test]
    fn arguments_take_exactly_one_mode() {
        let ok = [
            (json!({"query": "x"}), Request::Query("x".into(), 1)),
            (
                json!({"query": "x", "page": 2, "expand": null}),
                Request::Query("x".into(), 2),
            ),
            (json!({"expand": [3, 4]}), Request::Expand(vec![3, 4])),
            (json!({"range": [5, 54]}), Request::Range(5, 54)),
        ];
        for (args, want) in ok {
            assert_eq!(parse(&args), Ok(want), "{args}");
        }
        let bad = [
            json!({}),
            json!([1]),
            json!({"query": "x", "expand": [1]}),
            json!({"expand": [1], "range": [1, 2]}),
            json!({"query": " "}),
            json!({"query": 5}),
            json!({"query": "x", "page": 0}),
            json!({"query": "x", "page": 21}),
            json!({"expand": [1], "page": 2}),
            json!({"expand": []}),
            json!({"expand": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]}),
            json!({"expand": [-1]}),
            json!({"expand": 12}),
            json!({"expand": "12x"}),
            json!({"expand": "[]"}),
            json!({"expand": "garbage"}),
            json!({"expand": [true]}),
            json!({"range": [5, 4]}),
            json!({"range": [0, 50]}),
            json!({"range": "18542,2312"}),
            json!({"range": "#x"}),
            json!({"range": [1, 2, 3]}),
            json!({"query": "x", "scope": "all"}),
        ];
        for args in bad {
            assert!(parse(&args).is_err(), "{args}");
        }
    }

    #[test]
    fn expand_takes_the_list_shapes_the_model_sends() {
        let shapes = [
            json!([18542, 2312]),
            json!(["18542", "2312"]),
            json!(["#18542", "#2312"]),
            json!("[18542, 2312]"),
            json!("18542,2312"),
            json!("18542 2312"),
            json!("#18542, #2312"),
            json!(" [ #18542 ,2312 ] "),
        ];
        for shape in shapes {
            assert_eq!(
                parse(&json!({"expand": shape})),
                Ok(Request::Expand(vec![18542, 2312])),
                "{shape}"
            );
        }
        assert_eq!(parse(&json!({"expand": "#18542"})), Ok(Request::Expand(vec![18542])));
        assert_eq!(parse(&json!({"expand": "[12]"})), Ok(Request::Expand(vec![12])));
        assert_eq!(parse(&json!({"expand": "12"})), Ok(Request::Expand(vec![12])));
        let ten = "1,2,3,4,5,6,7,8,9,10,11";
        assert_eq!(parse(&json!({"expand": ten})), Err(BAD_EXPAND.into()), "eleven refs");
        assert_eq!(parse(&json!({"expand": "[]"})), Err(BAD_EXPAND.into()), "no refs");
    }

    #[test]
    fn range_takes_the_shapes_the_model_sends() {
        let shapes = [
            json!([5, 54]),
            json!(["5", "#54"]),
            json!("[5, 54]"),
            json!("5,54"),
            json!("#5 54"),
        ];
        for shape in shapes {
            assert_eq!(parse(&json!({"range": shape})), Ok(Request::Range(5, 54)), "{shape}");
        }
        // One entry is that entry alone, as a string (`"#18542"`) or in an array.
        assert_eq!(parse(&json!({"range": "#18542"})), Ok(Request::Range(18542, 18542)));
        assert_eq!(parse(&json!({"range": [7]})), Ok(Request::Range(7, 7)));
        // Reversed or too long is still refused, whatever the shape.
        for shape in [json!("[54, 5]"), json!("5,100")] {
            assert_eq!(parse(&json!({"range": shape})), Err(BAD_RANGE.into()), "{shape}");
        }
    }

    #[test]
    fn a_garbage_list_is_refused_with_the_expand_message() {
        let tool = RecallTool::new("/nonexistent/s.jsonl".into());
        for args in [
            json!({"expand": "[abc]"}),
            json!({"expand": {"n": 1}}),
            json!({"range": "nope"}),
        ] {
            let (err, text) = run(&tool, &args);
            let want = if args.get("range").is_some() {
                BAD_RANGE
            } else {
                BAD_EXPAND
            };
            assert!(err && text.starts_with(want), "{args}: {text}");
        }
    }

    #[test]
    fn bad_arguments_are_tool_errors() {
        let tool = RecallTool::new("/nonexistent/s.jsonl".into());
        let (err, text) = run(&tool, &json!({"query": "x", "range": [1, 2]}));
        assert!(
            err && text.starts_with("Pass exactly one of query, expand or range."),
            "{text}"
        );
        let (err, text) = run(&tool, &json!({"query": "x"}));
        assert!(
            err && text.starts_with("recall cannot read the session /nonexistent/s.jsonl"),
            "{text}"
        );
        let def = tool.definition();
        assert_eq!(def.name, "recall");
        assert!(def.description.contains("path:") && def.description.contains("#N"));
        assert_eq!(def.parameters["properties"]["page"]["maximum"], 20);
    }

    #[test]
    fn a_switched_session_file_is_the_one_recalled() {
        let first = sample(&temp_dir("follow-first"));
        let second_dir = temp_dir("follow-second");
        let second = second_dir.join("s.jsonl");
        fs::write(&second, jsonl(&[header("s2"), user("the cassowary plan")])).unwrap();
        let current = Arc::new(Mutex::new(first));
        let source = Arc::clone(&current);
        let tool = RecallTool::following(Arc::new(move || source.lock().unwrap().clone()));
        let (err, text) = run(&tool, &json!({"query": "haiku"}));
        assert!(!err && text.contains("haiku"), "{text}");
        *current.lock().unwrap() = second;
        let (err, text) = run(&tool, &json!({"query": "cassowary"}));
        assert!(!err && text.contains("cassowary plan"), "{text}");
        let (_, text) = run(&tool, &json!({"query": "haiku"}));
        assert!(
            text.contains("No matches"),
            "the first file is no longer recalled: {text}"
        );
    }

    #[test]
    fn query_pages_and_cites_refs() {
        let dir = temp_dir("tool-query");
        let path = sample(&dir);
        let tool = RecallTool::new(path.clone());
        let (err, text) = run(&tool, &json!({"query": "haiku"}));
        assert!(!err);
        assert!(text.contains("\n#0 [user] We decided to use haiku"), "{text}");
        assert!(
            text.ends_with("--- Full text: expand:[0]; around it: range:[0, 3] ---"),
            "{text}"
        );
        let lines: Vec<String> = (0..12).map(|i| user(&format!("otter n{i:02}"))).collect();
        let mut body = fs::read_to_string(&path).unwrap();
        body.push_str(&jsonl(&lines));
        fs::write(&path, body).unwrap();
        let (_, text) = run(&tool, &json!({"query": "otter"}));
        assert!(
            text.contains("#17 [user] otter n11") && text.ends_with("more: page:2 ---"),
            "{text}"
        );
        let (_, text) = run(&tool, &json!({"query": "otter", "page": 3}));
        assert!(
            text.contains("#7 [user] otter n01") && !text.contains("more:"),
            "{text}"
        );
        let (_, text) = run(&tool, &json!({"query": "otter", "page": 4}));
        assert!(text.starts_with("No matches for \"otter\" on page 4."), "{text}");
    }

    #[test]
    fn a_entry_outside_the_ref_space_is_searchable_but_not_citable() {
        let dir = temp_dir("tool-no-ref");
        let tool = RecallTool::new(sample(&dir));
        // The custom message and the compaction summary are indexed (search finds what compaction dropped) but take
        // no `#N` (Node pi-vcc counts message entries only), so there is no ref to expand and none to cite.
        let (err, text) = run(&tool, &json!({"query": "pelican"}));
        assert!(!err);
        assert_eq!(
            text,
            "Matches for \"pelican\", page 1:\n\n(no ref) [custom note] remember the pelican\n"
        );
        let (_, text) = run(&tool, &json!({"query": "flamingo"}));
        assert!(
            text.contains("(no ref) [compaction] Earlier: tuned the flamingo cache") && !text.contains("expand:["),
            "{text}"
        );
    }

    #[test]
    fn expand_brings_tool_results_and_explains_misses() {
        let dir = temp_dir("tool-expand");
        let tool = RecallTool::new(sample(&dir));
        let (err, text) = run(&tool, &json!({"expand": [3, 6, 99]}));
        assert!(!err);
        let want = "#3 [assistant] checking\nbash({\"command\":\"cd /repo && cargo test -p foo | tail\"})\n\n\
                    #4 (result of #3) [toolResult bash] test result: ok. 12 passed\n\n\
                    #6: no such entry (the session has #0..#5).\n\n\
                    #99: no such entry (the session has #0..#5).\n\n";
        assert_eq!(text, want);
    }

    #[test]
    fn range_lists_the_entries_that_carry_a_ref() {
        let dir = temp_dir("tool-range");
        let path = sample(&dir);
        let tool = RecallTool::new(path.clone());
        let (_, text) = run(&tool, &json!({"range": [0, 49]}));
        assert!(
            text.starts_with("#0 [user] We decided") && text.contains("\n#5 [bash] $ git status"),
            "{text}"
        );
        // The compaction (#6 line) and the custom message (#8 line) have no ref, so no range names them.
        assert!(
            !text.contains("[compaction] Earlier") && !text.contains("[custom note]"),
            "{text}"
        );
        let (_, text) = run(&tool, &json!({"range": [40, 45]}));
        assert_eq!(text, "No messages in #40..#45 (the session has #0..#5).");
        let big = "word ".repeat(12_000);
        let lines = [
            header("b"),
            call("c1", "bash", &json!({"command": big})),
            result("c1", "bash", &big),
        ];
        let mut lines = lines.to_vec();
        lines.extend((0..9).map(|_| user(&big)));
        fs::write(&path, jsonl(&lines)).unwrap();
        let (_, text) = run(&tool, &json!({"expand": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]}));
        assert!(
            text.len() < OUTPUT_CAP + 100 && text.ends_with(" bytes]"),
            "{}",
            text.len()
        );
        let (_, text) = run(&tool, &json!({"range": [0, 11]}));
        assert!(
            text.len() < 12 * (RANGE_ENTRY_CAP + 100) && text.contains("#10 [user] word"),
            "{}",
            text.len()
        );
    }

    #[test]
    fn debug_names_the_tool_and_not_the_session() {
        let tool = RecallTool::new("/secret/session.jsonl".into());
        let debug = format!("{tool:?}");
        assert!(debug.starts_with("RecallTool"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");
    }

    #[test]
    fn expand_explains_an_entry_that_has_no_content() {
        let dir = temp_dir("tool-expand-meta");
        let path = dir.join("s.jsonl");
        let lines = [
            header("s"),
            user("hi"),
            crate::index::tests::msg(&json!({"role": "system", "content": "rules"})),
        ];
        fs::write(&path, jsonl(&lines)).unwrap();
        let (err, text) = run(&RecallTool::new(path), &json!({"expand": [1]}));
        assert!(!err);
        assert!(text.contains("#1: no message content (session metadata)."), "{text}");
    }

    #[test]
    fn a_full_page_with_nothing_after_it_is_not_more() {
        let dir = temp_dir("tool-page-exact");
        let path = dir.join("s.jsonl");
        let mut lines = vec![header("p")];
        lines.extend((0..5).map(|i| user(&format!("quokka {i}"))));
        fs::write(&path, jsonl(&lines)).unwrap();
        let (err, text) = run(&RecallTool::new(path), &json!({"query": "quokka"}));
        assert!(!err);
        assert!(!text.contains("more:"), "{text}");
    }

    #[test]
    fn digits_are_ascii_digits_only_so_a_sign_is_refused() {
        assert_eq!(digits("+5"), None);
        assert_eq!(digits("5a"), None);
        assert_eq!(digits(""), None);
        assert_eq!(digits("15"), Some(15));
    }

    #[test]
    fn a_later_call_reads_what_was_appended_without_rewriting_the_index_file() {
        let dir = temp_dir("tool-keeps-index");
        let path = sample(&dir);
        let tool = RecallTool::new(path.clone());
        run(&tool, &json!({"query": "haiku"}));
        let saved = dir.join("s.jsonl.recall");
        fs::remove_file(&saved).unwrap();
        let mut body = fs::read_to_string(&path).unwrap();
        body.push_str(&jsonl(&[user("a small numbat")]));
        fs::write(&path, body).unwrap();
        let (_, text) = run(&tool, &json!({"query": "numbat"}));
        assert!(text.contains("a small numbat"), "{text}");
        assert!(!saved.exists(), "a few bytes are not worth a save");
    }
}
