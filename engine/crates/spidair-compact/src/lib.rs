//! No-model compaction and recall (docs/engine/VCC-COMPACTION.md).
//!
//! [`compact`] turns the dropped session entries plus the previous summary into a new summary without a model
//! call; [`RecallIndex`] and [`RecallTool`] let the model search and read the full session JSONL by `#N` ref.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod extract;
mod headless;
mod index;
mod merge;
mod normalize;
mod recall;

pub use headless::{HeadlessInput, KEEP_TOKENS, headless_summary, pi_context_tokens, pi_cut_index, pi_message_tokens};
pub use index::{Hit, RecallIndex, counted_entry};
pub use recall::{RecallTool, SessionFile};

/// One session entry handed to compaction. `n` = the entry's `#N` ref ([`counted_entry`]'s numbering: the position
/// among the session's message entries, which is what a summary cites and recall expands), `None` for an entry
/// outside it (a custom message, a branch summary).
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// The entry's `#N` ref, when it has one.
    pub n: Option<u64>,
    /// The entry's message.
    pub message: &'a spidair_types::Message,
}

/// What one compaction gets.
#[derive(Debug, Clone, Copy, Default)]
pub struct CompactInput<'a> {
    /// Entries dropped from the context, oldest first.
    pub dropped: &'a [Source<'a>],
    /// Summary of the previous compaction, if any.
    pub previous_summary: Option<&'a str>,
}

/// Target size of a summary in tokens (hard cap).
pub const SUMMARY_MAX_TOKENS: usize = 8000;

/// Tokens (estimated) of the recent tail a compaction keeps verbatim.
pub const TAIL_TOKENS: usize = 22_000;

/// Builds the summary text for `input` (no model call). Never panics on malformed messages.
pub fn compact(input: &CompactInput<'_>) -> String {
    let fresh = extract::sections(&normalize::items(input.dropped));
    let prev = input.previous_summary.map(merge::parse).unwrap_or_default();
    merge::summary(prev, fresh)
}

/// Index of the first entry to keep: the kept tail holds at least [`TAIL_TOKENS`] (estimated) and starts at a
/// user message, or at an assistant message when no user message qualifies (a run with one prompt and a long tool
/// loop). A cut keeps each tool result with its call, since a result follows the call that asked for it. 0 when there
/// is nothing to drop.
pub fn cut_index(entries: &[Source<'_>]) -> usize {
    let mut tail = 0;
    for (i, e) in entries.iter().enumerate().rev() {
        tail += normalize::message_tokens(e.message);
        if tail >= TAIL_TOKENS {
            return cut_at_or_before(entries, i);
        }
    }
    0
}

/// The newest user message, else the newest assistant message, at or before `at`, that drops something. The context
/// starts with the summaries of earlier compactions; a cut at or before the first message after them drops only those
/// summaries (0 when no later cut exists).
fn cut_at_or_before(entries: &[Source<'_>], at: usize) -> usize {
    let summaries = entries
        .iter()
        .take_while(|e| matches!(e.message, spidair_types::Message::CompactionSummary(_)))
        .count();
    if at <= summaries {
        return 0;
    }
    // A cut at `c` drops `entries[..c]`: the first droppable cut is `summaries + 1`.
    let window = &entries[summaries + 1..=at];
    let newest = |is_cut: fn(&spidair_types::Message) -> bool| {
        window
            .iter()
            .rposition(|e| is_cut(e.message))
            .map(|r| summaries + 1 + r)
    };
    newest(|m| matches!(m, spidair_types::Message::User(_)))
        .or_else(|| newest(|m| matches!(m, spidair_types::Message::Assistant(_))))
        .unwrap_or(0)
}

/// Rough token count (chars / 4, like pi-vcc's token-estimate).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_types::Message;

    use super::*;
    use crate::extract::tests::{call, result, said, sources, user};

    #[test]
    fn estimate_tokens_is_chars_over_four() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(compact(&CompactInput::default()), "");
    }

    /// One chunk of a session: `users` plain user turns, each with a reply, a read, an edit and a test run.
    fn chunk(first: usize, users: usize) -> Vec<Message> {
        let mut out = Vec::new();
        for i in first..first + users {
            out.push(user(&format!(
                "please look at module {i} and tell me what it does {}",
                "lorem ".repeat(60)
            )));
            out.push(said(&format!("Module {i} parses input. {}", "detail ".repeat(80))));
            out.push(call(&format!("r{i}"), "read", json!({"path": format!("src/m{i}.rs")})));
            out.push(result(&format!("r{i}"), &"line\n".repeat(300), None));
            out.push(call(
                &format!("e{i}"),
                "edit",
                json!({"path": format!("src/m{i}.rs"), "newText": "fn x()"}),
            ));
            out.push(call(
                &format!("b{i}"),
                "bash",
                json!({"command": format!("cargo test -p m{i}")}),
            ));
            out.push(result(&format!("b{i}"), "test result: ok. 3 passed", None));
        }
        out
    }

    #[test]
    fn standing_instruction_survives_chained_compactions() {
        let rule = "Never run the full workspace build on this machine; only use eb for cargo.\nThis stays true.";
        let mut msgs = vec![user(rule)];
        msgs.extend(chunk(0, 20));
        let mut summary = String::new();
        let mut n = 0;
        for round in 0..3 {
            let src = sources(&msgs, n);
            n += msgs.len() as u64;
            summary = compact(&CompactInput {
                dropped: &src,
                previous_summary: (round > 0).then_some(&summary),
            });
            msgs = chunk(100 * (round + 1), 20);
        }
        let instructions = summary.split("[Todo]").next().unwrap_or("");
        assert!(summary.contains(
            "- Never run the full workspace build on this machine; only use eb for cargo.\n  This stays true. (#0)"
        ));
        assert!(!instructions.contains("module 5"), "{instructions}");
        assert!(estimate_tokens(&summary) <= SUMMARY_MAX_TOKENS);
        assert!(summary.contains("[Working Set]\n- src/m219.rs RW 300L"), "{summary}");
        assert!(summary.ends_with("do not redo completed work."));
        let again = compact(&CompactInput {
            dropped: &[],
            previous_summary: Some(&summary),
        });
        assert_eq!(again, summary);
    }

    #[test]
    fn large_input_stays_under_the_cap() {
        let mut msgs = chunk(0, 400);
        for i in 0..200 {
            msgs.push(user(&format!("always keep rule {i}: {}", "must ".repeat(200))));
            msgs.push(said(&format!("- decision {i}\n- because {}", "x".repeat(300))));
        }
        let src = sources(&msgs, 0);
        let foreign = format!("## Goal\n{}\n## Constraints\n- be brief", "goal text\n".repeat(3000));
        let start = std::time::Instant::now();
        let summary = compact(&CompactInput {
            dropped: &src,
            previous_summary: Some(&foreign),
        });
        let tokens = estimate_tokens(&summary);
        assert!((6000..=SUMMARY_MAX_TOKENS).contains(&tokens), "{tokens}");
        assert!(summary.contains("\n## Goal\ngoal text\n") && summary.contains("\n## Constraints\n"));
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn cut_index_keeps_a_tail_from_a_user_message() {
        let big = "x".repeat(48_000);
        let msgs = [
            user("a"),
            said(&big),
            user("b"),
            said(&big),
            said(&big),
            user("c"),
            said("short"),
        ];
        let src = sources(&msgs, 0);
        assert_eq!(cut_index(&src), 2);
        assert_eq!(cut_index(&src[..2]), 0);
        assert_eq!(cut_index(&src[5..]), 0);
        // No user message: the tail reaches its budget at the second assistant, which is the cut.
        let no_user = [said(&big), said(&big), said(&big)];
        assert_eq!(cut_index(&sources(&no_user, 0)), 1);
    }

    #[test]
    fn cut_index_without_a_user_message_cuts_at_an_assistant() {
        // One prompt, then a tool loop: the tail reaches its 22k at the second result, so the cut is the assistant
        // call before that result (its result is kept with it), not the prompt.
        let big = "x".repeat(48_000);
        let msgs = [
            user("go"),
            call("1", "read", json!({"path": "a"})),
            result("1", &big, None),
            call("2", "read", json!({"path": "b"})),
            result("2", &big, None),
            call("3", "read", json!({"path": "c"})),
            result("3", &big, None),
        ];
        assert_eq!(cut_index(&sources(&msgs, 0)), 3);
        // A tail that never reaches the budget (less than TAIL_TOKENS in all) has nothing to cut.
        assert_eq!(cut_index(&sources(&msgs[..3], 0)), 0);
    }

    #[test]
    fn cut_index_never_drops_only_an_earlier_summary() {
        // After a compaction the context starts with its summary, then the prompt that was kept. Cutting at the prompt
        // drops only the summary, so the cut must move past it.
        let big = "x".repeat(48_000);
        let summary = Message::CompactionSummary(spidair_types::CompactionSummaryMessage {
            summary: "earlier".into(),
            ..Default::default()
        });
        let msgs = [
            summary,
            user("go"),
            call("1", "read", json!({"path": "a"})),
            result("1", &big, None),
            call("2", "read", json!({"path": "b"})),
            result("2", &big, None),
        ];
        assert_eq!(cut_index(&sources(&msgs, 0)), 2);
    }
}
