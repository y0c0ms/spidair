//! Gemini pool benchmark, the Rust twin of `.cache/tmp/gemini/pool.mjs` (same questions, same JSON fields).
//!
//! `cargo run --release -p spidair-search --features gemini --example gemini_bench -- <tabs> <questions>`
//! Asks live Google Gemini: space runs ~30 s apart and stop when it answers with a limit.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use spidair_search::SearchConfig;
use spidair_search::gemini::GeminiPool;
use spidair_types::CancelToken;

const TOPICS: [&str; 16] = [
    "terminal animations in Rust",
    "ANSI escape parsing in Rust",
    "SSE parsing in JavaScript",
    "PDF text extraction in Python",
    "terminal UIs in Go",
    "fuzzy matching in Rust",
    "git operations in Rust",
    "markdown to ANSI in JavaScript",
    "TOML parsing in Rust",
    "HTTP retries in Node",
    "file watching in Rust",
    "diffing text in JavaScript",
    "SQLite in Rust",
    "YAML in Go",
    "rate limiting in Node",
    "JSON schema validation in Rust",
];

/// RSS in MB of `root` and all its descendants (same sum as pool.mjs).
fn tree_rss_mb(root: u32) -> f64 {
    let mut kids: HashMap<String, Vec<String>> = HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else {
            continue;
        };
        if let Some(ppid) = rest.split(' ').nth(1) {
            kids.entry(ppid.to_owned()).or_default().push(pid);
        }
    }
    let mut kb = 0.0;
    let mut todo = vec![root.to_string()];
    while let Some(p) = todo.pop() {
        let status = std::fs::read_to_string(format!("/proc/{p}/status")).unwrap_or_default();
        if let Some(line) = status.lines().find(|l| l.starts_with("VmRSS:")) {
            kb += line
                .split_whitespace()
                .nth(1)
                .and_then(|n| n.parse::<f64>().ok())
                .unwrap_or(0.0);
        }
        todo.extend(kids.remove(&p).unwrap_or_default());
    }
    kb / 1024.0
}

/// Samples the RSS of `pid`'s process tree every 500 ms into `peak` (f64 bits) until `stop`.
fn spawn_sampler(pid: u32, peak: Arc<AtomicU64>, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            // Bits of non-negative floats order like the floats.
            peak.fetch_max(tree_rss_mb(pid).to_bits(), Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(500));
        }
    })
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<usize>().unwrap_or(1));
    let tabs = args.next().unwrap_or(4);
    let questions = args.next().unwrap_or(tabs);
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let mut cfg = SearchConfig::load(&home.join(".config/spidair/agent"), |k| std::env::var(k).ok());
    cfg.gemini_tabs = tabs;
    let pool = GeminiPool::new(&cfg);
    let t0 = Instant::now();
    if let Err(e) = pool.warm().await {
        eprintln!("warm failed: {e}");
        return;
    }
    let warm_secs = t0.elapsed().as_secs_f64();
    let pid = pool.bench_stats().0.unwrap_or(0);
    let warm_mb = tree_rss_mb(pid);
    let peak = Arc::new(AtomicU64::new(warm_mb.to_bits()));
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = spawn_sampler(pid, Arc::clone(&peak), Arc::clone(&stop));
    let cancel = CancelToken::new();
    let asks = (0..questions).map(|i| {
        let q = format!(
            "Name one MIT or Apache licensed library for {}. One line, name and repo URL.",
            TOPICS[i % TOPICS.len()]
        );
        let (pool, cancel) = (&pool, &cancel);
        async move { pool.ask(&q, cancel).await }
    });
    let results = futures::future::join_all(asks).await;
    let total_secs = t0.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    let (_, active_tabs, timings) = pool.bench_stats();
    pool.shutdown().await;
    let statuses: BTreeSet<String> = results
        .iter()
        .map(|r| r.as_ref().map_or_else(ToString::to_string, |_| "ok".into()))
        .collect();
    let sample: Vec<String> = results
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .take(2)
        .map(|a| {
            a.text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(70)
                .collect()
        })
        .collect();
    let out = serde_json::json!({
        "tabs": tabs,
        "questions": questions,
        "warmSecs": round2(warm_secs),
        "warmMb": warm_mb.round(),
        "peakMb": f64::from_bits(peak.load(Ordering::Relaxed)).round(),
        "totalSecs": round2(total_secs),
        "medianSecsPerQ": round2(median(timings.iter().map(|t| t[0] + t[1]).collect())),
        "medianGeminiSecs": round2(median(timings.iter().map(|t| t[1]).collect())),
        "medianLoadSecs": round2(median(timings.iter().map(|t| t[0]).collect())),
        "ok": results.iter().filter(|r| r.is_ok()).count(),
        "statuses": statuses,
        "activeTabsAtEnd": active_tabs,
        "sample": sample,
    });
    println!("{out}");
}
