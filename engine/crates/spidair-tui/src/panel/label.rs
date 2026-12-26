//! The run-tree naming and glyphs, shared by every view that draws a run.
//!
//! One place holds how a run reads on screen: its role (manager, lead, worker), its shortened task label, the role
//! glyph drawn before the label, and the state glyph drawn for its status. The rail tree rows, the inline tree, the
//! spark list and the selected run's detail head all derive their text and marks here, so a run is named and marked
//! the same everywhere (the operator asked for a lead to read `lead · design` while its workers read `html design`
//! and `icon refactor`, with a role symbol instead of the word `spidair-worker`).
//!
//! The glyphs come in the three [`IconMode`]s the side panel already uses for its tab icons: Nerd Font glyphs by
//! default, single-cell symbols in unicode, plain ASCII otherwise. [`role_glyph`]'s codepoints are pinned against the
//! Nerd Fonts cheat sheet (glyphnames.json v3.5.1) by `role_glyphs_match_the_cheat_sheet`.

use spidair_subagents::{RunNode, RunStatus};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text::slice_or_empty;

/// Columns the task part of a label is shortened to before a role prefix or the row width cuts it further.
pub(crate) const LABEL_MAX: usize = 28;

/// The role of a run, from its shape (children) and its agent name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// The top coordinator (agent name contains `manager`).
    Manager,
    /// Owns an area and runs workers under it (has children, or the agent name contains `lead`).
    Lead,
    /// A leaf run that edits files (everything else).
    Worker,
}

/// The role of `node`. Children win over the agent name for a lead (a lead whose workers have finished is still a
/// lead); the agent name is the fallback that also catches a lead that has not started its workers yet.
pub(crate) fn role_of(node: &RunNode) -> Role {
    let agent = node.agent.to_lowercase();
    if agent.contains("manager") {
        Role::Manager
    } else if !node.children.is_empty() || agent.contains("lead") {
        Role::Lead
    } else {
        Role::Worker
    }
}

/// `spidair-worker` -> `worker`.
pub(crate) fn short_agent(agent: &str) -> &str {
    agent.strip_prefix("spidair-").unwrap_or(agent)
}

/// The shortened task label of a run: the first clause of its task, cleaned of boilerplate prefixes, cut to
/// [`LABEL_MAX`] columns at a word boundary, or the agent name when the task is empty.
pub(crate) fn task_label(node: &RunNode) -> String {
    let text = strip_boilerplate(node.task.trim());
    let clause = first_clause(&text);
    let label = shorten(clause, LABEL_MAX);
    if label.is_empty() {
        short_agent(&node.agent).to_owned()
    } else {
        label
    }
}

/// The full name of a run for the detail head: `lead · <label>`, `manager · <label>`, or the bare `<label>` for a
/// worker (the worker's role is carried by its glyph, never the word). Rows use [`row_label`], which can drop the
/// role word when the row is too narrow for it.
pub(crate) fn run_label(node: &RunNode) -> String {
    let label = task_label(node);
    format!("{}{label}", role_prefix(role_of(node)))
}

/// `lead · ` / `manager · `, empty for a worker.
fn role_prefix(role: Role) -> &'static str {
    match role {
        Role::Manager => "manager · ",
        Role::Lead => "lead · ",
        Role::Worker => "",
    }
}

/// The label of a run in a row `room` columns wide: the whole [`run_label`] when it fits, the role word with as much
/// of the task as fits after it, and — when even that would show nothing of the task — the task alone. The role word
/// never eats the task: at 30 columns the row still says what the run is doing, and the role glyph says who it is.
pub(crate) fn row_label(node: &RunNode, room: usize) -> String {
    /// Columns of task the role word has to leave room for to be worth its own columns.
    const TASK_MIN: usize = 6;
    let label = task_label(node);
    let prefix = role_prefix(role_of(node));
    let full = format!("{prefix}{label}");
    if prefix.is_empty() || full.width() <= room {
        return shorten(&full, room);
    }
    if room >= prefix.width() + TASK_MIN {
        return format!("{prefix}{}", shorten(&label, room - prefix.width()));
    }
    shorten(&label, room)
}

/// The one-cell role glyph of `role`. A nested child (`nested`) is a worker under a lead and gets the child marker
/// instead of the top-level worker glyph; a nested lead or manager keeps its own glyph.
pub(crate) fn role_glyph(role: Role, nested: bool, mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => match (role, nested) {
            (Role::Manager, _) => "\u{F0A8B}",    // nf-md-account_supervisor
            (Role::Lead, _) => "\u{F0CE3}",       // nf-md-account_tie
            (Role::Worker, false) => "\u{F05B5}", // nf-md-account_hard_hat
            (Role::Worker, true) => "\u{F0A89}",  // nf-md-account_child
        },
        IconMode::Unicode => match (role, nested) {
            (Role::Manager, _) => glyphs(mode).star,
            (Role::Lead, _) => glyphs(mode).diamond,
            (Role::Worker, false) => glyphs(mode).small,
            (Role::Worker, true) => glyphs(mode).closed,
        },
        IconMode::Ascii => match (role, nested) {
            (Role::Manager, _) => "M",
            (Role::Lead, _) => "L",
            (Role::Worker, false) => "w",
            (Role::Worker, true) => ">",
        },
    }
}

/// The six states a run glyph shows. [`RunStatus::Interrupted`] is folded into [`StateKind::Stopped`] (both are
/// "not working, not done"), so no two state glyphs look alike; the word in the detail pane still says "interrupted".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateKind {
    /// Working now (the spinner, or a filled dot when still).
    Running,
    /// Waiting for a free slot (a hollow circle).
    Queued,
    /// Finished with a report (a dim, small, quiet mark).
    Done,
    /// Ended with an error (a red `!`).
    Failed,
    /// Stopped or interrupted (a filled square).
    Stopped,
    /// Blocked on a supervisor's reply (the ask mark).
    Blocked,
}

/// The state a status shows as a glyph.
pub(crate) fn state_kind(status: RunStatus) -> StateKind {
    match status {
        RunStatus::Running => StateKind::Running,
        RunStatus::Queued => StateKind::Queued,
        RunStatus::Done => StateKind::Done,
        RunStatus::Failed => StateKind::Failed,
        RunStatus::Stopped | RunStatus::Interrupted => StateKind::Stopped,
        RunStatus::Waiting => StateKind::Blocked,
    }
}

/// The state glyph of `kind` in `mode`, one cell wide.
pub(crate) fn state_glyph(kind: StateKind, mode: IconMode) -> &'static str {
    match mode {
        IconMode::Ascii => match kind {
            StateKind::Running => "*",
            StateKind::Queued => "o",
            StateKind::Done => ".",
            StateKind::Failed => "!",
            StateKind::Stopped => "#",
            StateKind::Blocked => "?",
        },
        IconMode::Nerd => match kind {
            StateKind::Running => "●",
            StateKind::Queued => "◌",
            StateKind::Done => "·",
            StateKind::Failed => "!",
            StateKind::Stopped => "■",
            StateKind::Blocked => "?",
        },
        IconMode::Unicode => {
            let g = glyphs(mode);
            match kind {
                StateKind::Running => g.mark,
                StateKind::Queued => g.queued,
                StateKind::Done => "·",
                StateKind::Failed => "!",
                StateKind::Stopped => g.stopped,
                StateKind::Blocked => "?",
            }
        }
    }
}

/// The static icon of a status in the unicode set (running nodes show the spinner instead). Used for the activity
/// log's final-status lines, which are plain text and do not carry the panel's icon mode.
pub(crate) fn status_icon(status: RunStatus) -> &'static str {
    state_glyph(state_kind(status), IconMode::Unicode)
}

/// The word of a status, for the detail head and the activity log.
pub(crate) fn status_word(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Done => "done",
        RunStatus::Queued => "queued",
        RunStatus::Waiting => "waiting",
        RunStatus::Failed => "failed",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Stopped => "stopped",
    }
}

/// Strips boilerplate sentence and token prefixes: `You are ...`, then `Task:`/`Repo:`/`Goal:`/`Objective:`/`Job:`.
fn strip_boilerplate(mut text: &str) -> String {
    loop {
        text = text.trim_start();
        if let Some(rest) = strip_you_are(text) {
            text = rest;
            continue;
        }
        if let Some(rest) = strip_prefix_token(text) {
            text = rest;
            continue;
        }
        break;
    }
    text.trim().to_owned()
}

/// `You are ...` up to the end of its first sentence (the whole text when it has no sentence boundary).
fn strip_you_are(text: &str) -> Option<&str> {
    let lower = text.to_lowercase();
    if !(lower.starts_with("you are") || lower.starts_with("you're")) {
        return None;
    }
    let end = sentence_end(text).map_or(text.len(), |i| i + 1);
    Some(slice_or_empty(text, end..))
}

/// A leading `<name>:` boilerplate token.
fn strip_prefix_token(text: &str) -> Option<&str> {
    let lower = text.to_lowercase();
    for prefix in ["task:", "repo:", "goal:", "objective:", "job:"] {
        if lower.starts_with(prefix) {
            return Some(slice_or_empty(text, prefix.len()..));
        }
    }
    None
}

/// The first clause of `text`: everything up to the first sentence boundary.
fn first_clause(text: &str) -> &str {
    let text = text.trim();
    match sentence_end(text) {
        Some(end) => slice_or_empty(text, ..end).trim(),
        None => text,
    }
}

/// The byte index of the first sentence boundary in `text`: a `.`, `!` or `?` that ends the text or is followed by
/// a space (so the dot of a path or a version is no boundary), or any `;` or line break.
fn sentence_end(text: &str) -> Option<usize> {
    for (i, c) in text.char_indices() {
        match c {
            ';' | '\n' | '\r' => return Some(i),
            '.' | '!' | '?' => {
                let next = slice_or_empty(text, i + c.len_utf8()..).chars().next();
                if next.is_none_or(char::is_whitespace) {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `text` shortened to at most `max` columns, cut at a word boundary and ended with `…`; empty with no room at all.
pub(crate) fn shorten(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let room = max - 1; // one column for the ellipsis
    let mut boundary = None;
    let mut width = 0;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            boundary = Some(i);
        }
        width += c.width().unwrap_or(0);
        if width > room {
            break;
        }
    }
    let cut = boundary.unwrap_or_else(|| cut_byte(text, room));
    format!("{}…", slice_or_empty(text, ..cut).trim_end())
}

/// The byte index after the first `cols` columns of `s` (a hard cut when there is no word boundary).
fn cut_byte(s: &str, cols: usize) -> usize {
    crate::text::prefix_within(s, cols).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(agent: &str, task: &str, children: Vec<RunNode>) -> RunNode {
        RunNode {
            pid: None,
            id: "run-test".into(),
            parent: None,
            agent: agent.into(),
            model: None,
            thinking: None,
            task: task.into(),
            status: RunStatus::Running,
            depth: 0,
            cwd: "/w".into(),
            worktree: None,
            output: "/w/out.md".into(),
            started_ms: 1,
            ended_ms: None,
            turns: 0,
            tool_calls: 0,
            tokens: 0,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: String::new(),
            question: None,
            children,
        }
    }

    fn child(agent: &str) -> RunNode {
        node(agent, "child task", Vec::new())
    }

    #[test]
    fn label_strips_boilerplate_prefixes() {
        assert_eq!(
            task_label(&node("spidair-worker", "Task: design the page", vec![])),
            "design the page"
        );
        assert_eq!(
            task_label(&node("spidair-worker", "Repo: fix the parser", vec![])),
            "fix the parser"
        );
        assert_eq!(
            task_label(&node("spidair-worker", "You are a worker. Edit src/lib.rs", vec![])),
            "Edit src/lib.rs"
        );
        assert_eq!(
            task_label(&node("spidair-worker", "You're a lead. Design the html", vec![])),
            "Design the html"
        );
    }

    #[test]
    fn label_takes_the_first_clause() {
        assert_eq!(
            task_label(&node("spidair-worker", "design the page. then test it", vec![])),
            "design the page"
        );
        assert_eq!(
            task_label(&node("spidair-worker", "html design; icon refactor", vec![])),
            "html design"
        );
    }

    #[test]
    fn label_cuts_at_a_word_boundary_with_an_ellipsis() {
        let task = "refactor the status footer into a shared widget for the run panel";
        let label = task_label(&node("spidair-worker", task, vec![]));
        assert!(label.ends_with('…'), "{label}");
        assert!(label.width() <= LABEL_MAX, "{label}");
        assert_eq!(label, "refactor the status footer…");
    }

    #[test]
    fn one_long_word_is_cut_at_the_last_column_that_fits() {
        let worker = node("spidair-worker", "internationalization", vec![]);
        assert_eq!(row_label(&worker, 8), "interna…");
    }

    #[test]
    fn label_falls_back_to_the_agent_name() {
        assert_eq!(task_label(&node("spidair-lead", "", vec![])), "lead");
        assert_eq!(task_label(&node("spidair-worker", "   ", vec![])), "worker");
        assert_eq!(task_label(&node("spidair-manager", "Task:", vec![])), "manager");
    }

    #[test]
    fn roles_are_detected_from_children_and_the_agent_name() {
        assert_eq!(
            role_of(&node("spidair-lead", "x", vec![child("spidair-worker")])),
            Role::Lead
        );
        assert_eq!(
            role_of(&node("spidair-lead", "x", vec![])),
            Role::Lead,
            "agent name is the fallback"
        );
        assert_eq!(role_of(&node("spidair-worker", "x", vec![])), Role::Worker);
        assert_eq!(
            role_of(&node("spidair-worker", "x", vec![child("spidair-worker")])),
            Role::Lead,
            "children make a lead whatever the agent name"
        );
        assert_eq!(
            role_of(&node("spidair-manager", "x", vec![child("spidair-lead")])),
            Role::Manager
        );
    }

    #[test]
    fn row_label_drops_the_role_word_before_it_eats_the_task() {
        let lead = node("spidair-lead", "design the page", vec![child("spidair-worker")]);
        assert_eq!(row_label(&lead, 30), "lead · design the page");
        assert_eq!(row_label(&lead, 20), "lead · design the…");
        // Under `lead · ` plus a word of task there is no room: the task is what the row is for.
        assert_eq!(row_label(&lead, 8), "design…");
        assert_eq!(row_label(&lead, 0), "");
        let short = node("spidair-lead", "fix", vec![child("spidair-worker")]);
        assert_eq!(row_label(&short, 10), "lead · fix", "both fit exactly");
        let worker = node("spidair-worker", "html design", vec![]);
        assert_eq!(row_label(&worker, 8), "html…", "cut at the word, never mid-word");
    }

    #[test]
    fn run_label_prefixes_leads_and_managers_not_workers() {
        assert_eq!(
            run_label(&node("spidair-lead", "design", vec![child("spidair-worker")])),
            "lead · design"
        );
        assert_eq!(run_label(&node("spidair-worker", "html design", vec![])), "html design");
        assert_eq!(
            run_label(&node("spidair-manager", "plan", vec![child("spidair-lead")])),
            "manager · plan"
        );
    }

    #[test]
    fn state_glyphs_are_distinct_in_every_mode() {
        let kinds = [
            StateKind::Running,
            StateKind::Queued,
            StateKind::Done,
            StateKind::Failed,
            StateKind::Stopped,
            StateKind::Blocked,
        ];
        for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
            let mut seen = std::collections::HashSet::new();
            for kind in kinds {
                let glyph = state_glyph(kind, mode);
                assert!(seen.insert(glyph), "{mode:?}: {kind:?} repeats {glyph:?}");
            }
        }
    }

    #[test]
    fn role_glyphs_are_distinct_and_one_cell_in_every_mode() {
        let roles = [Role::Manager, Role::Lead, Role::Worker];
        for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
            let mut glyphs: Vec<&str> = roles.iter().map(|r| role_glyph(*r, false, mode)).collect();
            glyphs.push(role_glyph(Role::Worker, true, mode)); // the nested child marker
            let mut seen = std::collections::HashSet::new();
            for glyph in glyphs {
                assert!(seen.insert(glyph), "{mode:?}: {glyph:?} repeats");
                assert_eq!(glyph.width(), 1, "{mode:?}: {glyph:?} is one cell");
            }
        }
    }

    #[test]
    fn no_state_glyph_is_a_tick_and_done_is_a_quiet_one_cell_mark() {
        let kinds = [
            StateKind::Running,
            StateKind::Queued,
            StateKind::Done,
            StateKind::Failed,
            StateKind::Stopped,
            StateKind::Blocked,
        ];
        for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
            for kind in kinds {
                let glyph = state_glyph(kind, mode);
                assert_eq!(glyph.width(), 1, "{mode:?}: {kind:?} is one cell");
                assert!(!matches!(glyph, "✓" | "✔" | "✗" | "✘"), "{mode:?}: {kind:?} is a tick");
            }
        }
        // Done is the quiet mark, not a tick and not a success colour (see the rail's `icon_token`).
        assert_eq!(state_glyph(StateKind::Done, IconMode::Nerd), "·");
        assert_eq!(state_glyph(StateKind::Failed, IconMode::Nerd), "!");
    }

    #[test]
    fn role_glyphs_match_the_cheat_sheet() {
        // Nerd Fonts glyphnames.json v3.5.1: each code point is the one the cheat sheet gives for the name.
        assert_eq!(role_glyph(Role::Manager, false, IconMode::Nerd), "\u{F0A8B}"); // nf-md-account_supervisor
        assert_eq!(role_glyph(Role::Lead, true, IconMode::Nerd), "\u{F0CE3}"); // nf-md-account_tie
        assert_eq!(role_glyph(Role::Worker, false, IconMode::Nerd), "\u{F05B5}"); // nf-md-account_hard_hat
        assert_eq!(role_glyph(Role::Worker, true, IconMode::Nerd), "\u{F0A89}"); // nf-md-account_child
    }

    #[test]
    fn interrupted_reads_as_stopped_in_the_glyph_but_keeps_its_word() {
        assert_eq!(state_kind(RunStatus::Interrupted), StateKind::Stopped);
        assert_eq!(state_glyph(state_kind(RunStatus::Interrupted), IconMode::Unicode), "#");
        assert_eq!(status_word(RunStatus::Interrupted), "interrupted");
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// The byte cut for a label stays on a character boundary, and the text before it fits the columns.
        #[test]
        fn cut_byte_is_a_boundary_within_the_columns(text in hostile_text(), cols in 0usize..60) {
            let at = cut_byte(&text, cols);
            prop_assert!(text.is_char_boundary(at));
            prop_assert!(UnicodeWidthStr::width(slice_or_empty(&text, ..at)) <= cols);
        }

    }
}
