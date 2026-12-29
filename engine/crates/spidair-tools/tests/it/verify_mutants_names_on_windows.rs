//! Windows drops the dots and spaces at the end of a file's name: the result of `write` and `edit` names the file on the disk.
#![cfg(windows)]

use serde_json::{Value, json};
use spidair_tools::{EditTool, WriteTool};
use spidair_types::{Tool, ToolContext, ToolOutcome};

#[tokio::test]
async fn the_result_names_the_file_that_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let call = async |tool: &dyn Tool, args: Value| {
        let ctx = ToolContext {
            cwd: dir.path().to_path_buf(),
            ..ToolContext::default()
        };
        let ToolOutcome::Done(out) = tool.execute("c".into(), args, ctx).await.unwrap() else {
            panic!("expected a result");
        };
        out.content[0].as_text().unwrap().to_owned()
    };
    let wrote = call(&WriteTool, json!({"path": "trail.txt. ", "content": "a"})).await;
    let edit = json!({"path": "trail.txt. ", "edits": [{"oldText": "a", "newText": "b"}]});
    let edited = call(&EditTool, edit).await;
    let file = dir.path().join("trail.txt");
    let note = format!(
        "{} (Windows drops the dots and spaces at the end of a name)",
        file.display()
    );
    assert_eq!(wrote, format!("Successfully wrote to {note}"));
    assert_eq!(edited, format!("Successfully replaced 1 block(s) in {note}."));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "b");
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["trail.txt"]);
}
