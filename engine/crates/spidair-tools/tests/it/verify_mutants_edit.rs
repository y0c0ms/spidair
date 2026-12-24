//! Edit tool behaviours found unpinned by mutation testing (`cargo mutants -p spidair-tools`): argument repair,
//! adjacent edits, Pi's fuzzy match widened to whole lines, CRLF seams, the display diff, and the per-file lock.
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_tools::EditTool;
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};

async fn edit_args(dir: &Path, args: Value) -> ToolOutput {
    let ctx = ToolContext {
        cwd: dir.to_path_buf(),
        ..ToolContext::default()
    };
    match EditTool.execute("c".into(), args, ctx).await.unwrap() {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(_) => panic!("expected Done"),
    }
}

/// Writes `content` to a file, applies `edits` (`[old, new]` pairs) and returns the result and the new content.
async fn edit(content: &str, edits: &[[&str; 2]]) -> (ToolOutput, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt");
    std::fs::write(&file, content).unwrap();
    let edits: Vec<Value> = edits
        .iter()
        .map(|[old, new]| json!({"oldText": old, "newText": new}))
        .collect();
    let out = edit_args(dir.path(), json!({"path": "f.txt", "edits": edits})).await;
    (out, std::fs::read_to_string(&file).unwrap())
}

/// Like [`edit`], and the edit must succeed.
async fn edited(content: &str, edits: &[[&str; 2]]) -> String {
    let (out, new) = edit(content, edits).await;
    assert!(!out.is_error, "{}", blocks_text(&out.content));
    new
}

#[tokio::test]
async fn malformed_edits_are_not_repaired_into_edits() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "a").unwrap();
    let invalid = "Edit tool input is invalid. edits must contain at least one replacement.";
    for edits in [json!({"oldText": "a"}), json!("{\"oldText\":\"a\"}"), json!("\"a\"")] {
        let out = edit_args(dir.path(), json!({"path": "f.txt", "edits": edits})).await;
        assert_eq!(blocks_text(&out.content), invalid, "{edits}");
    }
    let out = edit_args(dir.path(), json!({"path": "f.txt", "oldText": "a"})).await;
    assert_eq!(blocks_text(&out.content), invalid);
}

#[tokio::test]
async fn adjacent_edits_do_not_overlap() {
    assert_eq!(edited("abcd", &[["ab", "x"], ["cd", "y"]]).await, "xy");
}

#[tokio::test]
async fn fuzzy_edits_rewrite_only_the_lines_they_touch() {
    // Line 3's trailing spaces would be trimmed if it were rewritten from the fuzzy text.
    let content = "l1\nit\u{2019}s\nl3  \nthat\u{2019}s\nl5";
    let new = edited(content, &[["it's", "it is"], ["that's", "that is"]]).await;
    assert_eq!(new, "l1\nit is\nl3  \nthat is\nl5");
}

#[tokio::test]
async fn fuzzy_edits_spanning_lines() {
    let new = edited("x\nfoo \u{2018}a\u{2019}\nbar\ny", &[["'a'\nbar", "A\nBAR"]]).await;
    assert_eq!(new, "x\nfoo A\nBAR\ny");
    // A second edit starting on the line of the first and reaching the next line joins its group.
    let content = "l1\nfoo \u{2018}a\u{2019} bar \u{2018}b\u{2019}\nnext \u{2018}c\u{2019}\nend";
    let new = edited(content, &[["'a'", "A"], ["'b'\nnext", "B\nNEXT"]]).await;
    assert_eq!(new, "l1\nfoo A bar B\nNEXT 'c'\nend");
}

#[tokio::test]
async fn fuzzy_edits_at_the_end_of_the_file() {
    // The last line without a newline.
    assert_eq!(
        edited("a\nsay \u{201C}hi\u{201D}", &[["say \"hi\"", "bye"]]).await,
        "a\nbye"
    );
    // A match ending with the file's last newline.
    assert_eq!(edited("a\nit\u{2019}s\n", &[["it's\n", "it is\n"]]).await, "a\nit is\n");
    // A last line of only spaces has no line in the fuzzy text: Pi refuses rather than rewrite it.
    let (out, new) = edit("say \u{201C}hi\u{201D}\n  ", &[["say \"hi\"", "bye"]]).await;
    assert_eq!(
        blocks_text(&out.content),
        "Cannot preserve unchanged lines because the base content has a different line count."
    );
    assert!(out.is_error);
    assert_eq!(new, "say \u{201C}hi\u{201D}\n  ");
}

#[tokio::test]
async fn fuzzy_edits_on_adjacent_lines_keep_each_line_ending() {
    let content = "a\r\nit\u{2019}s\r\nthat\u{2019}s\nz";
    let new = edited(content, &[["it's", "it is"], ["that's", "that is"]]).await;
    assert_eq!(new, "a\r\nit is\r\nthat is\nz");
}

#[tokio::test]
async fn an_edit_starting_at_a_crlf_replaces_the_whole_line_break() {
    assert_eq!(edited("a\r\nb\r\n", &[["\nb", "-B"]]).await, "a-B\r\n");
}

fn diff_of(out: &ToolOutput) -> String {
    out.details.as_ref().unwrap()["diff"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn display_diff_line_numbers_and_context() {
    let (out, new) = edit("abc", &[["b", "x"]]).await;
    assert_eq!((new.as_str(), diff_of(&out).as_str()), ("axc", "-1 abc\n+1 axc"));
    // Ten lines need two digits.
    let content: Vec<String> = (1..=10).map(|i| format!("l{i}")).collect();
    let (out, _) = edit(&content.join("\n"), &[["l5\n", "X\n"]]).await;
    assert!(diff_of(&out).contains("\n- 5 l5\n+ 5 X\n"), "{}", diff_of(&out));
    // Three unchanged lines between two changes are all shown.
    let (out, _) = edit("a\nb\nc\nd\ne", &[["a\n", "A\n"], ["\ne", "\nE"]]).await;
    assert_eq!(diff_of(&out), "-1 a\n+1 A\n 2 b\n 3 c\n 4 d\n-5 e\n+5 E");
}

#[tokio::test]
async fn staggered_edits_of_one_file_never_lose_updates() {
    // Edits arriving while others wait must queue behind them (the per-file lock); a lost update would leave a
    // marker unreplaced.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("f.txt");
    let markers: Vec<String> = (0..40).map(|i| format!("<m{i}>")).collect();
    std::fs::write(
        &file,
        format!("{}{}", "filler line\n".repeat(20_000), markers.join("\n")),
    )
    .unwrap();
    let tasks: Vec<_> = (0..40u64)
        .map(|i| {
            let dir = dir.path().to_path_buf();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(i * 3)).await;
                let edits = json!([{"oldText": format!("<m{i}>"), "newText": format!("<X{i}>")}]);
                edit_args(&dir, json!({"path": "f.txt", "edits": edits})).await
            })
        })
        .collect();
    for task in tasks {
        let out = task.await.unwrap();
        assert!(!out.is_error, "{}", blocks_text(&out.content));
    }
    let content = std::fs::read_to_string(&file).unwrap();
    assert!(!content.contains("<m"), "lost updates");
}
