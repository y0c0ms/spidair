//! What Windows programs print through the bash tool. They print in the code page of their console (Windows PowerShell, `cmd`),
//! in the OEM one (`icacls`) or in the ANSI one (`attrib`), and none of them says which.
#![cfg(windows)]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;

use serde_json::json;
use spidair_tools::BashTool;
use spidair_types::{ContentBlock, Tool, ToolContext, ToolOutcome, ToolOutput};

fn text(out: &ToolOutput) -> String {
    out.content.iter().filter_map(ContentBlock::as_text).collect()
}

/// The output of `command` in `cwd`; as a background job it is the job's result.
async fn output(command: &str, cwd: &Path, background: bool) -> String {
    let args = json!({"command": command, "background": background});
    let ctx = ToolContext {
        cwd: cwd.to_path_buf(),
        ..ToolContext::default()
    };
    match BashTool::default().execute("c".into(), args, ctx).await.unwrap() {
        ToolOutcome::Done(out) => text(&out),
        ToolOutcome::Pending(job) => text(&job.result.await.unwrap()),
    }
}

#[tokio::test]
async fn powershell_and_cmd_print_accents_and_the_euro_sign() {
    let dir = tempfile::tempdir().unwrap();
    let powershell = "powershell -NoProfile -Command \"Write-Output 'olá ção €'; [Console]::Error.WriteLine('não €')\"";
    for background in [false, true] {
        let out = output(powershell, dir.path(), background).await;
        assert!(out.contains("olá ção €"), "{out:?}");
        assert!(out.contains("não €"), "stderr: {out:?}");
    }
    assert_eq!(output("cmd //c echo ção €", dir.path(), false).await, "ção €\r\n");
}

#[tokio::test]
async fn tools_that_print_in_a_code_page_of_their_own_are_read() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("relatório é.txt"), "x").unwrap();
    for tool in ["icacls", "attrib"] {
        let out = output(&format!("{tool} 'relatório é.txt'"), dir.path(), false).await;
        assert!(out.contains("relatório é.txt"), "{tool}: {out:?}");
    }
}

/// The command runs as `bash script` does: its name, its messages, its lines and its exit code.
#[tokio::test]
async fn the_code_page_is_set_without_a_trace_in_the_script() {
    let dir = tempfile::tempdir().unwrap();
    let out = output(
        "chcp.com | tr -dc 0-9; echo; echo $#$LINENO; missing_program; exit 3",
        dir.path(),
        false,
    )
    .await;
    assert!(out.starts_with("65001\n01\n"), "{out:?}");
    assert!(
        out.contains(".sh: line 1: missing_program: command not found"),
        "{out:?}"
    );
    assert!(out.ends_with("exit 3 (last command)"), "{out:?}");
}
