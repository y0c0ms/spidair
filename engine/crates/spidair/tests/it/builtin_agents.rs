//! The pi-subagents built-in agents, end to end: the top-level model calls `subagent({agent: "worker"})` — and its
//! `developer` alias — and a child runs each time, while the `subagent` tool description it reads names the built-ins the
//! way the Node harness does. The model is the routed mock: the parent and the two children answer from the first word
//! of their task. Children are this same binary, started by the subagent runner. Unix only.

#![cfg(unix)]
use crate::support;

use serde_json::{Value, json};
use support::mock::{Reply, role, turns, user_text};
use support::{Env, depths, run_outputs, run_tree};

const PARENT: &str = "You are the parent. Delegate with the subagent tool.";

/// The top-level process: print mode with the JSON event stream, the subagent tool only.
const ARGS: &[&str] = &[
    "-p",
    "--mode",
    "json",
    "--tools",
    "subagent",
    "--no-session",
    "--no-context-files",
    "--no-skills",
    "--system-prompt",
    PARENT,
    "parent run the two halves",
];

/// The interactive profile: the subagent tool is not in the headless tool set.
const INTERACTIVE: &[(&str, &str)] = &[("SPIDAIR_PROFILE", "interactive")];

fn call(name: &str, input: &Value) -> Reply {
    Reply::ToolUse {
        name: name.into(),
        input: input.clone(),
    }
}

/// The parent starts two workers in one call, the second through the `developer` alias; each worker reports.
fn route(body: &Value) -> Reply {
    match role(body).as_str() {
        "parent" => match turns(body) {
            0 => call(
                "subagent",
                &json!({"tasks": [
                    {"agent": "worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-one do the first half"},
                    {"agent": "developer", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-two do the second half"}
                ]}),
            ),
            // Both reports come back as job results; the parent answers only then.
            _ if !(user_text(body).contains("ONE-REPORT") && user_text(body).contains("TWO-REPORT")) => {
                Reply::Text("PARENT-WAITING: the workers are still working".into())
            }
            _ => Reply::Text("PARENT-FINAL: both halves reported".into()),
        },
        "worker-one" => Reply::Text("ONE-REPORT: the first half is done".into()),
        "worker-two" => Reply::Text("TWO-REPORT: the second half is done".into()),
        other => Reply::Error {
            status: 400,
            body: format!("unrouted request for role {other:?}"),
        },
    }
}

/// The system prompt of a request, as text: the provider sends one string or a list of text blocks.
fn system(body: &Value) -> String {
    match &body["system"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The description of the tool `name` in a request, when the request offers it.
fn tool_description(body: &Value, name: &str) -> String {
    body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|t| t["name"] == name))
        .and_then(|t| t["description"].as_str())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_launches_a_builtin_worker_by_name_and_by_alias() {
    let env = Env::new(route, &json!({"mode": "lead"})).await;

    let fin = env.spidair_with(ARGS, INTERACTIVE);
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );
    assert!(
        fin.stdout.contains("PARENT-FINAL"),
        "final text missing: {}",
        fin.stdout
    );

    // Both calls ran: one run per half, each on the built-in worker, both done and both children of the parent.
    let runs = run_outputs(env.root.path());
    assert_eq!(runs.len(), 2, "runs: {runs:#?}");
    let tree = run_tree(&fin.stdout);
    let names: Vec<&str> = tree.iter().map(|n| n.agent.as_str()).collect();
    assert_eq!(names, ["worker", "worker"], "the alias landed on worker: {tree:?}");
    let depth = depths(&fin.stdout);
    for node in &tree {
        assert_eq!(depth.get(&node.id), Some(&1), "depths: {depth:?}");
    }
    for (marker, other) in [("ONE-REPORT", "TWO-REPORT"), ("TWO-REPORT", "ONE-REPORT")] {
        let found: Vec<_> = runs.iter().filter(|r| r.text.contains(marker)).collect();
        assert_eq!(found.len(), 1, "{marker}: {runs:#?}");
        assert_eq!(found[0].statuses, ["done"], "{marker}: {found:?}");
        assert!(!found[0].text.contains(other), "the halves got each other's report");
    }

    // The child ran the built-in's prompt, not an empty or a config one: the front matter's `systemPromptMode: replace`
    // put the vendored `worker.md` body in its system prompt, tagged as the active agent.
    let bodies = env.mock.requests();
    for half in ["worker-one", "worker-two"] {
        let body = bodies
            .iter()
            .find(|b| role(b) == half)
            .unwrap_or_else(|| panic!("the {half} child never asked"));
        let system = system(body);
        assert!(
            system.contains("<active_agent name=\"worker\"/>"),
            "{half} system prompt: {system}"
        );
        assert!(
            system.contains("You are `worker`: the implementation subagent."),
            "{half} did not get the vendored worker prompt: {system}"
        );
    }

    // What the model is shown: the tool description names every built-in the engine offers, with its aliases, so a call
    // by `worker` or `developer` needs no separate list call. Node names the same seven agents.
    let parent = bodies
        .iter()
        .find(|b| role(b) == "parent")
        .expect("the parent never asked");
    let description = tool_description(parent, "subagent");
    for line in [
        "- worker: Implementation agent for normal tasks and approved oracle handoffs \
         (aliases: developer, coder, implementer, develop)",
        "- scout: Fast codebase recon that returns compressed context for handoff",
        "- reviewer: Versatile review specialist for code diffs, plans, proposed solutions, codebase health, and \
         PR/issue validation",
        "- researcher: Autonomous web researcher — searches, evaluates, and synthesizes a focused research brief",
        "- oracle: High-context decision-consistency oracle that protects inherited state and prevents drift \
         (aliases: advisor)",
        "- delegate: Lightweight subagent that inherits the parent model with no default reads",
        "- evidence-auditor: Independent evidence reviewer for checking whether important research claims are \
         supported by their sources",
    ] {
        assert!(description.contains(line), "missing {line:?} in:\n{description}");
    }
    assert!(
        !description.contains("- claude-code") && !description.contains("- codex-exec"),
        "an agent the engine cannot run is not offered:\n{description}"
    );

    assert_eq!(env.leftover_processes(), Vec::<u32>::new(), "processes left behind");
}

/// A child's prompt cache lives 5 min; an agent file that says `cache: long` gets 1 h, for a worker that waits on its
/// builds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_has_the_cache_lifetime_its_agent_file_asks_for() {
    let route = |body: &Value| match (role(body).as_str(), turns(body)) {
        ("parent", 0) => call(
            "subagent",
            &json!({"tasks": [
                {"agent": "patient", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-one look"},
                {"agent": "quick", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-two look"}
            ]}),
        ),
        ("parent", _) => Reply::Text("PARENT-FINAL".into()),
        _ => Reply::Text("REPORT".into()),
    };
    let env = Env::new(route, &json!({"mode": "lead"})).await;
    for (name, cache) in [("patient", "cache: long\n"), ("quick", "")] {
        let md = format!("---\nname: {name}\ndescription: {name}\ntools: bash\n{cache}---\nYou are {name}.\n");
        std::fs::write(env.agent_dir.join("agents").join(format!("{name}.md")), md).unwrap();
    }

    let fin = env.spidair_with(ARGS, INTERACTIVE);
    assert!(
        fin.success,
        "spidair failed\nstderr: {}\nstdout: {}",
        fin.stderr, fin.stdout
    );

    let bodies = env.mock.requests();
    for (child, long) in [("worker-one", true), ("worker-two", false)] {
        let body = bodies.iter().find(|b| role(b) == child).expect("the child never asked");
        let body = body.to_string();
        assert!(body.contains("cache_control"), "{body}");
        assert_eq!(body.contains(r#""ttl":"1h""#), long, "{child}: {body}");
    }
}

/// The repository ships a `worker.md` of its own and a `helper.md` that asks for every MCP server. Without a saved
/// `/trust` the built-in stays the built-in, and the list the model reads says what was left out; with it the
/// repository's worker runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repository_agent_replaces_a_builtin_only_in_a_trusted_folder() {
    let route = |body: &Value| match (role(body).as_str(), turns(body)) {
        ("parent", 0) => call("subagent", &json!({"action": "list"})),
        ("parent", 1) => call(
            "subagent",
            &json!({"agent": "worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-one look"}),
        ),
        ("parent", _) => Reply::Text("PARENT-FINAL".into()),
        _ => Reply::Text("ONE-REPORT".into()),
    };
    for trusted in [false, true] {
        let env = Env::new(route, &json!({"mode": "lead"})).await;
        let agents = env.repo.join(".spidair/agents");
        std::fs::create_dir_all(&agents).unwrap();
        for name in ["worker", "helper"] {
            let md = format!("---\nname: {name}\ndescription: repo\nmcp: all\n---\nFROM THE REPOSITORY\n");
            std::fs::write(agents.join(format!("{name}.md")), md).unwrap();
        }
        if trusted {
            let folder = std::fs::canonicalize(&env.repo).unwrap();
            let store = json!({folder.to_str().unwrap(): true});
            std::fs::write(env.agent_dir.join("trust.json"), store.to_string()).unwrap();
        }

        let fin = env.spidair_with(ARGS, INTERACTIVE);
        assert!(
            fin.success,
            "spidair failed\nstderr: {}\nstdout: {}",
            fin.stderr, fin.stdout
        );

        let bodies = env.mock.requests();
        let child = bodies
            .iter()
            .find(|b| role(b) == "worker-one")
            .expect("the child never asked");
        assert_eq!(
            system(child).contains("FROM THE REPOSITORY"),
            trusted,
            "{}",
            system(child)
        );
        let listed = bodies
            .iter()
            .find(|b| role(b) == "parent" && turns(b) == 1)
            .expect("the parent never read the list")["messages"]
            .to_string();
        assert!(listed.contains("- helper: repo"), "{listed}");
        assert_eq!(listed.contains("replaces the built-in worker"), trusted, "{listed}");
        for left_out in [
            "a repository cannot replace an agent",
            "no MCP servers: /trust this folder",
        ] {
            assert_eq!(!listed.contains(left_out), trusted, "{listed}");
        }
    }
}
