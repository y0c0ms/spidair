//! Control characters through the read and edit tools (issue #11): read shows them as `\xNN`, edit accepts that form in
//! `oldText` when the file does not match it as written. Ports `extensions/control-chars/index.test.ts`.
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;

use serde_json::{Value, json};
use spidair_tools::{EditTool, ReadTool};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput};

async fn run(tool: &dyn Tool, dir: &Path, args: Value) -> ToolOutput {
    let ctx = ToolContext {
        cwd: dir.to_path_buf(),
        ..ToolContext::default()
    };
    match tool.execute("c".into(), args, ctx).await.unwrap() {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(_) => panic!("expected Done"),
    }
}

fn text(out: &ToolOutput) -> &str {
    out.content[0].as_text().unwrap()
}

// ports control-chars/index.test.ts: 'read shows ESC and the other control characters as \xNN, and keeps tab and newline'
#[tokio::test]
async fn read_shows_control_characters_escaped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("colors.txt"),
        "\x1b[31mred\x1b[0m\ttab\r!\nbell\x07 del\x7f\nplain\n",
    )
    .unwrap();
    let out = run(&ReadTool, dir.path(), json!({"path": "colors.txt"})).await;
    assert_eq!(
        text(&out),
        "\\x1b[31mred\\x1b[0m\ttab\\x0d!\nbell\\x07 del\\x7f\nplain\n"
    );
    assert!(
        !text(&out)
            .chars()
            .any(|c| matches!(c, '\x00'..='\x08' | '\x0b'..='\x1f' | '\x7f')),
        "no raw control character reaches the model"
    );
}

// The structured form of a truncated read (details.truncation.content) carries the same escaped text.
#[tokio::test]
async fn read_escapes_the_structured_form_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut body = String::new();
    for i in 0..2500 {
        use std::fmt::Write as _;
        let _ = writeln!(body, "\x1b{i}");
    }
    std::fs::write(dir.path().join("long.txt"), body).unwrap();
    let out = run(&ReadTool, dir.path(), json!({"path": "long.txt"})).await;
    let shown = out.details.as_ref().unwrap()["truncation"]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(shown.starts_with("\\x1b0\n\\x1b1\n"), "{shown}");
    assert!(!shown.contains('\x1b'));
    assert!(text(&out).starts_with(&shown));
}

// ports control-chars/index.test.ts: 'read leaves a file without control characters unchanged'
#[tokio::test]
async fn read_leaves_plain_text_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("plain.txt"), "plain text\n").unwrap();
    let out = run(&ReadTool, dir.path(), json!({"path": "plain.txt"})).await;
    assert_eq!(text(&out), "plain text\n");
    assert!(out.details.is_none());
}

// ports control-chars/index.test.ts: 'edit accepts the oldText copied from read's output, and writes the raw text'
#[tokio::test]
async fn edit_accepts_text_copied_from_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    std::fs::write(&file, "const red = '\x1b[31m';\nconst reset = '\x1b[0m';\n").unwrap();
    let shown = run(&ReadTool, dir.path(), json!({"path": "file.txt"})).await;
    let copied = text(&shown).split('\n').next().unwrap()["const red = '".len()..]
        .strip_suffix("';")
        .unwrap()
        .to_owned();
    assert_eq!(copied, "\\x1b[31m");
    let args = json!({"path": "file.txt", "edits": [{"oldText": format!("'{copied}';"), "newText": "'\x1b[32m';"}]});
    let out = run(&EditTool, dir.path(), args).await;
    assert!(!out.is_error, "{}", text(&out));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "const red = '\x1b[32m';\nconst reset = '\x1b[0m';\n"
    );
}

// ports control-chars/index.test.ts: 'edit refuses an escaped oldText that matches more than once, and the file is not changed'
#[tokio::test]
async fn edit_refuses_escaped_text_matching_twice() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    let text_before = "a \x1b[31mX\nb \x1b[31mX\n";
    std::fs::write(&file, text_before).unwrap();
    let args = json!({"path": "file.txt", "edits": [{"oldText": "\\x1b[31mX", "newText": "Y"}]});
    let out = run(&EditTool, dir.path(), args).await;
    assert!(out.is_error);
    let msg = text(&out);
    assert!(
        msg.starts_with("oldText has no exact match in the file. ")
            && msg.contains("occurs 2 times, and it must be unique"),
        "{msg}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text_before);
}

// ports control-chars/index.test.ts: 'edit with two edits names the failing edit in the refusal'
#[tokio::test]
async fn edit_names_the_failing_edit_of_several() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "one\x1b\ntwo\x1b\n").unwrap();
    let args = json!({"path": "file.txt", "edits": [
        {"oldText": "one", "newText": "1"},
        {"oldText": "\\x1b", "newText": "E"},
    ]});
    let out = run(&EditTool, dir.path(), args).await;
    assert!(
        text(&out).starts_with("edits[1].oldText has no exact match"),
        "{}",
        text(&out)
    );
}

// ports control-chars/index.test.ts: 'an oldText the file holds as written (a literal backslash sequence) is not rewritten'
#[tokio::test]
async fn literal_backslash_sequence_is_not_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    std::fs::write(&file, "color = '\\x1b[31m'\n").unwrap();
    let args = json!({"path": "file.txt", "edits": [{"oldText": "'\\x1b[31m'", "newText": "'\\x1b[32m'"}]});
    let out = run(&EditTool, dir.path(), args).await;
    assert!(!out.is_error, "{}", text(&out));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "color = '\\x1b[32m'\n");
}

// ports control-chars/index.test.ts: 'a missing file is left to edit to report'
#[tokio::test]
async fn missing_file_is_reported_by_edit() {
    let dir = tempfile::tempdir().unwrap();
    let args = json!({"path": "missing.txt", "edits": [{"oldText": "\\x1b", "newText": ""}]});
    let out = run(&EditTool, dir.path(), args).await;
    assert!(out.is_error);
    assert_eq!(text(&out), "Could not edit file: missing.txt. Error code: ENOENT.");
}

/// What `read` shows of a file with CRLF line ends is found by `edit`, which keeps the line ends, also where they are mixed.
#[tokio::test]
async fn text_read_from_a_crlf_file_is_edited_with_its_line_ends() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("w.txt");
    for (raw, want) in [
        ("one\r\ntwo\r\nthree\r\n", "one\r\n2\r\n2b\r\nthree\r\n"),
        ("one\ntwo\r\nthree\r\n", "one\n2\r\n2b\r\nthree\r\n"),
    ] {
        std::fs::write(&file, raw).unwrap();
        let shown = run(&ReadTool, dir.path(), json!({"path": "w.txt"})).await;
        assert!(text(&shown).starts_with("one\ntwo\nthree\n"), "{}", text(&shown));
        let edit = json!({"path": "w.txt", "edits": [{"oldText": "two\nthree\n", "newText": "2\n2b\nthree\n"}]});
        let out = run(&EditTool, dir.path(), edit).await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), want);
    }
}
