//! Opt-in live test against gemini.google.com: `SPIDAIR_LIVE_GEMINI=1 cargo nextest run -p spidair-search --test gemini_live`.

use spidair_search::SearchConfig;
use spidair_search::gemini::GeminiPool;
use spidair_search::repos::{parse_repos, repos_prompt};
use spidair_types::CancelToken;

#[tokio::test(flavor = "multi_thread")]
async fn live_gemini_lists_repos() {
    if std::env::var("SPIDAIR_LIVE_GEMINI").as_deref() != Ok("1") {
        eprintln!("note: set SPIDAIR_LIVE_GEMINI=1 to ask the real Gemini");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = SearchConfig::load(dir.path(), |k| std::env::var(k).ok());
    cfg.gemini_tabs = 1;
    let pool = GeminiPool::new(&cfg);
    let cancel = CancelToken::new();
    let answer = pool
        .ask(&repos_prompt("parse TOML files in Rust"), &cancel)
        .await
        .unwrap();
    let repos = parse_repos(&answer.text);
    eprintln!("{:.1} s, {} repos: {repos:?}", answer.secs, repos.len());
    assert!(!repos.is_empty(), "answer: {}", answer.text);
    let again = pool
        .ask(&repos_prompt("parse TOML files in Rust"), &cancel)
        .await
        .unwrap();
    assert!(again.cached);
    pool.shutdown().await;
}
