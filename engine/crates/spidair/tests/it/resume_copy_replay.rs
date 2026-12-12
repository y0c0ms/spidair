//! The operator's session, copied and resumed by the real binary (in the interactive rpc mode the session ran in): a resume, a
//! compaction and a tool load after the resume,
//! each request checked by the Anthropic mock (its request shape and the prompt-cache invariant). The file is the operator's
//! 100 MB session, so the test is `#[ignore]` and reads the copy named by `SPIDAIR_REPLAY_SESSION`; run it with
//! `SPIDAIR_REPLAY_SESSION=<copy> TMPDIR=<disk with 1 GB free> eb cargo nextest run -p spidair --features gemini --test it
//! --run-ignored only the_operator_session_copy_resumes_compacts_and_loads_without_a_refused_body`.
//! The original session is never written: the test copies it into its own temp dir first.

use std::path::PathBuf;

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::support::resume::{Env, RpcStep};

/// The model the operator's session ends on (its last `model_change`): resuming on another would be a model switch.
const SESSION_MODEL: &str = "claude-opus-5-5";

#[ignore = "needs the operator's session copy: SPIDAIR_REPLAY_SESSION=<path to a copy>"]
#[tokio::test]
async fn the_operator_session_copy_resumes_compacts_and_loads_without_a_refused_body() {
    let Some(source) = std::env::var_os("SPIDAIR_REPLAY_SESSION").map(PathBuf::from) else {
        panic!("SPIDAIR_REPLAY_SESSION names the copy of the operator's session");
    };
    let env = Env::with_model(
        vec![
            // process A (rpc): a prompt after the restart, a compaction (it sends no model request in this engine), a prompt
            // that loads `describe_image`, one more turn
            Reply::Text("resumed".into()),
            Reply::ToolUse {
                id: "toolu_describe".into(),
                name: "enable_tools".into(),
                input: json!({"bundle": "describe_image"}),
                then_text: "loaded".into(),
            },
            Reply::Text("kept going".into()),
            // process B (rpc, the mode the session ran in: a print run cannot serve `ask_user`, a bundle this session loaded):
            // a resume of what A wrote
            Reply::Text("again".into()),
        ],
        SESSION_MODEL,
    )
    .await;
    let session = env.path("session.jsonl");
    if let Err(error) = std::fs::copy(&source, &session) {
        panic!("copying the session: {error}");
    }
    let mock = &env.mock;
    env.rpc(
        &session,
        vec![
            RpcStep::Prompt("continue after the restart".into()),
            RpcStep::Compact,
            RpcStep::Prompt("describe the attached picture".into()),
            RpcStep::Prompt("keep going".into()),
        ],
        |index| {
            if index == 1 {
                // the compaction rewrites the history: the next request is the one declared move
                mock.expect_bust("compaction");
            }
        },
    )
    .await;
    env.rpc(&session, vec![RpcStep::Prompt("and again".into())], |_| {})
        .await;
    let requests = env.mock.requests();
    assert_eq!(
        requests.len(),
        5,
        "A: a prompt; the load and its reply; one more turn (the compaction sends none). B: one request"
    );
    let after_load = requests[2].to_string();
    assert!(
        after_load.contains("\"tool_addition\"") && after_load.contains("\"describe_image\""),
        "the load after the resume is declared as a tool addition: {after_load}"
    );
    assert!(
        env.mock.cache_violations().is_empty(),
        "{:?}",
        env.mock.cache_violations()
    );
}
