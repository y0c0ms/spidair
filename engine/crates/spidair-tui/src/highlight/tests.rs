use std::path::Path;
use std::time::Duration;

use ratatui::style::Color;
use ratatui::text::Span;

use super::file::{LARGE_NOTE, PLAIN_OVER};
use super::*;
use crate::text::slice_or_empty;

const LANGS: [(&str, &str); 7] = [
    (
        "rust",
        "/* open\n  comment */\nfn f(x: u8) -> Option<u8> {\n    let s = \"a\\n\"; // x\n    Some(x + 1)\n}\n",
    ),
    (
        "typescript",
        "// c\nexport function f(x: number): string {\n  const s = `t${x}`;\n  return s;\n}\n",
    ),
    (
        "python",
        "# c\ndef f(x):\n    \"\"\"doc\n    more\"\"\"\n    return [i * 2 for i in range(x)]\n",
    ),
    ("json", "{\n  \"key\": [1, 2.5, true, null],\n  \"s\": \"v\\\"q\"\n}\n"),
    (
        "bash",
        "# c\nfor f in *.rs; do\n  echo \"$f\" | grep -q x && exit 1\ndone\n",
    ),
    (
        "diff",
        "diff --git a/x b/x\n@@ -1,2 +1,2 @@\n-old line\n+new line\n context\n",
    ),
    (
        "markdown",
        "# Title\n\nSome *em* and `code` [l](http://x).\n\n- item\n\n```rust\nfn f() {}\n```\n",
    ),
];

fn text(row: &[Span<'_>]) -> String {
    row.iter().map(|s| s.content.as_ref()).collect()
}

/// The rows of `doc` highlighted in one go, by a block of its own.
fn fresh(lang: &str, doc: &str) -> Vec<Vec<Span<'static>>> {
    let mut live = Live::new(lang, None).expect("known language");
    live.set(doc);
    live.rows
}

#[test]
fn warm_compiles_every_grammar() {
    warm();
    for (lang, _) in LANGS {
        assert!(grammars::find(lang).is_some(), "{lang} compiles");
    }
}

#[test]
fn rust_keywords_and_identifiers_get_different_colours() {
    let rows = highlight("rust", &["fn main() {}"]).expect("rust is known");
    let row = &rows[0];
    assert_eq!(text(row), "fn main() {}");
    let fg = |s: &str| row.iter().find(|x| x.content == s).and_then(|x| x.style.fg);
    assert!(fg("fn").is_some(), "keyword is coloured");
    assert_ne!(fg("fn"), fg("main"), "keyword and function name share a colour");
    assert_eq!(fg("()"), None, "punctuation keeps the default foreground");
}

#[test]
fn names_and_extensions_both_resolve() {
    assert!(highlight("Rust", &["let x = 1;"]).is_some());
    assert!(highlight("rs", &["let x = 1;"]).is_some());
    assert!(highlight("sh", &["echo hi"]).is_some());
    assert!(highlight("md", &["# h"]).is_some());
}

#[test]
fn unknown_or_missing_language_is_none() {
    assert!(highlight("nosuchlang", &["x"]).is_none());
    assert!(highlight("", &["x"]).is_none());
    assert!(highlight("js", &["x"]).is_none(), "javascript is not in the fixed set");
}

#[test]
fn rows_keep_every_line_and_its_text() {
    let lines = ["let a = \"x\";", "", "  // done"];
    let rows = highlight("rust", &lines).expect("rust is known");
    let texts: Vec<String> = rows.iter().map(|r| text(r)).collect();
    assert_eq!(texts, lines);
    assert_eq!(
        highlight("rust", &[]).expect("rust is known"),
        Vec::<Vec<Span<'static>>>::new()
    );
}

#[test]
fn every_language_colours_something() {
    for (lang, doc) in LANGS {
        let rows = fresh(lang, doc);
        let coloured = rows.iter().flatten().any(|s| s.style.fg.is_some());
        assert!(coloured, "{lang} has coloured tokens");
        let joined: Vec<String> = rows.iter().map(|r| text(r)).collect();
        let joined = joined.join("\n");
        assert_eq!(joined, doc, "{lang} keeps the text");
    }
}

#[test]
fn a_grown_text_matches_a_fresh_highlight_at_every_char() {
    for (lang, doc) in LANGS {
        let mut live = Live::new(lang, None).expect("known language");
        for end in 0..=doc.len() {
            if !doc.is_char_boundary(end) {
                continue;
            }
            live.set(slice_or_empty(doc, ..end));
            assert_eq!(
                live.rows,
                fresh(lang, slice_or_empty(doc, ..end)),
                "{lang} after {end} bytes"
            );
        }
    }
}

#[test]
fn an_edit_in_the_middle_matches_a_fresh_highlight() {
    let before = "fn a() {\n    let x = 1;\n}\n\nfn b() {}\n";
    let after = "fn a() {\n    let xyz = \"s\";\n}\n\nfn b() {}\n";
    let mut live = Live::new("rust", None).expect("rust is known");
    live.set(before);
    let first = live.set(after);
    assert_eq!(first, 1, "the first changed line is the one edited");
    assert_eq!(live.rows, fresh("rust", after));
}

#[test]
fn closing_a_comment_recolours_the_lines_it_covers() {
    let mut live = Live::new("rust", None).expect("rust is known");
    live.set("/* open\nlet x = 1;\n");
    let first = live.set("/* open\nlet x = 1;\n*/\nfn f() {}\n");
    assert!(first <= 1, "the comment started on line 0 (got {first})");
    assert_eq!(live.rows, fresh("rust", "/* open\nlet x = 1;\n*/\nfn f() {}\n"));
}

#[test]
fn a_set_reports_the_first_line_it_laid_out_again() {
    let mut live = Live::new("json", None).expect("json is known");
    assert_eq!(live.set("{\n  \"a\": 1"), 0);
    // An unclosed object is an error for the parser: its recovery may reach back to the first line.
    assert!(
        live.set("{\n  \"a\": 1,\n  \"b\"") <= 1,
        "appended lines start at or before the last old line"
    );
    assert_eq!(live.set("{\n  \"a\": 1,\n  \"b\""), 2, "same text: the last line again");
}

#[test]
fn over_budget_falls_back_to_plain_rows_for_good() {
    let mut live = Live::new("rust", Some(Duration::ZERO)).expect("rust is known");
    assert_eq!(live.set("fn f() {}\n"), 0);
    assert!(
        live.rows.iter().flatten().all(|s| s.style.fg.is_none()),
        "plain after the fallback"
    );
    let first = live.set("fn f() {}\nlet x = 1;");
    assert_eq!(first, 1, "plain from here on lays out the new line only");
    assert!(live.rows.iter().flatten().all(|s| s.style.fg.is_none()), "still plain");
    let plain: Vec<String> = live.rows.iter().map(|r| text(r)).collect();
    assert_eq!(plain, ["fn f() {}", "let x = 1;"]);
}

#[test]
fn plain_has_no_colours_and_keeps_the_text() {
    let mut live = Live::plain();
    live.set("a\n\nb");
    let texts: Vec<String> = live.rows.iter().map(|r| text(r)).collect();
    assert_eq!(texts, ["a", "", "b"]);
    assert!(live.rows.iter().flatten().all(|s| s.style.fg.is_none()));
}

#[test]
fn colours_come_from_the_palette() {
    assert_eq!(grammars::colour("keyword.function"), Some(Color::Rgb(0xcc, 0x99, 0xcc)));
    assert_eq!(grammars::colour("variable"), None);
    assert_eq!(grammars::colour("punctuation.bracket"), None);
}

/// Timing, not a check: `cargo nextest run -p spidair-tui --release --run-ignored only first_highlight`, with
/// `HL_LANG` set to one language per process (the first call of a language then includes its query compile).
#[test]
#[ignore = "timing; run in release, one HL_LANG per process"]
fn first_highlight_per_language() {
    let Ok(lang) = std::env::var("HL_LANG") else {
        return;
    };
    let (_, doc) = LANGS.iter().find(|(l, _)| *l == lang).expect("a known language");
    let lines: Vec<&str> = doc.lines().collect();
    let start = Instant::now();
    highlight(&lang, &lines).expect("known language");
    let first = start.elapsed();
    let start = Instant::now();
    for _ in 0..200 {
        highlight(&lang, &lines).expect("known language");
    }
    println!(
        "{lang}: first highlight {first:?} ({} lines), steady {:?} per block",
        lines.len(),
        start.elapsed() / 200
    );
}

/// Timing, not a check: per-frame cost of an open 150-line rust block, streamed 3 bytes a frame: incremental (one
/// [`Live`] for the block) against the plain fallback and a whole re-highlight of the text (sampled). Two shapes: a
/// function still open at its end (its braces are not closed, so the parser's recovery covers the block) and 30
/// balanced functions of five lines.
#[test]
#[ignore = "timing; run in release"]
fn open_rust_block_frame_cost() {
    let open_fn: String = std::iter::once("fn big() {\n".to_owned())
        .chain((0..150).map(|_| "    let total_value = compute(alpha, beta) + \"text\".len(); // note\n".to_owned()))
        .collect();
    let balanced: String = (0..30)
        .map(|i| {
            format!(
                "fn f{i}(x: u32) -> u32 {{\n    let y = x * {i}; // step\n    let s = \"text {i}\";\n    y + s.len() as u32\n}}\n\n"
            )
        })
        .collect::<Vec<String>>()
        .concat();
    for (shape, doc) in [("open function", open_fn), ("30 balanced functions", balanced)] {
        let frames: Vec<&str> = (1..=doc.len())
            .filter(|&end| doc.is_char_boundary(end))
            .step_by(3)
            .map(|end| slice_or_empty(&doc, ..end))
            .collect();
        let mut live = Live::new("rust", None).expect("rust is known");
        let mut plain = Live::plain();
        let (mut incremental, mut worst, mut over, mut fallback) = (Duration::ZERO, Duration::ZERO, 0, Duration::ZERO);
        let (mut whole, mut whole_frames) = (Duration::ZERO, 0u32);
        for (i, f) in frames.iter().enumerate() {
            let start = Instant::now();
            live.set(f);
            let t = start.elapsed();
            incremental += t;
            worst = worst.max(t);
            over += usize::from(t > FRAME_BUDGET);
            let start = Instant::now();
            plain.set(f);
            fallback += start.elapsed();
            if i % 50 == 0 {
                let start = Instant::now();
                let _ = fresh("rust", f);
                whole += start.elapsed();
                whole_frames += 1;
            }
        }
        let n = u32::try_from(frames.len()).expect("few frames");
        println!(
            "{shape}: {} lines, {} frames: incremental {:?} mean, {worst:?} worst, {over} over {FRAME_BUDGET:?}; plain fallback {:?} mean; whole re-highlight {:?} mean",
            doc.matches('\n').count(),
            frames.len(),
            incremental / n,
            fallback / n,
            whole / whole_frames
        );
    }
}

#[test]
fn a_window_of_lines_matches_the_rows_the_whole_text_gets() {
    let doc = "fn a() {}\n/* start\nmore\nend */\nfn b() { let s = \"x\"; }\n";
    let syntax = Syntax::new(Some("rs"), doc);
    let starts: Vec<usize> = std::iter::once(0)
        .chain(doc.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let (start, end) = (starts[2], starts[5]);
    let rows = syntax.rows(start, end, 3).expect("a rust file is coloured");
    let whole = fresh("rust", doc);
    assert_eq!(rows, whole[2..5].to_vec(), "the window is the whole text's rows here");
    assert_eq!(rows.len(), 3, "one row per line of the window");
    let comment: String = rows[0].iter().map(|span| span.content.as_ref()).collect();
    assert_eq!(comment, "more");
    assert!(
        rows[0][0].style.fg.is_some(),
        "a comment that opened above the window is coloured inside it"
    );
}

#[test]
fn a_name_the_grammars_do_not_know_is_plain_and_says_nothing() {
    let syntax = Syntax::new(Some("txt"), "fn main() {}\n");
    assert_eq!(syntax.plain(), Some(Plain::NoGrammar));
    assert!(syntax.rows(0, 14, 2).is_none(), "no grammar, no colours");
    assert_eq!(Plain::NoGrammar.note(), None, "an unknown extension says nothing");

    let unnamed = Syntax::new(None, "fn main() {}\n");
    assert_eq!(unnamed.plain(), Some(Plain::NoGrammar));
}

#[test]
fn a_path_names_its_language_by_its_extension() {
    assert_eq!(language_of(Path::new("crates/a/src/lib.rs")), Some("rs"));
    assert_eq!(language_of(Path::new("x.py")), Some("py"));
    assert_eq!(language_of(Path::new("x.sh")), Some("sh"));
    for (path, known) in [
        ("x.rs", true),
        ("x.py", true),
        ("x.ts", true),
        ("x.json", true),
        ("x.sh", true),
        ("x.diff", true),
        ("x.md", true),
        ("x.txt", false),
        ("x", false),
        ("Makefile", false),
    ] {
        assert_eq!(
            language_of(Path::new(path)).and_then(grammars::find).is_some(),
            known,
            "{path}"
        );
    }
}

/// Timing, not a check: what one frame of a whole file costs (the window of a page) against one reparse, for a file
/// just under the threshold. Run in release: `--ignored whole_file_frame_cost`.
#[test]
#[ignore = "timing; run in release"]
fn whole_file_frame_cost() {
    let line = "    let total_value = compute(alpha, beta) + \"text\".len(); // note\n";
    let doc = line.repeat(PLAIN_OVER / line.len());
    let mut syntax = Syntax::new(Some("rs"), &doc);
    let parsed = Instant::now();
    syntax.set_text(&doc);
    println!("{} KiB: parse {:?}", doc.len() / 1024, parsed.elapsed());
    // A page of 40 lines in the middle: what a frame asks for.
    let starts: Vec<usize> = std::iter::once(0)
        .chain(doc.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mid = starts.len() / 2;
    let start = Instant::now();
    for _ in 0..50 {
        let _ = syntax.rows(starts[mid], starts[mid + 40], 40);
    }
    println!("a 40-row window: {:?} mean", start.elapsed() / 50);
    let edited = format!("{doc}x");
    let start = Instant::now();
    syntax.set_text(&edited);
    println!("one reparse after an edit at the end: {:?}", start.elapsed());
}

#[test]
fn the_threshold_is_pinned_and_one_byte_over_it_is_plain() {
    assert_eq!(PLAIN_OVER, 256 * 1024, "the pane's tests size a large file past this");
    let line = "fn f() {}\n";
    let mut at = line.repeat(PLAIN_OVER / line.len());
    at.push_str(&"x".repeat(PLAIN_OVER - at.len()));
    assert_eq!(at.len(), PLAIN_OVER);
    let mut syntax = Syntax::new(Some("rs"), &at);
    assert!(syntax.plain().is_none(), "a file at the limit is coloured");
    assert!(syntax.rows(0, 6, 1).is_some(), "and has coloured rows");
    at.push(' ');
    syntax.set_text(&at);
    assert_eq!(syntax.plain(), Some(Plain::Large), "a byte over it is plain");
    assert!(syntax.rows(0, 6, 1).is_none(), "with no colours at all");
    assert_eq!(Plain::Large.note(), Some(LARGE_NOTE));
}

/// A comment or a fenced block that runs past the window's last row (a panic before: the paint ran off the end).
#[test]
fn a_block_that_runs_past_the_window_is_coloured_inside_it() {
    for (language, doc) in [
        ("rs", "/* a\nb\nc\n*/\nfn f() {}\n"),
        ("md", "```\nb\nc\n```\ntext\n"),
        ("py", "\"\"\"a\nb\nc\n\"\"\"\n"),
    ] {
        let syntax = Syntax::new(Some(language), doc);
        let end = doc.match_indices('\n').nth(1).map_or(0, |(at, _)| at + 1);
        let rows = syntax.rows(0, end, 2).expect("coloured");
        assert_eq!(rows.len(), 2, "{language}");
        assert!(rows[1][0].style.fg.is_some(), "{language}: the block is coloured");
    }
}

/// The scanner of the bash grammar looked up a character with a high number behind the end of a table: the program ended.
#[test]
fn an_icon_behind_a_brace_in_bash_is_text() {
    for icon in ["\u{E9}", "\u{1F389}", "\u{F004D}", "\u{10FE24}"] {
        let doc = format!("# {icon}\necho {{{icon} x\nfor f in {{{icon}; do\n  echo \"{icon}$f\"\ndone");
        let rows = fresh("bash", &doc);
        let shown: Vec<String> = rows.iter().map(|row| text(row)).collect();
        assert_eq!(shown.join("\n"), doc);
        assert!(
            rows[4].iter().any(|span| span.style.fg.is_some()),
            "`done` has its colour"
        );
    }
}

/// The other grammars read such characters themselves: they are letters of a name.
#[test]
fn a_name_with_an_accent_has_the_colour_of_a_name() {
    let colours = |doc: &str| -> Vec<(String, Option<Color>)> {
        let row = fresh("rust", doc).remove(0);
        row.iter()
            .map(|span| (span.content.to_string(), span.style.fg))
            .collect()
    };
    let plain = colours("fn grosse() -> u8 { 1 }");
    let accented = colours("fn größe() -> u8 { 1 }");
    let named = |spans: &[(String, Option<Color>)], name: &str| {
        let span = spans.iter().find(|(text, _)| text == name);
        span.unwrap_or_else(|| panic!("{name} is a span of its own: {spans:?}"))
            .1
    };
    assert!(named(&plain, "grosse").is_some());
    assert_eq!(named(&accented, "größe"), named(&plain, "grosse"));
}
