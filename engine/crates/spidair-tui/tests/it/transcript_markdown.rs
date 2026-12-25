//! Markdown rendering: one snapshot per construct at 80 columns (40 where wrapping matters).

use ratatui::style::{Color, Modifier};
use ratatui::text::Line;
use spidair_tui::Theme;
use spidair_tui::markdown::render;

fn text(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn md(src: &str, width: u16) -> String {
    let lines = render(src, width, &Theme::default());
    assert!(
        lines.iter().all(|l| l.width() <= usize::from(width)),
        "a line is wider than {width}"
    );
    text(&lines)
}

#[test]
fn headings() {
    insta::assert_snapshot!(md("# Title\n## Section\n### Sub\n#### Deep\ntext", 80));
}

#[test]
fn paragraphs_wrap_by_word() {
    let src = "The quick brown fox jumps over the lazy dog, again and again, until \
               supercalifragilisticexpialidociousandmuchlongerthanalinewordwhichmustsplit ends.\n\n\
               Second paragraph with 中文字符 wide characters that wrap correctly too.";
    insta::assert_snapshot!(md(src, 30));
}

#[test]
fn inline_styles() {
    let theme = Theme::default();
    let lines = render(
        "**bold** *it* ~~gone~~ `code` [site](https://x.dev) <https://y.dev>",
        80,
        &theme,
    );
    insta::assert_snapshot!(text(&lines));
    let span = |s: &str| lines[0].spans.iter().find(|x| x.content == s).unwrap().style;
    assert!(span("bold").add_modifier.contains(Modifier::BOLD));
    assert!(span("it").add_modifier.contains(Modifier::ITALIC));
    assert!(span("gone").add_modifier.contains(Modifier::CROSSED_OUT));
    assert_eq!(span("code").fg, Some(theme.color(spidair_tui::Token::MdCode)));
    assert!(span("site").add_modifier.contains(Modifier::UNDERLINED));
    assert_eq!(
        span(" (https://x.dev)").fg,
        Some(theme.color(spidair_tui::Token::MdLinkUrl))
    );
}

#[test]
fn fenced_code_hard_wraps() {
    let src =
        "```rust\nfn main() {\n\tprintln!(\"a very long line that does not fit into forty columns\");\n}\n```\nafter";
    insta::assert_snapshot!(md(src, 40));
}

#[test]
fn unclosed_fence_while_streaming() {
    insta::assert_snapshot!(md("Run:\n\n```sh\ncargo test\n``", 80));
    insta::assert_snapshot!("unclosed_fence_indented", md("    indented code\n\nnext", 80));
}

#[test]
fn quotes_and_callouts() {
    let src = "> quoted text that is long enough to wrap around at this width\n>\n> second\n\n\
               > [!WARNING]\n> careful";
    insta::assert_snapshot!(md(src, 40));
}

#[test]
fn nested_lists() {
    let src = "- one\n- two\n  - nested a\n  - nested b\n    1. deep\n    2. deeper\n- three\n\n\
               3. third\n4. fourth\n\n- [ ] todo\n- [x] done\n\n- loose\n\n- items\n\n-";
    insta::assert_snapshot!(md(src, 80));
}

#[test]
fn rule_and_html() {
    insta::assert_snapshot!(md("above\n\n---\n\n<div>html</div>\n\nbelow", 30));
}

#[test]
fn tables() {
    let src = "| Crate | Lines | Role |\n|:--|--:|:-:|\n| types | 3500 | contract |\n| tui | 12000 | terminal user interface for everything |";
    insta::assert_snapshot!(md(src, 80));
    insta::assert_snapshot!("tables_narrow", md(src, 40));
    insta::assert_snapshot!("tables_too_wide", md(src, 16));
}

#[test]
fn incomplete_markdown_never_panics() {
    let src = "# Head\n\n**bold *it `code [link](http://x\n\n| a | b |\n|--|\n> q\n- [";
    for end in (0..=src.len()).filter(|i| src.is_char_boundary(*i)) {
        for width in [1, 2, 5, 80] {
            let _ = render(&src[..end], width, &Theme::default());
        }
    }
    let lines = render("**bold", 80, &Theme::default());
    assert_eq!(text(&lines), "**bold");
}

#[test]
fn colors_come_from_the_theme() {
    let theme = Theme::default();
    let lines = render("# H\n\n```\nx\n```", 80, &theme);
    assert_eq!(
        lines[0].spans[0].style.fg,
        Some(theme.color(spidair_tui::Token::MdHeading))
    );
    assert_ne!(theme.color(spidair_tui::Token::MdCodeBlockBorder), Color::Reset);
    // Rows: heading, blank, code "  x", bottom rule.
    assert_eq!(text(&lines[2..3]), "  x");
    assert_eq!(
        lines[3].spans[0].style.fg,
        Some(theme.color(spidair_tui::Token::MdCodeBlockBorder))
    );
}

fn texts_of(lines: &[Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn closed_fence_shows_no_fence_lines() {
    let lines = render("```rust\nlet x = 1;\n```\nafter", 40, &Theme::default());
    let texts = texts_of(&lines);
    assert_eq!(texts[0], "  let x = 1;", "{texts:?}");
    assert!(texts[1].starts_with('─'), "bottom border: {texts:?}");
    assert_eq!(texts.last().map(String::as_str), Some("after"));
    assert!(texts.iter().all(|t| !t.contains("```")), "{texts:?}");
}

#[test]
fn opening_fence_line_is_not_shown_with_or_without_a_language() {
    let theme = Theme::default();
    let plain = texts_of(&render("```\nx\ny\n```", 40, &theme));
    assert_eq!(
        plain,
        ["  x", "  y", "───"],
        "no language: code rows and the bottom rule only"
    );
    let tagged = texts_of(&render("```sh\necho hi\n```", 40, &theme));
    assert_eq!(tagged, ["  echo hi", "─────────"], "a language is not shown either");
}

#[test]
fn rust_code_is_coloured_by_syntax() {
    let theme = Theme::default();
    let lines = render("```rust\nfn main() {}\n```", 80, &theme);
    let row = &lines[0];
    let fg = |s: &str| row.spans.iter().find(|x| x.content == s).and_then(|x| x.style.fg);
    assert!(fg("fn").is_some());
    assert_ne!(fg("fn"), fg("main"), "keyword and identifier share a colour");
    assert_eq!(text(&lines[0..1]), "  fn main() {}");
}

#[test]
fn unknown_language_renders_plain() {
    let theme = Theme::default();
    let lines = render("```nosuchlang\nlet x = 1;\n```", 80, &theme);
    assert_eq!(text(&lines[0..1]), "  let x = 1;");
    assert_eq!(
        lines[0].spans[1].style.fg,
        Some(theme.color(spidair_tui::Token::MdCodeBlock))
    );
}

#[test]
fn tabs_in_prose_do_not_overflow_a_row() {
    let lines = render(
        "a\tb\tc and a long run of words after the tab that wraps",
        12,
        &Theme::default(),
    );
    assert!(lines.iter().all(|l| l.width() <= 12), "{:?}", texts_of(&lines));
    assert_eq!(texts_of(&lines[..1]), ["a   b   c"]);
}
