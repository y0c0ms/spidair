//! The default system prompt (Pi's `core/system-prompt.js`) and the project context files it carries
//! (Pi's `loadProjectContextFiles` in `core/resource-loader.js`).

use std::path::{Path, PathBuf};

/// Context file names Pi looks for, in order; the first one found in a directory wins.
const CONTEXT_FILES: [&str; 5] = ["AGENTS.override.md", "AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];

/// Pi's one-line description and guidelines of each built-in tool (`*ToolSystemPromptContribution`).
fn tool_prompt(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match name {
        "read" => (
            "Read file contents",
            &["Use read to examine files instead of cat or sed."],
        ),
        "bash" => ("Execute bash commands (ls, grep, find, etc.)", &[]),
        "edit" => (
            "Make precise file edits with exact text replacement, including multiple disjoint edits in one call",
            &[
                "Use edit for targeted changes. Batch changes to one file in a single call.",
                "Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and \
                 non-overlapping; merge nearby changes without including large unchanged regions.",
            ],
        ),
        "write" => (
            "Create or overwrite files",
            &["Use write only for new files or complete rewrites."],
        ),
        "grep" => ("Search file contents for patterns (respects .gitignore)", &[]),
        "find" => ("Find files by glob pattern (respects .gitignore)", &[]),
        "ls" => ("List directory contents", &[]),
        crate::browser_tool::TOOL_NAME => (
            crate::browser_tool::PROMPT_SNIPPET,
            &[crate::browser_tool::PROMPT_GUIDELINE],
        ),
        // The default-on extensions' tools: their own `promptSnippet`, so the prompt names them as Node's does.
        "answer" => ("Send your answer to the operator's open question in their inbox", &[]),
        "ask" => (
            "Put a question to the operator in their inbox without waiting for the answer",
            &[],
        ),
        "progress" => ("Record a real milestone for the operator's progress log", &[]),
        "afk" => (ext_builtin::AFK_PROMPT_SNIPPET, &[]),
        "feedback" => (ext_builtin::FEEDBACK_PROMPT_SNIPPET, &[]),
        _ => return None,
    })
}

/// A context file: where it was found and its text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ContextFile {
    pub(crate) path: PathBuf,
    pub(crate) content: String,
}

/// The first context file of `dir`. A file that is not UTF-8 is read with replacement characters rather than passed over
/// for the next name; one that is there but cannot be read is passed over with a startup notice that names it.
fn context_file_in(dir: &Path) -> Option<ContextFile> {
    CONTEXT_FILES.iter().map(|name| dir.join(name)).find_map(|path| {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    spidair_types::startup_notice(&format!("context file {} not read: {e}", path.display()));
                }
                return None;
            }
        };
        let content = String::from_utf8_lossy(&bytes);
        let content = content.strip_prefix('\u{feff}').unwrap_or(&content).to_owned();
        Some(ContextFile { path, content })
    })
}

/// The global context file of `agent_dir`, then those of `cwd` and its ancestors, outermost first.
pub(crate) fn load_context_files(cwd: &Path, agent_dir: &Path) -> Vec<ContextFile> {
    let mut files: Vec<ContextFile> = context_file_in(agent_dir).into_iter().collect();
    let mut ancestors: Vec<ContextFile> = cwd
        .ancestors()
        .filter_map(context_file_in)
        .filter(|f| files.iter().all(|g| g.path != f.path))
        .collect();
    ancestors.reverse();
    files.extend(ancestors);
    files
}

/// Whether `rg` is on `PATH` (checked once per process). Tests take it as present, so the expected prompts do not
/// depend on the machine.
fn rg_on_path() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if cfg!(test) {
        return true;
    }
    *FOUND.get_or_init(|| {
        let exe = if cfg!(windows) { "rg.exe" } else { "rg" };
        spidair_types::path_dirs().iter().any(|dir| dir.join(exe).is_file())
    })
}

fn rules(tools: &[&str]) -> String {
    let mut rules: Vec<&str> = Vec::new();
    let has = |n: &str| tools.contains(&n);
    if has("bash") && !has("grep") && !has("find") && !has("ls") {
        // Pi's words name rg, which a machine may not have (a model reviewing its setup flagged a rule it could not be
        // sure to follow): grep stands in when rg is not on PATH. The same length either way.
        rules.push(if rg_on_path() {
            "Use bash for file operations like ls, rg, find"
        } else {
            "Use bash for file operations like ls, grep, find"
        });
    }
    for (_, guidelines) in tools.iter().filter_map(|t| tool_prompt(t)) {
        rules.extend(guidelines);
    }
    rules.extend([
        "Be concise in your responses",
        "Show file paths clearly when working with files",
    ]);
    let mut seen = Vec::new();
    rules.retain(|r| {
        let new = !seen.contains(r);
        seen.push(r);
        new
    });
    rules.iter().map(|r| format!("- {r}")).collect::<Vec<_>>().join("\n")
}

/// The operator's rules: the `Operator rules` section of the repo's `DECISIONS.md`, extracted by `build.rs`. It is the same
/// text in every run, on every machine (no timestamp, no per-machine copy); only the operator edits it.
pub(crate) const OPERATOR_RULES: &str = include_str!(concat!(env!("OUT_DIR"), "/operator_rules.md"));

/// The operator rules as the prompt renders them, for a prompt that replaces the default sections.
pub(crate) fn operator_rules_text() -> String {
    SystemPrompt::from_sections([section(OPERATOR_RULES_SECTION, OPERATOR_RULES)]).text()
}

/// The name of the operator rules section, rendered as `<operator_rules>`.
pub(crate) const OPERATOR_RULES_SECTION: &str = "operator_rules";

/// Pi's section names in the order Pi renders them. A name not listed here follows them, in the order it was added.
pub(crate) const SECTION_ORDER: [&str; 9] = [
    "preamble",
    OPERATOR_RULES_SECTION,
    "tools",
    "rules",
    "docs",
    "addendum",
    "project_context",
    "skills",
    "cwd",
];

/// One named part of the system prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptSection {
    /// The section name; also the element name it is wrapped in (except `preamble`).
    pub(crate) name: String,
    /// The section text.
    pub(crate) body: String,
}

/// The system prompt as ordered named sections (Pi's `buildSystemPromptSections` in `core/system-prompt.js`).
///
/// Each section renders as `<name>\n{body}\n</name>` and sections are joined by blank lines, except `preamble`, which
/// is the opening text and renders bare. Empty sections are left out (Pi skips empty custom sections).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SystemPrompt {
    sections: Vec<PromptSection>,
}

fn rank(name: &str) -> usize {
    SECTION_ORDER
        .iter()
        .position(|known| *known == name)
        .unwrap_or(SECTION_ORDER.len())
}

impl SystemPrompt {
    /// The prompt with `sections` added in order; a later section with the same name replaces an earlier one.
    pub(crate) fn from_sections(sections: impl IntoIterator<Item = PromptSection>) -> Self {
        let mut prompt = Self::default();
        for section in sections {
            prompt.set_section(section.name, section.body);
        }
        prompt
    }

    /// Replace the body of section `name`, or add it at its place in the order.
    pub(crate) fn set_section(&mut self, name: impl Into<String>, body: impl Into<String>) {
        let name = name.into();
        let body = body.into();
        match self.sections.iter_mut().find(|s| s.name == name) {
            Some(section) => section.body = body,
            None => self.sections.push(PromptSection { name, body }),
        }
        self.sections.sort_by_key(|s| rank(&s.name));
    }

    /// Remove section `name`. Returns whether it was present.
    #[cfg(test)]
    pub(crate) fn remove_section(&mut self, name: &str) -> bool {
        let before = self.sections.len();
        self.sections.retain(|s| s.name != name);
        self.sections.len() != before
    }

    /// The sections in render order.
    #[cfg(test)]
    pub(crate) fn sections(&self) -> &[PromptSection] {
        &self.sections
    }

    /// The rendered prompt text, as sent to the model.
    pub(crate) fn text(&self) -> String {
        self.sections
            .iter()
            .filter(|s| !s.body.is_empty())
            .map(|s| {
                if s.name == "preamble" {
                    s.body.clone()
                } else {
                    format!("<{0}>\n{1}\n</{0}>", s.name, s.body)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// The opening sentence of Pi's system prompt.
const PREAMBLE: &str = "You are a coding assistant running inside spidair, a coding agent harness. Help users inspect files, run \
    commands, and modify code.";

/// Pi's default system prompt for `tools` in `cwd` as named sections, with the context files and today's date
/// (`YYYY-MM-DD`).
pub(crate) fn default_prompt(tools: &[&str], cwd: &Path, context: &[ContextFile], date: &str) -> SystemPrompt {
    let listed: Vec<String> = tools
        .iter()
        .filter_map(|t| tool_prompt(t).map(|(snippet, _)| format!("- {t}: {snippet}")))
        .collect();
    let listed = if listed.is_empty() {
        "(none)".to_owned()
    } else {
        listed.join("\n")
    };
    let mut prompt = SystemPrompt::from_sections([
        section("preamble", PREAMBLE),
        section("tools", format!("{listed}\n\nAdditional tools may be available.")),
        section("rules", rules(tools)),
    ]);
    if !context.is_empty() {
        let mut text = vec!["Project-specific instructions and guidelines:".to_owned()];
        text.extend(context.iter().map(|f| {
            format!(
                "<project_instructions path=\"{}\">\n{}\n</project_instructions>",
                f.path.display(),
                f.content
            )
        }));
        prompt.set_section("project_context", text.join("\n\n"));
    }
    prompt.set_section("cwd", cwd.display().to_string().replace('\\', "/"));
    prompt.set_section("date", date);
    prompt
}

fn section(name: &str, body: impl Into<String>) -> PromptSection {
    PromptSection {
        name: name.to_owned(),
        body: body.into(),
    }
}

/// Pi's default system prompt as text (see [`default_prompt`]).
#[cfg(test)]
pub(crate) fn system_prompt(tools: &[&str], cwd: &Path, context: &[ContextFile], date: &str) -> String {
    default_prompt(tools, cwd, context, date).text()
}

/// The efficiency lines of the headless prompt (Pi's `LEAN_LINES` in `extensions/lean-prompt/prompt.ts`).
const LEAN_LINES: [&str; 4] = [
    "Batch independent read-only tool calls in one response.",
    "Do not re-read files you already have unless they changed.",
    "When verification passes, stop. Final reply: one short line.",
    "Use tool paths relative to the working directory, not absolute.",
];

/// The docs section of the headless prompt: one line, so the model does not read Pi's documentation.
const LEAN_DOCS: &str = "Pi documentation is not needed in this run.";

/// The headless prompt: the docs section shrinks to one line and the efficiency lines get their own section.
/// Applying it again gives the same prompt.
pub(crate) fn lean(mut prompt: SystemPrompt) -> SystemPrompt {
    prompt.set_section("docs", LEAN_DOCS);
    prompt.set_section("efficiency", LEAN_LINES.join("\n"));
    prompt
}

/// True only for the headless profile (`SPIDAIR_PROFILE=headless`). An unset or other profile keeps Pi's prompt.
pub(crate) fn is_headless(profile: Option<&str>) -> bool {
    profile == Some("headless")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operator_rules_are_the_root_decisions_section_when_the_repo_has_it() {
        // The export has no root DECISIONS.md: the test then has nothing to compare with.
        let Ok(text) = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../DECISIONS.md"))
        else {
            return;
        };
        let heading = "## Operator rules\n";
        let start = text.find(heading).expect("DECISIONS.md has the Operator rules section") + heading.len();
        let rest = &text[start..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        assert_eq!(OPERATOR_RULES, rest[..end].trim());
    }

    #[test]
    fn prompt_lists_tools_rules_context_cwd_and_date() {
        let ctx = [ContextFile {
            path: "/p/AGENTS.md".into(),
            content: "Use tabs.".into(),
        }];
        let p = system_prompt(&["read", "bash", "ls", "job"], Path::new("/p"), &ctx, "2026-11-28");
        assert!(p.starts_with("You are a coding assistant running inside spidair"));
        assert!(p.contains("<tools>\n- read: Read file contents\n- bash: Execute bash commands (ls, grep, find, etc.)\n- ls: List directory contents\n\nAdditional tools may be available.\n</tools>"));
        assert!(p.contains("<rules>\n- Use read to examine files instead of cat or sed.\n- Be concise"));
        assert!(!p.contains("Use bash for file operations"));
        assert!(p.contains("<project_instructions path=\"/p/AGENTS.md\">\nUse tabs.\n</project_instructions>"));
        assert!(p.ends_with("<cwd>\n/p\n</cwd>\n\n<date>\n2026-11-28\n</date>"));
        // The default-on extensions' tools carry their own one-line snippet, as Node's `promptSnippet` does.
        let ext = system_prompt(&["afk", "feedback"], Path::new("/p"), &[], "d");
        assert!(
            ext.contains("- afk: Turn on away mode when the user says they are leaving"),
            "{ext}"
        );
        assert!(
            ext.contains("- feedback: Report harness friction that wasted your tokens or time"),
            "{ext}"
        );
        let bare = system_prompt(&["bash"], Path::new("/p"), &[], "d");
        assert!(bare.contains("- Use bash for file operations like ls, rg, find"));
        assert!(!bare.contains("project_context"));
        assert!(system_prompt(&[], Path::new("/"), &[], "d").contains("<tools>\n(none)"));
    }

    #[test]
    fn an_agents_file_that_is_not_utf8_is_read_and_not_passed_over() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("AGENTS.md"), b"\xe9 rules").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("CLAUDE.md"), "other rules").unwrap_or_else(|e| panic!("{e}"));
        let found = context_file_in(dir.path()).expect("a context file");
        assert_eq!(found.path, dir.path().join("AGENTS.md"));
        assert_eq!(found.content, "\u{fffd} rules");
    }

    #[cfg(unix)]
    #[test]
    fn a_context_file_that_cannot_be_read_is_named_in_a_notice() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        // A folder under the file's name: there, but not readable as a file.
        std::fs::create_dir(dir.path().join("AGENTS.md")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.path().join("CLAUDE.md"), "other rules").unwrap_or_else(|e| panic!("{e}"));
        let found = context_file_in(dir.path()).expect("a context file");
        assert_eq!(found.content, "other rules");
        let named = format!("context file {} not read", dir.path().join("AGENTS.md").display());
        let notices = spidair_types::take_startup_notices();
        assert!(notices.iter().any(|n| n.starts_with(&named)), "{notices:?}");
    }

    #[test]
    fn context_files_global_then_outermost_first() {
        let dir = tempfile::tempdir().unwrap();
        let (agent, outer) = (dir.path().join("agent"), dir.path().join("repo"));
        let inner = outer.join("sub");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(agent.join("AGENTS.md"), "global").unwrap();
        std::fs::write(outer.join("CLAUDE.md"), "\u{feff}outer").unwrap();
        std::fs::write(inner.join("AGENTS.md"), "inner").unwrap();
        std::fs::write(inner.join("CLAUDE.md"), "ignored").unwrap();
        let files = load_context_files(&inner, &agent);
        let texts: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(texts[0], "global");
        assert_eq!(&texts[texts.len() - 2..], ["outer", "inner"]);
        assert_eq!(load_context_files(&agent, &agent).len(), files.len() - 2);
    }

    /// The default prompt as the engine built it before the sections existed (byte for byte).
    const GOLDEN_FULL: &str = r#"You are a coding assistant running inside spidair, a coding agent harness. Help users inspect files, run commands, and modify code.

<tools>
- read: Read file contents
- bash: Execute bash commands (ls, grep, find, etc.)
- edit: Make precise file edits with exact text replacement, including multiple disjoint edits in one call
- write: Create or overwrite files
- ls: List directory contents

Additional tools may be available.
</tools>

<rules>
- Use read to examine files instead of cat or sed.
- Use edit for targeted changes. Batch changes to one file in a single call.
- Each edits[].oldText must exactly and uniquely match the original file. Keep matches short and non-overlapping; merge nearby changes without including large unchanged regions.
- Use write only for new files or complete rewrites.
- Be concise in your responses
- Show file paths clearly when working with files
</rules>

<project_context>
Project-specific instructions and guidelines:

<project_instructions path="/p/AGENTS.md">
Use tabs.
</project_instructions>
</project_context>

<cwd>
/p/sub
</cwd>

<date>
2026-11-28
</date>"#;

    const GOLDEN_BARE: &str = r"You are a coding assistant running inside spidair, a coding agent harness. Help users inspect files, run commands, and modify code.

<tools>
- read: Read file contents
- grep: Search file contents for patterns (respects .gitignore)

Additional tools may be available.
</tools>

<rules>
- Use read to examine files instead of cat or sed.
- Be concise in your responses
- Show file paths clearly when working with files
</rules>

<cwd>
/w
</cwd>

<date>
2026-01-02
</date>";

    fn full_context() -> Vec<ContextFile> {
        vec![ContextFile {
            path: "/p/AGENTS.md".into(),
            content: "Use tabs.".into(),
        }]
    }

    #[test]
    fn default_prompt_is_byte_identical_to_the_pre_section_engine() {
        let full = system_prompt(
            &["read", "bash", "edit", "write", "ls", "job"],
            Path::new("/p/sub"),
            &full_context(),
            "2026-11-28",
        );
        assert_eq!(full, GOLDEN_FULL);
        let bare = system_prompt(&["read", "job", "grep"], Path::new("/w"), &[], "2026-01-02");
        assert_eq!(bare, GOLDEN_BARE);
    }

    #[test]
    fn default_prompt_sections_follow_pi_names_and_order() {
        let prompt = default_prompt(&["read", "bash"], Path::new("/p"), &full_context(), "d");
        let names: Vec<&str> = prompt.sections().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["preamble", "tools", "rules", "project_context", "cwd", "date"]);
    }

    #[test]
    fn the_skills_section_sits_between_the_project_context_and_the_cwd_as_in_pi() {
        // Pi's order (`buildSystemPromptSections` in core/system-prompt.js): skills after the project context, before
        // the working directory. The body is `spidair_skills::available_skills` (see the skills module).
        let listing = "The following skills provide specialized instructions for specific tasks.\n\n<available_skills>\n\
                       </available_skills>";
        let mut prompt = default_prompt(&["read", "bash"], Path::new("/p"), &full_context(), "d");
        prompt.set_section("skills", listing);
        let names: Vec<&str> = prompt.sections().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["preamble", "tools", "rules", "project_context", "skills", "cwd", "date"]
        );
        assert!(prompt.text().contains(&format!(
            "</project_context>\n\n<skills>\n{listing}\n</skills>\n\n<cwd>"
        )));
    }

    #[test]
    fn lean_shrinks_docs_and_adds_the_efficiency_lines_last() {
        let text = lean(default_prompt(&["read", "bash"], Path::new("/p"), &[], "d")).text();
        assert_eq!(
            text,
            "You are a coding assistant running inside spidair, a coding agent harness. Help users inspect files, run commands, and modify code.\n\n\
             <tools>\n- read: Read file contents\n- bash: Execute bash commands (ls, grep, find, etc.)\n\nAdditional tools may be available.\n</tools>\n\n\
             <rules>\n- Use bash for file operations like ls, rg, find\n- Use read to examine files instead of cat or sed.\n- Be concise in your responses\n- Show file paths clearly when working with files\n</rules>\n\n\
             <docs>\nPi documentation is not needed in this run.\n</docs>\n\n\
             <cwd>\n/p\n</cwd>\n\n\
             <date>\nd\n</date>\n\n\
             <efficiency>\nBatch independent read-only tool calls in one response.\n\
             Do not re-read files you already have unless they changed.\n\
             When verification passes, stop. Final reply: one short line.\n\
             Use tool paths relative to the working directory, not absolute.\n</efficiency>"
        );
    }

    #[test]
    fn lean_keeps_guidelines_tools_and_context() {
        let text = lean(default_prompt(
            &["read", "bash", "edit"],
            Path::new("/p"),
            &full_context(),
            "d",
        ))
        .text();
        for line in [
            "- Use read to examine files instead of cat or sed.",
            "- Be concise in your responses",
            "Additional tools may be available.",
            "<project_instructions path=\"/p/AGENTS.md\">",
        ] {
            assert!(text.contains(line), "missing: {line}");
        }
        assert!(!text.contains("Pi documentation (read only"));
    }

    #[test]
    fn lean_is_idempotent() {
        let once = lean(default_prompt(&["read", "bash"], Path::new("/p"), &[], "d"));
        let twice = lean(once.clone());
        assert_eq!(twice.text(), once.text());
    }

    #[test]
    fn browser_view_is_listed_with_its_guideline_only_when_offered() {
        let with = system_prompt(&["read", "browser_view"], Path::new("/"), &[], "d");
        assert!(with.contains("- browser_view: Open, close or check the live browser view in the side panel"));
        assert!(with.contains("- Use browser_view to show the browser view in the side panel"));
        let without = system_prompt(&["read"], Path::new("/"), &[], "d");
        assert!(!without.contains("browser_view"));
    }

    #[test]
    fn is_headless_only_for_the_headless_profile() {
        assert!(is_headless(Some("headless")));
        for value in [None, Some(""), Some("interactive"), Some("auto"), Some("Headless")] {
            assert!(!is_headless(value), "{value:?}");
        }
    }

    fn section(name: &str, body: &str) -> PromptSection {
        PromptSection {
            name: name.to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn sections_render_with_pi_wrapping_and_a_bare_preamble() {
        let prompt = SystemPrompt::from_sections([
            section("cwd", "/p"),
            section("preamble", "You are a helper."),
            section("tools", "- read: Read"),
        ]);
        assert_eq!(
            prompt.text(),
            "You are a helper.\n\n<tools>\n- read: Read\n</tools>\n\n<cwd>\n/p\n</cwd>"
        );
    }

    #[test]
    fn from_sections_sorts_stably_into_pi_order() {
        let prompt = SystemPrompt::from_sections([
            section("zeta", "z1"),
            section("cwd", "c"),
            section("alpha", "a"),
            section("rules", "r"),
            section("tools", "t"),
            section("preamble", "p"),
            section("beta", "b"),
        ]);
        let names: Vec<&str> = prompt.sections().iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["preamble", "tools", "rules", "cwd", "zeta", "alpha", "beta"]);
    }

    #[test]
    fn later_section_with_the_same_name_replaces_the_earlier() {
        let prompt = SystemPrompt::from_sections([section("rules", "old"), section("rules", "new")]);
        assert_eq!(prompt.text(), "<rules>\nnew\n</rules>");
    }

    #[test]
    fn set_section_replaces_in_place_or_inserts_in_order() {
        let mut prompt = SystemPrompt::from_sections([section("tools", "t"), section("cwd", "c")]);
        prompt.set_section("tools", "t2");
        prompt.set_section("docs", "d");
        prompt.set_section("custom", "x");
        assert_eq!(
            prompt.text(),
            "<tools>\nt2\n</tools>\n\n<docs>\nd\n</docs>\n\n<cwd>\nc\n</cwd>\n\n<custom>\nx\n</custom>"
        );
    }

    #[test]
    fn remove_section_reports_whether_it_was_there() {
        let mut prompt = SystemPrompt::from_sections([section("docs", "d"), section("cwd", "c")]);
        assert!(prompt.remove_section("docs"));
        assert!(!prompt.remove_section("docs"));
        assert_eq!(prompt.text(), "<cwd>\nc\n</cwd>");
    }

    #[test]
    fn empty_sections_are_left_out() {
        let mut prompt = SystemPrompt::from_sections([section("docs", ""), section("cwd", "c")]);
        prompt.set_section("addendum", "");
        assert_eq!(prompt.text(), "<cwd>\nc\n</cwd>");
        assert_eq!(SystemPrompt::default().text(), "");
    }

    #[test]
    fn setting_the_same_sections_again_gives_the_same_text() {
        let mut prompt = SystemPrompt::from_sections([section("preamble", "p"), section("cwd", "c")]);
        let once = prompt.text();
        prompt.set_section("cwd", "c");
        prompt.set_section("preamble", "p");
        assert_eq!(prompt.text(), once);
    }
}
