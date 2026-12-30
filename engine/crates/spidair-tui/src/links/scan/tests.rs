use proptest::prelude::*;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Span;
use spidair_testkit::hostile::{cases, hostile_text};

use super::*;

const CODE: Color = Color::Red;
const LABEL: Color = Color::Green;

fn mark_of(style: &Style) -> Mark {
    match style.fg {
        Some(CODE) => Mark::Code,
        Some(LABEL) => Mark::Label,
        _ => Mark::Plain,
    }
}

fn plain(text: &str) -> Span<'static> {
    Span::raw(text.to_owned())
}

fn drawn(text: &str, colour: Color) -> Span<'static> {
    Span::styled(text.to_owned(), Style::new().fg(colour))
}

/// A flow of `rows`: each row's spans and whether the row before it was full. Row `n` is on the screen's row `n`.
fn flow(rows: Vec<(Vec<Span<'static>>, bool)>) -> Flow {
    let mut flow = Flow::default();
    for ((spans, full), line) in rows.into_iter().zip(0..) {
        let row = Row {
            text: &Line::from(spans),
            cols: (0, u16::MAX),
            line,
            x: 0,
            y: u16::try_from(line).ok(),
        };
        flow.push(row, full, false, mark_of);
    }
    flow
}

fn sentence(text: &str) -> Flow {
    flow(vec![(vec![plain(text)], false)])
}

fn texts(flow: &Flow) -> Vec<String> {
    scan(flow).into_iter().map(|named| named.ask.text).collect()
}

fn looked(flow: &Flow) -> Vec<(String, Look)> {
    scan(flow)
        .into_iter()
        .map(|named| (named.ask.text, named.ask.look))
        .collect()
}

#[test]
fn a_sentence_names_its_paths_without_its_punctuation() {
    for (text, paths) in [
        ("See src/main.rs, then docs/.", vec!["src/main.rs", "docs/"]),
        ("(in `Cargo.toml`) and [src/a.rs]:", vec!["Cargo.toml", "src/a.rs"]),
        ("It is in 'src/a.rs'; ask @src/b.rs!", vec!["src/a.rs", "src/b.rs"]),
        (
            "app/(home)/page.tsx (app/(home))",
            vec!["app/(home)/page.tsx", "app/(home)"],
        ),
        ("**src/a.rs** and src/**", vec!["src/a.rs", "src/"]),
        ("~/notes and /tmp", vec!["~/notes", "/tmp"]),
        ("a file like .gitignore or main.rs", vec![".gitignore", "main.rs"]),
        ("version 0.2.13, e.g. now... or .5 etc.", vec!["e.g"]),
        ("https://a.example/src/main.rs", vec![]),
        ("plain words / and -- more", vec![]),
        ("src/a.rs:42: broken", vec!["src/a.rs:42"]),
        ("a.rs...", vec!["a.rs"]),
        (r"C:\Users\Zoé\a.txt", vec![r"C:\Users\Zoé\a.txt"]),
        (
            "a path with spaces is no link: C:/My Files/x.txt",
            vec!["C:/My", "Files/x.txt"],
        ),
        ("see (src/a.rs and more", vec!["src/a.rs"]),
        ("see (home)/page.tsx now", vec!["(home)/page.tsx"]),
    ] {
        assert_eq!(texts(&sentence(text)), paths, "{text}");
    }
}

#[test]
fn a_line_behind_a_path_is_read_and_is_no_part_of_it() {
    for (text, path, line) in [
        ("a.rs:42", "a.rs", Some(42)),
        ("a.rs:42:7", "a.rs", Some(42)),
        ("a.rs:42-60", "a.rs", Some(42)),
        ("a.rs:42-", "a.rs", Some(42)),
        ("a.rs#L42", "a.rs", Some(42)),
        ("a.rs#L42-L60", "a.rs", Some(42)),
        ("a.rs#L42C7", "a.rs", Some(42)),
        ("a.rs:0", "a.rs", Some(1)),
        ("a.rs#L0", "a.rs", Some(1)),
        ("day-2026-12:5", "day-2026-12", Some(5)),
        ("a.rs", "a.rs", None),
        ("a.rs:", "a.rs:", None),
        ("a-12", "a-12", None),
        (":42", ":42", None),
        ("#L42", "#L42", None),
        ("a#Lines", "a#Lines", None),
        ("a#L4x", "a#L4x", None),
        (r"C:\a.rs:42", r"C:\a.rs", Some(42)),
        ("a.rs:99999999999", "a.rs:99999999999", None),
    ] {
        assert_eq!(location(text), (path, line), "{text}");
    }
}

#[test]
fn code_is_one_name_with_its_spaces_and_a_bare_word_in_code_is_a_name() {
    let marked = vec![
        plain("open "),
        drawn("My Notes/día 1.md", CODE),
        plain(" or "),
        drawn("src", CODE),
        plain(" and "),
        drawn("cargo test src/a.rs", CODE),
    ];
    let one = flow(vec![(marked, false)]);
    let found = looked(&one);
    assert_eq!(
        found,
        vec![
            ("My Notes/día 1.md".to_owned(), Look::Code),
            ("Notes/día".to_owned(), Look::Word),
            ("1.md".to_owned(), Look::Word),
            ("src".to_owned(), Look::Code),
            ("cargo test src/a.rs".to_owned(), Look::Code),
            ("src/a.rs".to_owned(), Look::Word),
        ]
    );
    let whole = &scan(&one)[0];
    assert_eq!(one.cells(&whole.span), [Rect::new(5, 0, 17, 1)]);
    for text in ["--", "https://a.example/c.rs", &format!("a/{}", "a".repeat(LONGEST))] {
        let marked = flow(vec![(vec![drawn(text, CODE)], false)]);
        assert!(scan(&marked).is_empty(), "{text}");
    }
}

#[test]
fn a_path_in_quotes_may_hold_spaces() {
    for text in [
        r#"in "My Files/a b.txt" now"#,
        "in “My Files/a b.txt” now",
        "in «My Files/a b.txt» now",
    ] {
        let flow = sentence(text);
        let named = &scan(&flow)[0];
        assert_eq!(named.ask.text, "My Files/a b.txt", "{text}");
        assert_eq!(named.ask.look, Look::Word);
        assert_eq!(flow.cells(&named.span), [Rect::new(4, 0, 16, 1)]);
    }
    assert_eq!(texts(&sentence(r#"he said "no more words" and "a/b"#)), ["a/b"]);
    let long = format!("he said \"{} a/b.rs\"", "word ".repeat(QUOTED / 5));
    assert_eq!(texts(&sentence(&long)), ["a/b.rs"]);
    // A quoted text with spaces is asked about as a whole, and the words in it are not looked at apart.
    assert_eq!(
        texts(&sentence(r#"say "see src/a.rs now" please"#)),
        ["see src/a.rs now"]
    );
}

#[test]
fn a_word_cut_by_a_full_row_is_one_and_a_break_at_a_space_is_not() {
    // A word longer than a row starts a row of its own: the full rows inside it hold nothing else.
    let cut = flow(vec![
        (vec![plain("/very/long/pa")], false),
        (vec![plain("th/to/a.rs")], true),
    ]);
    assert_eq!(texts(&cut), ["/very/long/path/to/a.rs"]);
    let whole = &scan(&cut)[0];
    assert_eq!(cut.cells(&whole.span), [Rect::new(0, 0, 13, 1), Rect::new(0, 1, 10, 1)]);
    assert_eq!(cut.start(&whole.span), Some((0, 0)));
    // The row before was full at a space behind its last word: the words stay apart.
    let apart = flow(vec![
        (vec![plain("see src/a.rs")], false),
        (vec![plain("and src/b.rs")], true),
    ]);
    assert_eq!(texts(&apart), ["src/a.rs", "src/b.rs"]);
}

#[test]
fn the_ends_of_a_code_name_are_read_as_the_row_says() {
    let code = |rows: [&str; 2], full| {
        let rows = vec![(vec![drawn(rows[0], CODE)], false), (vec![drawn(rows[1], CODE)], full)];
        texts(&flow(rows))
    };
    assert_eq!(code(["My Files/a", "b.txt"], false)[0], "My Files/a b.txt");
    assert_eq!(code(["src/long_na", "me.rs"], true)[0], "src/long_name.rs");
}

#[test]
fn the_words_of_a_web_link_are_no_path_and_the_address_of_a_file_link_is_one() {
    let web = flow(vec![(
        vec![
            drawn("src/a.rs", LABEL),
            plain(" (https://a.example/b.rs)"),
            plain(" src/b.rs"),
        ],
        false,
    )]);
    assert_eq!(texts(&web), ["src/b.rs"]);
    let file = flow(vec![(vec![drawn("the client", LABEL), plain(" (src/a.rs).")], false)]);
    assert_eq!(texts(&file), ["src/a.rs"]);
}

#[test]
fn what_is_off_the_screen_has_no_cells_and_no_start() {
    let mut flow = Flow::default();
    for (text, y) in [("/one/tw", None), ("o/three", Some(4))] {
        let row = Row {
            text: &Line::raw(text),
            cols: (0, u16::MAX),
            line: 7,
            x: 3,
            y,
        };
        flow.push(row, y.is_some(), false, mark_of);
    }
    let named = &scan(&flow)[0];
    assert_eq!(named.ask.text, "/one/two/three");
    assert_eq!(flow.cells(&named.span), [Rect::new(3, 4, 7, 1)]);
}

#[test]
fn a_row_is_cut_to_its_columns_and_wide_characters_count_double() {
    let mut flow = Flow::default();
    let row = Row {
        text: &Line::raw("│ 日本/a.rs │ src/b.rs │"),
        cols: (2, 11),
        line: 0,
        x: 0,
        y: Some(0),
    };
    flow.push(row, false, false, mark_of);
    let named = scan(&flow);
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].ask.text, "日本/a.rs");
    assert_eq!(flow.cells(&named[0].span), [Rect::new(2, 0, 9, 1)]);
    assert!(flow.ends_at(11) && flow.ends_at(12) && !flow.ends_at(13));
}

#[test]
fn a_dot_and_one_letter_is_no_file_name() {
    assert!(!like_a_path(".c"));
    assert!(like_a_path(".cc") && like_a_path("a.c"));
}

proptest! {
    #![proptest_config(cases())]

    /// Any text is scanned without a panic, and every place found is inside it.
    #[test]
    fn a_scan_stays_inside_its_text(first in hostile_text(), second in hostile_text(), full: bool) {
        let clean = |text: String| text.replace(['\n', '\r'], " ");
        let flow = flow(vec![(vec![plain(&clean(first))], false), (vec![drawn(&clean(second), CODE)], full)]);
        for named in scan(&flow) {
            prop_assert!(named.span.start < named.span.end && named.span.end <= flow.len());
        }
    }
}
