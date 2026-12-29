//! `/tmp` is one folder for bash and the file tools: the one Git Bash has there.
#![cfg(windows)]
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;

use serde_json::{Value, json};
use spidair_tools::{BashTool, EditTool, FindTool, GrepTool, LsTool, ReadTool, WriteTool};
use spidair_types::{ContentBlock, Tool, ToolContext, ToolOutcome};

async fn call(tool: &dyn Tool, args: Value, cwd: &Path) -> String {
    let ctx = ToolContext {
        cwd: cwd.to_path_buf(),
        ..ToolContext::default()
    };
    let ToolOutcome::Done(out) = tool.execute("c".into(), args, ctx).await.unwrap() else {
        panic!("expected a result");
    };
    let text: String = out.content.iter().filter_map(ContentBlock::as_text).collect();
    assert!(!out.is_error, "{text}");
    text
}

#[tokio::test]
async fn every_tool_opens_the_file_that_bash_wrote_in_tmp() {
    let cwd = tempfile::tempdir().unwrap();
    let cwd = cwd.path();
    let dir = format!("/tmp/spidair ção {}", std::process::id());
    let tool = BashTool::default();
    let bash = |command: String| call(&tool, json!({ "command": command }), cwd);
    bash(format!("mkdir '{dir}' && echo from-bash > '{dir}/x.txt'")).await;
    let file = format!("{dir}/x.txt");
    assert!(
        call(&ReadTool, json!({ "path": file }), cwd)
            .await
            .contains("from-bash")
    );
    call(
        &EditTool,
        json!({"path": file, "edits": [{"oldText": "from-bash", "newText": "from-edit"}]}),
        cwd,
    )
    .await;
    call(
        &WriteTool,
        json!({"path": format!("{dir}/y.txt"), "content": "from-write\n"}),
        cwd,
    )
    .await;
    assert_eq!(
        bash(format!("cat '{dir}/x.txt' '{dir}/y.txt'")).await,
        "from-edit\nfrom-write\n"
    );
    assert_eq!(call(&LsTool, json!({ "path": dir }), cwd).await.trim(), "x.txt\ny.txt");
    let found = call(&FindTool, json!({"path": dir, "pattern": "*.txt"}), cwd).await;
    assert!(found.contains("x.txt") && found.contains("y.txt"), "{found}");
    let hit = call(&GrepTool, json!({"path": dir, "pattern": "from-w"}), cwd).await;
    assert!(hit.contains("y.txt"), "{hit}");
    bash(format!("rm -r '{dir}'")).await;
}
