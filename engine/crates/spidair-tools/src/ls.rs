//! The `ls` tool (Pi's `ls.js`): directory entries sorted case-insensitively, `/` after directories.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::truncate::{DEFAULT_MAX_BYTES, Limits, format_size, truncate_head};
use crate::{Body, check_cancel, finish, parse_args, path};

const DEFAULT_LIMIT: usize = 500;

/// Lists a directory.
#[derive(Debug, Clone, Copy, Default)]
pub struct LsTool;

#[derive(Deserialize)]
struct LsArgs {
    path: Option<String>,
    limit: Option<f64>,
}

impl Tool for LsTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "ls".into(),
            description: format!(
                "List directory contents. Returns entries sorted alphabetically, with '/' suffix for directories. \
                 Includes dotfiles. Output is truncated to {DEFAULT_LIMIT} entries or {}KB (whichever is hit first).",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory to list (default: current directory)"},
                    "limit": {"type": "number", "description": "Maximum number of entries to return (default: 500)"},
                },
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            check_cancel(&ctx)?;
            let args = match parse_args::<LsArgs>("ls", &args) {
                Ok(args) => args,
                Err(out) => return Ok(ToolOutcome::Done(out)),
            };
            let cancel = ctx.cancel.clone();
            let run = tokio::task::spawn_blocking(move || ls(&args, &ctx));
            match cancel.run_until_cancelled(run).await {
                Some(joined) => finish(joined.map_err(|e| spidair_types::Error::Tool(e.to_string()))?),
                None => Err(spidair_types::Error::Aborted),
            }
        })
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "limit is clamped to >= 1 first"
)]
fn ls(args: &LsArgs, ctx: &ToolContext) -> Body {
    let dir = path::resolve_to_cwd(args.path.as_deref().filter(|p| !p.is_empty()).unwrap_or("."), &ctx.cwd);
    // A limit of 0 would list nothing and report "(empty directory)", so it means 1.
    let limit = args.limit.map_or(DEFAULT_LIMIT, |l| l.floor().max(1.0) as usize);
    let Ok(meta) = std::fs::metadata(&dir) else {
        return Ok(Err(format!("Path not found: {}", dir.display())));
    };
    if !meta.is_dir() {
        return Ok(Err(format!("Not a directory: {}", dir.display())));
    }
    let read = std::fs::read_dir(&dir).and_then(Iterator::collect::<std::io::Result<Vec<_>>>);
    let mut names: Vec<String> = match read {
        Ok(entries) => entries
            .iter()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(e) => return Ok(Err(format!("Cannot read directory: {e}"))),
    };
    names.sort_by_cached_key(|n| (n.to_lowercase(), n.clone()));
    let mut results = Vec::new();
    let mut limit_reached = false;
    for name in names {
        if results.len() >= limit {
            limit_reached = true;
            break;
        }
        check_cancel(ctx)?;
        // Entries that cannot be stat'ed (broken links) are skipped.
        let Ok(meta) = std::fs::metadata(dir.join(&name)) else {
            continue;
        };
        results.push(if meta.is_dir() { format!("{name}/") } else { name });
    }
    if results.is_empty() {
        return Ok(Ok(ToolOutput::text("(empty directory)")));
    }
    // No separate line limit: the entry count is already capped.
    let truncation = truncate_head(
        &results.join("\n"),
        Limits {
            max_lines: usize::MAX,
            ..Limits::default()
        },
    );
    let mut output = truncation.content.clone();
    let mut notices = Vec::new();
    let mut details = Map::new();
    if limit_reached {
        notices.push(format!(
            "{limit} entries limit reached. Use limit={} for more",
            limit * 2
        ));
        details.insert("entryLimitReached".into(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
        details.insert("truncation".into(), json!(truncation));
    }
    if !notices.is_empty() {
        output = format!("{output}\n\n[{}]", notices.join(". "));
    }
    let out = ToolOutput::text(output);
    Ok(Ok(if details.is_empty() {
        out
    } else {
        out.with_details(Value::Object(details))
    }))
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
        match LsTool.execute("c".into(), args, ctx).await? {
            ToolOutcome::Done(out) => Ok(out),
            ToolOutcome::Pending(_) => panic!("pending"),
        }
    }

    fn text(out: &ToolOutput) -> &str {
        out.content[0].as_text().unwrap()
    }

    #[tokio::test]
    async fn null_optional_arguments_mean_missing() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["b.txt", "A.md"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let want = run(json!({}), ctx(dir.path())).await.unwrap();
        let got = run(json!({"path": null, "limit": null}), ctx(dir.path()))
            .await
            .unwrap();
        assert!(!want.is_error && text(&want).contains("b.txt"));
        assert_eq!((text(&got), got.is_error), (text(&want), want.is_error));
    }

    #[tokio::test]
    async fn lists_sorted_with_dirs() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["b.txt", "A.md", ".hidden"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing", dir.path().join("broken")).unwrap();
        let out = run(json!({}), ctx(dir.path())).await.unwrap();
        assert_eq!(text(&out), ".hidden\nA.md\nb.txt\nsub/");
        assert!(out.details.is_none());
        let out = run(json!({"path": "sub"}), ctx(dir.path())).await.unwrap();
        assert_eq!(text(&out), "(empty directory)");
    }

    #[tokio::test]
    async fn limit_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("f{i}")), "").unwrap();
        }
        let out = run(json!({"limit": 2}), ctx(dir.path())).await.unwrap();
        assert_eq!(text(&out), "f0\nf1\n\n[2 entries limit reached. Use limit=4 for more]");
        assert_eq!(out.details.unwrap()["entryLimitReached"], 2);
        let out = run(json!({"limit": 0}), ctx(dir.path())).await.unwrap();
        assert!(text(&out).starts_with("f0\n\n[1 entries limit reached"));
        let out = run(json!({"path": "nope"}), ctx(dir.path())).await.unwrap();
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            format!("Path not found: {}", dir.path().join("nope").display())
        );
        let out = run(json!({"path": "f0"}), ctx(dir.path())).await.unwrap();
        assert_eq!(
            text(&out),
            format!("Not a directory: {}", dir.path().join("f0").display())
        );
        let c = ctx(dir.path());
        c.cancel.cancel();
        assert!(matches!(run(json!({}), c).await, Err(Error::Aborted)));
    }

    #[tokio::test]
    async fn byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..300 {
            std::fs::write(dir.path().join(format!("{i:03}{}", "x".repeat(200))), "").unwrap();
        }
        let out = run(json!({}), ctx(dir.path())).await.unwrap();
        assert!(text(&out).ends_with("\n\n[50.0KB limit reached]"));
        assert_eq!(out.details.unwrap()["truncation"]["truncatedBy"], "bytes");
    }
}
