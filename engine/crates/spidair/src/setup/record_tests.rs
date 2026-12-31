//! The model and level a start records in a resumed session: only once the start can no longer be refused.

use clap::Parser;
use spidair::config::{AgentDir, Config, Env};

use super::*;

const MODELS_JSON: &str = r#"{"providers": {
    "anth": {"baseUrl": "http://127.0.0.1:9", "api": "anthropic-messages", "apiKey": "test-key",
             "models": [{"id": "claude-test", "name": "Claude test", "contextWindow": 200000},
                        {"id": "claude-other", "name": "Claude other", "contextWindow": 200000}]}}}"#;

const SESSION: &str = concat!(
    r#"{"type":"session","version":3,"id":"r1","timestamp":"2026-12-04T10:00:00.000Z","cwd":"/work"}"#,
    "\n",
    r#"{"type":"model_change","id":"c1","parentId":null,"timestamp":"2026-12-04T10:00:00.000Z","provider":"anth","modelId":"claude-test"}"#,
    "\n",
    r#"{"type":"message","id":"m1","parentId":"c1","timestamp":"2026-12-04T10:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"hello"}],"timestamp":1}}"#,
    "\n",
);

/// Builds a start that resumes the session in `dir` with `args` after the `--session` pair.
fn resume(dir: &Path, args: &[&str]) -> Result<Built> {
    std::fs::write(dir.join("models.json"), MODELS_JSON).expect("models.json");
    let env = Env::fixed(std::iter::empty::<(&str, &str)>());
    let config = Config::load(AgentDir::new(dir), env.clone()).expect("config");
    let path = dir.join("s.jsonl").display().to_string();
    let all = ["spidair", "--session", path.as_str()]
        .into_iter()
        .chain(args.iter().copied());
    let args = Args::try_parse_from(all).expect("args");
    build(&args, &config, dir, Vec::new(), &env)
}

#[test]
fn a_refused_start_leaves_the_resumed_session_unchanged() {
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("s.jsonl");
    std::fs::write(&file, SESSION).expect("session file");
    let refused = resume(dir.path(), &["--model", "anth/claude-other", "--tools", "teleport"]);
    assert!(refused.is_err(), "an unknown tool refuses the start");
    assert_eq!(
        std::fs::read_to_string(&file).expect("session file"),
        SESSION,
        "the refused start recorded nothing"
    );
    // A start that goes through records its model.
    let built = resume(dir.path(), &["--model", "anth/claude-other"]).expect("build");
    drop(built);
    let after = std::fs::read_to_string(&file).expect("session file");
    assert!(after.contains(r#""modelId":"claude-other""#), "{after}");
}
