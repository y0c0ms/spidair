//! `new_session` over rpc: the checkpoints and the loaded tools move to the new session.

use clap::Parser;
use spidair::config::{AgentDir, Config, Env};
use spidair_session::Session;

use super::*;

const MODELS_JSON: &str = r#"{"providers": {
    "anth": {"baseUrl": "http://127.0.0.1:9", "api": "anthropic-messages", "apiKey": "test-key",
             "models": [{"id": "claude-test", "name": "Claude test", "contextWindow": 200000}]}}}"#;

#[test]
fn a_new_session_gets_its_own_checkpoints_and_none_of_the_old_loads() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("models.json"), MODELS_JSON).expect("models.json");
    let env = Env::fixed(std::iter::empty::<(&str, &str)>());
    let config = Config::load(AgentDir::new(dir.path()), env.clone()).expect("config");
    let first = dir.path().join("s1.jsonl").display().to_string();
    let args = Args::try_parse_from(["spidair", "--session", first.as_str()]).expect("args");
    let built = crate::setup::build(&args, &config, dir.path(), Vec::new(), &env).expect("build");
    let (agent, rewind) = (built.agent, built.rewind.expect("checkpoints"));
    let shared = built.session.expect("a session");
    let registry = agent.config().lazy_tools.expect("a registry");
    registry.restore(&["vcc_recall"]);
    assert!(
        registry.loaded_bundles().contains(&"vcc_recall".to_owned()),
        "loaded in the first session"
    );

    // `new_session` puts a new session in place.
    let fresh = Session::create(dir.path(), dir.path()).expect("new session");
    let fresh_dir = fresh.path().with_extension("");
    *lock(&shared) = fresh;
    follow_session_state(Some(&rewind), Some(&shared), &agent, dir.path());

    rewind
        .store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .begin_turn("a prompt of the new session")
        .expect("turn");
    assert!(fresh_dir.join("checkpoints").is_dir(), "the turn is the new session's");
    assert!(
        !registry.loaded_bundles().contains(&"vcc_recall".to_owned()),
        "the new session loaded nothing: {:?}",
        registry.loaded_bundles()
    );
}
