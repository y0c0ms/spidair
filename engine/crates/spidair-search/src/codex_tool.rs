//! `codex_answer`: a grounded web answer from `OpenAI` Codex, awaited in one call. `OpenAI`'s server-side web search
//! runs the search (the `codex` provider of omp), so unlike `web_search` this one is not a background job
//! and unlike `gemini_answer` it needs no local browser.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::SearchError;
use crate::codex::{self, Endpoints, Opts};
use crate::tool_common::{def, parse_args};

/// The tool's name.
const CODEX_TOOL: &str = "codex_answer";

/// The arguments: the question only.
#[derive(Debug, Deserialize)]
struct Args {
    query: String,
}

/// The `codex_answer` tool: the agent's `auth.json` holds the `openai-codex` login it asks with.
pub(crate) fn codex_answer(client: Result<reqwest::Client, String>, agent_dir: &std::path::Path) -> Arc<dyn Tool> {
    let auth_file = if agent_dir.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        agent_dir.join("auth.json")
    };
    Arc::new(CodexAnswer {
        client,
        opts: Opts {
            endpoints: Endpoints::default(),
            auth_file,
            timeout: codex::TIMEOUT,
        },
    })
}

struct CodexAnswer {
    /// The shared client, or its build error (reported by each call).
    client: Result<reqwest::Client, String>,
    opts: Opts,
}

/// What the model sees: one required question.
fn parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "The question to answer from the web, in full sentences."}
        },
        "required": ["query"]
    })
}

/// What the model is told the tool does.
const DESCRIPTION: &str = "Ask OpenAI Codex a web question and get a grounded answer with its sources, through \
OpenAI's server-side web search. Use it for research that needs current web facts. Needs the machine's OpenAI Codex \
login (the openai-codex credential in the agent's auth.json); without it the tool is not offered.";

/// The failure text: a cancel and a timeout keep their own sentences, any other failure is `codex_answer: <reason>`.
fn failure(err: &SearchError) -> String {
    match err {
        SearchError::Cancelled => "codex_answer was cancelled".to_owned(),
        SearchError::Timeout => "codex_answer timed out".to_owned(),
        other => format!("codex_answer: {other}"),
    }
}

impl CodexAnswer {
    /// The answer as the model reads it: the text, then one line per source.
    fn output(answer: &codex::Answer, query: &str) -> ToolOutput {
        let mut text = answer.text.clone();
        if !answer.sources.is_empty() {
            text.push_str("\n\nSources:");
            for source in &answer.sources {
                let _ = write!(text, "\n- {} - {}", source.title, source.url);
            }
        }
        let sources: Vec<Value> = answer
            .sources
            .iter()
            .map(|source| json!({"title": source.title, "url": source.url}))
            .collect();
        ToolOutput::text(text).with_details(json!({
            "query": query,
            "model": answer.model,
            "sources": sources,
            "secs": answer.secs,
        }))
    }

    async fn run(&self, args: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
        let args: Args = match parse_args(CODEX_TOOL, args) {
            Ok(args) => args,
            Err(out) => return Ok(ToolOutcome::Done(out)),
        };
        let client = match &self.client {
            Ok(client) => client,
            Err(e) => return Ok(ToolOutcome::Done(ToolOutput::error(e.clone()))),
        };
        let out = match codex::ask(client, &self.opts, &args.query, &cancel).await {
            Ok(answer) => Self::output(&answer, &args.query),
            Err(err) => ToolOutput::error(failure(&err)),
        };
        Ok(ToolOutcome::Done(out))
    }
}

impl Tool for CodexAnswer {
    fn definition(&self) -> ToolDef {
        def(CODEX_TOOL, DESCRIPTION, parameters())
    }

    /// Without the `openai-codex` login the tool can only fail, so the tool set does not offer it at all. The check is
    /// one small `auth.json` read; the answer re-checks the login the same way when it runs.
    fn unavailable(&self) -> Option<String> {
        (!codex::auth::configured(&self.opts.auth_file))
            .then(|| "not configured on this machine (no OpenAI Codex login)".to_owned())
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

    /// The definition the model sees: one required `query` and the schema the tool was written for.
    #[test]
    fn definition_is_the_query_tool() {
        let def = codex_answer(Ok(reqwest::Client::new()), std::path::Path::new("/nonexistent/agent")).definition();
        assert_eq!(def.name, "codex_answer");
        assert_eq!(def.description, DESCRIPTION);
        assert_eq!(
            def.parameters,
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "The question to answer from the web, in full sentences."}
                },
                "required": ["query"]
            })
        );
        assert!(
            DESCRIPTION.contains("openai-codex"),
            "the login the tool needs is named"
        );
    }

    /// Without the `openai-codex` login the tool set leaves the tool out; with a login (even an expired one, which the
    /// first call refreshes) it is offered.
    #[test]
    fn the_tool_is_unavailable_without_a_login() {
        let dir = tempfile::tempdir().unwrap();
        let tool = codex_answer(Ok(reqwest::Client::new()), dir.path());
        assert_eq!(
            tool.unavailable().as_deref(),
            Some("not configured on this machine (no OpenAI Codex login)")
        );
        std::fs::write(
            dir.path().join("auth.json"),
            json!({
                "openai-codex": {
                    "type": "oauth",
                    "access": "a",
                    "refresh": "r",
                    "expires": 0,
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(tool.unavailable(), None, "an expired login is offered: it refreshes");
        // An API key under the provider is not the OAuth login the tool asks with.
        std::fs::write(
            dir.path().join("auth.json"),
            json!({"openai-codex": {"type": "api_key", "access": "a", "refresh": "r", "expires": 0}}).to_string(),
        )
        .unwrap();
        assert!(tool.unavailable().is_some());
    }

    #[test]
    fn failure_wording_keeps_cancel_and_timeout() {
        assert_eq!(failure(&SearchError::Cancelled), "codex_answer was cancelled");
        assert_eq!(failure(&SearchError::Timeout), "codex_answer timed out");
        assert_eq!(
            failure(&SearchError::Unavailable("no login".into())),
            "codex_answer: unavailable: no login"
        );
    }

    /// The output: the answer, then a `Sources` list with one line per page, and the same pages as UI details.
    #[test]
    fn output_lists_the_answer_and_its_sources() {
        let answer = codex::Answer {
            text: "The answer.".to_owned(),
            sources: vec![codex::Source {
                title: "Example".to_owned(),
                url: "https://example.com/a".to_owned(),
            }],
            model: "gpt-5.2-codex".to_owned(),
            secs: 3.4,
        };
        let out = CodexAnswer::output(&answer, "why?");
        assert_eq!(
            spidair_types::blocks_text(&out.content),
            "The answer.\n\nSources:\n- Example - https://example.com/a"
        );
        assert!(!out.is_error);
        let details = out.details.unwrap_or_default();
        assert_eq!(details["query"], "why?");
        assert_eq!(details["model"], "gpt-5.2-codex");
        assert_eq!(details["sources"][0]["url"], "https://example.com/a");
    }

    /// An answer without a page still reads as an answer.
    #[test]
    fn an_answer_without_sources_has_no_sources_section() {
        let answer = codex::Answer {
            text: "Just this.".to_owned(),
            sources: Vec::new(),
            model: "m".to_owned(),
            secs: 0.0,
        };
        assert_eq!(
            spidair_types::blocks_text(&CodexAnswer::output(&answer, "q").content),
            "Just this."
        );
    }
}
