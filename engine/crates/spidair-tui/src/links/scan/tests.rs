use proptest::prelude::*;
use ratatui::style::{Color, Style};
use ratatui::text::Span;
use spidair_testkit::hostile::{cases, hostile_text};

use super::*;

const CODE: Color = Color::Red;
const LABEL: Color = Color::Green;
const ADDRESS: Color = Color::Blue;

fn mark_of(style: &Style) -> Mark {
    match style.fg {
        Some(CODE) => Mark::Code,
        Some(LABEL) => Mark::Label,
        Some(ADDRESS) => Mark::Address,
        _ => Mark::Plain,
    }
}

fn plain(text: &str) -> Span<'static> {
    Span::raw(text.to_owned())
}

fn drawn(text: &str, colour: Color) -> Span<'static> {
    Span::styled(text.to_owned(), Style::new().fg(colour))
}

/// A flow of `rows`, each with whether the row before it was full. Row `n` is on the screen's row `n`.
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
        flow.push(row, full, mark_of);
    }
    flow
}

fn sentence(text: &str) -> Flow {
    flow(vec![(vec![plain(text)], false)])
}

/// The first readings of the places in `flow`.
fn texts(flow: &Flow) -> Vec<String> {
    scan(flow).into_iter().map(|named| named.ask.texts[0].clone()).collect()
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
fn a_code_span_is_one_name_with_its_spaces() {
    let spans = vec![
        plain("open "),
        drawn("My Notes/día 1.md", CODE),
        plain(" or "),
        drawn("src", CODE),
    ];
    let flow = flow(vec![(spans, false)]);
    let named = scan(&flow);
    let whole = &named[0];
    assert_eq!(whole.ask.texts, ["My Notes/día 1.md"]);
    assert_eq!(whole.ask.look, Look::Code);
    assert_eq!(flow.cells(&whole.spans[0]), [Rect::new(5, 0, 17, 1)]);
    let last = named.last().unwrap();
    assert_eq!(last.ask.texts, ["src"], "a name alone, in code");
    // Its words are places too, should the whole lead nowhere (`cargo test src/a.rs`).
    assert!(named.iter().any(|named| named.ask.texts == ["Notes/día"]), "{named:?}");
}

#[test]
fn a_command_in_code_is_no_name_but_its_paths_are() {
    let flow = flow(vec![(
        vec![drawn("cargo test", CODE), plain(" "), drawn("https://a.b/c d.rs", CODE)],
        false,
    )]);
    assert_eq!(texts(&flow), ["d.rs"]);
}

#[test]
fn a_path_with_spaces_in_a_sentence_is_tried_with_the_words_behind_it() {
    let flow = sentence("Look at C:/My Files/día um.txt, please, and");
    let named = &scan(&flow)[0];
    assert_eq!(named.ask.texts, ["C:/My"]);
    assert_eq!(named.ask.more, ["C:/My Files/día um.txt", "C:/My Files/día"]);
    // The spans follow the texts.
    assert_eq!(flow.cells(&named.spans[1]), [Rect::new(8, 0, 22, 1)]);
    assert_eq!(flow.cells(&named.spans[2]), [Rect::new(8, 0, 15, 1)]);

    let more = |text: &str| scan(&sentence(text))[0].ask.more.clone();
    assert_eq!(
        more("a/b c d e f g h i"),
        [
            "a/b c d e f g h",
            "a/b c d e f g",
            "a/b c d e f",
            "a/b c d e",
            "a/b c d",
            "a/b c"
        ]
    );
    assert_eq!(
        more("a/b /tmp/c"),
        Vec::<String>::new(),
        "the next word is a path of its own"
    );
    assert_eq!(more(r"a/b C:\c"), Vec::<String>::new());
    assert_eq!(more("a/b \"c\""), Vec::<String>::new(), "a quote is between them");
    assert_eq!(
        more("main.rs is here"),
        Vec::<String>::new(),
        "a name alone has no spaces"
    );
}

#[test]
fn a_quoted_text_with_a_space_is_one_name() {
    for text in [
        r#"in "My Files/a b.txt" now"#,
        "in “My Files/a b.txt” now",
        "in «My Files/a b.txt» now",
    ] {
        let flow = sentence(text);
        let named = &scan(&flow)[0];
        assert_eq!(named.ask.texts, ["My Files/a b.txt"], "{text}");
        assert_eq!(flow.cells(&named.spans[0]), [Rect::new(4, 0, 16, 1)]);
    }
    // No path, and no end.
    assert_eq!(texts(&sentence(r#"he said "no more words" and "a/b"#)), ["a/b"]);
}

#[test]
fn a_word_broken_by_a_full_row_is_read_whole_and_alone() {
    let flow = flow(vec![
        (vec![plain("  /very/long/pa")], false),
        (vec![plain("  th/to/a.rs is")], true),
    ]);
    let named = &scan(&flow)[0];
    assert_eq!(named.ask.texts, ["/very/long/path/to/a.rs", "/very/long/pa"]);
    assert_eq!(
        flow.cells(&named.spans[0]),
        [Rect::new(2, 0, 13, 1), Rect::new(2, 1, 10, 1)],
        "one piece on each row"
    );
    assert_eq!(flow.start(&named.spans[0]), Some((0, 2)));
}

#[test]
fn a_word_over_three_rows_is_one() {
    let rows = ["/one/tw", "o/three", "/four"];
    let flow = flow(
        rows.iter()
            .zip([false, true, true])
            .map(|(row, full)| (vec![plain(row)], full))
            .collect(),
    );
    assert_eq!(texts(&flow)[0], "/one/two/three/four");
}

#[test]
fn a_row_that_ended_between_words_joins_nothing() {
    let flow = flow(vec![
        (vec![plain("see src/a.rs")], false),
        (vec![plain("and src/b.rs")], false),
    ]);
    assert_eq!(texts(&flow), ["src/a.rs", "src/b.rs"]);
}

/// A code span that is wrapped: at a space the space is back, in a word nothing is, and what the row does not tell is
/// asked both ways.
#[test]
fn a_wrapped_code_span_is_one_name() {
    let span = |rows: [&str; 2], full| {
        let rows = vec![(vec![drawn(rows[0], CODE)], false), (vec![drawn(rows[1], CODE)], full)];
        scan(&flow(rows))[0].ask.texts.clone()
    };
    assert_eq!(span(["My Files/a", "b.txt"], false), ["My Files/a b.txt"]);
    assert_eq!(
        span(["src/long_na", "me.rs"], true),
        ["src/long_name.rs", "src/long_na me.rs"]
    );
    assert_eq!(
        span(["My Files/a", "b.txt"], true),
        ["My Files/a b.txt", "My Files/ab.txt"]
    );
}

#[test]
fn the_words_of_a_link_lead_where_it_leads() {
    let link = |address: &str| {
        flow(vec![(
            vec![
                drawn("the client", LABEL),
                drawn(&format!(" ({address})"), ADDRESS),
                plain("."),
            ],
            false,
        )])
    };
    let to_file = link("src/my%20client.rs:7");
    let named = scan(&to_file);
    assert_eq!(named[0].ask.texts, ["src/my client.rs:7"]);
    assert_eq!(to_file.cells(&named[0].spans[0]), [Rect::new(0, 0, 10, 1)]);
    assert_eq!(texts(&link("https://a.example/src/a.rs")), Vec::<String>::new());
    assert_eq!(texts(&link("#usage")), Vec::<String>::new());
    // The name of a file on the web is no file here.
    let web = flow(vec![(
        vec![
            drawn("src/a.rs", LABEL),
            drawn(" (https://a.example/a.rs)", ADDRESS),
            plain(" src/b.rs"),
        ],
        false,
    )]);
    assert_eq!(texts(&web), ["src/b.rs"]);
    // Without an address behind it the text is the address.
    let bare = flow(vec![(vec![drawn("src/a.rs", LABEL), plain(" and more")], false)]);
    assert_eq!(texts(&bare), ["src/a.rs"]);
}

#[test]
fn of_two_places_that_begin_together_the_longer_is_first() {
    let flow = flow(vec![(vec![drawn("a/b c.rs", CODE)], false)]);
    assert_eq!(texts(&flow), ["a/b c.rs", "a/b", "c.rs"]);
}

#[test]
fn a_row_off_the_screen_has_no_cells() {
    let mut flow = Flow::default();
    for (text, y) in [("/one/tw", None), ("o/three", Some(4))] {
        let row = Row {
            text: &Line::raw(text),
            cols: (0, u16::MAX),
            line: 7,
            x: 3,
            y,
        };
        flow.push(row, y.is_some(), mark_of);
    }
    let named = scan(&flow);
    assert_eq!(flow.cells(&named[0].spans[0]), [Rect::new(3, 4, 7, 1)]);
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
    flow.push(row, false, mark_of);
    let named = scan(&flow);
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].ask.texts, ["日本/a.rs"]);
    assert_eq!(flow.cells(&named[0].spans[0]), [Rect::new(2, 0, 9, 1)]);
    assert!(flow.ends_at(11) && flow.ends_at(12) && !flow.ends_at(13));
}

#[test]
fn a_very_long_word_is_no_path() {
    assert!(like_a_path(&format!("/{}", "a".repeat(LONGEST - 1))));
    assert!(!like_a_path(&format!("/{}", "a".repeat(LONGEST))));
    let long = format!("a/{}", "a".repeat(LONGEST));
    assert!(scan(&flow(vec![(vec![drawn(&long, CODE)], false)])).is_empty());
}

proptest! {
    #![proptest_config(cases())]

    /// Any text is scanned without a panic, and every place found is inside it.
    #[test]
    fn a_scan_stays_inside_its_text(first in hostile_text(), second in hostile_text(), full: bool) {
        let clean = |text: String| text.replace(['\n', '\r'], " ");
        let flow = flow(vec![(vec![plain(&clean(first))], false), (vec![drawn(&clean(second), CODE)], full)]);
        for named in scan(&flow) {
            prop_assert_eq!(named.spans.len(), named.ask.texts.len() + named.ask.more.len());
            for span in named.spans {
                prop_assert!(span.start < span.end && span.end <= flow.len());
            }
        }
    }
}
