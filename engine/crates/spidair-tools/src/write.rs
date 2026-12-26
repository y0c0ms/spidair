//! The `write` tool (Pi's `write.js`): creates or overwrites a file, creating parent directories.

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{
    BoxFuture, ConstrainedSampling, Result, StrictMode, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
};

use crate::{Body, check_cancel, finish, io_text, mutation, parse_args, path};

/// Writes a whole file.
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteTool;

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

impl Tool for WriteTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "write".into(),
            description: "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. \
                          Automatically creates parent directories."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
                    "content": {"type": "string", "description": "Content to write to the file"},
                },
                "required": ["path", "content"],
            }),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            match parse_args::<WriteArgs>("write", &args) {
                Ok(args) => finish(write(args, &ctx).await),
                Err(out) => Ok(ToolOutcome::Done(out)),
            }
        })
    }
}

async fn write(args: WriteArgs, ctx: &ToolContext) -> Body {
    let abs = path::resolve_to_cwd(&args.path, &ctx.cwd);
    let _lock = mutation::lock_file(&abs).await;
    check_cancel(ctx)?;
    if let Some(dir) = abs.parent()
        && let Err(e) = tokio::fs::create_dir_all(dir).await
    {
        return Ok(Err(io_text(&e, "mkdir", dir)));
    }
    check_cancel(ctx)?;
    // Windows refuses to open a directory for writing with ERROR_ACCESS_DENIED; Node and Linux say EISDIR. Checking
    // first gives the same model-visible error on every OS.
    if tokio::fs::metadata(&abs).await.is_ok_and(|m| m.is_dir()) {
        let dir_error = std::io::Error::from(std::io::ErrorKind::IsADirectory);
        return Ok(Err(io_text(&dir_error, "open", &abs)));
    }
    if let Err(e) = crate::save::save(abs.clone(), args.content.into_bytes()).await {
        return Ok(Err(io_text(&e, "open", &abs)));
    }
    check_cancel(ctx)?;
    let path = path::named(&args.path, &abs);
    Ok(Ok(ToolOutput::text(format!("Successfully wrote to {path}"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::Error;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_path_buf(),
            ..ToolContext::default()
        }
    }

    async fn run(args: Value, ctx: ToolContext) -> Result<ToolOutput> {
        match WriteTool.execute("c".into(), args, ctx).await? {
            ToolOutcome::Done(out) => Ok(out),
            ToolOutcome::Pending(_) => panic!("pending"),
        }
    }

    #[tokio::test]
    async fn null_required_fields_still_fail() {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            json!({"path": "w.txt", "content": null}),
            json!({"path": null, "content": "x"}),
        ] {
            let out = run(args, ctx(dir.path())).await.unwrap();
            assert!(out.is_error);
            assert!(
                out.content[0]
                    .as_text()
                    .unwrap()
                    .starts_with("Validation failed for tool \"write\"")
            );
        }
        assert!(!dir.path().join("w.txt").exists());
    }

    #[tokio::test]
    async fn writes_and_makes_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(json!({"path": "a/b/c.txt", "content": "hi\n"}), ctx(dir.path()))
            .await
            .unwrap();
        assert_eq!(out, ToolOutput::text("Successfully wrote to a/b/c.txt"));
        assert_eq!(std::fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap(), "hi\n");
        run(json!({"path": "a/b/c.txt", "content": ""}), ctx(dir.path()))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap(), "");
    }

    /// `@src/x` is how a user points at a file, so the `@` is no part of the name; the result says so.
    #[tokio::test]
    async fn a_path_with_an_at_sign_names_the_file_that_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let out = run(json!({"path": "@types/a.d.ts", "content": "x"}), ctx(dir.path()))
            .await
            .unwrap();
        let file = dir.path().join("types").join("a.d.ts");
        assert!(file.exists());
        assert_eq!(
            out,
            ToolOutput::text(format!(
                "Successfully wrote to {} (the @ at the start is dropped; ./@types/a.d.ts keeps it)",
                file.display()
            ))
        );
        run(json!({"path": "./@types/a.d.ts", "content": "y"}), ctx(dir.path()))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("@types").join("a.d.ts")).unwrap(),
            "y"
        );
    }

    #[tokio::test]
    async fn errors_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "x").unwrap();
        let out = run(json!({"path": "file/x", "content": "y"}), ctx(dir.path()))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(
            out.content[0]
                .as_text()
                .unwrap()
                .starts_with("EEXIST: file already exists, mkdir")
        );
        let out = run(json!({"path": "."}), ctx(dir.path())).await.unwrap();
        assert!(out.is_error);
        let out = run(json!({"path": ".", "content": "x"}), ctx(dir.path()))
            .await
            .unwrap();
        assert!(out.is_error);
        assert_eq!(
            out.content[0].as_text().unwrap(),
            format!(
                "EISDIR: illegal operation on a directory, open '{}'",
                dir.path().display()
            )
        );
        let c = ctx(dir.path());
        c.cancel.cancel();
        let err = run(json!({"path": "n.txt", "content": "x"}), c).await.unwrap_err();
        assert!(matches!(err, Error::Aborted));
        assert!(!dir.path().join("n.txt").exists());
        assert_eq!(
            WriteTool.definition().parameters["required"],
            json!(["path", "content"])
        );
    }
}
