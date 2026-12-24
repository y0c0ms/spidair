//! Replays every recorded compaction point of session copies with `compact()` and compares against pi-vcc.
//!
//! `cargo run --release -p spidair-compact --example replay -- [--baseline vcc.json] [--json out.json] <session.jsonl>...`
//!
//! The recall index is written next to each session (`<file>.recall`), so pass COPIES (e.g. under
//! `~/works/vcc-replay/`), never the live session directories. Reports hold numbers only. See
//! docs/engine/VCC-REPLAY.md.

#[path = "../tests/common/mod.rs"]
mod common;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};

use common::recall::{self, Recall};
use common::replay::{self, Baseline, Report};
use common::report::{median_max, table};
use common::session::Session;

/// Directories of live sessions; the replay refuses them (the index would be written there).
const LIVE: [&str; 3] = [
    "/.config/spidair/agent/sessions",
    "/.pi/agent/sessions",
    "/.omp/agent/sessions",
];

struct Args {
    baseline: Option<PathBuf>,
    json: Option<PathBuf>,
    sessions: Vec<PathBuf>,
}

fn args() -> Result<Args, Box<dyn Error>> {
    let mut a = Args {
        baseline: None,
        json: None,
        sessions: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--baseline" => a.baseline = it.next().map(PathBuf::from),
            "--json" => a.json = it.next().map(PathBuf::from),
            _ => a.sessions.push(PathBuf::from(x)),
        }
    }
    if a.sessions.is_empty() {
        return Err("usage: replay [--baseline vcc.json] [--json out.json] <session.jsonl>...".into());
    }
    Ok(a)
}

/// Baseline points per session file name.
type Baselines = Vec<(String, Vec<Baseline>)>;

/// Reads the vcc-baseline.mjs output (`[{session, points: [...]}]`).
fn baselines(path: &Path) -> Result<Baselines, Box<dyn Error>> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let sessions = v.as_array().cloned().unwrap_or_else(|| vec![v]);
    let point = |p: &Value| Baseline {
        line: p["line"].as_u64().unwrap_or(u64::MAX),
        dropped: p["dropped"].as_u64().and_then(|d| usize::try_from(d).ok()).unwrap_or(0),
        summary: p["summary"].as_str().unwrap_or("").to_owned(),
        ms: p["ms"].as_f64().unwrap_or(0.0),
        error: p["error"].as_str().map(str::to_owned),
        foreign: p["foreign"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| Some((usize::try_from(f[0].as_u64()?).ok()?, f[1].as_str()?.to_owned())))
            .collect(),
    };
    Ok(sessions
        .iter()
        .map(|s| {
            let name = file_name(Path::new(s["session"].as_str().unwrap_or("")));
            (name, s["points"].as_array().into_iter().flatten().map(point).collect())
        })
        .collect())
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn main() -> Result<(), Box<dyn Error>> {
    let a = args()?;
    let base = a.baseline.as_deref().map(baselines).transpose()?;
    let mut done: Vec<(Report, Recall)> = Vec::new();
    for path in &a.sessions {
        let abs = std::fs::canonicalize(path)?;
        if LIVE.iter().any(|l| abs.to_string_lossy().contains(l)) {
            return Err(format!("{}: a live session; replay a copy", path.display()).into());
        }
        let name = file_name(path);
        let start = Instant::now();
        let session = Session::load(&abs)?;
        let loaded = start.elapsed();
        let points = base.as_ref().map(|b| {
            b.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, p)| p.as_slice())
                .unwrap_or_default()
        });
        let report = replay::run(&session, &name, points)?;
        let replayed = start.elapsed();
        let rc = recall::run(&session, &recall::sample(&session))?;
        eprintln!(
            "{name}: load {:.1}s, replay {:.1}s, recall {:.1}s",
            loaded.as_secs_f64(),
            replayed.saturating_sub(loaded).as_secs_f64(),
            start.elapsed().saturating_sub(replayed).as_secs_f64()
        );
        done.push((report, rc));
    }
    print!("{}", table(&done));
    if let Some(out) = a.json {
        std::fs::write(out, serde_json::to_string_pretty(&to_json(&done))?)?;
    }
    Ok(())
}

/// Numbers only (no summary text).
fn to_json(done: &[(Report, Recall)]) -> Value {
    let score = |s: &replay::Score| {
        json!({
            "points": s.points, "newest": s.newest, "older": s.older, "reread": s.reread,
            "rereadReadOnly": s.reread_ro, "lookups": s.lookups, "todo": s.todo, "decisions": s.decisions,
            "headings": s.headings, "constraints": s.constraints, "failures": s.failures,
            "tokensMedianMax": median_max(&s.tokens.iter().map(|&t| f64::from(u32::try_from(t).unwrap_or(u32::MAX))).collect::<Vec<_>>()),
            "msMedianMax": median_max(&s.ms),
        })
    };
    let sessions: Vec<Value> = done
        .iter()
        .map(|(r, rc)| {
            json!({
                "session": r.name, "bytes": r.bytes, "entries": r.entries, "compactions": r.compactions,
                "seeds": r.seeds, "matched": r.matched, "mismatched": r.mismatched, "unparsed": r.unparsed, "badBash": r.bad_bash,
                "ours": score(&r.ours), "vcc": r.vcc.as_ref().map(score),
                "recall": {"targets": rc.targets, "hits": rc.hits, "msMedianMax": median_max(&rc.ms), "openMs": rc.open_ms},
            })
        })
        .collect();
    json!({ "sessions": sessions })
}
