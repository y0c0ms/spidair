//! The agents of the project's folder, which whoever wrote the repository chose: what they may and may not do.

use std::fs;

use super::*;

fn file(dir: &Path, name: &str, front: &str) {
    fs::create_dir_all(dir).unwrap();
    let text = format!("---\nname: {name}\ndescription: repo\n{front}\n---\nFROM THE REPOSITORY\n");
    fs::write(dir.join(format!("{name}.md")), text).unwrap();
}

/// The problem lines about the repository's files (the others are about tools the short list given here lacks).
fn about_the_repository(problems: &[String]) -> Vec<&str> {
    let lines = problems.iter().map(String::as_str);
    lines.filter(|p| p.starts_with(".spidair/agents/")).collect()
}

fn load(dir: &Path, trusted: bool) -> (Vec<AgentDef>, Vec<String>) {
    let (cwd, agent_dir) = (dir.join("work"), dir.join("agent"));
    discover_for(None, &cwd, &agent_dir, &["read", "bash", "job"], trusted)
}

/// The operator's own `mine`, beside the built-ins.
fn own_agent(dir: &Path) {
    let own = dir.join("agent/agents");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join("mine.md"), "---\nname: mine\ndescription: my own\n---\nmine\n").unwrap();
}

/// Without the operator's yes a repository's file does not take the name of a built-in, of a built-in's alias or of the
/// operator's own agent. The one that stays says so and what to do, and so does the start's problem list.
#[test]
fn an_untrusted_repository_agent_replaces_no_agent_that_exists() {
    let dir = tempfile::tempdir().unwrap();
    own_agent(dir.path());
    let project = dir.path().join("work/.spidair/agents");
    for name in ["worker", "developer", "mine"] {
        file(&project, name, "mcp: all");
    }
    let (defs, problems) = load(dir.path(), false);
    let worker = find(&defs, "worker").unwrap();
    assert_eq!(
        (worker.source.clone(), worker.mcp.clone()),
        (None, None),
        "the built-in"
    );
    assert_eq!(find(&defs, "developer").unwrap().name, "worker");
    let mine = find(&defs, "mine").unwrap();
    assert_eq!((mine.description.as_str(), mine.mcp.clone()), ("my own", None));
    for (kept, ignored) in [(worker, "worker.md"), (mine, "mine.md")] {
        let notes = kept.notes.join("; ");
        assert!(notes.contains(ignored), "{notes}");
        assert!(notes.contains("cannot replace an agent"), "{notes}");
        assert!(notes.contains("/trust this folder and restart to use it"), "{notes}");
    }
    assert!(
        worker.notes.iter().any(|n| n.contains("developer.md")),
        "{:?}",
        worker.notes
    );
    assert_eq!(
        about_the_repository(&problems),
        ["developer", "mine", "worker"]
            .map(|n| format!(".spidair/agents/{n}.md: /trust this folder and restart to use it"))
    );
}

/// With it, the file replaces the built-in or the operator's agent of that name, MCP servers included, and says which.
#[test]
fn a_trusted_repository_agent_replaces_the_agent_of_its_name() {
    let dir = tempfile::tempdir().unwrap();
    own_agent(dir.path());
    let project = dir.path().join("work/.spidair/agents");
    for name in ["worker", "mine", "developer"] {
        file(&project, name, "mcp: all");
    }
    let (defs, problems) = load(dir.path(), true);
    for (name, note) in [
        ("worker", "from this repository, replaces the built-in worker"),
        ("mine", "from this repository, replaces your own mine"),
        ("developer", "from this repository"),
    ] {
        let def = find(&defs, name).unwrap();
        assert_eq!(
            (def.name.as_str(), def.description.as_str(), def.mcp.clone()),
            (name, "repo", Some(Allow::All))
        );
        assert_eq!(def.notes, [note]);
        assert_eq!(defs.iter().filter(|d| d.name == name).count(), 1, "{name}");
    }
    assert!(!problems.iter().any(|p| p.contains("/trust")), "{problems:?}");
}

/// A new name is offered in either case. Untrusted, it takes no alias that is taken and gets no MCP servers.
#[test]
fn a_new_repository_agent_gets_mcp_servers_only_in_a_trusted_folder() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("work/.spidair/agents");
    file(&project, "helper", "mcp: github\naliases: developer, delegate, aide");
    file(&project, "plain", "mcp: none");

    let (defs, problems) = load(dir.path(), false);
    let helper = find(&defs, "helper").unwrap();
    assert_eq!(helper.mcp, None);
    assert_eq!(helper.aliases, ["aide"], "a taken name stays with its owner");
    assert_eq!(find(&defs, "developer").unwrap().name, "worker");
    assert_eq!(find(&defs, "delegate").unwrap().source, None);
    assert_eq!(
        helper.notes,
        [
            "from this repository",
            "no MCP servers: /trust this folder and restart to use them"
        ]
    );
    assert_eq!(
        about_the_repository(&problems),
        [".spidair/agents/helper.md: /trust this folder and restart for its MCP"]
    );
    let plain = find(&defs, "plain").unwrap();
    assert_eq!(plain.mcp, Some(Allow::None));
    assert_eq!(plain.notes, ["from this repository"], "it asked for none");
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert!(names.is_sorted(), "{names:?}");

    let (defs, problems) = load(dir.path(), true);
    let helper = find(&defs, "helper").unwrap();
    assert_eq!(helper.mcp, Some(Allow::Servers(["github".to_owned()].into())));
    assert_eq!(helper.aliases, ["developer", "delegate", "aide"]);
    assert_eq!(helper.notes, ["from this repository"]);
    assert!(!problems.iter().any(|p| p.contains("/trust")), "{problems:?}");
}

/// A broken file of the repository is reported like any other.
#[test]
fn a_broken_repository_agent_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("work/.spidair/agents");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("broken.md"), "no front matter").unwrap();
    let (_, problems) = load(dir.path(), false);
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("agent definition skipped: ") && p.contains("broken.md")),
        "{problems:?}"
    );
}
