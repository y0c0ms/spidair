//! Demo: `cargo run -p spidair-search --example search -- web|answer|repos|fetch "<text>"`.
//!
//! Loads the real settings (`~/.config/spidair/agent`, env), calls the tool through the `Tool` trait, prints the
//! receipt, waits for the job and prints the result and the elapsed time.

use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;
use spidair_search::{SearchConfig, tools};
use spidair_types::{ToolContext, ToolOutcome, blocks_text};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [kind, text] = args.as_slice() else {
        return Err("usage: search web|answer|repos|fetch \"<text>\"".into());
    };
    let home = PathBuf::from(std::env::var("HOME")?);
    let cfg = SearchConfig::load(&home.join(".config/spidair/agent"), |k| std::env::var(k).ok());
    println!("searxng: {}", cfg.searxng_url);
    let tools = tools(cfg);
    let (name, call_args) = match kind.as_str() {
        "fetch" => ("fetch_content", json!({ "url": text })),
        mode => ("web_search", json!({ "query": text, "mode": mode })),
    };
    let tool = tools
        .iter()
        .find(|t| t.definition().name == name)
        .ok_or("tool missing")?;
    let started = Instant::now();
    let out = match tool.execute("demo".into(), call_args, ToolContext::default()).await? {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => {
            println!("receipt ({:.3} s): {}", started.elapsed().as_secs_f64(), job.receipt);
            job.result.await?
        }
    };
    println!("{}", blocks_text(&out.content));
    println!(
        "--- {} in {:.2} s{}",
        name,
        started.elapsed().as_secs_f64(),
        if out.is_error { " (error)" } else { "" }
    );
    Ok(())
}
