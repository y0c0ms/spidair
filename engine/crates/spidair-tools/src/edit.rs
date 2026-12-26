//! The `edit` tool (Pi's `edit.js`): exact, unique, non-overlapping text replacements in one file, with Pi's
//! fuzzy fallback; BOM and line endings are kept; a diff goes to the UI in `details`.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use spidair_types::{
    BoxFuture, ConstrainedSampling, Result, StrictMode, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
};

use crate::edit_diff::{Edit, apply_edits, apply_to_original, check_no_op_edits, edit_diff, normalize_to_lf};
use crate::escape::resolve_old_text;
use crate::{Body, check_cancel, finish, io_code, mutation, parse_args, path, save};

/// Edits a file by text replacement.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditTool;

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    edits: Vec<Edit>,
}

impl Tool for EditTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "edit".into(),
            description: "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, \
                          non-overlapping region of the original file. If two changes affect the same block or nearby \
                          lines, merge them into one edit instead of emitting overlapping edits. Do not include large \
                          unchanged regions just to connect distant changes."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to edit (relative or absolute)"},
                    "edits": {
                        "type": "array",
                        "description": "One or more targeted replacements. Each edit is matched against the original \
                            file, not incrementally. Do not include overlapping or nested edits. If two changes touch \
                            the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": {"type": "string", "description": "Exact text for one targeted replacement. \
                                    It must be unique in the original file and must not overlap with any other \
                                    edits[].oldText in the same call."},
                                "newText": {"type": "string", "description": "Replacement text for this targeted edit."},
                            },
                            "required": ["oldText", "newText"],
                        },
                    },
                },
                "required": ["path", "edits"],
            }),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let args = prepare_args(args);
            if args.get("edits").and_then(Value::as_array).is_none_or(Vec::is_empty) {
                return Ok(ToolOutcome::Done(ToolOutput::error(
                    "Edit tool input is invalid. edits must contain at least one replacement.",
                )));
            }
            match parse_args::<EditArgs>("edit", &args) {
                Ok(args) => finish(edit(args, &ctx).await),
                Err(out) => Ok(ToolOutcome::Done(out)),
            }
        })
    }
}

fn is_single_edit(v: &Value) -> bool {
    v.get("oldText").is_some_and(Value::is_string) && v.get("newText").is_some_and(Value::is_string)
}

/// Repairs argument shapes models send (Pi's `prepareEditArguments`): `edits` as a JSON string or a single
/// object, and the legacy top-level `oldText`/`newText`.
fn prepare_args(args: Value) -> Value {
    let Value::Object(mut map) = args else { return args };
    match map.get("edits") {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(v @ Value::Array(_)) => _ = map.insert("edits".into(), v),
            Ok(v) if is_single_edit(&v) => _ = map.insert("edits".into(), Value::Array(vec![v])),
            _ => {}
        },
        Some(v) if is_single_edit(v) => {
            let v = v.clone();
            map.insert("edits".into(), Value::Array(vec![v]));
        }
        _ => {}
    }
    if is_single_edit(&Value::Object(map.clone())) {
        let mut legacy = Map::new();
        legacy.insert("oldText".into(), map.remove("oldText").unwrap_or_default());
        legacy.insert("newText".into(), map.remove("newText").unwrap_or_default());
        let mut edits = match map.remove("edits") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        edits.push(Value::Object(legacy));
        map.insert("edits".into(), Value::Array(edits));
    }
    Value::Object(map)
}

async fn edit(mut args: EditArgs, ctx: &ToolContext) -> Body {
    let path = &args.path;
    // Nothing to change: reject before the file is touched or read.
    if let Err(text) = check_no_op_edits(&args.edits, path) {
        return Ok(Err(text));
    }
    let abs = path::resolve_to_cwd(path, &ctx.cwd);
    let _lock = mutation::lock_file(&abs).await;
    check_cancel(ctx)?;
    let opened = tokio::fs::OpenOptions::new().read(true).write(true).open(&abs).await;
    let bytes = match opened {
        Ok(_) => tokio::fs::read(&abs).await,
        Err(e) => Err(e),
    };
    check_cancel(ctx)?;
    let raw = match bytes {
        // Read with replacement characters and written back, every byte that is not UTF-8 would be lost, in lines nobody asked
        // to change too.
        Ok(b) => match String::from_utf8(b) {
            Ok(text) => text,
            Err(e) => {
                let at = e.utf8_error().valid_up_to();
                return Ok(Err(format!(
                    "Could not edit file: {path}. It is not UTF-8 text (first invalid byte at offset {at}). Nothing was changed. Edit it with bash, in its own encoding."
                )));
            }
        },
        Err(e) => {
            return Ok(Err(format!(
                "Could not edit file: {path}. Error code: {}.",
                io_code(&e).0
            )));
        }
    };
    // The model never includes an invisible BOM in oldText: match without it, write it back.
    let (bom, content) = raw
        .strip_prefix('\u{feff}')
        .map_or(("", raw.as_str()), |t| ("\u{feff}", t));
    let normalized = normalize_to_lf(content);
    // Matching and diffing a large file is work: off the runtime's thread, and not waited for after a cancel.
    let (label, mut edits) = (path.clone(), std::mem::take(&mut args.edits));
    let count = edits.len();
    let work = tokio::task::spawn_blocking(move || {
        resolve_edits(&mut edits, &normalized)?;
        let (new, replacements) = apply_edits(&normalized, &edits, &label)?;
        let details = edit_diff(&label, &normalized, &new);
        Ok::<_, String>((normalized, new, replacements, details))
    });
    let Some(done) = ctx.cancel.run_until_cancelled(work).await else {
        return Err(spidair_types::Error::Aborted);
    };
    let (normalized, new, replacements, details) = match done.map_err(|e| spidair_types::Error::Tool(e.to_string()))? {
        Ok(done) => done,
        Err(text) => return Ok(Err(text)),
    };
    check_cancel(ctx)?;
    // Splice into the original so untouched lines keep their line endings; without CRs the result is final.
    let body = if content == normalized {
        new
    } else {
        apply_to_original(content, &replacements)
    };
    if let Err(e) = save::save(abs.clone(), format!("{bom}{body}").into_bytes()).await {
        return Ok(Err(crate::io_text(&e, "open", &abs)));
    }
    check_cancel(ctx)?;
    let path = path::named(path, &abs);
    let text = format!("Successfully replaced {count} block(s) in {path}.");
    Ok(Ok(ToolOutput::text(text).with_details(details)))
}

/// What the `edit` tool would make of `raw`, the file as read, for the call `args`: the text before and after, both with
/// LF line ends and no BOM, or the tool's own refusal. For the approval question, which shows the change before it runs.
pub fn preview_edit(raw: &str, args: Value) -> std::result::Result<(String, String), String> {
    let mut args: EditArgs = serde_json::from_value(prepare_args(args)).map_err(|e| e.to_string())?;
    if args.edits.is_empty() {
        return Err("edits must contain at least one replacement.".into());
    }
    check_no_op_edits(&args.edits, &args.path)?;
    let before = normalize_to_lf(raw.strip_prefix('\u{feff}').unwrap_or(raw));
    resolve_edits(&mut args.edits, &before)?;
    let (after, _) = apply_edits(&before, &args.edits, &args.path)?;
    Ok((before, after))
}

/// Reads the escaped control characters of each `oldText` the file does not match as written (see `escape`). A
/// single edit is labelled `oldText`, several `edits[i].oldText`.
fn resolve_edits(edits: &mut [Edit], content: &str) -> std::result::Result<(), String> {
    let single = edits.len() == 1;
    for (i, edit) in edits.iter_mut().enumerate() {
        let label = if single {
            "oldText".to_owned()
        } else {
            format!("edits[{i}].oldText")
        };
        edit.old_text = resolve_old_text(content, &edit.old_text, &label)?;
    }
    Ok(())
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

    async fn run(dir: &std::path::Path, args: Value) -> ToolOutput {
        match EditTool.execute("c".into(), args, ctx(dir)).await.unwrap() {
            ToolOutcome::Done(out) => out,
            ToolOutcome::Pending(_) => panic!("pending"),
        }
    }

    fn text(out: &ToolOutput) -> &str {
        out.content[0].as_text().unwrap()
    }

    fn edit1(old: &str, new: &str) -> Value {
        json!({"path": "f.txt", "edits": [{"oldText": old, "newText": new}]})
    }

    /// `edit` and `write` put a new file in the old one's place, so a write cut short leaves the old content.
    #[cfg(unix)]
    #[tokio::test]
    async fn edit_and_write_replace_the_file_instead_of_emptying_it() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "one\n").unwrap();
        let ino = || std::fs::metadata(&file).unwrap().ino();
        let first = ino();
        assert!(!run(dir.path(), edit1("one", "two")).await.is_error);
        let second = ino();
        assert_ne!(second, first, "edit");
        crate::WriteTool
            .execute(
                "c".into(),
                json!({"path": "f.txt", "content": "three"}),
                ctx(dir.path()),
            )
            .await
            .unwrap();
        assert_ne!(ino(), second, "write");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three");
    }

    /// The approval question shows this before the edit runs.
    #[test]
    fn the_preview_gives_the_text_before_and_after_or_the_refusal() {
        let raw = "\u{feff}a\r\nb\r\n";
        let done = preview_edit(raw, edit1("b", "c"));
        assert_eq!(done, Ok(("a\nb\n".to_owned(), "a\nc\n".to_owned())));
        let missing = preview_edit(raw, edit1("z", "c")).unwrap_err();
        assert!(
            missing.starts_with("Could not find the exact text in f.txt."),
            "{missing}"
        );
        let empty = preview_edit(raw, json!({"path": "f.txt", "edits": []}));
        assert_eq!(empty, Err("edits must contain at least one replacement.".to_owned()));
    }

    #[tokio::test]
    async fn a_file_that_is_not_utf8_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        let latin1 = b"set\xe9 = 1\nother = 2\n";
        std::fs::write(&file, latin1).unwrap();
        let out = run(dir.path(), edit1("other = 2", "other = 3")).await;
        assert!(out.is_error);
        assert!(
            text(&out).contains("not UTF-8 text (first invalid byte at offset 3)"),
            "{}",
            text(&out)
        );
        assert_eq!(std::fs::read(&file).unwrap(), latin1);
    }

    /// 2,400 lines and a 40-line `oldText` that is out of date took 27 s, and nothing could stop it.
    #[tokio::test]
    async fn an_old_text_that_is_not_found_is_answered_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let line = |n: usize| {
            format!(
                "    let value_{n} = compute(input_{n}, \"some text {}\");",
                n * 7919 % 1000
            )
        };
        let lines: Vec<String> = (0..2400).map(line).collect();
        std::fs::write(dir.path().join("f.txt"), lines.join("\n")).unwrap();
        let mut old = lines[1500..1540].to_vec();
        old[20] = "    let renamed = compute(other);".into();
        let started = std::time::Instant::now();
        let out = run(dir.path(), edit1(&old.join("\n"), "x")).await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let said = text(&out);
        assert!(said.contains("Closest match at line 1501 ("), "{said}");
        assert!(said.contains("first difference at line 1521."), "{said}");
    }

    #[tokio::test]
    async fn null_arguments_fail_like_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), "a\n").unwrap();
        let missing = run(dir.path(), json!({"path": "f.txt"})).await;
        let null = run(dir.path(), json!({"path": "f.txt", "edits": null})).await;
        assert!(null.is_error);
        assert_eq!((text(&null), null.is_error), (text(&missing), missing.is_error));
        let out = run(
            dir.path(),
            json!({"path": "f.txt", "edits": [{"oldText": "a", "newText": null}]}),
        )
        .await;
        assert!(out.is_error);
        assert!(text(&out).starts_with("Validation failed for tool \"edit\""));
        assert_eq!(std::fs::read_to_string(dir.path().join("f.txt")).unwrap(), "a\n");
    }

    #[tokio::test]
    async fn replaces_and_reports_diff() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(&f, "one\ntwo\nthree\n").unwrap();
        let out = run(dir.path(), edit1("two", "2")).await;
        assert_eq!(text(&out), "Successfully replaced 1 block(s) in f.txt.");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\n2\nthree\n");
        let d = out.details.unwrap();
        assert_eq!(d["diff"], " 1 one\n-2 two\n+2 2\n 3 three");
        assert_eq!(d["firstChangedLine"], 2);
        assert!(
            d["patch"]
                .as_str()
                .unwrap()
                .starts_with("--- f.txt\n+++ f.txt\n@@ -1,3 +1,3 @@")
        );
        let two = json!({"path": "f.txt", "edits": [{"oldText": "one", "newText": "1"}, {"oldText": "three", "newText": "3"}]});
        assert_eq!(
            text(&run(dir.path(), two).await),
            "Successfully replaced 2 block(s) in f.txt."
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\n2\n3\n");
    }

    #[tokio::test]
    async fn errors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), "a a\nb\n").unwrap();
        let out = run(dir.path(), edit1("zzz", "y")).await;
        assert!(out.is_error);
        assert!(
            text(&out).starts_with(
                "Could not find the exact text in f.txt. The old text must match exactly including all whitespace and newlines.\nClosest match at line 1 ("
            ),
            "{}",
            text(&out)
        );
        let out = run(dir.path(), edit1("a", "y")).await;
        assert_eq!(
            text(&out),
            "Found 2 occurrences of the text in f.txt. The text must be unique. Please provide more context to make it unique."
        );
        let out = run(dir.path(), edit1("b", "b")).await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "oldText and newText are identical in f.txt: nothing to change. Set newText to the text you want in the file."
        );
        let out = run(
            dir.path(),
            json!({"path": "f.txt", "edits": [{"oldText": "a", "newText": "x"}, {"oldText": "b\r\n", "newText": "b\n"}]}),
        )
        .await;
        assert_eq!(
            text(&out),
            "oldText and newText are identical in edits[1] of f.txt: nothing to change. Set newText to the text you want in the file."
        );
        assert_eq!(std::fs::read_to_string(dir.path().join("f.txt")).unwrap(), "a a\nb\n");
        let out = run(dir.path(), edit1("zzz", "y")).await;
        assert!(text(&out).starts_with("Could not find the exact text in f.txt. The old text must match exactly including all whitespace and newlines.\nClosest match at line 1 ("));
        let out = run(dir.path(), json!({"path": "f.txt", "edits": []})).await;
        assert_eq!(
            text(&out),
            "Edit tool input is invalid. edits must contain at least one replacement."
        );
        let out = run(
            dir.path(),
            json!({"path": "nope.txt", "edits": [{"oldText": "a", "newText": "b"}]}),
        )
        .await;
        assert_eq!(text(&out), "Could not edit file: nope.txt. Error code: ENOENT.");
        let out = run(dir.path(), json!({"edits": [{"oldText": "a", "newText": "b"}]})).await;
        assert!(text(&out).starts_with("Validation failed for tool \"edit\""));
        let c = ctx(dir.path());
        c.cancel.cancel();
        let res = EditTool.execute("c".into(), edit1("b", "c"), c).await;
        assert!(matches!(res, Err(Error::Aborted)));
        assert_eq!(std::fs::read_to_string(dir.path().join("f.txt")).unwrap(), "a a\nb\n");
    }

    #[tokio::test]
    async fn not_found_points_at_the_closest_lines() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        let out = run(dir.path(), edit1("two\nthrea", "x")).await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "Could not find the exact text in f.txt. The old text must match exactly including all whitespace and newlines.\n\
             Closest match at line 2 (89% similar); first difference at line 3.\n\
             \u{20}2 | two\n\
             >3 | three"
        );
        // Several edits name the index; the window is the file's own lines.
        let multi = json!({"path": "f.txt", "edits": [{"oldText": "one", "newText": "1"}, {"oldText": "fuor", "newText": "4"}]});
        let out = run(dir.path(), multi).await;
        assert!(text(&out).starts_with("Could not find edits[1] in f.txt. The oldText must match exactly including all whitespace and newlines.\nClosest match at line 4 ("), "{}", text(&out));
        assert!(text(&out).contains("\n>4 | four"), "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\ntwo\nthree\nfour\n");
    }

    #[tokio::test]
    async fn not_found_says_when_only_whitespace_differs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), "fn f() {\n    x = 1;\n}\n").unwrap();
        let out = run(dir.path(), edit1("fn f() {\n  x = 1;\n}", "fn g() {}")).await;
        assert!(out.is_error);
        assert!(
            text(&out).contains("Closest match at line 1 (") && text(&out).contains("differs only in whitespace."),
            "{}",
            text(&out)
        );
        assert!(text(&out).contains("    x = 1;"), "{}", text(&out));
    }

    #[tokio::test]
    async fn keeps_crlf_and_bom() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(&f, "\u{feff}a\r\nb\r\nc\r\n").unwrap();
        let out = run(dir.path(), edit1("b\n", "x\ny\n")).await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "\u{feff}a\r\nx\r\ny\r\nc\r\n");
    }

    #[tokio::test]
    async fn fuzzy_match_rewrites_only_what_matched() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f.txt");
        std::fs::write(
            &f,
            "keep \u{201c}q\u{201d}  \nsay \u{2018}hi\u{2019} \u{2014} ok   \nend\n",
        )
        .unwrap();
        let out = run(dir.path(), edit1("say 'hi' - ok", "say 'bye'")).await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "keep \u{201c}q\u{201d}  \nsay 'bye'   \nend\n"
        );
    }

    #[test]
    fn prepares_model_argument_shapes() {
        let want = json!({"path": "p", "edits": [{"oldText": "a", "newText": "b"}]});
        let s = json!({"path": "p", "edits": "[{\"oldText\":\"a\",\"newText\":\"b\"}]"});
        assert_eq!(prepare_args(s), want);
        let s = json!({"path": "p", "edits": "{\"oldText\":\"a\",\"newText\":\"b\"}"});
        assert_eq!(prepare_args(s), want);
        assert_eq!(
            prepare_args(json!({"path": "p", "edits": {"oldText": "a", "newText": "b"}})),
            want
        );
        assert_eq!(prepare_args(json!({"path": "p", "oldText": "a", "newText": "b"})), want);
        let both = json!({"path": "p", "edits": [{"oldText": "x", "newText": "y"}], "oldText": "a", "newText": "b"});
        assert_eq!(prepare_args(both)["edits"].as_array().unwrap().len(), 2);
        assert_eq!(prepare_args(json!({"edits": "not json"})), json!({"edits": "not json"}));
        assert_eq!(prepare_args(json!(3)), json!(3));
    }
}
