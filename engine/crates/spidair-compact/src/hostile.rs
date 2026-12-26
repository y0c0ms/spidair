//! Chains of compactions over text made to break them (tests only).

use serde_json::json;
use spidair_types::Message;

use super::*;
use crate::extract::tests::{call, result, said, sources, user};

/// A pseudo-random number generator (a fixed LCG), so a failure repeats.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap_or(0) % n
    }
}

/// Text made of pieces that mean something to the extraction or to the parse of a previous summary.
fn hostile_text(rng: &mut Lcg) -> String {
    const PIECES: [&str; 31] = [
        "\n\n<workspace>\n",
        "\n</workspace>",
        "always run the linter",
        "never do that. ",
        "\n",
        "\n\n",
        "```",
        "\n```\n",
        "\n---\n",
        "[Todo]",
        "\n[Earlier Summary]\n",
        "## Goal\n",
        "\n# Constraints\n- be brief\n",
        "- item\n",
        "  indented",
        "(#4)",
        "[x3]",
        "[x18446744073709551615]",
        "(Q: what?) A: ",
        "?",
        "é🦀",
        "\u{202e}\u{0}",
        "<skill name=\"a\">",
        "</skill>",
        "<system-reminder>",
        "exit 1 (last command)",
        "[main 1234567] subject",
        "[9 more lines in file. Use offset=3 to continue.]",
        " -> exit 0: ",
        "src/a b.rs R W",
        "wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww ",
    ];
    (0..rng.below(12))
        .map(|_| PIECES[rng.below(PIECES.len())].repeat(1 + rng.below(3) * rng.below(20)))
        .collect()
}

/// The messages one step of a hostile conversation adds: a text, or a call with its result.
fn hostile_step(rng: &mut Lcg, id: &str) -> Vec<Message> {
    let text = hostile_text(rng);
    match rng.below(5) {
        0 => vec![said(&text)],
        1 => vec![
            call(id, "bash", json!({"command": text})),
            result(id, &hostile_text(rng), None),
        ],
        2 => vec![
            call(id, "read", json!({"path": text})),
            result(id, &hostile_text(rng), None),
        ],
        _ => vec![user(&text)],
    }
}

/// Up to 13 steps of a hostile conversation.
fn hostile_messages(rng: &mut Lcg) -> Vec<Message> {
    let steps = rng.below(14);
    (0..steps).flat_map(|i| hostile_step(rng, &i.to_string())).collect()
}

#[test]
fn hostile_messages_never_break_a_chain_of_compactions() {
    for seed in 0..400 {
        let mut rng = Lcg(seed);
        let mut summary: Option<String> = None;
        for round in 0..4 {
            let msgs = hostile_messages(&mut rng);
            let src = sources(&msgs, 100 * round);
            let input = CompactInput {
                dropped: &src,
                previous_summary: summary.as_deref(),
                todo: None,
            };
            let next = compact(&input);
            assert!(estimate_tokens(&next) <= SUMMARY_MAX_TOKENS, "seed {seed}");
            assert!(
                next.is_empty() || next.ends_with("do not redo completed work."),
                "seed {seed}"
            );
            // Nothing new: the summary carries over as it is.
            let same = compact(&CompactInput {
                dropped: &[],
                previous_summary: Some(&next),
                todo: None,
            });
            // Item ends are trimmed when a summary is read back; nothing else may change.
            let lines = |s: &str| s.lines().map(|l| l.trim_end().to_owned()).collect::<Vec<_>>();
            let (same, kept) = (lines(&same), lines(&next));
            let changed = kept.iter().zip(&same).find(|(a, b)| a != b);
            assert!(
                same == kept,
                "seed {seed}, round {round}: the first changed line is {changed:?}"
            );
            summary = Some(next);
        }
    }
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
