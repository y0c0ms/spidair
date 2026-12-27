//! `gemini_answer`: a grounded web answer from Gemini, awaited in one call (Node: `extensions/gemini-search/index.ts`).
//! Unlike `web_search` it is not a background job: the answer comes back as the tool result.
//!
//! Compiled in every build so the schema test runs in both configs; the tool is listed by `tools()` only with the
//! `gemini` feature. Without it the pool is the stand-in in `gemini_off.rs`, which always fails.
// Without the feature nothing constructs the tool, so its items are unused there.
#![cfg_attr(
    not(feature = "gemini"),
    allow(dead_code, reason = "the tool is only registered with the gemini feature")
)]

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::SearchError;
#[cfg(feature = "gemini")]
use crate::gemini::GeminiPool;
#[cfg(not(feature = "gemini"))]
use crate::gemini_off::GeminiPool;
use crate::repos::repos_prompt;
use crate::tool_common::{def, parse_args};
use crate::with_sources;

/// The tool's name (Node `GEMINI_TOOL`).
const GEMINI_TOOL: &str = "gemini_answer";
/// The modes Node accepts (`MODES`); `answer` is the default.
const MODES: [&str; 2] = ["answer", "repos"];

/// The arguments, as Node's `GeminiParams` declares them.
#[derive(Debug, Deserialize)]
struct Args {
    query: String,
    mode: Option<String>,
}

/// The `gemini_answer` tool, sharing the Gemini pool with `web_search`.
pub(crate) fn gemini_answer(pool: Arc<GeminiPool>) -> Arc<dyn Tool> {
    Arc::new(GeminiAnswer { pool })
}

struct GeminiAnswer {
    pool: Arc<GeminiPool>,
}

/// Node's `ParamsSchema` for the tool: a required `query` and an optional `mode` from `MODES`.
fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "The question to answer from the web, in full sentences."},
            "mode": {
                "type": "string",
                "enum": MODES,
                "description": "answer (default): a grounded answer with sources. repos: a list of matching repositories."
            }
        },
        "required": ["query"]
    })
}

/// Node's `description` for the tool, verbatim.
const DESCRIPTION: &str = "Ask Gemini a web question and get a grounded answer with its sources, through the local browser search. Use it for research that needs current web facts. Slow (up to two minutes); the answer is cached.";

/// The failure text, in Node's wording: a cancel and a timeout keep their own sentences, any other failure is
/// `gemini_answer: <reason>`.
fn failure(err: &SearchError) -> String {
    match err {
        SearchError::Cancelled => "gemini_answer was cancelled".to_owned(),
        SearchError::Timeout => "gemini_answer timed out".to_owned(),
        other => format!("gemini_answer: {other}"),
    }
}

impl GeminiAnswer {
    async fn run(&self, args: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
        let args: Args = match parse_args(GEMINI_TOOL, args) {
            Ok(args) => args,
            Err(out) => return Ok(ToolOutcome::Done(out)),
        };
        let mode = args.mode.as_deref().unwrap_or("answer");
        if !MODES.contains(&mode) {
            let out = ToolOutput::error(format!(
                "{GEMINI_TOOL}: bad arguments: mode must be one of {}",
                MODES.join(", ")
            ));
            return Ok(ToolOutcome::Done(out));
        }
        // Node sends the question to the server as `mode`; here `repos` asks with the same prompt `web_search` uses.
        let question = if mode == "repos" {
            repos_prompt(&args.query)
        } else {
            args.query
        };
        let out = match self.pool.ask(&question, &cancel).await {
            Ok(answer) => ToolOutput::text(with_sources(&answer.text, &answer.sources))
                .with_details(json!({"secs": answer.secs, "cached": answer.cached, "sources": answer.sources})),
            Err(err) => ToolOutput::error(failure(&err)),
        };
        Ok(ToolOutcome::Done(out))
    }
}

impl Tool for GeminiAnswer {
    fn definition(&self) -> ToolDef {
        def(GEMINI_TOOL, DESCRIPTION, parameters())
    }

    /// The answer needs a headless Chrome or Chromium; without one every call fails, so the tool set leaves the tool
    /// out. This is the pool's own lookup and nothing is launched by it. Without the `gemini` feature the tool is
    /// never registered, so there is no check to make.
    #[cfg(feature = "gemini")]
    fn unavailable(&self) -> Option<String> {
        self.pool.browser_unavailable()
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(self.run(args, ctx.cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Node's `index.ts` `GeminiParams` and `registerTool` description, copied from `extensions/gemini-search/index.ts`.
    #[test]
    fn definition_matches_node() {
        let cfg = crate::SearchConfig {
            searxng_url: String::new(),
            searxng_fallback_url: None,
            searxng_headers: Vec::new(),
            agent_dir: std::path::PathBuf::new(),
            gemini_tabs: 1,
            browser: None,
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: std::time::Duration::from_secs(30),
            providers: crate::DEFAULT_PROVIDERS.to_vec(),
        };
        let pool = Arc::new(GeminiPool::new(&cfg));
        let def = gemini_answer(pool).definition();
        assert_eq!(def.name, "gemini_answer");
        assert_eq!(
            def.description,
            "Ask Gemini a web question and get a grounded answer with its sources, through the local browser search. \
             Use it for research that needs current web facts. Slow (up to two minutes); the answer is cached."
        );
        assert_eq!(
            def.parameters,
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "The question to answer from the web, in full sentences."},
                    "mode": {
                        "type": "string",
                        "enum": ["answer", "repos"],
                        "description": "answer (default): a grounded answer with sources. repos: a list of matching repositories."
                    }
                },
                "required": ["query"]
            })
        );
    }

    #[test]
    fn the_answer_text_lists_its_sources_or_says_there_were_none() {
        let sources = [
            crate::Source {
                title: "Rust".into(),
                url: "https://rust-lang.org/".into(),
            },
            crate::Source {
                title: String::new(),
                url: "https://example.com/x".into(),
            },
        ];
        assert_eq!(
            with_sources("  An answer.  ", &sources),
            "An answer.\n\nSources:\n- Rust \u{2014} https://rust-lang.org/\n- https://example.com/x"
        );
        assert_eq!(
            with_sources("An answer.", &[]),
            "An answer.\n\nSources:\n(none came back with this answer)"
        );
    }

    /// The tool is offered when the browser it drives is there, and a configured path that is not there says so.
    #[cfg(feature = "gemini")]
    #[test]
    fn the_tool_is_offered_when_its_browser_is_and_a_missing_path_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::SearchConfig {
            searxng_url: String::new(),
            searxng_fallback_url: None,
            searxng_headers: Vec::new(),
            agent_dir: dir.path().to_path_buf(),
            gemini_tabs: 1,
            browser: Some(dir.path().join("chrome")),
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: std::time::Duration::from_secs(30),
            providers: crate::DEFAULT_PROVIDERS.to_vec(),
        };
        let missing = gemini_answer(Arc::new(GeminiPool::new(&cfg))).unavailable();
        assert!(
            missing.as_deref().is_some_and(|m| m.contains("not found")),
            "{missing:?}"
        );
        std::fs::write(dir.path().join("chrome"), "").unwrap();
        assert_eq!(
            gemini_answer(Arc::new(GeminiPool::new(&cfg))).unavailable(),
            None,
            "a configured browser path that is a file is what the pool launches"
        );
        cfg.browser = Some(std::path::PathBuf::from("edge"));
        if GeminiPool::new(&crate::SearchConfig {
            browser: None,
            ..cfg.clone()
        })
        .browser_missing()
        {
            assert!(
                !std::env::var("SPIDAIR_REQUIRE_BROWSER").is_ok_and(|v| v == "1"),
                "no Chrome/Chromium found and SPIDAIR_REQUIRE_BROWSER=1"
            );
            eprintln!("note: no Chrome/Chromium found, a browser given by name is not checked");
            return;
        }
        assert_eq!(
            gemini_answer(Arc::new(GeminiPool::new(&cfg))).unavailable(),
            None,
            "a browser name is looked up, not opened as a path"
        );
    }

    #[test]
    fn failure_wording_follows_node() {
        assert_eq!(failure(&SearchError::Cancelled), "gemini_answer was cancelled");
        assert_eq!(failure(&SearchError::Timeout), "gemini_answer timed out");
        assert_eq!(
            failure(&SearchError::Unavailable("no browser".into())),
            "gemini_answer: unavailable: no browser"
        );
    }
}
