//! The `find` tool (Pi's `find.js`): finds files by glob with the `ignore` and `globset` crates instead of `fd`.
//!
//! Same rules as Pi's `fd --glob --hidden` call: a pattern without `/` matches file names at any depth, a relative
//! path pattern is anchored at the search directory, an absolute one matches the absolute path; an all-lowercase
//! pattern matches case-insensitively (fd's smart case). Directories are listed with a trailing `/`. `.gitignore` is
//! respected; inside a git repo only up to the repo boundary (fd's default), outside one everywhere
//! (`--no-require-git`).

use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::grep::{Listing, parse_args, run_blocking, whole};
use crate::path::resolve_to_cwd;
use crate::truncate::DEFAULT_MAX_BYTES;

const DEFAULT_LIMIT: usize = 1000;

/// Finds files and directories by glob pattern, like Pi's `find` tool.
#[derive(Debug, Clone, Copy, Default)]
pub struct FindTool;

#[derive(Deserialize)]
struct FindArgs {
    pattern: String,
    path: Option<String>,
    limit: Option<f64>,
}

impl Tool for FindTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "find".into(),
            description: format!(
                "Search for files by glob pattern. Returns matching file paths relative to the search directory. \
                 Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} results or {}KB (whichever is hit first).",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "path": {"type": "string", "description": "Directory to search in (default: current directory)"},
                    "limit": {"type": "number", "description": "Maximum number of results (default: 1000)"}
                },
                "required": ["pattern"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let args: FindArgs = match parse_args("find", args) {
                Ok(args) => args,
                Err(out) => return Ok(ToolOutcome::Done(out)),
            };
            let cwd = ctx.cwd;
            run_blocking(&ctx.cancel, move |cancel| find(&args, &cwd, &cancel)).await
        })
    }
}

/// What a pattern is matched against.
#[derive(Clone, Copy)]
enum Target {
    FileName,
    Relative,
    Absolute,
}

fn find(args: &FindArgs, cwd: &Path, cancel: &CancelToken) -> ToolOutput {
    let root = resolve_to_cwd(args.path.as_deref().filter(|p| !p.is_empty()).unwrap_or("."), cwd);
    match std::fs::metadata(&root) {
        Err(_) => return ToolOutput::error(format!("Path not found: {}", root.display())),
        Ok(m) if !m.is_dir() => return ToolOutput::error(format!("Not a directory: {}", root.display())),
        Ok(_) => {}
    }
    let limit = whole(args.limit).unwrap_or(DEFAULT_LIMIT).max(1);
    let (glob, target) = match pattern_matcher(&args.pattern) {
        Ok(m) => m,
        Err(e) => return ToolOutput::error(e.to_string()),
    };
    let mut walk = WalkBuilder::new(&root);
    walk.hidden(false)
        .require_git(inside_git_repo(&root))
        .add_custom_ignore_filename(".fdignore")
        .sort_by_file_name(Ord::cmp);
    let mut out = Listing::default();
    let mut limit_reached = false;
    for entry in walk.build().skip(1) {
        if cancel.is_cancelled() {
            break;
        }
        let Ok(entry) = entry else { continue };
        let Ok(rel) = entry.path().strip_prefix(&root) else {
            continue;
        };
        let rel = rel.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/");
        let hit = match target {
            Target::FileName => glob.is_match(entry.file_name()),
            Target::Relative => glob.is_match(&rel),
            Target::Absolute => glob.is_match(entry.path()),
        };
        if !hit {
            continue;
        }
        // One result past the limit tells "exactly N matches" apart from "more than N".
        if out.len() == limit {
            limit_reached = true;
            break;
        }
        let dir = entry.file_type().is_some_and(|t| t.is_dir());
        out.push(if dir { format!("{rel}/") } else { rel });
    }
    if out.len() == 0 {
        return ToolOutput::text("No files found matching pattern");
    }
    let notice = limit_reached.then(|| {
        (
            format!(
                "{limit} results limit reached. Use limit={} for more, or refine pattern",
                limit * 2
            ),
            "resultLimitReached",
            json!(limit),
        )
    });
    out.render(notice, false)
}

/// The glob for `pattern` and what it is matched against.
fn pattern_matcher(pattern: &str) -> std::result::Result<(GlobMatcher, Target), globset::Error> {
    // On Windows `\` is a path separator; on POSIX it stays a glob escape.
    let mut pattern = if cfg!(windows) {
        pattern.replace('\\', "/")
    } else {
        pattern.to_owned()
    };
    // Paths never contain "/./", so "./src/*.ts" would find nothing; drop the "./".
    while let Some(rest) = pattern.strip_prefix("./") {
        pattern = rest.to_owned();
    }
    let target = if !pattern.contains('/') {
        Target::FileName
    } else if Path::new(&pattern).is_absolute() {
        Target::Absolute
    } else {
        Target::Relative
    };
    let glob = GlobBuilder::new(&pattern)
        .literal_separator(!matches!(target, Target::FileName))
        .case_insensitive(pattern == pattern.to_lowercase())
        .build()?;
    Ok((glob.compile_matcher(), target))
}

/// True when `dir` or a parent holds `.git`.
fn inside_git_repo(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grep::tests::{outside_repo, run, tree};

    async fn find(cwd: &Path, args: Value) -> String {
        run(&FindTool, cwd, args).await.0
    }

    fn sample() -> tempfile::TempDir {
        tree(&[
            (".git/HEAD", ""),
            (".gitignore", "dist/\n"),
            ("dist/out.ts", ""),
            ("src/a.ts", ""),
            ("src/B.TS", ""),
            ("pkg/src/b.ts", ""),
            (".env.ts", ""),
            ("README.md", ""),
        ])
    }

    #[tokio::test]
    async fn null_optional_arguments_mean_missing() {
        let dir = sample();
        let want = find(dir.path(), json!({"pattern": "*.ts"})).await;
        assert!(want.contains("a.ts"));
        assert_eq!(
            find(dir.path(), json!({"pattern": "*.ts", "path": null, "limit": null})).await,
            want
        );
        let (text, out) = run(&FindTool, dir.path(), json!({"pattern": null})).await;
        assert!(out.is_error);
        assert!(text.starts_with("Validation failed for tool \"find\""));
    }

    #[tokio::test]
    async fn file_name_patterns_match_at_any_depth() {
        let d = sample();
        let text = find(d.path(), json!({"pattern": "*.ts"})).await;
        assert_eq!(text, ".env.ts\npkg/src/b.ts\nsrc/B.TS\nsrc/a.ts");
        // Smart case: an uppercase letter makes the match case-sensitive.
        assert_eq!(find(d.path(), json!({"pattern": "*.TS"})).await, "src/B.TS");
        assert_eq!(find(d.path(), json!({"pattern": "src"})).await, "pkg/src/\nsrc/");
        assert_eq!(
            find(d.path(), json!({"pattern": "*.rs"})).await,
            "No files found matching pattern"
        );
        let def = FindTool.definition();
        assert_eq!(def.name, "find");
        assert!(def.description.contains("1000 results or 50KB"));
    }

    #[tokio::test]
    async fn path_patterns_are_anchored_at_the_search_path() {
        let d = sample();
        assert_eq!(
            find(d.path(), json!({"pattern": "src/*.ts"})).await,
            "src/B.TS\nsrc/a.ts"
        );
        assert_eq!(find(d.path(), json!({"pattern": "./src/a.ts"})).await, "src/a.ts");
        let text = find(d.path(), json!({"pattern": "**/src/*.ts"})).await;
        assert_eq!(text, "pkg/src/b.ts\nsrc/B.TS\nsrc/a.ts");
        assert_eq!(find(d.path(), json!({"pattern": "src/**"})).await, "src/B.TS\nsrc/a.ts");
        let abs = format!("{}/pkg/**/*.ts", d.path().display());
        assert_eq!(find(d.path(), json!({"pattern": abs})).await, "pkg/src/b.ts");
        assert!(run(&FindTool, d.path(), json!({"pattern": "a{"})).await.1.is_error);
    }

    #[tokio::test]
    async fn gitignore_applies_outside_repos_too() {
        let Some(d) = outside_repo() else { return };
        for f in [".gitignore", "a.log", "b.txt"] {
            std::fs::write(d.path().join(f), "*.log\n").unwrap();
        }
        assert_eq!(find(d.path(), json!({"pattern": "*"})).await, ".gitignore\nb.txt");
    }

    #[tokio::test]
    async fn limit_notice_and_details() {
        let d = tree(&[("a", ""), ("b", ""), ("c", "")]);
        let (text, out) = run(&FindTool, d.path(), json!({"pattern": "*", "limit": 2})).await;
        assert_eq!(
            text,
            "a\nb\n\n[2 results limit reached. Use limit=4 for more, or refine pattern]"
        );
        assert_eq!(out.details, Some(json!({"resultLimitReached": 2})));
        let (text, out) = run(&FindTool, d.path(), json!({"pattern": "*", "limit": 3})).await;
        assert_eq!((text.as_str(), out.details), ("a\nb\nc", None));
    }

    #[tokio::test]
    async fn byte_limit() {
        let d = tree(&[]);
        for i in 0..600 {
            std::fs::write(d.path().join(format!("{i:0>100}")), "").unwrap();
        }
        let (text, out) = run(&FindTool, d.path(), json!({"pattern": "*"})).await;
        assert!(text.ends_with("\n\n[50.0KB limit reached]"));
        assert_eq!(out.details.unwrap()["truncation"]["totalLines"], 600);
    }

    #[tokio::test]
    async fn search_path_outside_cwd_and_errors() {
        let cwd = tree(&[("f", "")]);
        let other = tree(&[("x/y.md", "")]);
        let path = other.path().display().to_string();
        assert_eq!(
            find(cwd.path(), json!({"pattern": "*.md", "path": path})).await,
            "x/y.md"
        );
        let (text, out) = run(&FindTool, cwd.path(), json!({"pattern": "*", "path": "nope"})).await;
        assert!(out.is_error);
        assert_eq!(text, format!("Path not found: {}", cwd.path().join("nope").display()));
        let (text, out) = run(&FindTool, cwd.path(), json!({"pattern": "*", "path": "f"})).await;
        assert!(out.is_error && text.starts_with("Not a directory: "));
        let (text, out) = run(&FindTool, cwd.path(), json!({"pattern": 1})).await;
        assert!(out.is_error && text.starts_with("Validation failed for tool \"find\""));
    }
}
