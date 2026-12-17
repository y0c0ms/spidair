//! Demo and measurement driver for `spidair-subagents`.
//!
//! * `child` — a minimal Rust RPC child on stdin/stdout JSON lines: `prompt` answers with `message_end` (text
//!   `done: <prompt>`, usage) and `agent_end`; the prompt `ask` calls `contact_supervisor` first, so the run waits.
//!   `get_state` gets a response line. Exits on EOF. It is the floor of a Rust child until `spidair --mode rpc` exists.
//! * `run [--child-command CMD] [--agent-dir DIR] [--model M] [--async] (--task T | --tasks T.. | --chain T..)` —
//!   calls the `subagent` tool like an agent would and prints each progress tree and the result.
//! * `bench N [--child-command CMD]` (hidden) — N times spawn a child, prompt it and wait for idle; prints the median
//!   and p90 in ms and the `VmRSS` of one idle child.
//! * `hold N [--child-command CMD] [--runner]` (hidden) — keeps N idle children alive and prints the parent's `VmRSS`
//!   before and after. `--runner` launches them through the `Runner` with task `ask` (status waiting).
//!
//! `--child-command` is split on whitespace (default: this example's `child` mode). Runs: `~/works/subagents-measure/runs`.

use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{Value, json};
use spidair_subagents::child::{Child, command_for};
use spidair_subagents::runner::{LaunchRequest, Runner};
use spidair_subagents::settings::Settings;
use spidair_subagents::tool::SubagentTool;
use spidair_subagents::{ChildEvent, RunStatus, agents};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolUpdates, blocks_text};

type Res<T> = Result<T, Box<dyn Error>>;

/// Parsed command line options (everything after the mode).
#[derive(Default)]
struct Opts {
    child_command: Vec<String>,
    agent_dirs: Vec<PathBuf>,
    model: Option<String>,
    background: bool,
    runner: bool,
    /// `task`, `tasks` or `chain`, with the texts given.
    shape: Option<(String, Vec<String>)>,
    count: usize,
}

fn parse(args: &[String]) -> Res<Opts> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--child-command" => o.child_command = value()?.split_whitespace().map(str::to_owned).collect(),
            "--agent-dir" => o.agent_dirs.push(value()?.into()),
            "--model" => o.model = Some(value()?),
            "--async" => o.background = true,
            "--runner" => o.runner = true,
            "--task" | "--tasks" | "--chain" => o.shape.get_or_insert((arg[2..].to_owned(), vec![])).1.push(value()?),
            n => o.count = n.parse().map_err(|_| format!("unknown argument {n}"))?,
        }
    }
    if o.child_command.is_empty() {
        o.child_command = vec![std::env::current_exe()?.to_string_lossy().into_owned(), "child".into()];
    }
    Ok(o)
}

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((mode, rest)) = args.split_first() else {
        return Err("usage: subagents_demo child | run ... | bench N | hold N (see the file header)".into());
    };
    let rt = || tokio::runtime::Builder::new_current_thread().enable_all().build();
    let (rt, opts) = match mode.as_str() {
        "child" => return child(),
        _ => (rt()?, parse(rest)?),
    };
    match mode.as_str() {
        "run" => rt.block_on(run(opts)),
        "bench" => rt.block_on(bench(&opts)),
        "hold" => rt.block_on(hold(&opts)),
        m => Err(format!("unknown mode {m}").into()),
    }
}

/// The minimal RPC child, with blocking std I/O (the crate's tokio has no `io-std` feature; lines are all it needs).
fn child() -> Res<()> {
    use std::io::{BufRead as _, Write as _};
    let mut out = std::io::stdout().lock();
    let mut send = |v: Value| writeln!(out, "{v}").and_then(|()| out.flush());
    for line in std::io::stdin().lock().lines() {
        let cmd: Value = serde_json::from_str(&line?)?;
        let id = &cmd["id"];
        match cmd["type"].as_str().unwrap_or_default() {
            "prompt" => {
                let task = cmd["message"].as_str().unwrap_or_default();
                send(json!({"type": "response", "id": id, "command": "prompt", "success": true}))?;
                if task == "ask" {
                    let args = json!({"reason": "need_decision", "message": "left or right?"});
                    send(json!({"type": "tool_execution_start", "toolName": "contact_supervisor", "args": args}))?;
                }
                let msg = json!({"role": "assistant", "content": [{"type": "text", "text": format!("done: {task}")}],
                                 "usage": {"totalTokens": 12}, "stopReason": "stop"});
                send(json!({"type": "message_end", "message": msg}))?;
                send(json!({"type": "agent_end", "messages": [msg]}))?;
            }
            t => {
                let data = (t == "get_state").then(|| json!({"isStreaming": false, "messageCount": 0}));
                send(json!({"type": "response", "id": id, "command": t, "success": true, "data": data}))?;
            }
        }
    }
    Ok(())
}

/// Calls the `subagent` tool and prints the progress trees and the result.
async fn run(o: Opts) -> Res<()> {
    let (shape, texts) = o.shape.ok_or("give --task, --tasks or --chain")?;
    let mut args = match shape.as_str() {
        "task" => json!({"task": texts.join(" ")}),
        _ => json!({ shape: texts.iter().map(|t| json!({"task": t})).collect::<Vec<_>>() }),
    };
    args["async"] = json!(o.background);
    args["model"] = json!(o.model);
    let repo_agents = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../config/agents");
    let (defs, errors) = agents::discover(&[vec![repo_agents], o.agent_dirs].concat());
    for e in errors {
        eprintln!("agent file skipped: {e}");
    }
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    println!("agents: {}", names.join(" "));
    let settings = Settings::from_json(&json!({ "childCommand": o.child_command }));
    let tool = SubagentTool::new(Runner::new(
        settings,
        defs,
        runs_dir()?,
        std::env::current_dir()?,
        0,
        None,
    ));
    let (updates, mut rx) = ToolUpdates::channel();
    let ctx = ToolContext {
        cwd: std::env::current_dir()?,
        updates,
        ..ToolContext::default()
    };
    println!("subagent {args}");
    let started = Instant::now();
    let printer = tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            println!("--- progress\n{}", blocks_text(&update.content).trim_end());
        }
    });
    let out = match tool.execute("call-1".into(), args, ctx).await? {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => {
            println!("--- receipt ({} ms)\n{}", started.elapsed().as_millis(), job.receipt);
            job.result.await?
        }
    };
    printer.await?;
    let (state, ms) = (if out.is_error { "error" } else { "ok" }, started.elapsed().as_millis());
    println!("--- result {state} ({ms} ms)\n{}", blocks_text(&out.content));
    Ok(())
}

fn runs_dir() -> Res<PathBuf> {
    Ok(PathBuf::from(std::env::var("HOME")?).join("build/subagents-measure/runs"))
}

/// Spawns, prompts and stops `count` children one after the other; prints spawn-to-idle times and one idle RSS.
async fn bench(o: &Opts) -> Res<()> {
    let mut ms = Vec::new();
    let mut child_kb = 0;
    for i in 0..o.count.max(1) {
        let start = Instant::now();
        let (child, idle) = idle_child(o, "hi").await?;
        ms.push(start.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            child_kb = rss_kb(&child.pid().to_string())?;
            println!("first idle event: {idle:?}");
        }
        child.stop().await;
    }
    ms.sort_by(f64::total_cmp);
    let pick = |p: usize| ms[(ms.len() * p).div_ceil(100).max(1) - 1];
    let (n, p50, p90, mb) = (ms.len(), pick(50), pick(90), f64::from(child_kb) / 1024.0);
    println!("n={n} median={p50:.1}ms p90={p90:.1}ms child_rss={mb:.1}MB");
    Ok(())
}

/// Starts a child for the default agent, sends `prompt` and waits for the first `Idle` (or `Exited`) event.
async fn idle_child(o: &Opts, prompt: &str) -> Res<(Child, Option<ChildEvent>)> {
    let cwd = std::env::current_dir()?;
    let session = std::env::temp_dir().join(format!("spidair-demo-{}.jsonl", std::process::id()));
    let cmd = command_for(
        &o.child_command,
        &agents::delegate(),
        o.model.as_deref(),
        None,
        &cwd,
        vec![],
        &session,
    )?;
    let (child, mut rx) = Child::spawn(cmd, None).await?;
    child.prompt(prompt).await?;
    while let Some(e) = rx.recv().await {
        if matches!(e, ChildEvent::Idle { .. } | ChildEvent::Exited { .. }) {
            return Ok((child, Some(e)));
        }
    }
    Ok((child, None))
}

/// Keeps `count` idle children alive and prints the parent's RSS before and after, and the children's RSS.
async fn hold(o: &Opts) -> Res<()> {
    let before = rss_kb("self")?;
    if !o.runner {
        let mut children = Vec::new();
        for _ in 0..o.count {
            children.push(idle_child(o, "ask").await?.0);
        }
        return report(before, o.count);
    }
    let settings = Settings::from_json(&json!({ "childCommand": o.child_command, "maxActiveRuns": 0 }));
    let runner = Runner::new(settings, vec![], runs_dir()?, std::env::current_dir()?, 0, None);
    let req = LaunchRequest {
        agent: None,
        task: "ask".into(),
        cwd: std::env::current_dir()?,
        worktree: false,
        model: o.model.clone(),
        thinking: None,
        budget: None,
    };
    let ids: Vec<_> = (0..o.count)
        .map(|_| runner.launch(req.clone()))
        .collect::<Result<_, _>>()?;
    for id in &ids {
        let seg = runner.wait(id).await?;
        if seg.status != RunStatus::Waiting {
            return Err(format!("{id} ended {:?}: {}", seg.status, seg.text).into());
        }
    }
    report(before, o.count)
}

/// Prints the parent RSS before/now, the per-child overhead and the children's total RSS.
fn report(before: u32, count: usize) -> Res<()> {
    let now = rss_kb("self")?;
    let me = std::process::id().to_string();
    let mut kids = 0;
    for entry in std::fs::read_dir("/proc")?.flatten() {
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        let ppid = stat.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1));
        if ppid == Some(me.as_str()) {
            kids += rss_kb(&entry.file_name().to_string_lossy())?;
        }
    }
    let mb = |kb: u32| f64::from(kb) / 1024.0;
    let per = mb(now.saturating_sub(before)) / f64::from(u32::try_from(count.max(1))?);
    let (before, now, kids) = (mb(before), mb(now), mb(kids));
    println!("parent_rss_before={before:.1}MB parent_rss={now:.1}MB per_child_parent={per:.2}MB kids_rss={kids:.1}MB");
    Ok(())
}

/// `VmRSS` in kB of `/proc/<pid>`.
fn rss_kb(pid: &str) -> Res<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).ok_or("no VmRSS")?;
    Ok(line.split_whitespace().nth(1).ok_or("bad VmRSS")?.parse()?)
}
