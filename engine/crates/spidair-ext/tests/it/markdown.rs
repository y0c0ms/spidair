//! Tests for the Markdown transformer chain (B9).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use spidair_ext::markdown::{BATCH_BUDGET, DEFAULT_KINDS, Entry, MarkdownTransformer, MessageKind, Pipeline};

/// Appends a fixed suffix to the text.
struct Append(&'static str);

impl MarkdownTransformer for Append {
    fn transform(&mut self, text: &str) -> Result<String, String> {
        Ok(format!("{text}{}", self.0))
    }
}

/// Always fails.
struct Fail;

impl MarkdownTransformer for Fail {
    fn transform(&mut self, _text: &str) -> Result<String, String> {
        Err("boom".to_string())
    }
}

/// Counts its calls through a shared counter.
struct Counting(Arc<AtomicUsize>);

impl MarkdownTransformer for Counting {
    fn transform(&mut self, text: &str) -> Result<String, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("{text}!"))
    }
}

fn entry(kind: MessageKind, text: &str) -> Entry<'_> {
    Entry {
        kind,
        text,
        finished: true,
    }
}

#[test]
fn stages_run_in_load_order() {
    // spec: transformers run in load order; each stage gets the previous output
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Append("|a")));
    pipeline.add(None, Box::new(Append("|b")));
    let out = pipeline.render_batch(&[entry(MessageKind::User, "x")], BATCH_BUDGET);
    assert_eq!(out, vec!["x|a|b".to_string()]);

    let mut reversed = Pipeline::new();
    reversed.add(None, Box::new(Append("|b")));
    reversed.add(None, Box::new(Append("|a")));
    let out = reversed.render_batch(&[entry(MessageKind::User, "x")], BATCH_BUDGET);
    assert_eq!(out, vec!["x|b|a".to_string()]);
}

#[test]
fn err_keeps_previous_text_and_chain_continues() {
    // spec: fail-open: an Err keeps the previous text and the next stage still runs
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Append("|a")));
    pipeline.add(None, Box::new(Fail));
    pipeline.add(None, Box::new(Append("|c")));
    let out = pipeline.render_batch(&[entry(MessageKind::Assistant, "x")], BATCH_BUDGET);
    assert_eq!(out, vec!["x|a|c".to_string()]);
}

#[test]
fn unfinished_entries_are_untouched() {
    // spec: only finished entries are transformed; streaming entries are left alone
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Append("|a")));
    let streaming = Entry {
        kind: MessageKind::Assistant,
        text: "partial",
        finished: false,
    };
    let out = pipeline.render_batch(&[streaming, entry(MessageKind::Assistant, "done")], BATCH_BUDGET);
    assert_eq!(out, vec!["partial".to_string(), "done|a".to_string()]);
}

#[test]
fn default_kinds_are_user_assistant_and_thinking() {
    // spec: default kinds are user, assistant, assistant-thinking; tool results are not transformed
    assert_eq!(
        DEFAULT_KINDS,
        [
            MessageKind::User,
            MessageKind::Assistant,
            MessageKind::AssistantThinking
        ]
    );
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Append("|t")));
    let entries = [
        entry(MessageKind::User, "u"),
        entry(MessageKind::Assistant, "a"),
        entry(MessageKind::AssistantThinking, "h"),
        entry(MessageKind::ToolResult, "r"),
    ];
    let out = pipeline.render_batch(&entries, BATCH_BUDGET);
    assert_eq!(out, vec!["u|t", "a|t", "h|t", "r"]);
}

#[test]
fn explicit_kinds_override_defaults() {
    // spec: an explicit messageTypes list replaces the default kinds
    let mut pipeline = Pipeline::new();
    pipeline.add(Some(vec![MessageKind::ToolResult]), Box::new(Append("|r")));
    let entries = [entry(MessageKind::User, "u"), entry(MessageKind::ToolResult, "r")];
    let out = pipeline.render_batch(&entries, BATCH_BUDGET);
    assert_eq!(out, vec!["u", "r|r"]);
}

#[test]
fn input_entries_are_unchanged() {
    // spec: transformers only change display; the stored text and the entries are not modified
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Append("|a")));
    let stored = String::from("**stored**");
    let entries = [Entry {
        kind: MessageKind::User,
        text: &stored,
        finished: true,
    }];
    let before = entries;
    let out = pipeline.render_batch(&entries, BATCH_BUDGET);
    assert_eq!(out, vec!["**stored**|a".to_string()]);
    assert_eq!(entries, before);
    assert_eq!(stored, "**stored**");
}

#[test]
fn no_stage_is_identity() {
    // spec: with no transformer registered, the text comes back unchanged
    let mut pipeline = Pipeline::new();
    assert!(pipeline.is_empty());
    let out = pipeline.render_batch(&[entry(MessageKind::User, "**kept**")], BATCH_BUDGET);
    assert_eq!(out, vec!["**kept**".to_string()]);
}

#[test]
fn zero_budget_makes_no_calls() {
    // spec: the batch budget is checked before each transformer call; an exhausted budget skips them all
    let calls = Arc::new(AtomicUsize::new(0));
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Counting(Arc::clone(&calls))));
    pipeline.add(None, Box::new(Counting(Arc::clone(&calls))));
    let entries = [entry(MessageKind::User, "a"), entry(MessageKind::Assistant, "b")];
    let out = pipeline.render_batch(&entries, Duration::ZERO);
    assert_eq!(out, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn large_budget_transforms_all() {
    // spec: within the budget every matching stage runs for every entry
    let calls = Arc::new(AtomicUsize::new(0));
    let mut pipeline = Pipeline::new();
    pipeline.add(None, Box::new(Counting(Arc::clone(&calls))));
    pipeline.add(None, Box::new(Counting(Arc::clone(&calls))));
    let entries = [entry(MessageKind::User, "a"), entry(MessageKind::Assistant, "b")];
    let out = pipeline.render_batch(&entries, Duration::from_secs(60));
    assert_eq!(out, vec!["a!!".to_string(), "b!!".to_string()]);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}
