//! Opt-in live check against the Codex backend: `SPIDAIR_LIVE_CODEX=1 cargo nextest run -p spidair-search codex`.
//!
//! It asks the real `https://chatgpt.com/backend-api/codex/responses` with the `openai-codex` login of the agent
//! `auth.json` (Pi's `/login`, provider openai-codex; a `ChatGPT` subscription, no API key), so it spends the
//! subscription's quota. Nothing here prints a token.

use std::path::PathBuf;

use serde_json::json;
use spidair_search::{SearchConfig, tools};
use spidair_types::{ToolContext, ToolOutcome, blocks_text};

#[tokio::test]
async fn live_codex_answer_cites_its_pages() {
    if std::env::var("SPIDAIR_LIVE_CODEX").as_deref() != Ok("1") {
        eprintln!("skipped: set SPIDAIR_LIVE_CODEX=1 (and log in to openai-codex in Pi)");
        return;
    }
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let cfg = SearchConfig::load(&home.join(".config/spidair/agent"), |k| std::env::var(k).ok());
    let tool = tools(cfg)
        .into_iter()
        .find(|t| t.definition().name == "codex_answer")
        .expect("codex_answer is registered");
    let ToolOutcome::Done(out) = tool
        .execute(
            "c1".into(),
            json!({"query": "which Rust version is the current stable release?"}),
            ToolContext::default(),
        )
        .await
        .unwrap()
    else {
        panic!("codex_answer answers in one call");
    };
    let text = blocks_text(&out.content);
    assert!(!out.is_error, "{text}");
    let sources = out
        .details
        .as_ref()
        .and_then(|details| details["sources"].as_array())
        .cloned()
        .unwrap_or_default();
    eprintln!(
        "{} source(s), model {:?}\n{text}",
        sources.len(),
        out.details.unwrap_or_default()["model"]
    );
    assert!(
        !sources.is_empty(),
        "an answer from a web search cites its pages: {text}"
    );
    assert!(text.contains("\n\nSources:"), "the reply lists the sources: {text}");
}
