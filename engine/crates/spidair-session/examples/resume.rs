//! Resume measurement: `cargo run --release -p spidair-session --example resume -- <session.jsonl>` opens the
//! session, builds the context and prints the times; with `--json` after the path it also prints the context as
//! JSON (compare with `node tests/pi_context.mjs <session.jsonl>`).

use std::path::PathBuf;
use std::time::Instant;

fn main() -> spidair_types::Result<()> {
    let path: PathBuf = std::env::args_os()
        .nth(1)
        .ok_or_else(|| spidair_types::Error::Config("usage: resume <session.jsonl>".into()))?
        .into();
    let t0 = Instant::now();
    let session = spidair_session::Session::open(&path)?;
    let t1 = Instant::now();
    let context = session.build_context()?;
    let t2 = Instant::now();
    eprintln!(
        "open {:.1} ms, build_context {:.1} ms, open+build_context {:.1} ms, {} entries, {} messages",
        (t1 - t0).as_secs_f64() * 1e3,
        (t2 - t1).as_secs_f64() * 1e3,
        (t2 - t0).as_secs_f64() * 1e3,
        session.len(),
        context.messages.len()
    );
    if std::env::args().nth(2).as_deref() == Some("--json") {
        println!("{}", serde_json::to_string(&context)?);
    }
    Ok(())
}
