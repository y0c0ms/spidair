//! Truncation, grep, find and ls behaviours found unpinned by mutation testing (`cargo mutants -p spidair-tools`).
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use spidair_tools::truncate::{Limits, TruncatedBy, format_size, truncate_head, truncate_tail};
use spidair_tools::{FindTool, GrepTool, LsTool};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};

fn limits(max_lines: usize, max_bytes: usize) -> Limits {
    Limits { max_lines, max_bytes }
}

#[test]
fn format_size_switches_to_mb_at_one_mebibyte() {
    assert_eq!(format_size(1024 * 1024 - 1), "1024.0KB");
    assert_eq!(format_size(1024 * 1024), "1.0MB");
}

#[test]
fn head_keeps_a_first_line_of_exactly_the_byte_limit() {
    let t = truncate_head("abcde\nf", limits(10, 5));
    assert_eq!((t.content.as_str(), t.first_line_exceeds_limit), ("abcde", false));
    assert_eq!(t.truncated_by, Some(TruncatedBy::Bytes));
}

#[test]
fn tail_byte_limit_edges() {
    // A line that fits exactly is kept.
    let t = truncate_tail("x\nab\ncde", limits(10, 6));
    assert_eq!((t.content.as_str(), t.output_lines), ("ab\ncde", 2));
    // Separators count: "ab\ncde" is 6 bytes, over 5.
    assert_eq!(truncate_tail("x\nab\ncde", limits(10, 5)).content, "cde");
    assert_eq!(truncate_tail("a\nb\nc\nd", limits(10, 5)).content, "b\nc\nd");
}

#[test]
fn tail_partial_line_after_blank_lines() {
    // No byte left for the partial line: only the blank lines are kept.
    let t = truncate_tail("abc\n\n\n", limits(10, 2));
    assert_eq!((t.content.as_str(), t.last_line_partial), ("\n", false));
    // The partial line fills the byte limit and reaches the line limit: cut by lines (as Pi).
    let t = truncate_tail("abcdefghij\n\n\n\n", limits(4, 8));
    assert_eq!((t.content.as_str(), t.last_line_partial), ("fghij\n\n\n", true));
    assert_eq!((t.output_bytes, t.truncated_by), (8, Some(TruncatedBy::Lines)));
}

async fn run(tool: &dyn Tool, cwd: &Path, args: Value) -> (String, ToolOutput) {
    let ctx = ToolContext {
        cwd: cwd.to_path_buf(),
        ..ToolContext::default()
    };
    let ToolOutcome::Done(out) = tool.execute("c".into(), args, ctx).await.unwrap() else {
        panic!("expected Done")
    };
    (blocks_text(&out.content), out)
}

fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, content) in files {
        let p = dir.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    dir
}

#[tokio::test]
async fn grep_limit_context_does_not_reach_into_the_next_file() {
    let d = tree(&[("a.txt", "x\nhit\n"), ("b.txt", "hit\n")]);
    let (text, _) = run(&GrepTool, d.path(), json!({"pattern": "hit", "limit": 1, "context": 1})).await;
    assert!(
        text.starts_with("a.txt-1- x\na.txt:2: hit\n\n[1 matches limit reached."),
        "{text}"
    );
}

#[tokio::test]
async fn grep_limit_keeps_the_trailing_context_of_the_last_match() {
    // A match inside the limit match's context is shown as context, and the context goes on to its end.
    let d = tree(&[("a.txt", "hit1\nhit2\nc\nd\ne\n")]);
    let (text, _) = run(&GrepTool, d.path(), json!({"pattern": "hit", "limit": 1, "context": 2})).await;
    assert!(
        text.starts_with("a.txt:1: hit1\na.txt-2- hit2\na.txt-3- c\n\n[1 matches limit reached."),
        "{text}"
    );
}

#[tokio::test]
async fn grep_byte_truncation_reports_the_total_bytes() {
    let lines: Vec<String> = (0..200).map(|i| format!("{i:03} {}", "x".repeat(400))).collect();
    let d = tree(&[("f.txt", &lines.join("\n"))]);
    let (_, out) = run(&GrepTool, d.path(), json!({"pattern": "x", "limit": 1000})).await;
    let shown: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| format!("f.txt:{}: {l}", i + 1))
        .collect();
    let truncation = &out.details.unwrap()["truncation"];
    assert_eq!(truncation["totalBytes"], shown.join("\n").len());
    assert_eq!(truncation["totalLines"], 200);
}

#[tokio::test]
async fn find_path_globs_do_not_cross_directories() {
    let d = tree(&[("src/a.ts", ""), ("src/sub/b.ts", "")]);
    let (text, _) = run(&FindTool, d.path(), json!({"pattern": "src/*.ts"})).await;
    assert_eq!(text, "src/a.ts");
    let (text, _) = run(&FindTool, d.path(), json!({"pattern": "src/**/*.ts"})).await;
    assert_eq!(text, "src/a.ts\nsrc/sub/b.ts");
}

#[tokio::test]
async fn ls_has_no_line_limit_of_its_own() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..2100 {
        std::fs::write(d.path().join(format!("f{i:04}")), "").unwrap();
    }
    let (text, out) = run(&LsTool, d.path(), json!({"path": ".", "limit": 3000})).await;
    assert_eq!((text.lines().count(), out.details), (2100, None));
}

/// Git Bash style paths only mean drives when they look like one (`/c/...` without backslashes).
#[cfg(windows)]
#[test]
fn windows_shell_paths_need_the_drive_form() {
    use spidair_tools::path::expand_path;
    assert_eq!(expand_path("xc/foo"), PathBuf::from("xc/foo"));
    assert_eq!(expand_path("/c/a\\b"), PathBuf::from("/c/a\\b"));
    assert_eq!(expand_path("/c/a/b"), PathBuf::from("C:\\a\\b"));
}

#[tokio::test]
async fn find_ignore_rules_above_a_repo_stop_at_its_root() {
    // Pi (fd): outside a repo .gitignore files apply; inside one, those above the repo root do not.
    let Some(base) = [std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .find(|d| d.is_dir() && !d.ancestors().any(|a| a.join(".git").exists()))
    else {
        return;
    };
    let outer = tempfile::tempdir_in(base).unwrap();
    for (path, content) in [
        (".gitignore", "*.log\n"),
        ("repo/.git/HEAD", ""),
        ("repo/a.log", ""),
        ("repo/b.txt", ""),
        ("plain/c.log", ""),
        ("plain/d.txt", ""),
    ] {
        let file = outer.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    let (text, _) = run(&FindTool, &outer.path().join("repo"), json!({"pattern": "?.*"})).await;
    assert_eq!(text, "a.log\nb.txt");
    let (text, _) = run(&FindTool, &outer.path().join("plain"), json!({"pattern": "?.*"})).await;
    assert_eq!(text, "d.txt");
}

/// A model calls a tool by the arguments its definition declares.
#[test]
fn find_and_ls_say_what_they_do_and_which_arguments_they_take() {
    let arguments = |parameters: &Value| -> Vec<String> {
        let mut names: Vec<String> = parameters["properties"].as_object().unwrap().keys().cloned().collect();
        names.sort();
        names
    };
    let find = FindTool.definition();
    assert_eq!(arguments(&find.parameters), ["limit", "path", "pattern"]);
    assert_eq!(find.parameters["required"], json!(["pattern"]));
    let ls = LsTool.definition();
    assert_eq!(arguments(&ls.parameters), ["limit", "path"]);
    assert!(ls.description.contains("Includes dotfiles"), "{}", ls.description);
}
