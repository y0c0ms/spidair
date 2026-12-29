//! Skill loading and injection for the spidair engine.
//!
//! Two readings of the same skills. [`available_skills`] is Pi's `<available_skills>` block, the listing the system
//! prompt carries, so the model knows which skills exist and reads one with the read tool. [`injection`] is the Node
//! `skill-inject` extension's way round: no listing, and the skill whose SKILL.md (name, triggers, description) best
//! fits a user prompt by BM25 goes in after it. The layout, the frontmatter and the matching follow that extension
//! and Pi's skill loader.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod bm25;
pub mod control;
mod frontmatter;
mod load;
pub mod store;

pub use control::Control;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A skill loaded from a SKILL.md.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// The frontmatter `name`, else the parent folder name.
    pub name: String,
    /// The frontmatter `description`. Never blank.
    pub description: String,
    /// The SKILL.md path.
    pub path: PathBuf,
    /// The file text after the frontmatter.
    pub body: String,
    triggers: Vec<String>,
    hidden: bool,
}

impl Skill {
    /// The model never invokes this skill (`disable-model-invocation: true`): it is started by the user only.
    #[must_use]
    pub fn user_only(&self) -> bool {
        self.hidden
    }
}

/// The text injected for one prompt: the best-matching skill, as the Node extension stores it after the user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    /// The skill's name.
    pub skill: String,
    /// The message text: the header naming the skill, the file and the body (capped).
    pub text: String,
}

/// The injection cap, in tokens (chars / 3.9, as the Node extension estimates).
const MAX_TOKENS: usize = 1200;
/// `MAX_TOKENS * 3.9`, the cap in UTF-16 units (JavaScript's `length`, as in the Node extension).
const MAX_CHARS: usize = 4680;

/// A temp file name beside `path` that no other write of this process uses (a counter) and no other process uses (its
/// pid), so two writers of one state file never share a temp file.
pub(crate) fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |f| f.to_string_lossy().into_owned());
    path.with_file_name(format!("{name}.{}.{n}.tmp", std::process::id()))
}

/// Loads the skills under the directories, in the given order. An unreadable or invalid SKILL.md is skipped.
#[must_use]
pub fn load_skills(dirs: &[PathBuf]) -> Vec<Skill> {
    load::load_dirs(dirs)
}

/// The skill whose BM25 score for the prompt is the highest and reaches the threshold. Skills that set
/// `disable-model-invocation` are never matched.
#[must_use]
pub fn best_match<'a>(prompt: &str, skills: &'a [Skill]) -> Option<&'a Skill> {
    let visible: Vec<&Skill> = skills.iter().filter(|s| !s.hidden).collect();
    let docs: Vec<bm25::Doc<'_>> = visible
        .iter()
        .map(|s| bm25::Doc {
            name: &s.name,
            description: &s.description,
            triggers: &s.triggers,
        })
        .collect();
    let index = bm25::build(&docs);
    let hits = bm25::search(&index, prompt);
    bm25::top_above_threshold(&hits).map(|i| visible[i])
}

/// Pi's skills section (`formatSkillsForPrompt` in Pi's `core/skills.js`): the lines placed under the prompt's
/// `<skills>` heading. None when every skill is hidden from the model (`disable-model-invocation`).
#[must_use]
pub fn available_skills(skills: &[Skill]) -> Option<String> {
    let visible: Vec<&Skill> = skills.iter().filter(|s| !s.hidden).collect();
    if visible.is_empty() {
        return None;
    }
    let mut lines = vec![
        "The following skills provide specialized instructions for specific tasks.".to_owned(),
        "Use the read tool to load a skill's file when the task matches its description.".to_owned(),
        "Resolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool \
         calls."
            .to_owned(),
        String::new(),
        "<available_skills>".to_owned(),
    ];
    for skill in visible {
        lines.push("  <skill>".to_owned());
        lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
        lines.push(format!(
            "    <description>{}</description>",
            escape_xml(&skill.description)
        ));
        lines.push(format!(
            "    <location>{}</location>",
            escape_xml(&skill.path.display().to_string())
        ));
        lines.push("  </skill>".to_owned());
    }
    lines.push("</available_skills>".to_owned());
    Some(lines.join("\n"))
}

/// Pi's `escapeXml`: the five XML entities, in this order.
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The injection for the prompt: the best match's text, or None when no skill matches.
#[must_use]
pub fn injection(prompt: &str, skills: &[Skill]) -> Option<Injection> {
    best_match(prompt, skills).map(|skill| Injection {
        skill: skill.name.clone(),
        text: injection_text(skill),
    })
}

fn injection_text(skill: &Skill) -> String {
    let file = skill.path.display().to_string();
    let text = format!(
        "Skill \"{}\" matches this request. Follow it where it applies.\nFile: {file}\n\n{}",
        skill.name,
        skill.body.trim()
    );
    cap(&text, &skill.path)
}

/// Keeps the text within [`MAX_CHARS`] UTF-16 units. A cut text ends with a footer that gives the full path. The
/// footer counts too.
fn cap(text: &str, path: &Path) -> String {
    if utf16_len(text) <= MAX_CHARS {
        return text.to_string();
    }
    let footer = format!("\n[cut at {MAX_TOKENS} tokens. Full file: {}]", path.display());
    let room = MAX_CHARS - utf16_len(&footer);
    let mut cut = prefix_utf16(text, room).to_string();
    if let Some(brk) = cut.rfind('\n')
        && utf16_len(&cut[..brk]) * 2 > room
    {
        cut.truncate(brk);
    }
    cut.push_str(&footer);
    cut
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The longest prefix of `text` within `units` UTF-16 units, cut on a char boundary.
fn prefix_utf16(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..i];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, description: &str, hidden: bool) -> Skill {
        Skill {
            name: name.to_owned(),
            description: description.to_owned(),
            path: PathBuf::from(format!("/pkg/skills-cluster/{name}/SKILL.md")),
            body: String::new(),
            triggers: Vec::new(),
            hidden,
        }
    }

    #[test]
    fn the_listing_is_pis_available_skills_block() {
        let skills = [
            skill("cluster-access", "Reach cluster nodes & <pods>.", false),
            skill("explicit-only", "Never listed.", true),
        ];
        assert_eq!(
            available_skills(&skills).unwrap(),
            "The following skills provide specialized instructions for specific tasks.\n\
             Use the read tool to load a skill's file when the task matches its description.\n\
             Resolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool \
             calls.\n\
             \n\
             <available_skills>\n\
             \x20 <skill>\n\
             \x20   <name>cluster-access</name>\n\
             \x20   <description>Reach cluster nodes &amp; &lt;pods&gt;.</description>\n\
             \x20   <location>/pkg/skills-cluster/cluster-access/SKILL.md</location>\n\
             \x20 </skill>\n\
             </available_skills>"
        );
        assert_eq!(available_skills(&[]), None, "no skill, no block");
        assert_eq!(
            available_skills(&[skill("explicit-only", "Never listed.", true)]),
            None,
            "a skill the model may not invoke is not a listing someone can use"
        );
    }

    #[test]
    fn cap_counts_utf16_units_and_cuts_on_chars() {
        let path = Path::new("/s/SKILL.md");
        // Astral characters are two UTF-16 units each, as in JavaScript.
        let astral = "\u{1F600}".repeat(3000);
        let capped = cap(&astral, path);
        assert!(utf16_len(&capped) <= MAX_CHARS);
        assert!(capped.ends_with("[cut at 1200 tokens. Full file: /s/SKILL.md]"));
        assert_eq!(prefix_utf16("ab\u{1F600}c", 3), "ab");
        assert_eq!(prefix_utf16("short", 99), "short");
    }

    #[test]
    fn temp_names_are_unique_per_write_and_beside_the_file() {
        let path = Path::new("/agent/skills-state.json");
        let (a, b) = (temp_path(path), temp_path(path));
        assert_ne!(a, b);
        assert_eq!(a.parent(), path.parent());
        assert!(a.to_string_lossy().ends_with(".tmp") && a.to_string_lossy().contains("skills-state.json."));
    }
}
