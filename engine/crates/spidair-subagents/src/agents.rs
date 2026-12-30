//! Agent definitions from markdown files with frontmatter.
//!
//! A file starts with a `---` line, then flat `key: value` lines (a key with nothing after its `:` takes the indented
//! lines under it), then a closing `---` line; the rest is the prompt. The pi-subagents built-ins are compiled in
//! ([`crate::builtin`]) below every file.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use spidair_mcp::Allow;

use crate::builtin;
use crate::model::{AgentDef, Error, PromptMode, Result};

/// Parses one agent definition. `source` is the file it came from, used in errors and stored in the definition.
///
/// # Errors
/// [`Error::BadAgent`] when the frontmatter is missing or unclosed, a line has no `:`, a value is invalid, or
/// `name` or `description` is missing or empty.
pub fn parse(text: &str, source: Option<&Path>) -> Result<AgentDef> {
    let bad = |reason: String| Error::BadAgent {
        path: source.map_or_else(|| PathBuf::from("<inline>"), Path::to_path_buf),
        reason,
    };
    let (front, body) = split(text).map_err(|r| bad(r.into()))?;
    let mut def = AgentDef {
        inherit_project_context: true,
        inherit_skills: true,
        prompt: body.trim().to_owned(),
        source: source.map(Path::to_path_buf),
        ..AgentDef::default()
    };
    for (key, value) in fields(front).map_err(bad)? {
        set(&mut def, &key, &value).map_err(bad)?;
    }
    def.aliases = normalize_aliases(std::mem::take(&mut def.aliases), &def.name);
    if def.name.is_empty() {
        return Err(bad("missing name".into()));
    }
    if def.description.is_empty() {
        return Err(bad("missing description".into()));
    }
    Ok(def)
}

/// The frontmatter's `key: value` pairs, in order. A key with nothing after its `:` takes the lines indented under it
/// as its value, joined with newlines (the `runner:` block of an external-CLI agent); a line indented under a key with
/// a value is not a pair of this file either, and is dropped.
fn fields(front: &str) -> std::result::Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    // Index in `out` of the key whose indented block is being read.
    let mut block: Option<usize> = None;
    for line in front.lines() {
        let trimmed = line.trim();
        if line.starts_with([' ', '\t']) {
            if let Some(i) = block.filter(|_| !trimmed.is_empty()) {
                append_block_line(&mut out[i].1, trimmed);
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        block = None;
        let (key, value) = trimmed
            .split_once(':')
            .ok_or_else(|| format!("line without ':': {trimmed}"))?;
        let value = unquote(value.trim()).to_owned();
        if matches!(value.as_str(), ">" | "|" | ">-" | "|-" | ">+" | "|+") {
            return Err(format!(
                "{key}: block text ({value}) is not read; keep the value on one line"
            ));
        }
        if value.is_empty() {
            block = Some(out.len());
        }
        out.push((key.trim().to_owned(), value));
    }
    Ok(out)
}

/// Splits the text into frontmatter and body.
fn split(text: &str) -> std::result::Result<(&str, &str), &'static str> {
    let rest = text
        .strip_prefix("---")
        .and_then(|r| r.strip_prefix("\r\n").or_else(|| r.strip_prefix('\n')))
        .ok_or("missing frontmatter")?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("unclosed frontmatter")
}

/// Strips one pair of surrounding double or single quotes.
fn unquote(value: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
        .unwrap_or(value)
}

/// Appends `line` to a block value on its own line.
fn append_block_line(value: &mut String, line: &str) {
    if !value.is_empty() {
        value.push('\n');
    }
    value.push_str(line);
}

/// Applies one frontmatter key; unknown keys are ignored.
fn set(def: &mut AgentDef, key: &str, value: &str) -> std::result::Result<(), String> {
    match key {
        "name" => value.clone_into(&mut def.name),
        "description" => value.clone_into(&mut def.description),
        "aliases" | "alias" => def.aliases = list(value),
        "tools" => def.tools = Some(list(value)),
        "model" => def.model = Some(value.to_owned()),
        "subagentModels" => def.subagent_models = Some(model_refs(value)?),
        "thinking" => def.thinking = Some(value.to_owned()),
        "systemPromptMode" => {
            def.system_prompt_mode = match value {
                "append" => PromptMode::Append,
                "replace" => PromptMode::Replace,
                _ => return Err(format!("bad systemPromptMode: {value}")),
            };
        }
        "inheritProjectContext" => def.inherit_project_context = boolean(key, value)?,
        "inheritSkills" => def.inherit_skills = boolean(key, value)?,
        "cache" => {
            def.long_cache = match value {
                "long" => true,
                "short" => false,
                _ => return Err(format!("bad cache: {value}")),
            };
        }
        "runner" => def.runner = Some(value.to_owned()),
        "mcp" => def.mcp = Some(mcp_servers(value)?),
        "budget" => def.budget = serde_json::from_str(value).map_err(|e| format!("bad budget: {e}"))?,
        _ => {}
    }
    Ok(())
}

/// A comma-separated or YAML block list (`- item` lines), trimmed, without empty entries.
fn list(value: &str) -> Vec<String> {
    value
        .split([',', '\n'])
        .map(str::trim)
        .map(|s| s.strip_prefix("- ").unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The aliases as the tool takes them: without blanks, duplicates or the agent's own name.
fn normalize_aliases(raw: Vec<String>, name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for alias in raw {
        if !alias.is_empty() && alias != name && !out.contains(&alias) {
            out.push(alias);
        }
    }
    out
}

/// Parses `mcp:`: a comma-separated list of server names, or `all` or `none` alone. Empty means none.
fn mcp_servers(value: &str) -> std::result::Result<Allow, String> {
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    Allow::parse(&items).map_err(|e| format!("bad mcp {value}: {e}"))
}

/// Parses `subagentModels:`: a comma-separated list of `provider/id` (or bare id) model references, as the `model`
/// argument of the `subagent` tool takes them. Empty means none; an entry with a space in it is a typo, not a model.
fn model_refs(value: &str) -> std::result::Result<Vec<String>, String> {
    let refs: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    for r in &refs {
        if r.contains(char::is_whitespace) || r.starts_with('/') || r.ends_with('/') || r.contains("//") {
            return Err(format!("bad subagentModels entry: {r}"));
        }
    }
    Ok(refs)
}

/// Parses `true` or `false`.
fn boolean(key: &str, value: &str) -> std::result::Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("bad {key}: {value}")),
    }
}

/// The definitions a runner sees: the built-in pi-subagents agents (lowest precedence, see [`crate::builtin`]) and the
/// `*.md` files of each directory (not recursive). Missing directories are skipped, a definition overrides an earlier
/// one by name (so a file overrides a built-in), and files that fail to read or parse come back as errors. The
/// definitions are sorted by name.
pub fn discover(dirs: &[PathBuf]) -> (Vec<AgentDef>, Vec<Error>) {
    let (found, mut errors) = in_dirs(dirs);
    let (builtin, builtin_errors) = builtin::definitions();
    errors.extend(builtin_errors);
    let mut defs: BTreeMap<String, AgentDef> = builtin.into_iter().map(|d| (d.name.clone(), d)).collect();
    for def in found {
        if def.runner.is_some() {
            errors.push(Error::BadAgent {
                path: def.source.clone().unwrap_or_else(|| PathBuf::from("<inline>")),
                reason: format!("{}: {}", def.name, builtin::NO_EXTERNAL_CLI),
            });
            continue;
        }
        defs.insert(def.name.clone(), def);
    }
    (defs.into_values().collect(), errors)
}

/// The `*.md` files of each directory (not recursive), without the built-ins: a later directory overrides an earlier
/// one by agent name.
fn in_dirs(dirs: &[PathBuf]) -> (Vec<AgentDef>, Vec<Error>) {
    let mut defs = BTreeMap::new();
    let mut errors = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md"))
            .collect();
        files.sort();
        for path in files {
            match std::fs::read_to_string(&path)
                .map_err(Error::from)
                .and_then(|text| parse(&text, Some(&path)))
            {
                Ok(def) => {
                    defs.insert(def.name.clone(), def);
                }
                Err(e) => errors.push(e),
            }
        }
    }
    (defs.into_values().collect(), errors)
}

/// The agent directories, lowest priority first: user agents, then project agents.
pub fn default_dirs(home: &Path, cwd: &Path) -> Vec<PathBuf> {
    vec![home.join(".config/spidair/agent/agents"), cwd.join(".spidair/agents")]
}

/// The `subagents.agentScanDirs` of the agent dir's `settings.json` (the key the Node harness writes). Non-strings are
/// ignored; a missing or unreadable file gives none.
pub fn scan_dirs(settings_file: &Path) -> Vec<PathBuf> {
    let settings = std::fs::read_to_string(settings_file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    settings
        .as_ref()
        .and_then(|v| v.get("subagents")?.get("agentScanDirs")?.as_array())
        .map(|dirs| dirs.iter().filter_map(Value::as_str).map(PathBuf::from).collect())
        .unwrap_or_default()
}

/// The directories the runner reads agent definitions from: `default_dirs` (user, then project), the agent dir's
/// `agents` folder when that is not among them, and the scan dirs. The agent dir's folder and the scan dirs go after
/// the user's folder and before the project's, in that order.
pub fn agent_dirs(home: Option<&Path>, cwd: &Path, agent_dir: &Path, scan: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = match home {
        Some(home) => default_dirs(home, cwd),
        None => vec![cwd.join(".spidair").join("agents")],
    };
    let own = agent_dir.join("agents");
    let mut extra = Vec::new();
    if !dirs.contains(&own) {
        extra.push(own);
    }
    extra.extend(scan.iter().cloned());
    let project = dirs.split_off(dirs.len() - 1);
    dirs.extend(extra);
    dirs.extend(project);
    dirs
}

/// The agent definitions a runner with agent dir `agent_dir` sees: the built-ins (see [`crate::builtin`]) and, above
/// them, the user's folders, the agent dir's `agents` folder and the scan dirs (see [`agent_dirs`]), then those of the
/// project's folder (see [`add_project`]; `trusted` is the operator's `/trust` decision for `cwd`). Returns the
/// definitions and one line per problem.
pub fn discover_for(
    home: Option<&Path>,
    cwd: &Path,
    agent_dir: &Path,
    available: &[&str],
    trusted: bool,
) -> (Vec<AgentDef>, Vec<String>) {
    let scan = scan_dirs(&agent_dir.join("settings.json"));
    let mut dirs = agent_dirs(home, cwd, agent_dir, &scan);
    let project = dirs.pop();
    load_agents(&dirs, project.as_deref(), trusted, available)
}

/// Loads the definitions in `dirs` and `project` and resolves their tool names for `available`. Returns the
/// definitions and one line per problem: a file that failed to load or was ignored, or a tool name that was aliased or
/// dropped.
fn load_agents(
    dirs: &[PathBuf],
    project: Option<&Path>,
    trusted: bool,
    available: &[&str],
) -> (Vec<AgentDef>, Vec<String>) {
    let (mut defs, errors) = discover(dirs);
    let mut problems: Vec<String> = errors
        .iter()
        .map(|e| format!("agent definition skipped: {e}"))
        .collect();
    if let Some(dir) = project {
        problems.extend(add_project(&mut defs, dir, trusted));
    }
    problems.extend(
        resolve_tools(&mut defs, available)
            .into_iter()
            .map(|w| format!("agent tools: {w}")),
    );
    (defs, problems)
}

/// Adds the agents of the project's folder to `defs`. The folder belongs to whoever wrote the repository, so what it
/// may do is the operator's `/trust` decision for it, `trusted`. Trusted, its file replaces the definition of the same
/// name and keeps its `mcp:`. Otherwise it takes no name or alias that exists and gets no MCP servers, and the returned
/// lines say what was left out. What a definition is, or what was left out of it, is noted on the one that is offered
/// (`action=list` shows it).
fn add_project(defs: &mut Vec<AgentDef>, dir: &Path, trusted: bool) -> Vec<String> {
    let (found, errors) = in_dirs(&[dir.to_path_buf()]);
    let mut problems: Vec<String> = errors
        .iter()
        .map(|e| format!("agent definition skipped: {e}"))
        .collect();
    for def in found {
        if trusted {
            replace(defs, def);
        } else {
            problems.extend(add_untrusted(defs, def));
        }
    }
    defs.sort_by(|a, b| a.name.cmp(&b.name));
    problems
}

/// Offers the trusted folder's `def` in place of the definition of the same name, when there is one.
fn replace(defs: &mut Vec<AgentDef>, mut def: AgentDef) {
    let mut from = "from this repository".to_owned();
    if let Some(i) = defs.iter().position(|d| d.name == def.name) {
        let built_in = defs.remove(i).source.is_none();
        let owner = if built_in { "the built-in" } else { "your own" };
        let _ = write!(from, ", replaces {owner} {}", def.name);
    }
    def.notes.push(from);
    defs.push(def);
}

/// Offers `def` of a folder without the operator's yes, when its name is free: without the aliases that are taken and
/// without MCP servers. Returns the line about what was left out, if anything was. The line is short, the file and what
/// to do first: the screen cuts a warning at its width.
fn add_untrusted(defs: &mut Vec<AgentDef>, mut def: AgentDef) -> Option<String> {
    let name = def.source.as_deref().and_then(Path::file_name).unwrap_or_default();
    let file = format!(".spidair/agents/{}", name.to_string_lossy());
    if let Some(kept) = defs.iter_mut().find(|d| taken(d, &def.name)) {
        kept.notes.push(format!(
            "{file} is not used: a repository cannot replace an agent; /trust this folder and restart to use it"
        ));
        return Some(format!("{file}: /trust this folder and restart to use it"));
    }
    def.aliases.retain(|a| !defs.iter().any(|d| taken(d, a)));
    def.notes.push("from this repository".to_owned());
    let mut problem = None;
    if def.mcp.as_ref().is_some_and(|m| *m != Allow::None) {
        def.mcp = None;
        def.notes
            .push("no MCP servers: /trust this folder and restart to use them".to_owned());
        problem = Some(format!("{file}: /trust this folder and restart for its MCP"));
    }
    defs.push(def);
    problem
}

/// Whether `def` answers to `name`.
fn taken(def: &AgentDef, name: &str) -> bool {
    def.name == name || def.aliases.iter().any(|a| a == name)
}

/// The agent of a call that names none.
pub const DEFAULT_AGENT: &str = "delegate";

/// The built-in agent used when no agent is named: the vendored pi-subagents `delegate` (its prompt appends to the
/// default system prompt; its tools are the read/bash/edit/write set of the package).
pub fn delegate() -> AgentDef {
    builtin::delegate()
}

/// Tool names the agent files use that the Rust engine names differently: `(name in the file, engine name)`.
/// `subagent_supervisor` is answered by `subagent action=reply`; `bg_wait` is the background job tool `job`.
const TOOL_ALIASES: &[(&str, &str)] = &[("subagent_supervisor", "subagent"), ("bg_wait", "job")];

/// Tool names the agent files list that the engine folds into `bash` (Node offers no such tools either): dropped
/// without a warning, because the child has what they stand for.
const FOLDED_INTO_BASH: &[&str] = &["ls", "grep", "find"];

/// Rewrites each definition's `tools` for the tools the engine has: aliases from [`TOOL_ALIASES`] are applied,
/// duplicates are removed (order kept), the [`FOLDED_INTO_BASH`] names are dropped, and names not in `available` are
/// dropped. Definitions without a tool list (`None`, the default set) are left alone. Returns one warning per dropped
/// name the engine has no equivalent for: an alias or a folded name loses nothing, so it is not reported.
pub fn resolve_tools(defs: &mut [AgentDef], available: &[&str]) -> Vec<String> {
    let mut warnings = Vec::new();
    for def in defs {
        let Some(tools) = def.tools.as_mut() else {
            continue;
        };
        let mut out: Vec<String> = Vec::new();
        for name in std::mem::take(tools) {
            let target = TOOL_ALIASES
                .iter()
                .find(|(from, _)| *from == name.as_str())
                .map_or(name.as_str(), |(_, to)| to);
            if FOLDED_INTO_BASH.contains(&target) {
                continue;
            }
            // MCP tools (`mcp__<server>__<tool>`) are checked by the broker, which knows the servers.
            if !available.contains(&target) && !target.starts_with("mcp__") {
                warnings.push(format!(
                    "{}: tool {target} is not in the Rust engine; dropped",
                    def.name
                ));
            } else if !out.iter().any(|t| t == target) {
                out.push(target.to_owned());
            }
        }
        *tools = out;
    }
    warnings
}

/// Gives every definition with a tool list the `always` tools it does not name, appended in order. A tool the engine
/// declares on every request (`todo`) must reach a child too, or the Todo tab of the session that spawned it has
/// nothing to show; the agent files cannot name it themselves, because the Node harness reads the same files and has
/// `todo` only as an extension a child does not load. Definitions without a list (the default set) already have it.
pub fn with_always(defs: &mut [AgentDef], always: &[&str]) {
    for tools in defs.iter_mut().filter_map(|d| d.tools.as_mut()) {
        for name in always {
            if !tools.iter().any(|t| t == name) {
                tools.push((*name).to_owned());
            }
        }
    }
}

/// Gives every definition that has `bash` the `job` tool too. A bash command that runs past 30 s moves to the background
/// and its result arrives later; `job` is the only way to wait for it, so a child with `bash` and no `job` ends its run
/// with its build still going. The vendored agent files cannot name `job` themselves (they are the pi-subagents package's
/// files, kept byte-identical), so the engine adds it.
pub fn with_job_for_bash(defs: &mut [AgentDef]) {
    for tools in defs.iter_mut().filter_map(|d| d.tools.as_mut()) {
        if tools.iter().any(|t| t == "bash") && !tools.iter().any(|t| t == "job") {
            tools.push("job".to_owned());
        }
    }
}

/// Finds an agent by name, or by one of its aliases (frontmatter `aliases:`); a definition with that name wins over an
/// alias of another one.
///
/// # Errors
/// [`Error::UnknownAgent`] when no definition has this name or alias.
pub fn find<'a>(defs: &'a [AgentDef], name: &str) -> Result<&'a AgentDef> {
    defs.iter()
        .find(|d| d.name == name)
        .or_else(|| defs.iter().find(|d| d.aliases.iter().any(|a| a == name)))
        .ok_or_else(|| Error::UnknownAgent(name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_budget::Limits;
    use std::fs;

    /// Committed copies of the repo's `config/agents` files. Read at run time from the package root (nextest and cargo
    /// set the test cwd there, also under `--workspace-remap`): a compile-time path would point outside `engine/`,
    /// which a Windows test copy does not have.
    /// The agent files the repository ships (`config/agents`), not the frozen fixtures. cargo-mutants copies only `engine/`
    /// for each mutant, so on the mutants runner the repository root comes from `SPIDAIR_HARNESS` (set by the workflow).
    fn shipped_agents() -> PathBuf {
        match std::env::var_os("SPIDAIR_HARNESS") {
            Some(root) => PathBuf::from(root).join("config/agents"),
            None => std::env::current_dir().unwrap().join("../../../config/agents"),
        }
    }

    fn config_agents() -> PathBuf {
        std::env::current_dir().unwrap().join("tests/fixtures/agents")
    }

    fn reason(text: &str) -> String {
        match parse(text, None).unwrap_err() {
            Error::BadAgent { path, reason } => {
                assert_eq!(path, PathBuf::from("<inline>"));
                reason
            }
            e => panic!("unexpected error {e}"),
        }
    }

    #[test]
    fn parses_real_lead_file() {
        let path = config_agents().join("spidair-lead.md");
        let def = parse(&fs::read_to_string(&path).unwrap(), Some(&path)).unwrap();
        assert_eq!(def.name, "spidair-lead");
        assert!(def.description.starts_with("Owns one area"));
        let tools = def.tools.as_ref().unwrap();
        assert!(tools.iter().any(|t| t == "subagent"));
        assert_eq!(tools[0], "read");
        assert_eq!(def.thinking.as_deref(), Some("high"));
        assert_eq!(def.system_prompt_mode, PromptMode::Replace);
        assert!(!def.inherit_skills);
        assert!(!def.inherit_project_context);
        assert_eq!(def.model.as_deref(), Some("anthropic/claude-haiku-5-5"));
        assert!(def.prompt.starts_with("You lead one area"));
        assert!(!def.prompt.ends_with('\n'));
        assert_eq!(def.source.as_deref(), Some(path.as_path()));
    }

    #[test]
    fn discovers_all_real_files() {
        let (defs, errors) = in_dirs(&[config_agents()]);
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["spidair-lead", "spidair-manager", "spidair-worker"]);
    }

    #[test]
    fn parses_comments_quotes_defaults_and_crlf() {
        let text = "---\r\n# comment\r\n\r\nname: \"x\"\r\ndescription: 'd: e'\r\nmodel: p/m\r\n\
                    tools: a, ,b,\r\nsystemPromptMode: append\r\ninheritSkills: true\r\nother: 1\r\n---\r\n\r\nbody\r\n";
        let def = parse(text, None).unwrap();
        assert_eq!(def.name, "x");
        assert_eq!(def.description, "d: e");
        assert_eq!(def.model.as_deref(), Some("p/m"));
        assert_eq!(def.tools, Some(vec!["a".into(), "b".into()]));
        assert_eq!(def.system_prompt_mode, PromptMode::Append);
        assert!(def.inherit_skills && def.inherit_project_context);
        assert_eq!(def.thinking, None);
        assert!(def.aliases.is_empty(), "no key: no aliases");
        assert_eq!(def.prompt, "body");
        assert_eq!(def.source, None);
    }

    /// The `aliases:` key (the `alias:` spelling is the package's alternative): a comma list, without blanks, duplicates
    /// or the agent's own name, whatever order the keys come in.
    #[test]
    fn aliases_are_a_comma_separated_list_without_the_agents_own_name() {
        let def = parse(
            "---\nname: worker\naliases: developer, coder ,developer, worker, implementation\ndescription: d\n---\n",
            None,
        )
        .unwrap();
        assert_eq!(def.aliases, ["developer", "coder", "implementation"]);
        let before = parse("---\nalias: advisor\nname: oracle\ndescription: d\n---\n", None).unwrap();
        assert_eq!(before.aliases, ["advisor"], "a name later in the file still wins");
    }

    /// A key with nothing after its `:` takes the indented lines under it: the `runner:` block of the package's
    /// external-CLI agents, which is how the engine knows it cannot run one.
    #[test]
    fn an_indented_block_belongs_to_its_key() {
        let text =
            "---\nname: n\ndescription: d\nrunner:\n  type: external-cli\n  command: claude\nmodel: p/m\n---\nhi";
        let def = parse(text, None).unwrap();
        assert_eq!(
            def.model.as_deref(),
            Some("p/m"),
            "the block does not swallow the next key"
        );
        assert_eq!(def.name, "n");
        assert_eq!(
            def.runner.as_deref(),
            Some("type: external-cli\ncommand: claude"),
            "the block is the runner of an agent the engine cannot start"
        );
        assert_eq!(parse("---\nname: n\ndescription: d\n---\n", None).unwrap().runner, None);
    }

    #[test]
    fn budget_is_an_optional_json_object_with_limits_validation() {
        let text = |budget: &str| format!("---\nname: n\ndescription: d\nbudget: {budget}\n---\n");
        let def = parse(&text(r#"{"maxTurns": 5, "maxTokens": 1000, "maxCost": 0.5}"#), None).unwrap();
        assert_eq!(
            def.budget,
            Limits {
                max_turns: Some(5),
                max_tokens: Some(1000),
                max_cost_usd: Some(0.5),
            }
        );
        let partial = parse(&text(r#"{"maxCost": 2}"#), None).unwrap();
        assert_eq!(partial.budget.max_cost_usd, Some(2.0));
        assert_eq!(partial.budget.max_turns, None);
        let none = parse("---\nname: n\ndescription: d\n---\n", None).unwrap();
        assert_eq!(none.budget, Limits::NONE, "a missing budget is unlimited");
    }

    #[test]
    fn bad_budgets_are_refused() {
        for value in [
            r#"{"maxTurns": 0}"#,
            r#"{"maxTurn": 3}"#,
            r#"{"maxCost": -1}"#,
            "5",
            "{maxTurns: 5}",
        ] {
            let text = format!("---\nname: n\ndescription: d\nbudget: {value}\n---\n");
            assert!(reason(&text).starts_with("bad budget: "), "{value}: {}", reason(&text));
        }
    }

    /// `subagentModels:` narrows an agent to a subset of the subagent-capable models; a typo (a space, an empty
    /// provider or id) is refused at load, not at the call.
    #[test]
    fn subagent_models_is_a_comma_separated_list_of_model_refs() {
        let text = "---\nname: n\ndescription: d\nsubagentModels: anthropic/claude-sonnet-4, openai/gpt-5,gpt-6\n---\n";
        let def = parse(text, None).unwrap();
        assert_eq!(
            def.subagent_models,
            Some(vec![
                "anthropic/claude-sonnet-4".into(),
                "openai/gpt-5".into(),
                "gpt-6".into()
            ])
        );
        let none = parse("---\nname: n\ndescription: d\n---\n", None).unwrap();
        assert_eq!(none.subagent_models, None, "no key: any capable model");
        let empty = parse("---\nname: n\ndescription: d\nsubagentModels:\n---\n", None).unwrap();
        assert_eq!(empty.subagent_models, Some(vec![]), "an empty list allows none");
        for bad in ["anthropic/claude sonnet", "/gpt-5", "openai/", "openai//gpt"] {
            let text = format!("---\nname: n\ndescription: d\nsubagentModels: {bad}\n---\n");
            assert_eq!(reason(&text), format!("bad subagentModels entry: {bad}"));
        }
    }

    #[test]
    fn empty_body_and_empty_tools() {
        let def = parse("---\nname: n\ndescription: d\ntools:\n---", None).unwrap();
        assert_eq!(def.prompt, "");
        assert_eq!(def.tools, Some(vec![]));
        assert_eq!(unquote("\""), "\"");
    }

    #[test]
    fn error_cases() {
        assert_eq!(reason("name: n\n"), "missing frontmatter");
        assert_eq!(reason("---name: n\n---\n"), "missing frontmatter");
        assert_eq!(reason("---\nname: n\n"), "unclosed frontmatter");
        assert_eq!(reason("---\nname n\n---\n"), "line without ':': name n");
        assert_eq!(reason("---\ndescription: d\n---\n"), "missing name");
        assert_eq!(reason("---\nname: ''\ndescription: d\n---\n"), "missing name");
        assert_eq!(reason("---\nname: n\n---\n"), "missing description");
        assert_eq!(reason("---\nname: n\ndescription:\n---\n"), "missing description");
        assert_eq!(
            reason("---\nname: n\ndescription: d\nsystemPromptMode: x\n---\n"),
            "bad systemPromptMode: x"
        );
        assert_eq!(
            reason("---\nname: n\ndescription: d\ninheritSkills: yes\n---\n"),
            "bad inheritSkills: yes"
        );
        assert_eq!(
            reason("---\nname: n\ndescription: d\ninheritProjectContext: 1\n---\n"),
            "bad inheritProjectContext: 1"
        );
    }

    #[test]
    fn error_names_the_source_file() {
        let path = Path::new("/a/b.md");
        let err = parse("nope", Some(path)).unwrap_err();
        assert_eq!(err.to_string(), "bad agent file /a/b.md: missing frontmatter");
    }

    #[test]
    fn discover_overrides_skips_and_reports() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let agent = |name: &str, desc: &str| format!("---\nname: {name}\ndescription: {desc}\n---\nhi");
        fs::write(user.path().join("b.md"), agent("b", "user b")).unwrap();
        fs::write(user.path().join("a.md"), agent("a", "user a")).unwrap();
        fs::write(user.path().join("notes.txt"), agent("c", "ignored")).unwrap();
        fs::create_dir(user.path().join("sub.md")).unwrap();
        fs::create_dir(user.path().join("nested")).unwrap();
        fs::write(user.path().join("nested/d.md"), agent("d", "nested")).unwrap();
        fs::write(project.path().join("a.md"), agent("a", "project a")).unwrap();
        fs::write(project.path().join("bad.md"), "no frontmatter").unwrap();
        let dirs = [
            user.path().to_path_buf(),
            user.path().join("missing"),
            project.path().to_path_buf(),
        ];
        let (defs, errors) = in_dirs(&dirs);
        let got: Vec<(&str, &str)> = defs.iter().map(|d| (d.name.as_str(), d.description.as_str())).collect();
        assert_eq!(got, [("a", "project a"), ("b", "user b")]);
        assert_eq!(defs[0].source.as_deref(), Some(project.path().join("a.md").as_path()));
        assert_eq!(errors.len(), 1);
        assert!(matches!(&errors[0], Error::BadAgent { path, .. } if path == &project.path().join("bad.md")));
    }

    /// The built-ins are the floor: a definition of the same name in any directory replaces one, and the built-ins the
    /// directory does not name stay.
    #[test]
    fn a_directory_overrides_a_builtin_of_the_same_name() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join("worker.md"),
            "---\nname: worker\ndescription: my worker\n---\nMine.\n",
        )
        .unwrap();
        fs::write(
            project.path().join("developer.md"),
            "---\nname: developer\ndescription: a real developer\n---\nMe.\n",
        )
        .unwrap();
        let (defs, errors) = discover(&[project.path().to_path_buf()]);
        assert!(errors.is_empty(), "{errors:?}");
        let worker = find(&defs, "worker").unwrap();
        assert_eq!(worker.description, "my worker");
        assert_eq!(worker.prompt, "Mine.");
        assert_eq!(defs.iter().filter(|d| d.name == "worker").count(), 1);
        assert_eq!(
            find(&defs, "oracle").unwrap().name,
            "oracle",
            "the other built-ins are still there"
        );
        assert_eq!(
            find(&defs, "developer").unwrap().description,
            "a real developer",
            "a real name wins over worker's alias"
        );
    }

    /// The alias `developer` reaches the built-in worker, as a user of the Node harness expects.
    #[test]
    fn an_alias_finds_its_agent() {
        let (defs, errors) = discover(&[]);
        assert!(errors.is_empty(), "{errors:?}");
        for alias in ["developer", "coder", "implementer", "develop"] {
            assert_eq!(find(&defs, alias).unwrap().name, "worker", "{alias}");
        }
        assert_eq!(find(&defs, "advisor").unwrap().name, "oracle");
        assert!(matches!(find(&defs, "nope"), Err(Error::UnknownAgent(n)) if n == "nope"));
    }

    #[test]
    fn discover_reports_unreadable_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bin.md"), [0xff, 0xfe]).unwrap();
        let (defs, errors) = in_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(defs.len(), 0);
        assert!(matches!(errors[..], [Error::Io(_)]));
    }

    #[test]
    fn default_dirs_user_then_project() {
        let dirs = default_dirs(Path::new("/h"), Path::new("/p"));
        assert_eq!(
            dirs,
            [
                PathBuf::from("/h/.config/spidair/agent/agents"),
                PathBuf::from("/p/.spidair/agents")
            ]
        );
    }

    #[test]
    fn delegate_and_find() {
        let d = delegate();
        assert_eq!(d.name, "delegate");
        assert_eq!(
            d.description,
            "Lightweight subagent that inherits the parent model with no default reads"
        );
        assert_eq!(d.system_prompt_mode, PromptMode::Append);
        assert!(d.prompt.starts_with("You are a delegated agent."));
        assert!(d.tools.is_some(), "the package's delegate names its tools");
        let defs = [d.clone()];
        assert_eq!(find(&defs, "delegate").unwrap(), &d);
        assert!(matches!(find(&defs, "x"), Err(Error::UnknownAgent(n)) if n == "x"));
    }

    /// The tools the Rust engine offers to a run (the names after aliasing).
    /// The engine's tool names as the runner gives them (see `engine_tool_names` in the binary): no `ls`, `grep` or
    /// `find` (folded into bash), the web tools of the search crate, `todo`.
    const ENGINE_TOOLS: &[&str] = &[
        "read",
        "bash",
        "edit",
        "write",
        "web_search",
        "fetch_content",
        "get_search_content",
        "gemini_answer",
        "codex_answer",
        "todo",
        "subagent",
        "job",
        "contact_supervisor",
    ];

    fn resolved(name: &str) -> (AgentDef, Vec<String>) {
        let (defs, errors) = discover(&[config_agents()]);
        assert!(errors.is_empty(), "{errors:?}");
        let mut defs: Vec<AgentDef> = defs.into_iter().filter(|d| d.name == name).collect();
        let warnings = resolve_tools(&mut defs, ENGINE_TOOLS);
        (defs.remove(0), warnings)
    }

    #[test]
    fn lead_tools_resolve_to_engine_names() {
        let (def, warnings) = resolved("spidair-lead");
        let tools = def.tools.unwrap();
        for want in [
            "read",
            "subagent",
            "job",
            "web_search",
            "fetch_content",
            "get_search_content",
        ] {
            assert!(tools.iter().any(|t| t == want), "missing {want}: {tools:?}");
        }
        for gone in ["subagent_supervisor", "bg_wait", "ls", "grep", "find", "reuse_scout"] {
            assert!(!tools.iter().any(|t| t == gone), "{gone} kept: {tools:?}");
        }
        assert_eq!(tools.iter().filter(|t| *t == "subagent").count(), 1, "{tools:?}");
        assert_eq!(tools.first().map(String::as_str), Some("read"));
        assert_eq!(
            warnings,
            Vec::<String>::new(),
            "an alias or a name folded into bash loses nothing and is not reported"
        );
    }

    #[test]
    fn worker_tools_keep_the_editing_set() {
        let (def, warnings) = resolved("spidair-worker");
        let tools = def.tools.unwrap();
        for want in [
            "bash",
            "edit",
            "write",
            "read",
            "contact_supervisor",
            "web_search",
            "fetch_content",
        ] {
            assert!(tools.iter().any(|t| t == want), "missing {want}: {tools:?}");
        }
        assert!(!tools.iter().any(|t| t == "subagent"), "{tools:?}");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// The shipped lead, manager and worker keep `todo` and the web tools, and lose only what the engine has no
    /// equivalent for: the Todo tab of a session that spawns them has their lists, and a worker can search.
    #[test]
    fn the_shipped_agents_keep_todo_and_the_web_tools() {
        let (mut defs, errors) = in_dirs(&[shipped_agents()]);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(defs.len(), 3, "{defs:?}");
        // The files must stay loadable by the Node harness, where `todo` is an extension a child does not load: the
        // engine adds it, the files do not name it.
        assert!(
            defs.iter()
                .all(|d| !d.tools.as_deref().unwrap_or_default().iter().any(|t| t == "todo"))
        );
        let warnings = resolve_tools(&mut defs, ENGINE_TOOLS);
        with_always(&mut defs, &["todo"]);
        for def in &defs {
            let tools = def.tools.as_deref().unwrap_or_default();
            for want in ["read", "bash", "todo", "web_search", "fetch_content", "gemini_answer"] {
                assert!(
                    tools.iter().any(|t| t == want),
                    "{}: missing {want}: {tools:?}",
                    def.name
                );
            }
        }
        assert!(
            warnings
                .iter()
                .all(|w| w.ends_with("tool reuse_scout is not in the Rust engine; dropped")),
            "{warnings:?}"
        );
    }

    #[test]
    fn always_tools_join_a_list_once_and_leave_the_default_set_alone() {
        let mut defs = [
            parse("---\nname: a\ndescription: d\ntools: read, bash\n---", None).unwrap(),
            parse("---\nname: b\ndescription: d\ntools: todo, read\n---", None).unwrap(),
            parse("---\nname: c\ndescription: d\n---", None).unwrap(),
        ];
        with_always(&mut defs, &["todo"]);
        assert_eq!(defs[0].tools, Some(vec!["read".into(), "bash".into(), "todo".into()]));
        assert_eq!(
            defs[1].tools,
            Some(vec!["todo".into(), "read".into()]),
            "named once, order kept"
        );
        assert_eq!(defs[2].tools, None, "the default set already declares it");
    }

    #[test]
    fn manager_tools_resolve_like_lead() {
        let (def, warnings) = resolved("spidair-manager");
        let tools = def.tools.unwrap();
        assert!(tools.iter().any(|t| t == "subagent") && tools.iter().any(|t| t == "job"));
        assert!(!tools.iter().any(|t| t == "subagent_supervisor" || t == "bg_wait"));
        assert!(warnings.iter().all(|w| w.starts_with("spidair-manager: ")));
    }

    #[test]
    fn unknown_tool_is_dropped_with_warning() {
        let mut defs = [parse("---\nname: n\ndescription: d\ntools: read, teleport\n---", None).unwrap()];
        let warnings = resolve_tools(&mut defs, ENGINE_TOOLS);
        assert_eq!(defs[0].tools, Some(vec!["read".into()]));
        assert_eq!(warnings, ["n: tool teleport is not in the Rust engine; dropped"]);
    }

    #[test]
    fn alias_dedupes_and_keeps_order() {
        let text = "---\nname: n\ndescription: d\ntools: subagent, subagent_supervisor, bg_wait, job, read\n---";
        let mut defs = [parse(text, None).unwrap()];
        let warnings = resolve_tools(&mut defs, ENGINE_TOOLS);
        assert_eq!(
            defs[0].tools,
            Some(vec!["subagent".into(), "job".into(), "read".into()])
        );
        assert!(warnings.is_empty(), "an alias is the same tool: {warnings:?}");
    }

    fn with_mcp(value: &str) -> Result<AgentDef> {
        parse(&format!("---\nname: n\ndescription: d\nmcp: {value}\n---\nbody"), None)
    }

    /// `cache: long` asks for the 1 h prompt cache; `short` and no line keep 5 min, anything else is refused.
    #[test]
    fn an_agent_file_chooses_its_cache_lifetime() {
        let with = |line: &str| parse(&format!("---\nname: n\ndescription: d\n{line}---\n"), None);
        assert!(with("cache: long\n").unwrap().long_cache);
        assert!(!with("cache: short\n").unwrap().long_cache);
        assert!(!with("").unwrap().long_cache);
        let refused = with("cache: forever\n").unwrap_err().to_string();
        assert!(refused.contains("bad cache: forever"), "{refused}");
    }

    #[test]
    fn mcp_absent_means_no_broker_allow() {
        let def = parse("---\nname: n\ndescription: d\n---\n", None).unwrap();
        assert_eq!(def.mcp, None, "the runner reads None as no servers");
        assert_eq!(delegate().mcp, None);
    }

    #[test]
    fn mcp_keywords_and_lists_parse_into_the_broker_allow() {
        assert_eq!(with_mcp("all").unwrap().mcp, Some(Allow::All));
        assert_eq!(with_mcp("none").unwrap().mcp, Some(Allow::None));
        assert_eq!(with_mcp("").unwrap().mcp, Some(Allow::None), "empty list allows none");
        let def = with_mcp("fake, github ,").unwrap();
        let want = Allow::Servers(["fake".to_owned(), "github".to_owned()].into());
        assert_eq!(def.mcp, Some(want));
        assert!(def.mcp.as_ref().unwrap().allows("fake"));
        assert!(!def.mcp.as_ref().unwrap().allows("other"));
    }

    #[test]
    fn mcp_all_or_none_mixed_with_names_is_rejected() {
        for value in ["all, fake", "fake, all", "none, fake"] {
            let r = reason(&format!("---\nname: n\ndescription: d\nmcp: {value}\n---\n"));
            assert!(r.starts_with(&format!("bad mcp {value}: ")), "{value}: {r}");
        }
    }

    #[test]
    fn mcp_invalid_server_name_is_rejected() {
        for value in ["bad name", "../escape", "fake, a/b"] {
            let r = reason(&format!("---\nname: n\ndescription: d\nmcp: {value}\n---\n"));
            assert!(r.starts_with(&format!("bad mcp {value}: ")), "{value}: {r}");
        }
    }

    #[test]
    fn mcp_tool_names_survive_resolve_tools() {
        let text = "---\nname: n\ndescription: d\ntools: read, mcp__fake__echo, nope\nmcp: fake\n---";
        let mut defs = [parse(text, None).unwrap()];
        let warnings = resolve_tools(&mut defs, ENGINE_TOOLS);
        assert_eq!(defs[0].tools, Some(vec!["read".into(), "mcp__fake__echo".into()]));
        assert_eq!(warnings, ["n: tool nope is not in the Rust engine; dropped"]);
    }

    #[test]
    fn default_tool_set_is_left_alone() {
        let mut defs = [parse("---\nname: n\ndescription: d\n---", None).unwrap()];
        assert_eq!(resolve_tools(&mut defs, ENGINE_TOOLS), Vec::<String>::new());
        assert_eq!(defs[0].tools, None);
    }

    #[test]
    fn agent_scan_dirs_are_read_and_non_strings_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"subagents": {"agentScanDirs": ["/a", 3, null, "/b"]}}"#).unwrap();
        assert_eq!(scan_dirs(&file), [PathBuf::from("/a"), PathBuf::from("/b")]);
        fs::write(&file, r#"{"subagents": {"agentScanDirs": "/a"}}"#).unwrap();
        assert_eq!(scan_dirs(&file), Vec::<PathBuf>::new(), "not an array");
        fs::write(&file, r#"{"defaultModel": "m"}"#).unwrap();
        assert_eq!(scan_dirs(&file), Vec::<PathBuf>::new(), "no key");
        assert_eq!(
            scan_dirs(&dir.path().join("none.json")),
            Vec::<PathBuf>::new(),
            "missing file"
        );
    }

    #[test]
    fn agent_dirs_add_the_agent_dir_and_scan_dirs_before_the_project() {
        let home = Path::new("/home/u");
        let cwd = Path::new("/work");
        let default = Path::new("/home/u/.config/spidair/agent");
        let scan = [PathBuf::from("/scan/one")];
        assert_eq!(
            agent_dirs(Some(home), cwd, default, &[]),
            [
                PathBuf::from("/home/u/.config/spidair/agent/agents"),
                PathBuf::from("/work/.spidair/agents"),
            ]
        );
        let custom = Path::new("/opt/agent");
        assert_eq!(
            agent_dirs(Some(home), cwd, custom, &scan),
            [
                PathBuf::from("/home/u/.config/spidair/agent/agents"),
                PathBuf::from("/opt/agent/agents"),
                PathBuf::from("/scan/one"),
                PathBuf::from("/work/.spidair/agents"),
            ]
        );
        assert_eq!(
            agent_dirs(None, cwd, custom, &[]),
            [
                PathBuf::from("/opt/agent/agents"),
                PathBuf::from("/work/.spidair/agents")
            ]
        );
    }

    #[test]
    fn lead_file_names_are_resolved_and_each_change_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("spidair-lead.md"),
            "---\nname: lead\ndescription: test\ntools: read, subagent_supervisor, web_search, reuse_scout, contact_supervisor\n---\nYou lead.\n",
        )
        .unwrap();
        let available = [
            "read",
            "write",
            "subagent",
            "job",
            "contact_supervisor",
            "web_search",
            "fetch_content",
            "get_search_content",
        ];
        let (defs, problems) = load_agents(&[dir.path().to_path_buf()], None, false, &available);
        let lead = find(&defs, "lead").unwrap();
        assert_eq!(
            lead.tools.as_deref(),
            Some(
                &[
                    "read".to_owned(),
                    "subagent".to_owned(),
                    "web_search".to_owned(),
                    "contact_supervisor".to_owned()
                ][..]
            )
        );
        assert!(
            problems.contains(&"agent tools: lead: tool reuse_scout is not in the Rust engine; dropped".to_owned()),
            "{problems:?}"
        );
    }

    #[test]
    fn an_agent_with_bash_gets_job_and_one_without_does_not() {
        let mut defs = vec![
            AgentDef {
                name: "worker".into(),
                tools: Some(vec!["read".into(), "bash".into()]),
                ..AgentDef::default()
            },
            AgentDef {
                name: "researcher".into(),
                tools: Some(vec!["read".into(), "web_search".into()]),
                ..AgentDef::default()
            },
            AgentDef {
                name: "lead".into(),
                tools: Some(vec!["bash".into(), "job".into()]),
                ..AgentDef::default()
            },
            AgentDef {
                name: "default".into(),
                tools: None,
                ..AgentDef::default()
            },
        ];
        with_job_for_bash(&mut defs);
        let tools = |i: usize| defs[i].tools.clone().unwrap();
        assert_eq!(tools(0), ["read", "bash", "job"]);
        assert_eq!(tools(1), ["read", "web_search"]);
        assert_eq!(tools(2), ["bash", "job"], "not twice");
        assert!(defs[3].tools.is_none(), "the default set is left alone");
    }

    #[test]
    fn the_builtin_worker_resolves_with_job() {
        let (mut defs, errors) = builtin::definitions();
        assert!(errors.is_empty(), "{errors:?}");
        resolve_tools(&mut defs, ENGINE_TOOLS);
        with_job_for_bash(&mut defs);
        for name in ["worker", "delegate", "scout"] {
            let def = defs.iter().find(|d| d.name == name).unwrap();
            let tools = def.tools.as_ref().unwrap();
            assert!(tools.iter().any(|t| t == "job"), "{name}: {tools:?}");
        }
    }

    #[test]
    fn an_agent_inherits_context_and_skills_unless_its_file_says_no() {
        let def = parse("---\nname: x\ndescription: d\n---\nbody\n", None).unwrap();
        assert!(def.inherit_project_context && def.inherit_skills);
        let off = "---\nname: x\ndescription: d\ninheritProjectContext: false\ninheritSkills: false\n---\nbody\n";
        let def = parse(off, None).unwrap();
        assert!(!def.inherit_project_context && !def.inherit_skills);
    }

    #[test]
    fn a_runner_sees_the_builtin_scanned_and_project_agents_and_each_problem() {
        let dir = tempfile::tempdir().unwrap();
        let (cwd, agent_dir, scan) = (
            dir.path().join("work"),
            dir.path().join("agent"),
            dir.path().join("scan"),
        );
        let project = cwd.join(".spidair/agents");
        for d in [&project, &agent_dir, &scan] {
            fs::create_dir_all(d).unwrap();
        }
        let settings = serde_json::json!({"subagents": {"agentScanDirs": [scan]}});
        fs::write(agent_dir.join("settings.json"), settings.to_string()).unwrap();
        let file = |name: &str, tools: &str| format!("---\nname: {name}\ndescription: d\ntools: {tools}\n---\nbody\n");
        fs::write(scan.join("scanned.md"), file("scanned", "read, bg_wait")).unwrap();
        fs::write(project.join("mine.md"), file("mine", "read, teleport")).unwrap();
        fs::write(project.join("broken.md"), "no front matter").unwrap();
        let known = ["read", "bash", "edit", "write", "job", "subagent", "contact_supervisor"];
        let (defs, problems) = discover_for(None, &cwd, &agent_dir, &known, false);
        let tools = |name: &str| find(&defs, name).unwrap().tools.clone().unwrap();
        assert_eq!(tools("scanned"), ["read", "job"]);
        assert_eq!(tools("mine"), ["read"]);
        assert!(find(&defs, "delegate").is_ok(), "the built-in agents are there");
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("agent definition skipped: ") && p.contains("broken.md")),
            "{problems:?}"
        );
        assert!(
            problems.contains(&"agent tools: mine: tool teleport is not in the Rust engine; dropped".to_owned()),
            "{problems:?}"
        );
    }
}

#[cfg(test)]
#[path = "agents/repo_tests.rs"]
mod repo_tests;

#[cfg(test)]
#[path = "agents/yaml_tests.rs"]
mod yaml_tests;
