//! The pi-subagents built-in agents, embedded in the binary.
//!
//! The Node harness gets `worker`, `scout`, `reviewer`, `researcher`, `oracle`, `delegate` and `evidence-auditor` from
//! the pi-subagents package (`pi-subagents/agents/*.md`, pinned in `engine/tools/pi-ref`). The engine has no packages at run time, so the same
//! files are vendored under `builtin-agents/` and compiled in with `include_str!`: same names, aliases, descriptions,
//! prompts and settings as Node reports them. They are the lowest precedence: a definition of the same name in the
//! user's, the agent dir's, a scan dir's or the project's folder replaces one (see [`crate::agents::discover`]).
//!
//! The package's six external-CLI agents (`claude-code[-writer]`, `codex-exec[-writer]`, `cursor-agent[-writer]`) are
//! vendored too but not offered: their `runner: type: external-cli` needs the adapter that starts `claude`, `codex` or
//! `cursor-agent` under a tool sandbox and translates its stream into run events, which [`crate::child`] does not have.
//!
//! Update a vendored file by copying it over from the package: `vendored_files_match_the_package` fails while the two
//! differ, and when the package ships a built-in that is not vendored here.

use std::collections::BTreeMap;

use crate::agents::parse;
use crate::model::{AgentDef, Error};

/// The vendored definitions: the package's file stem and the file's text, in the package's order.
pub const FILES: &[(&str, &str)] = &[
    ("claude-code", include_str!("../builtin-agents/claude-code.md")),
    (
        "claude-code-writer",
        include_str!("../builtin-agents/claude-code-writer.md"),
    ),
    ("codex-exec", include_str!("../builtin-agents/codex-exec.md")),
    (
        "codex-exec-writer",
        include_str!("../builtin-agents/codex-exec-writer.md"),
    ),
    ("cursor-agent", include_str!("../builtin-agents/cursor-agent.md")),
    (
        "cursor-agent-writer",
        include_str!("../builtin-agents/cursor-agent-writer.md"),
    ),
    ("delegate", include_str!("../builtin-agents/delegate.md")),
    (
        "evidence-auditor",
        include_str!("../builtin-agents/evidence-auditor.md"),
    ),
    ("oracle", include_str!("../builtin-agents/oracle.md")),
    ("researcher", include_str!("../builtin-agents/researcher.md")),
    ("reviewer", include_str!("../builtin-agents/reviewer.md")),
    ("scout", include_str!("../builtin-agents/scout.md")),
    ("worker", include_str!("../builtin-agents/worker.md")),
];

/// The vendored definition of the agent a call without `agent` runs.
const DELEGATE: &str = include_str!("../builtin-agents/delegate.md");

/// Why an agent that runs an external CLI is not offered.
pub(crate) const NO_EXTERNAL_CLI: &str =
    "runner.type external-cli: the engine has no Claude Code, Codex or Cursor CLI adapter, so the agent cannot run";

/// The engine's own team agents (`config/agents`, the manager, lead and worker of a swarm). A checkout reads them from its
/// `config/agents` scan dir; a release install has no `config/` above it, so they are compiled in too. The same text
/// (`team_agents_match_the_repo` fails while the two differ).
pub const TEAM: &[(&str, &str)] = &[
    ("spidair-lead", include_str!("../team-agents/spidair-lead.md")),
    ("spidair-manager", include_str!("../team-agents/spidair-manager.md")),
    ("spidair-worker", include_str!("../team-agents/spidair-worker.md")),
];

/// The vendored definitions this engine does not offer: the agent name and why.
pub const NOT_OFFERED: &[(&str, &str)] = &[
    ("claude-code", NO_EXTERNAL_CLI),
    ("claude-code-writer", NO_EXTERNAL_CLI),
    ("codex-exec", NO_EXTERNAL_CLI),
    ("codex-exec-writer", NO_EXTERNAL_CLI),
    ("cursor-agent", NO_EXTERNAL_CLI),
    ("cursor-agent-writer", NO_EXTERNAL_CLI),
];

/// The front-matter keys the vendored files use that the engine accepts but has no behaviour for, with why: they load
/// (a built-in must never fail over them), and `docs/engine/builtin-agents.md` says what they mean in Node.
pub const IGNORED_KEYS: &[(&str, &str)] = &[
    (
        "acceptanceRole",
        "the engine has no acceptance contract and no review gate",
    ),
    (
        "defaultContext",
        "`fresh` is what a child always gets; a `fork` of the parent's context is not ported",
    ),
    (
        "defaultReads",
        "a child reads the files its task names, not a list read at start",
    ),
    ("defaultProgress", "a child keeps no progress file"),
    ("output", "a run's report goes to its own `<run>/output.md`"),
    ("async", "every call returns at once; an agent's default is not read"),
];

/// The vendored definitions the engine offers (the package's and the [`TEAM`] agents): sorted by name, without the ones
/// that declare a `runner:` (the [`NOT_OFFERED`] external-CLI agents), and one error per file that fails to parse.
pub fn definitions() -> (Vec<AgentDef>, Vec<Error>) {
    let mut defs = BTreeMap::new();
    let mut errors = Vec::new();
    for (_, text) in FILES.iter().chain(TEAM) {
        match parse(text, None) {
            Ok(def) if def.runner.is_none() => {
                defs.insert(def.name.clone(), def);
            }
            Ok(_) => {}
            Err(e) => errors.push(e),
        }
    }
    (defs.into_values().collect(), errors)
}

/// The built-in `delegate` definition.
#[expect(
    clippy::expect_used,
    reason = "`the_vendored_files_parse` checks this file: it always parses"
)]
pub fn delegate() -> AgentDef {
    parse(DELEGATE, None).expect("the embedded delegate definition parses")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PromptMode;

    /// The package's agents in the reference install (`npm ci` in `engine/tools/pi-ref`), `None` where it is not
    /// installed. CI installs it, so it must be there. The path is read at run time from the package root (nextest and
    /// cargo set the test cwd there).
    fn package_agents() -> Option<std::path::PathBuf> {
        let dir = std::env::current_dir()
            .ok()?
            .join("../../tools/pi-ref/node_modules/pi-subagents/agents");
        if dir.is_dir() {
            return Some(dir);
        }
        assert!(
            std::env::var_os("CI").is_none(),
            "{} is missing: CI runs `npm ci` in engine/tools/pi-ref before the tests",
            dir.display()
        );
        None
    }

    /// Every `*.md` of a directory, by file stem. Line endings are normalized: a Windows checkout with `core.autocrlf`
    /// writes CRLF, and the agents are the same text either way.
    fn markdown(dir: &std::path::Path) -> BTreeMap<String, String> {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        entries
            .map(|e| {
                let path = e.unwrap().path();
                let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
                (stem, std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n"))
            })
            .collect()
    }

    /// The team agents are the repository's `config/agents` files, byte for byte (line endings aside). Skipped where the
    /// repository is not beside the engine (cargo-mutants copies `engine/` only).
    #[test]
    fn team_agents_match_the_repo() {
        let repo = std::env::current_dir().unwrap().join("../../../config/agents");
        if !repo.is_dir() {
            return;
        }
        let repo = markdown(&repo);
        for (name, text) in TEAM {
            assert_eq!(
                repo.get(*name).map(String::as_str),
                Some(text.replace("\r\n", "\n").as_str()),
                "team-agents/{name}.md differs from config/agents/{name}.md: copy it over"
            );
        }
    }

    #[test]
    fn the_team_agents_are_offered_with_the_package_agents() {
        let (defs, errors) = definitions();
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        for (name, _) in TEAM {
            assert!(names.contains(name), "{name} is offered: {names:?}");
        }
    }

    /// Drift between the vendored copies and the `pi-subagents` package they come from: a vendored file must be byte
    /// for byte the package's, and every built-in the package ships must be vendored. Skipped outside CI where the
    /// reference package is not installed; `the_vendored_files_parse` still holds the vendored set together.
    #[test]
    fn vendored_files_match_the_package() {
        let Some(dir) = package_agents() else { return };
        let package = markdown(&dir);
        let vendored = markdown(&std::env::current_dir().unwrap().join("builtin-agents"));
        assert_eq!(
            vendored.keys().collect::<Vec<_>>(),
            package.keys().collect::<Vec<_>>(),
            "the vendored set differs from {}: copy the missing or extra file",
            dir.display()
        );
        for (name, text) in &package {
            assert_eq!(
                vendored.get(name),
                Some(text),
                "builtin-agents/{name}.md differs from {}: copy it over",
                dir.join(format!("{name}.md")).display()
            );
        }
    }

    #[test]
    fn the_vendored_files_parse() {
        let (defs, errors) = definitions();
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "delegate",
                "evidence-auditor",
                "oracle",
                "researcher",
                "reviewer",
                "scout",
                "spidair-lead",
                "spidair-manager",
                "spidair-worker",
                "worker"
            ]
        );
        // A built-in must never fail to load, offered or not.
        for (name, text) in FILES.iter().chain(TEAM) {
            let def = parse(text, None).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&def.name, name, "{name}: the file's name is its file stem");
            assert!(!def.prompt.is_empty(), "{name}: no prompt");
        }
    }

    /// The frontmatter of a vendored file: its top-level keys, each with the keys of the block under it.
    fn frontmatter(text: &str) -> Vec<(String, Vec<String>)> {
        let mut keys: Vec<(String, Vec<String>)> = Vec::new();
        for line in text.split("---").nth(1).unwrap_or_default().lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Some((key, _)) = line.split_once(':') else {
                panic!("line without ':': {line:?}");
            };
            if line.starts_with([' ', '\t']) {
                match keys.last_mut() {
                    Some((_, nested)) => nested.push(key.trim().to_owned()),
                    None => panic!("an indented line comes before any key: {line:?}"),
                }
                continue;
            }
            keys.push((key.trim().to_owned(), Vec::new()));
        }
        keys
    }

    /// What each vendored file declares: the keys the engine maps, and the keys it accepts and ignores. A key the
    /// package adds later fails here instead of being dropped silently.
    #[test]
    fn every_vendored_frontmatter_key_is_mapped_or_ignored() {
        const MAPPED: &[&str] = &[
            "name",
            "description",
            "aliases",
            "tools",
            "model",
            "thinking",
            "systemPromptMode",
            "inheritProjectContext",
            "inheritSkills",
            "runner",
        ];
        for (name, text) in FILES {
            for (key, nested) in frontmatter(text) {
                assert!(
                    MAPPED.contains(&key.as_str()) || IGNORED_KEYS.iter().any(|(k, _)| *k == key),
                    "{name}: front-matter key {key} is neither mapped nor in IGNORED_KEYS"
                );
                assert!(
                    nested.is_empty() || key == "runner",
                    "{name}: {key} has a block of its own: {nested:?}"
                );
            }
        }
    }

    /// The split between offered and not offered is the `runner:` block: a definition that declares one is an
    /// external CLI the engine cannot start, and it is in [`NOT_OFFERED`] with its reason.
    #[test]
    fn the_agents_with_a_runner_are_the_ones_not_offered() {
        let (defs, errors) = definitions();
        assert!(errors.is_empty(), "{errors:?}");
        for (name, reason) in NOT_OFFERED {
            let text = FILES
                .iter()
                .find(|(stem, _)| stem == name)
                .unwrap_or_else(|| panic!("{name} is not vendored"));
            let def = parse(text.1, None).unwrap();
            assert!(
                def.runner
                    .as_deref()
                    .is_some_and(|block| block.contains("type: external-cli")),
                "{name}: {def:?}"
            );
            assert!(!defs.iter().any(|d| d.name == *name), "{name} is offered");
            assert_eq!(*reason, NO_EXTERNAL_CLI, "{name}");
        }
        // Every vendored file is either offered or named in NOT_OFFERED: none is skipped silently.
        for (name, text) in FILES {
            let def = parse(text, None).unwrap();
            let listed = NOT_OFFERED.iter().any(|(listed, _)| listed == name);
            assert_eq!(def.runner.is_some(), listed, "{name}");
            assert_eq!(!defs.iter().any(|d| d.name == *name), listed, "{name}");
        }
    }

    #[test]
    fn the_builtin_delegate_is_the_vendored_file() {
        let d = delegate();
        assert_eq!(d.name, "delegate");
        assert_eq!(
            d.description,
            "Lightweight subagent that inherits the parent model with no default reads"
        );
        assert_eq!(d.system_prompt_mode, PromptMode::Append);
        assert!(d.inherit_project_context && !d.inherit_skills);
        assert!(d.source.is_none(), "a built-in comes from the binary, not a file");
        assert_eq!(
            d.tools.as_deref(),
            Some(
                &[
                    "read".to_owned(),
                    "grep".to_owned(),
                    "find".to_owned(),
                    "ls".to_owned(),
                    "bash".to_owned(),
                    "edit".to_owned(),
                    "write".to_owned(),
                    "contact_supervisor".to_owned()
                ][..]
            )
        );
        assert!(d.prompt.starts_with("You are a delegated agent."));
    }

    /// The aliases the package declares, which the `subagent` tool must accept for the agent.
    #[test]
    fn the_aliases_are_read_from_the_files() {
        let (defs, _) = definitions();
        let aliases = |name: &str| {
            defs.iter()
                .find(|d| d.name == name)
                .map(|d| d.aliases.clone())
                .unwrap_or_default()
        };
        assert_eq!(aliases("worker"), ["developer", "coder", "implementer", "develop"]);
        assert_eq!(aliases("oracle"), ["advisor"]);
        assert_eq!(aliases("reviewer"), Vec::<String>::new());
        assert_eq!(defs.iter().filter(|d| !d.aliases.is_empty()).count(), 2);
    }
}
