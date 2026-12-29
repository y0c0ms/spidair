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
pub use normalize::without_brief;
mod recall;

pub use headless::{HeadlessInput, KEEP_TOKENS, headless_summary, pi_context_tokens, pi_cut_index, pi_message_tokens};
pub use index::{Hit, RecallIndex, counted_entry, index_path};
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
    /// The session's todo list as it is now, one line per item; `Some("")` for a list that was emptied. `None` when the
    /// session has none of the engine's own: it is then read from the dropped calls (sessions of older tools).
    pub todo: Option<&'a str>,
}

/// How the `ask` tool's receipt begins: the question is recorded, nobody has answered it.
pub const ASK_RECEIPT: &str = "Question recorded; the run continues";

/// Target size of a summary in tokens (hard cap).
pub const SUMMARY_MAX_TOKENS: usize = 8000;

/// Tokens (estimated) of the recent tail a compaction keeps verbatim.
pub const TAIL_TOKENS: usize = 22_000;

/// The largest tail (estimated) a cut keeps to start at a user message: 2.5 times [`TAIL_TOKENS`], as pi-vcc's cut. Past it
/// the cut goes by the budget, inside the turn.
const USER_TAIL_TOKENS: usize = TAIL_TOKENS / 2 * 5;

/// Builds the summary text for `input` (no model call). Never panics on malformed messages.
pub fn compact(input: &CompactInput<'_>) -> String {
    let mut fresh = extract::sections(&normalize::items(input.dropped));
    let mut prev = input.previous_summary.map(merge::parse).unwrap_or_default();
    if let Some(todo) = input.todo {
        // The tool answers a call with a receipt ("Set 8 todos."), so the calls do not tell the list.
        fresh.todo = todo
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        prev.todo.clear();
    }
    merge::summary(prev, fresh)
}

/// Index of the first entry to keep: the kept tail holds at least [`TAIL_TOKENS`] (estimated) and starts at a
/// user message, or at an assistant message when no user message qualifies (a run with one prompt and a long tool
/// loop, or a last prompt so far back that its tail is over [`USER_TAIL_TOKENS`]). A cut keeps each tool result with its call, since a result follows the call that asked for it. 0 when there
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

/// The newest user message at or before `at` whose tail is within [`USER_TAIL_TOKENS`], else the newest assistant message,
/// that drops something. The context starts with the summaries of earlier compactions (and the system message a Pi
/// compaction carries); a cut at or before the first message after them drops only those (0 when no later cut exists).
fn cut_at_or_before(entries: &[Source<'_>], at: usize) -> usize {
    use spidair_types::Message;
    let head = entries
        .iter()
        .take_while(|e| matches!(e.message, Message::CompactionSummary(_) | Message::System(_)))
        .count();
    if at <= head {
        return 0;
    }
    // A cut at `c` drops `entries[..c]`: the first droppable cut is `head + 1`.
    let window = &entries[head + 1..=at];
    let newest = |is_cut: fn(&Message) -> bool| window.iter().rposition(|e| is_cut(e.message)).map(|r| head + 1 + r);
    let user = newest(|m| matches!(m, Message::User(_)));
    let assistant = newest(|m| matches!(m, Message::Assistant(_)));
    let tail = |cut: usize| -> usize {
        entries[cut..]
            .iter()
            .map(|e| normalize::message_tokens(e.message))
            .sum()
    };
    user.filter(|&cut| tail(cut) <= USER_TAIL_TOKENS)
        .or(assistant)
        .or(user)
        .unwrap_or(0)
}

/// Rough token count (chars / 4, like pi-vcc's token-estimate).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

#[cfg(test)]
mod hostile;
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
        assert_eq!(estimate_tokens("\u{e9}\u{e9}\u{e9}\u{e9}"), 1, "characters, not bytes");
        assert_eq!(compact(&CompactInput::default()), "");
    }

    #[test]
    fn the_todo_list_of_the_session_is_the_summarys() {
        let calls = [
            user("go"),
            call(
                "t",
                "todo",
                json!({"action": "set", "items": [{"text": "wire the cache"}]}),
            ),
            result("t", "Set 1 todos.\n0/1 done.", None),
        ];
        let dropped = sources(&calls, 0);
        let summary = |todo, previous_summary| {
            compact(&CompactInput {
                dropped: &dropped,
                previous_summary,
                todo,
            })
        };
        let first = summary(Some("[ ] #1 wire the cache\n[x] #2 read the plan"), None);
        assert!(
            first.contains("[ ] #1 wire the cache") && first.contains("[x] #2 read the plan"),
            "{first}"
        );
        assert!(!first.contains("Set 1 todos"), "{first}");
        let emptied = summary(Some(""), Some(&first));
        assert!(
            !emptied.contains("wire the cache") && !emptied.contains("[Todo]"),
            "{emptied}"
        );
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
                todo: None,
            });
            msgs = chunk(100 * (round + 1), 20);
        }
        // The one rule, and none of the ordinary messages, is a standing instruction.
        assert!(
            summary.starts_with(
                "[Standing Instructions]\n- Never run the full workspace build on this machine; only use eb for cargo.\n  This stays true. (#0)\n\n"
            ),
            "{summary}"
        );
        assert!(estimate_tokens(&summary) <= SUMMARY_MAX_TOKENS);
        assert!(summary.contains("[Working Set]\n- src/m219.rs RW 300L"), "{summary}");
        assert!(summary.ends_with("do not redo completed work."));
        let again = compact(&CompactInput {
            dropped: &[],
            previous_summary: Some(&summary),
            todo: None,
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
            todo: None,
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

    #[test]
    fn cut_index_leaves_a_far_back_prompt_and_cuts_by_the_budget() {
        // Two short turns, then one prompt whose tool loop fills the context. Cutting at that prompt drops the short turn
        // and keeps the whole loop, so an overflow compacted that way overflows again.
        let mut msgs = vec![user("hi"), said("hello"), user("do the big job")];
        for i in 0..100 {
            msgs.push(call(&i.to_string(), "read", json!({"path": "a"})));
            msgs.push(result(&i.to_string(), &"x".repeat(8000), None));
        }
        let cut = cut_index(&sources(&msgs, 0));
        let kept: usize = msgs[cut..].iter().map(normalize::message_tokens).sum();
        assert!(matches!(msgs[cut], Message::Assistant(_)), "cut at {cut}");
        assert!((TAIL_TOKENS..=USER_TAIL_TOKENS).contains(&kept), "kept {kept} tokens");
        // A prompt whose tail is within the limit is still where the cut goes: 20 results of 2,000 tokens.
        assert_eq!(cut_index(&sources(&msgs[..43], 0)), 2);
    }

    #[test]
    fn cut_index_counts_images() {
        // Screenshots with a word of text each: 1,200 tokens an image, so 100 of them are far over the tail.
        let shot = |i: usize| -> Message {
            serde_json::from_value(json!({"role": "user", "timestamp": 1, "content": [
                {"type": "text", "text": format!("shot {i}")},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"}]}))
            .expect("user message")
        };
        let msgs: Vec<Message> = (0..100).flat_map(|i| [shot(i), said("ok")]).collect();
        let cut = cut_index(&sources(&msgs, 0));
        assert!((160..200).contains(&cut), "cut at {cut} of 200");
        // The same in a tool result (the read tool returns a picture as an image block).
        let read = |i: usize| -> Message {
            serde_json::from_value(
                json!({"role": "toolResult", "toolCallId": i.to_string(), "toolName": "read",
                "isError": false, "timestamp": 1,
                "content": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}]}),
            )
            .expect("tool result")
        };
        let msgs: Vec<Message> = (0..100)
            .flat_map(|i| [call(&i.to_string(), "read", json!({"path": "a.png"})), read(i)])
            .collect();
        assert!(cut_index(&sources(&msgs, 0)) > 0);
    }

    #[test]
    fn cut_index_counts_pasted_text_and_every_image_of_a_message() {
        // Each big message is about 12,000 tokens, so the newest two are over the tail: the cut is at the second of three.
        let pasted = || "x".repeat(48_000);
        let images = |n: usize| vec![json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}); n];
        let of = |value: serde_json::Value| -> Message { serde_json::from_value(value).expect("message") };
        let cut_of = |big: &dyn Fn() -> Message| {
            let msgs = [big(), said("ok"), big(), said("ok"), big(), said("ok")];
            cut_index(&sources(&msgs, 0))
        };
        assert_eq!(cut_of(&|| user(&pasted())), 2, "text without an image");
        let shots = || of(json!({"role": "user", "timestamp": 1, "content": images(10)}));
        assert_eq!(cut_of(&shots), 2, "ten images in one prompt");

        // What an extension or a background job adds is no place to cut, but it fills the tail as well.
        let custom = |content: serde_json::Value| {
            of(
                json!({"role": "custom", "customType": "job_result", "display": true, "timestamp": 1, "content": content}),
            )
        };
        let msgs = [
            user("a"),
            said("ok"),
            user("b"),
            custom(json!(pasted())),
            said("ok"),
            custom(json!(images(10))),
            said("ok"),
        ];
        assert_eq!(cut_index(&sources(&msgs, 0)), 2);
    }

    #[test]
    fn cut_index_never_drops_only_a_system_message_and_a_summary() {
        // A Pi compaction carries the session's system message: the context starts with it, then the summary.
        let big = "x".repeat(60_000);
        let msgs = [
            Message::System(spidair_types::SystemMessage::default()),
            Message::CompactionSummary(spidair_types::CompactionSummaryMessage::default()),
            user("go"),
            call("1", "read", json!({"path": "a"})),
            result("1", &big, None),
            call("2", "read", json!({"path": "b"})),
            result("2", &big, None),
        ];
        assert_eq!(cut_index(&sources(&msgs, 0)), 3);
    }
}
