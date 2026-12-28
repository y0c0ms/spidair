//! Opt-in live check against the real network: `SPIDAIR_LIVE_SEARCH=1 cargo nextest run -p spidair-search live`.

use std::path::PathBuf;

use serde_json::json;
use spidair_search::{SearchConfig, tools};
use spidair_types::{ToolContext, ToolOutcome, blocks_text};

#[tokio::test]
async fn live_web_search_and_fetch() {
    if std::env::var("SPIDAIR_LIVE_SEARCH").as_deref() != Ok("1") {
        eprintln!("skipped: set SPIDAIR_LIVE_SEARCH=1");
        return;
    }
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let cfg = SearchConfig::load(&home.join(".config/spidair/agent"), |k| std::env::var(k).ok());
    let tools = tools(cfg);
    let (web, fetch) = (&tools[0], &tools[1]);

    let ToolOutcome::Pending(job) = web
        .execute(
            "c1".into(),
            json!({"query": "rust html to markdown crate"}),
            ToolContext::default(),
        )
        .await
        .unwrap()
    else {
        panic!("web_search must run in the background");
    };
    let out = job.result.await.unwrap();
    let text = blocks_text(&out.content);
    assert!(!out.is_error, "{text}");
    let first_url = out.details.unwrap()["hits"][0]["url"].as_str().unwrap().to_owned();

    let ToolOutcome::Done(page) = fetch
        .execute(
            "c2".into(),
            json!({"url": "https://docs.rs/htmd", "max_chars": 4000}),
            ToolContext::default(),
        )
        .await
        .unwrap()
    else {
        panic!("fetch_content runs inline");
    };
    let text = blocks_text(&page.content);
    assert!(!page.is_error, "{text}");
    assert!(text.to_lowercase().contains("markdown"), "{text}");
    eprintln!("first hit {first_url}; fetched {} chars", text.len());
}
