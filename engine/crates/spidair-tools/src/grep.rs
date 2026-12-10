//! The `grep` tool (Pi's `grep.js`): searches file contents with ripgrep's crates in process instead of `rg --json`.
//!
//! Same defaults as Pi's `rg --hidden` call: hidden files are searched, `.gitignore` (inside git repos), `.ignore`
//! and `.rgignore` are respected, binary files are skipped. Files are walked in name order so output is stable.

use std::path::Path;

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use spidair_types::{BoxFuture, CancelToken, Error, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::path::resolve_to_cwd;
use crate::truncate::{DEFAULT_MAX_BYTES, GREP_MAX_LINE_LENGTH, Limits, format_size, truncate_head, truncate_line};

const DEFAULT_LIMIT: usize = 100;

/// Searches file contents for a pattern (regex or literal), like Pi's `grep` tool.
#[derive(Debug, Clone, Copy, Default)]
pub struct GrepTool;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
    literal: Option<bool>,
    context: Option<f64>,
    limit: Option<f64>,
}

impl Tool for GrepTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "grep".into(),
            description: format!(
                "Search file contents for a pattern. Returns matching lines with file paths and line numbers. Respects \
                 .gitignore. Output is truncated to {DEFAULT_LIMIT} matches or {}KB (whichever is hit first). Long \
                 lines are truncated to {GREP_MAX_LINE_LENGTH} chars.",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Search pattern (regex or literal string)"},
                    "path": {"type": "string", "description": "Directory or file to search (default: current directory)"},
                    "glob": {"type": "string", "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"},
                    "ignoreCase": {"type": "boolean", "description": "Case-insensitive search (default: false)"},
                    "literal": {"type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)"},
                    "context": {"type": "number", "description": "Number of lines to show before and after each match (default: 0)"},
                    "limit": {"type": "number", "description": "Maximum number of matches to return (default: 100)"}
                },
                "required": ["pattern"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let args: GrepArgs = match parse_args("grep", args) {
                Ok(args) => args,
                Err(out) => return Ok(ToolOutcome::Done(out)),
            };
            let cwd = ctx.cwd;
            run_blocking(&ctx.cancel, move |cancel| grep(&args, &cwd, &cancel)).await
        })
    }
}

/// Parses tool arguments; the error is the tool result the model sees.
pub(crate) fn parse_args<T: DeserializeOwned>(tool: &str, args: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(args).map_err(|e| ToolOutput::error(format!("Validation failed for tool \"{tool}\": {e}")))
}

/// Runs a search on the blocking pool; a cancelled token (before or after) makes the call [`Error::Aborted`].
pub(crate) async fn run_blocking<F>(cancel: &CancelToken, search: F) -> Result<ToolOutcome>
where
    F: FnOnce(CancelToken) -> ToolOutput + Send + 'static,
{
    if cancel.is_cancelled() {
        return Err(Error::Aborted);
    }
    let token = cancel.clone();
    let out = tokio::task::spawn_blocking(move || search(token))
        .await
        .map_err(|e| Error::Tool(e.to_string()))?;
    if cancel.is_cancelled() {
        return Err(Error::Aborted);
    }
    Ok(ToolOutcome::Done(out))
}

/// A JSON number argument as a whole count (JS `Math.floor`; negative, NaN and infinite give `None`).
pub(crate) fn whole(value: Option<f64>) -> Option<usize> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite, non-negative and floored; `as` saturates huge values"
    )]
    value.filter(|v| v.is_finite() && *v >= 0.0).map(|v| v.floor() as usize)
}

fn grep(args: &GrepArgs, cwd: &Path, cancel: &CancelToken) -> ToolOutput {
    let search_path = resolve_to_cwd(args.path.as_deref().filter(|p| !p.is_empty()).unwrap_or("."), cwd);
    let Ok(meta) = std::fs::metadata(&search_path) else {
        return ToolOutput::error(format!("Path not found: {}", search_path.display()));
    };
    let context = whole(args.context).unwrap_or(0);
    let limit = whole(args.limit).unwrap_or(DEFAULT_LIMIT).max(1);
    let matcher = match RegexMatcherBuilder::new()
        .case_insensitive(args.ignore_case.unwrap_or(false))
        .fixed_strings(args.literal.unwrap_or(false))
        .line_terminator(Some(b'\n'))
        .build(&args.pattern)
    {
        Ok(m) => m,
        Err(e) => return ToolOutput::error(e.to_string()),
    };
    let walk = match walker(&search_path, args.glob.as_deref()) {
        Ok(w) => w,
        Err(e) => return ToolOutput::error(e.to_string()),
    };
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .before_context(context)
        .after_context(context)
        .binary_detection(BinaryDetection::quit(0))
        .build();
    let mut sink = Collector::new(limit, context as u64, cancel.clone());
    for entry in walk.build() {
        if sink.stopped() {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        sink.file = display_path(entry.path(), meta.is_dir().then_some(search_path.as_path()));
        sink.file_no += 1;
        // Unreadable files are skipped, as rg does (it only warns).
        let _ = searcher.search_path(&matcher, entry.path(), &mut sink);
    }
    sink.finish()
}

/// rg's walk: hidden files included, ignore files respected; `glob` filters paths relative to `root`.
fn walker(root: &Path, glob: Option<&str>) -> std::result::Result<WalkBuilder, ignore::Error> {
    let mut walk = WalkBuilder::new(root);
    walk.hidden(false)
        .add_custom_ignore_filename(".rgignore")
        .sort_by_file_name(Ord::cmp);
    if let Some(glob) = glob {
        // rg never matches a leading "./"; "!" negates.
        let (neg, rest) = glob.strip_prefix('!').map_or(("", glob), |r| ("!", r));
        let mut rest = rest;
        while let Some(r) = rest.strip_prefix("./") {
            rest = r;
        }
        let mut overrides = OverrideBuilder::new(root);
        overrides.add(&format!("{neg}{rest}"))?;
        walk.overrides(overrides.build()?);
    }
    Ok(walk)
}

/// The path shown for a match: relative to the searched directory (`/` separators), else the file name.
fn display_path(file: &Path, dir: Option<&Path>) -> String {
    if let Some(rel) = dir.and_then(|d| file.strip_prefix(d).ok()) {
        let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
        if !parts.is_empty() {
            return parts.join("/");
        }
    }
    file.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// Output lines of a listing: kept up to just past the byte cap, but all counted (Pi stores no more than it shows).
#[derive(Default)]
pub(crate) struct Listing {
    lines: Vec<String>,
    count: usize,
    bytes: usize,
}

impl Listing {
    /// Adds one output line.
    pub(crate) fn push(&mut self, line: String) {
        let len = line.len();
        if self.bytes.saturating_sub(1) <= DEFAULT_MAX_BYTES {
            self.lines.push(line);
        }
        self.bytes += len + 1;
        self.count += 1;
    }

    /// Number of lines added.
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// The tool result: the lines cut at the byte cap, then `[notice. notice]`; `limit` is the limit notice and its
    /// details entry.
    pub(crate) fn render(self, limit: Option<(String, &str, Value)>, lines_truncated: bool) -> ToolOutput {
        let mut truncation = truncate_head(
            &self.lines.join("\n"),
            Limits {
                max_lines: usize::MAX,
                max_bytes: DEFAULT_MAX_BYTES,
            },
        );
        truncation.total_lines = self.count;
        truncation.total_bytes = self.bytes.saturating_sub(1);
        let mut text = truncation.content.clone();
        let mut notices = Vec::new();
        let mut details = Map::new();
        if let Some((notice, key, value)) = limit {
            notices.push(notice);
            details.insert(key.into(), value);
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".into(), json!(truncation));
        }
        if lines_truncated {
            notices.push(format!(
                "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
            ));
            details.insert("linesTruncated".into(), Value::Bool(true));
        }
        if !notices.is_empty() {
            text = format!("{text}\n\n[{}]", notices.join(". "));
        }
        let out = ToolOutput::text(text);
        if details.is_empty() {
            out
        } else {
            out.with_details(Value::Object(details))
        }
    }
}

/// Where a search stands against the match limit.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Under the limit.
    Open,
    /// The limit-th match was seen; its trailing context ends at `end`. `cut` once another match proved that the
    /// limit cut results off.
    Limit { end: u64, cut: bool },
    /// Cut off and nothing more to show.
    Done,
}

/// Collects match and context lines with Pi's limit rules.
struct Collector {
    out: Listing,
    limit: usize,
    context: u64,
    cancel: CancelToken,
    /// Display path and sequence number of the file being searched.
    file: String,
    file_no: usize,
    last_file: usize,
    matches: usize,
    phase: Phase,
    lines_truncated: bool,
}

impl Collector {
    fn new(limit: usize, context: u64, cancel: CancelToken) -> Self {
        Self {
            out: Listing::default(),
            limit,
            context,
            cancel,
            file: String::new(),
            file_no: 0,
            last_file: 0,
            matches: 0,
            phase: Phase::Open,
            lines_truncated: false,
        }
    }

    fn stopped(&self) -> bool {
        self.phase == Phase::Done || self.cancel.is_cancelled()
    }

    fn line(&mut self, number: u64, bytes: &[u8], is_match: bool) -> bool {
        let Phase::Limit { end, cut } = self.phase else {
            self.push(number, bytes, is_match);
            self.matches += usize::from(is_match);
            if is_match && self.matches >= self.limit {
                self.phase = Phase::Limit {
                    end: number + self.context,
                    cut: false,
                };
            }
            return !self.stopped();
        };
        let in_window = self.file_no == self.last_file && number <= end;
        // A match inside the last match's trailing context is shown as context.
        if in_window {
            self.push(number, bytes, false);
        }
        // Only another match proves that the limit cut results off.
        let cut = cut || is_match;
        self.phase = if cut && !(in_window && number < end) {
            Phase::Done
        } else {
            Phase::Limit { end, cut }
        };
        !self.stopped()
    }

    fn push(&mut self, number: u64, bytes: &[u8], is_match: bool) {
        self.last_file = self.file_no;
        let text = String::from_utf8_lossy(bytes);
        // Strip only the line terminator: a lone CR inside a line is content.
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let (text, cut) = truncate_line(text, GREP_MAX_LINE_LENGTH);
        self.lines_truncated |= cut;
        let sep = if is_match { ':' } else { '-' };
        self.out.push(format!("{}{sep}{number}{sep} {text}", self.file));
    }

    fn finish(self) -> ToolOutput {
        if self.matches == 0 {
            return ToolOutput::text("No matches found");
        }
        let cut = matches!(self.phase, Phase::Done | Phase::Limit { cut: true, .. });
        let limit = cut.then(|| {
            (
                format!(
                    "{} matches limit reached. Use limit={} for more, or refine pattern",
                    self.limit,
                    self.limit * 2
                ),
                "matchLimitReached",
                json!(self.limit),
            )
        });
        self.out.render(limit, self.lines_truncated)
    }
}

impl Sink for Collector {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, m: &SinkMatch<'_>) -> std::io::Result<bool> {
        Ok(self.line(m.line_number().unwrap_or(0), m.bytes(), true))
    }

    fn context(&mut self, _: &Searcher, c: &SinkContext<'_>) -> std::io::Result<bool> {
        Ok(self.line(c.line_number().unwrap_or(0), c.bytes(), false))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// Writes `files` (path, content) under a new temp dir.
    pub(crate) fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let p = dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
        dir
    }

    /// A temp dir outside any git repo (TMPDIR may lie inside one; then /tmp), if there is one.
    pub(crate) fn outside_repo() -> Option<tempfile::TempDir> {
        let base = [std::env::temp_dir(), PathBuf::from("/tmp")]
            .into_iter()
            .find(|d| d.is_dir() && !d.ancestors().any(|a| a.join(".git").exists()))?;
        Some(tempfile::tempdir_in(base).unwrap())
    }

    /// Runs `tool` in `cwd`; returns the text and the output.
    pub(crate) async fn run(tool: &dyn Tool, cwd: &Path, args: Value) -> (String, ToolOutput) {
        let ctx = ToolContext {
            cwd: PathBuf::from(cwd),
            ..ToolContext::default()
        };
        let ToolOutcome::Done(out) = tool.execute("c".into(), args, ctx).await.unwrap() else {
            panic!("expected Done")
        };
        (spidair_types::blocks_text(&out.content), out)
    }

    async fn grep(cwd: &Path, args: Value) -> String {
        run(&GrepTool, cwd, args).await.0
    }

    #[tokio::test]
    async fn null_optional_arguments_mean_missing() {
        let dir = tree(&[("a.txt", "one\nTwo\ntwo\n")]);
        let want = grep(dir.path(), json!({"pattern": "Two"})).await;
        assert!(want.contains("Two") && !want.contains("two"));
        let nulls = json!({"pattern": "Two", "path": null, "glob": null, "ignoreCase": null, "literal": null, "context": null, "limit": null});
        assert_eq!(grep(dir.path(), nulls).await, want);
        let (text, out) = run(&GrepTool, dir.path(), json!({"pattern": null})).await;
        assert!(out.is_error);
        assert!(text.starts_with("Validation failed for tool \"grep\""));
    }

    #[tokio::test]
    async fn finds_matches_with_relative_paths_and_respects_gitignore() {
        let d = tree(&[
            (".git/HEAD", ""),
            (".gitignore", "ignored.txt\n"),
            ("ignored.txt", "needle\n"),
            (".hidden", "needle here\n"),
            ("src/a.rs", "fn main() {}\nlet needle = 1;\r\n"),
            ("b.txt", "nothing\n"),
        ]);
        let text = grep(d.path(), json!({"pattern": "needle"})).await;
        assert_eq!(text, ".hidden:1: needle here\nsrc/a.rs:2: let needle = 1;");
        assert_eq!(grep(d.path(), json!({"pattern": "zzz"})).await, "No matches found");
        let def = GrepTool.definition();
        assert_eq!(def.name, "grep");
        assert!(def.description.contains("100 matches or 50KB"));
        assert_eq!(def.parameters["required"], json!(["pattern"]));
    }

    #[tokio::test]
    async fn gitignore_outside_a_repo_is_not_used() {
        let Some(d) = outside_repo() else { return };
        fs::write(d.path().join(".gitignore"), "x.txt\n").unwrap();
        fs::write(d.path().join("x.txt"), "hit\n").unwrap();
        assert_eq!(grep(d.path(), json!({"pattern": "hit"})).await, "x.txt:1: hit");
    }

    #[tokio::test]
    async fn glob_filters_relative_to_the_search_path() {
        let d = tree(&[
            ("src/a.rs", "hit\n"),
            ("src/deep/b.rs", "hit\n"),
            ("c.txt", "hit\n"),
            ("a.rs", "hit\n"),
        ]);
        let g = |glob: &str| json!({"pattern": "hit", "glob": glob});
        assert_eq!(
            grep(d.path(), g("*.rs")).await,
            "a.rs:1: hit\nsrc/a.rs:1: hit\nsrc/deep/b.rs:1: hit"
        );
        assert_eq!(grep(d.path(), g("./src/*.rs")).await, "src/a.rs:1: hit");
        assert_eq!(
            grep(d.path(), g("src/**/*.rs")).await,
            "src/a.rs:1: hit\nsrc/deep/b.rs:1: hit"
        );
        assert_eq!(grep(d.path(), g("!*.rs")).await, "c.txt:1: hit");
        let text = grep(d.path(), json!({"pattern": "hit", "path": "src", "glob": "deep/*"})).await;
        assert_eq!(text, "deep/b.rs:1: hit");
        assert!(run(&GrepTool, d.path(), g("[")).await.1.is_error);
    }

    #[tokio::test]
    async fn case_and_literal() {
        let d = tree(&[("f", "Foo.Bar\nfooxbar\n")]);
        assert_eq!(grep(d.path(), json!({"pattern": "foo.bar"})).await, "f:2: fooxbar");
        let text = grep(d.path(), json!({"pattern": "foo.bar", "ignoreCase": true})).await;
        assert_eq!(text, "f:1: Foo.Bar\nf:2: fooxbar");
        let text = grep(
            d.path(),
            json!({"pattern": "foo.bar", "ignoreCase": true, "literal": true}),
        )
        .await;
        assert_eq!(text, "f:1: Foo.Bar");
        assert_eq!(
            grep(d.path(), json!({"pattern": "(", "literal": true})).await,
            "No matches found"
        );
        let (text, out) = run(&GrepTool, d.path(), json!({"pattern": "("})).await;
        assert!(out.is_error && text.contains("regex parse error"), "{text}");
    }

    #[tokio::test]
    async fn context_lines() {
        let d = tree(&[("f", "1\n2\nhit\n4\n5\n6\nhit\n")]);
        let text = grep(d.path(), json!({"pattern": "hit", "context": 1.7})).await;
        assert_eq!(text, "f-2- 2\nf:3: hit\nf-4- 4\nf-6- 6\nf:7: hit");
    }

    #[tokio::test]
    async fn match_limit_notice_keeps_trailing_context() {
        let d = tree(&[("a", "hit\nhit\nx\nhit\n"), ("b", "hit\n")]);
        let (text, out) = run(&GrepTool, d.path(), json!({"pattern": "hit", "limit": 1, "context": 1})).await;
        assert_eq!(
            text,
            "a:1: hit\na-2- hit\n\n[1 matches limit reached. Use limit=2 for more, or refine pattern]"
        );
        assert_eq!(out.details, Some(json!({"matchLimitReached": 1})));
        // Exactly `limit` matches: no notice.
        let (text, out) = run(&GrepTool, d.path(), json!({"pattern": "hit", "limit": 4})).await;
        assert_eq!(text, "a:1: hit\na:2: hit\na:4: hit\nb:1: hit");
        assert_eq!(out.details, None);
        let text = grep(d.path(), json!({"pattern": "hit", "limit": 0})).await;
        assert!(text.starts_with("a:1: hit\n\n[1 matches limit reached"), "{text}");
    }

    #[tokio::test]
    async fn byte_limit_and_long_lines() {
        let many = "hit some text to fill the output up\n".repeat(2000);
        let long = format!("hit{}\n", "é".repeat(600));
        let d = tree(&[("many", &many), ("long", &long)]);
        let (text, out) = run(
            &GrepTool,
            d.path(),
            json!({"pattern": "hit", "glob": "many", "limit": 5000}),
        )
        .await;
        assert!(
            text.ends_with("\n\n[50.0KB limit reached]"),
            "{}",
            &text[text.len() - 80..]
        );
        let details = out.details.unwrap();
        assert_eq!(details["truncation"]["totalLines"], 2000);
        assert_eq!(details["truncation"]["truncated"], true);
        let (text, out) = run(&GrepTool, d.path(), json!({"pattern": "hit", "glob": "long"})).await;
        let want = format!(
            "long:1: hit{}... [truncated]\n\n[Some lines truncated to 500 chars. Use read tool to see full lines]",
            "é".repeat(497)
        );
        assert_eq!(text, want);
        assert_eq!(out.details, Some(json!({"linesTruncated": true})));
    }

    #[tokio::test]
    async fn binary_files_are_skipped() {
        let d = tree(&[("bin", "hit\0\x01\x02"), ("text", "hit\n")]);
        assert_eq!(grep(d.path(), json!({"pattern": "hit"})).await, "text:1: hit");
    }

    #[tokio::test]
    async fn paths_outside_cwd_and_single_files() {
        let cwd = tree(&[]);
        let other = tree(&[("sub/f.txt", "hit\n")]);
        let path = other.path().display().to_string();
        assert_eq!(
            grep(cwd.path(), json!({"pattern": "hit", "path": path})).await,
            "sub/f.txt:1: hit"
        );
        let file = other.path().join("sub/f.txt").display().to_string();
        assert_eq!(
            grep(cwd.path(), json!({"pattern": "hit", "path": file})).await,
            "f.txt:1: hit"
        );
        let (text, out) = run(&GrepTool, cwd.path(), json!({"pattern": "hit", "path": "nope"})).await;
        assert!(out.is_error);
        assert_eq!(text, format!("Path not found: {}", cwd.path().join("nope").display()));
    }

    #[tokio::test]
    async fn bad_arguments_and_cancel() {
        let d = tree(&[]);
        let (text, out) = run(&GrepTool, d.path(), json!({"path": "."})).await;
        assert!(out.is_error && text.starts_with("Validation failed for tool \"grep\": missing field `pattern`"));
        let ctx = ToolContext::default();
        ctx.cancel.cancel();
        let res = GrepTool.execute("c".into(), json!({"pattern": "x"}), ctx).await;
        assert!(matches!(res, Err(Error::Aborted)));
        assert_eq!(whole(Some(f64::NAN)), None);
        assert_eq!(whole(Some(-1.0)), None);
        assert_eq!(whole(Some(2.9)), Some(2));
    }

    #[test]
    fn collector_stops_when_cancelled() {
        let cancel = CancelToken::new();
        let mut c = Collector::new(10, 0, cancel.clone());
        assert!(c.line(1, b"x\n", true));
        cancel.cancel();
        assert!(!c.line(2, b"x\n", true));
    }
}
