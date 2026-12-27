//! The one text module of the TUI: display width, ANSI text to styled spans, truncation and word wrap of styled
//! lines. Every component measures, cuts and wraps through here.
//!
//! Behaviour follows pi-tui's `utils.js` (`visibleWidth`, `truncateToWidth`, `wrapTextWithAnsi`, MIT), rewritten
//! for ratatui spans: a style belongs to its span, so it survives every cut and break without SGR bookkeeping. ANSI
//! parsing is spidair-anim's [`FrameBuilder`] (the workspace's only ANSI parser). Width is the width ratatui draws
//! (unicode-width per grapheme: CJK and emoji 2, combining marks 0, ZWJ sequences one glyph) except a tab, which
//! counts 3 as in Pi.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use spidair_anim::FrameBuilder;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Columns of a tab (Pi's `visibleWidth`).
const TAB: usize = 3;

/// Display width of `s` in terminal columns. Escape sequences (SGR, OSC 8 links, APC markers) count 0, a tab 3,
/// other control chars 0.
pub fn width(s: &str) -> usize {
    if s.contains('\x1b') {
        return ansi_line(s).spans.iter().map(|span| plain_width(&span.content)).sum();
    }
    plain_width(s)
}

/// Width of text without escapes, by grapheme (the measure `wrap` and the cutting helpers use too).
fn plain_width(s: &str) -> usize {
    s.graphemes(true).map(grapheme_width).sum()
}

fn grapheme_width(g: &str) -> usize {
    match g {
        "\t" => TAB,
        _ if g.contains(char::is_control) => 0,
        _ => g.width(),
    }
}

/// One line of ANSI text (what extensions pass to `setStatus`, `setWidget`, `setFooter`) as styled spans: SGR
/// colors (16, 256, 24-bit) and attributes become span styles, tabs three spaces; other escapes and control chars
/// are dropped, OSC 8 links keep their text. Colors the text never set stay unset, so the caller's style shows.
pub fn ansi_line(s: &str) -> Line<'static> {
    FrameBuilder::line(s)
}

/// `line` cut to at most `max` columns. When it does not fit, the kept prefix is followed by `ellipsis` (unstyled,
/// counted in `max`; clipped itself when wider than `max`). Wide graphemes are never split; styles are kept.
pub fn truncate(line: &Line<'_>, max: usize, ellipsis: &str) -> Line<'static> {
    let total: usize = line
        .spans
        .iter()
        .flat_map(|s| s.content.graphemes(true))
        .map(grapheme_width)
        .sum();
    if total <= max {
        return owned(line);
    }
    let ellipsis_width = width(ellipsis);
    let (keep, ellipsis) = if ellipsis_width >= max {
        (0, clip(&Line::raw(ellipsis), max).to_string())
    } else {
        (max - ellipsis_width, ellipsis.to_owned())
    };
    let mut out = with_spans(line, Vec::new());
    let mut col = 0;
    'cut: for span in &line.spans {
        for g in span.content.graphemes(true) {
            let w = grapheme_width(g);
            if col + w > keep {
                break 'cut;
            }
            push(&mut out.spans, g, span.style);
            col += w;
        }
    }
    if !ellipsis.is_empty() {
        out.spans.push(Span::raw(ellipsis));
    }
    out
}

/// `line` cut to at most `max` columns, without an ellipsis.
pub fn clip(line: &Line<'_>, max: usize) -> Line<'static> {
    truncate(line, max, "")
}

/// A key hint (`key action · key action`) in at most `max` columns: whole items, never half a word. The items that do not
/// fit are dropped from the end and `…` stands for them where it fits. A last item that is the way out (`esc close`)
/// stays; one that opens the list of every key (`? keys`) stays while two items stay with it. A text without ` · ` is cut
/// with `…`.
pub fn fit_hint(hint: &str, max: usize) -> String {
    const SEP: &str = " · ";
    if width(hint) <= max {
        return hint.to_owned();
    }
    let mut items: Vec<&str> = hint.split(SEP).collect();
    let last = items.pop_if(|last| last.starts_with("esc") || last.starts_with('?'));
    let way_out = last.filter(|last| last.starts_with("esc"));
    // The last item that stays after an ellipsis, with the fewest items worth keeping before it.
    if let Some(last) = last {
        let fewest = if way_out.is_some() { 1 } else { 2 };
        for kept in (fewest..=items.len()).rev() {
            let short = [&items[..kept], &["…", last]].concat().join(SEP);
            if width(&short) <= max {
                return short;
            }
        }
    }
    // Else as many items as fit, each count with `…` for the rest, or without it where only that fits (never at the cost
    // of the way out).
    for kept in (1..=items.len()).rev() {
        let kept = &items[..kept];
        let marked = way_out.is_none().then(|| [kept, &["…"]].concat());
        let plain = [kept, way_out.as_slice()].concat();
        for short in marked.into_iter().chain([plain]) {
            let short = short.join(SEP);
            if width(&short) <= max {
                return short;
            }
        }
    }
    let first = way_out.or_else(|| items.first().copied()).unwrap_or(hint);
    if width(first) <= max {
        return first.to_owned();
    }
    match max {
        0 => String::new(),
        _ => format!("{}…", prefix_within(first, max - 1)),
    }
}

/// Word-wraps `line` to `max` columns (at least 1), Pi's `wrapTextWithAnsi`: `\n` (and `\r\n`, `\r`) starts a new
/// line; breaks fall between words (runs of spaces or of other graphemes; each CJK character is a word of its own);
/// the spaces at a break are dropped and wrapped lines lose trailing spaces; a word longer than a line is split by
/// grapheme. Styles stay with their text. Always at least one line.
pub fn wrap(line: &Line<'_>, max: usize) -> Vec<Line<'static>> {
    let max = max.max(1);
    let mut out = Vec::new();
    let mut input: Vec<Piece<'_>> = Vec::new();
    for span in &line.spans {
        for g in span.content.graphemes(true) {
            if matches!(g, "\n" | "\r\n" | "\r") {
                out.extend(wrap_one(&input, max).into_iter().map(|s| with_spans(line, s)));
                input.clear();
            } else {
                input.push((g, span.style));
            }
        }
    }
    out.extend(wrap_one(&input, max).into_iter().map(|s| with_spans(line, s)));
    out
}

/// `s[range]`, or "" when `range` is out of bounds or cuts a character. Debug builds and tests assert the cut is valid
/// first, so a bad boundary fails there; release builds never panic on it.
#[track_caller]
pub fn slice_or_empty<R>(s: &str, range: R) -> &str
where
    R: std::slice::SliceIndex<str, Output = str>,
{
    let cut = s.get(range);
    debug_assert!(
        cut.is_some(),
        "a slice of {s:?} is out of bounds or not on a character boundary"
    );
    cut.unwrap_or_default()
}

/// The longest prefix of `s` at most `max` cells wide, cut between graphemes (a ZWJ sequence or a variation selector
/// stays whole, so the cut never splits a character).
pub fn prefix_within(s: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, g) in s.grapheme_indices(true) {
        used += UnicodeWidthStr::width(g);
        if used > max {
            return s.get(..i).unwrap_or_default();
        }
    }
    s
}

/// The longest suffix of `s` at most `max` cells wide, cut between graphemes like [`prefix_within`].
pub fn suffix_within(s: &str, max: usize) -> &str {
    let mut used = 0;
    let mut start = s.len();
    for (i, g) in s.grapheme_indices(true).rev() {
        used += UnicodeWidthStr::width(g);
        if used > max {
            break;
        }
        start = i;
    }
    s.get(start..).unwrap_or_default()
}

/// Splits plain `text` into pieces at most `max` columns wide (at least 1), by grapheme, without word wrap (Pi's
/// `breakLongWord`, widths as [`width`]: a tab 3, control chars 0). A grapheme wider than `max` gets a piece of its
/// own. Always at least one piece.
pub fn hard_wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut out = vec![String::new()];
    let mut col = 0;
    for g in text.graphemes(true) {
        let w = grapheme_width(g);
        if col > 0 && col + w > max {
            out.push(String::new());
            col = 0;
        }
        if let Some(last) = out.last_mut() {
            last.push_str(g);
        }
        col += w;
    }
    out
}

/// A grapheme and its style.
type Piece<'a> = (&'a str, Style);

/// Wraps one input line (no line breaks in it) into lines of spans.
fn wrap_one(pieces: &[Piece<'_>], max: usize) -> Vec<Vec<Span<'static>>> {
    let total: usize = pieces.iter().map(|(g, _)| grapheme_width(g)).sum();
    if total <= max {
        return vec![spans_of(pieces)];
    }
    let mut lines = Vec::new();
    let mut cur: Vec<Piece<'_>> = Vec::new();
    let mut col = 0;
    for token in tokens(pieces) {
        let w: usize = token.iter().map(|(g, _)| grapheme_width(g)).sum();
        let space = token.first().is_some_and(|(g, _)| *g == " ");
        if w > max && !space {
            split_long_token(&mut cur, &mut lines, token, max, &mut col);
        } else if col + w > max && col > 0 {
            lines.push(std::mem::take(&mut cur));
            (cur, col) = if space { (Vec::new(), 0) } else { (token.to_vec(), w) };
        } else {
            cur.extend_from_slice(token);
            col += w;
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
        .iter()
        .map(|l| {
            let end = l.iter().rposition(|(g, _)| !g.chars().all(char::is_whitespace));
            spans_of(&l[..end.map_or(0, |e| e + 1)])
        })
        .collect()
}

/// Splits an over-wide token (or one that does not fit) into grapheme pieces, pushing overfull lines into `lines`.
fn split_long_token<'a>(
    cur: &mut Vec<Piece<'a>>,
    lines: &mut Vec<Vec<Piece<'a>>>,
    token: &[Piece<'a>],
    max: usize,
    col: &mut usize,
) {
    if !cur.is_empty() {
        lines.push(std::mem::take(cur));
    }
    *col = 0;
    for &(g, style) in token {
        let gw = grapheme_width(g);
        if *col + gw > max && *col > 0 {
            lines.push(std::mem::take(cur));
            *col = 0;
        }
        cur.push((g, style));
        *col += gw;
    }
}

/// Splits pieces into words: runs of spaces, runs of other graphemes, and each CJK grapheme alone.
fn tokens<'p, 'a>(pieces: &'p [Piece<'a>]) -> Vec<&'p [Piece<'a>]> {
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=pieces.len() {
        let split = i == pieces.len() || {
            let (a, b) = (pieces[i - 1].0, pieces[i].0);
            cjk(a) || cjk(b) || (a == " ") != (b == " ")
        };
        if split {
            out.push(&pieces[start..i]);
            start = i;
        }
    }
    out
}

/// Han, kana, Hangul, Bopomofo and CJK punctuation: Pi breaks a line before or after any of them.
fn cjk(g: &str) -> bool {
    g.chars().next().is_some_and(|c| {
        matches!(u32::from(c),
            0x1100..=0x11FF | 0x2E80..=0x2FDF | 0x3000..=0x303F | 0x3040..=0x31FF | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFF61..=0xFF9F
            | 0x2_0000..=0x3_FFFF)
    })
}

/// Pieces as spans, neighbours of equal style merged.
fn spans_of(pieces: &[Piece<'_>]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for &(g, style) in pieces {
        push(&mut spans, g, style);
    }
    spans
}

fn push(spans: &mut Vec<Span<'static>>, g: &str, style: Style) {
    match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(g),
        _ => spans.push(Span::styled(g.to_owned(), style)),
    }
}

/// A line with `line`'s style and alignment and the given spans.
fn with_spans(line: &Line<'_>, spans: Vec<Span<'static>>) -> Line<'static> {
    Line {
        spans,
        style: line.style,
        alignment: line.alignment,
    }
}

fn owned(line: &Line<'_>) -> Line<'static> {
    let spans = line
        .spans
        .iter()
        .map(|s| Span::styled(s.content.to_string(), s.style))
        .collect();
    with_spans(line, spans)
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier, Stylize};

    use super::*;

    #[test]
    fn a_hint_drops_whole_items_and_keeps_the_way_out() {
        let hint = "esc back to prompt · ↑↓ move · enter open · / filter · ? keys";
        assert_eq!(fit_hint(hint, 80), hint);
        assert_eq!(fit_hint(hint, 44), "esc back to prompt · ↑↓ move · … · ? keys");
        assert_eq!(fit_hint(hint, 30), "esc back to prompt · ↑↓ move");
        assert_eq!(fit_hint(hint, 20), "esc back to prompt");
        assert_eq!(
            fit_hint("↑↓ move · enter choose · x remove · esc close", 34),
            "↑↓ move · … · esc close"
        );
        assert_eq!(
            fit_hint("alt+0 settings · alt+1-9 tabs · alt+\\ hide", 36),
            "alt+0 settings · alt+1-9 tabs · …"
        );
        assert_eq!(fit_hint("one long sentence", 9), "one long…");
        for max in 0..60 {
            assert!(width(&fit_hint(hint, max)) <= max, "{max}");
        }
    }

    fn texts(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    // Ported from the fork's `tui_visible_width_*` cases and Pi's `visibleWidth`.
    #[test]
    fn width_counts_terminal_columns() {
        assert_eq!(width("中文"), 4);
        assert_eq!(width("Ａ"), 2, "fullwidth Latin");
        assert_eq!(width("⚠"), 1, "text-default symbol");
        assert_eq!(width("e\u{301}"), 1, "combining mark");
        assert_eq!(width("⚠\u{fe0f}"), 2, "VS16 makes it an emoji");
        assert_eq!(width("👨\u{200d}👩\u{200d}👧"), 2, "ZWJ family is one glyph");
        assert_eq!(width("👍"), 2);
        assert_eq!(width("🇧🇷"), 2, "flag");
        assert_eq!(width("a\t"), 4, "tab is 3");
        assert_eq!(width("a\u{7}b"), 2, "controls are 0");
        assert_eq!(width(""), 0);
    }

    #[test]
    fn width_ignores_sgr_osc8_and_apc() {
        assert_eq!(width("\x1b[31mred\x1b[0m"), 3);
        assert_eq!(width("\x1b[38;2;1;2;3m中\x1b[0m\t"), 5);
        assert_eq!(width("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\"), 4);
        assert_eq!(
            width("\x1b_pi:c\x1b\\ab"),
            2,
            "APC (Pi ends its cursor marker with BEL; ST here)"
        );
        // Pi counts an unterminated CSI as text (3); the parser swallows it as a terminal would.
        assert_eq!(width("\x1b[31"), 0);
    }

    // The fork's `ext_text_sgr_*` cases and Pi's SGR handling.
    #[test]
    fn ansi_line_styles_and_strips() {
        let line = ansi_line("\x1b[1mbold");
        assert_eq!(line.spans.len(), 1);
        assert_eq!(
            (line.spans[0].content.as_ref(), line.spans[0].style),
            ("bold", Style::new().bold())
        );
        let line = ansi_line("\x1b[31mred\x1b[0m\x1b]0;title\x07\x1b[2J");
        assert_eq!(texts(std::slice::from_ref(&line)), ["red"]);
        assert_eq!(line.spans[0].style, Style::new().fg(Color::Red));
        let line = ansi_line("\x1b[38;5;99;48;2;10;20;30;2;3;4;7;9ma\x1b[22;23;24;27;29mb\x1b[39;49mc");
        let all = Modifier::DIM | Modifier::ITALIC | Modifier::UNDERLINED | Modifier::REVERSED | Modifier::CROSSED_OUT;
        let styles: Vec<_> = line.spans.iter().map(|s| s.style).collect();
        let colored = Style::new().fg(Color::Indexed(99)).bg(Color::Rgb(10, 20, 30));
        assert_eq!(styles, [colored.add_modifier(all), colored, Style::new()]);
        assert_eq!(
            ansi_line("\x1b]8;;https://e.com\x07link\x1b]8;;\x07").to_string(),
            "link"
        );
        assert_eq!(ansi_line("a\tb").to_string(), "a   b");
    }

    fn trunc(s: &str, max: usize, ellipsis: &str) -> String {
        truncate(&Line::raw(s.to_owned()), max, ellipsis).to_string()
    }

    // The fork's `tui_truncate_*` cases (SGR resets become span styles here).
    #[test]
    fn truncate_never_splits_a_wide_grapheme_and_counts_the_ellipsis() {
        assert_eq!(trunc("中文字", 3, ""), "中");
        assert_eq!(trunc("a中", 2, ""), "a");
        assert_eq!(trunc("中文字", 4, "..."), "...");
        assert_eq!(trunc("中文字", 2, "..."), "..", "a too wide ellipsis is clipped itself");
        assert_eq!(trunc("中文字hello", 6, "..."), "中...");
        assert_eq!(trunc("hello world", 8, "…"), "hello w…");
        assert_eq!(trunc("ab", 5, "..."), "ab", "fits: unchanged, no ellipsis");
        assert_eq!(trunc("abc", 3, "..."), "abc");
        assert_eq!(trunc("abcd", 0, "..."), "");
        assert_eq!(trunc("abcd", 1, "…"), "…");
        assert_eq!(trunc("a\tb", 4, "…"), "a…", "a tab is 3 columns");
        assert_eq!(clip(&Line::raw("◆".repeat(200)), 40).to_string(), "◆".repeat(40));
        assert_eq!(clip(&Line::raw("一二三四五六七八九十"), 7).to_string(), "一二三");
    }

    #[test]
    fn truncate_keeps_styles() {
        let line = ansi_line("\x1b[31mhello world\x1b[0m");
        let out = truncate(&line.clone().italic(), 8, "...");
        assert_eq!(out.style, Style::new().italic(), "the line style stays");
        let spans: Vec<_> = out.spans.iter().map(|s| (s.content.to_string(), s.style)).collect();
        assert_eq!(
            spans,
            [
                ("hello".into(), Style::new().fg(Color::Red)),
                ("...".into(), Style::new())
            ]
        );
        let link_line = ansi_line("\x1b]8;;https://example.com\x1b\\linktext\x1b]8;;\x1b\\");
        assert_eq!(truncate(&link_line, 6, "...").to_string(), "lin...");
    }

    fn assert_fits_max(text: &str, line: &Line<'_>, max: usize, ellipsis: &str) {
        let out = truncate(line, max, ellipsis);
        let w = width(&out.to_string());
        assert!(w <= max, "{text:?} max={max} {ellipsis:?} -> {out} ({w})");
        if width(text) > max && width(ellipsis) < max {
            assert!(out.to_string().ends_with(ellipsis), "{text:?} {max} -> {out}");
        }
    }

    #[test]
    fn truncate_fits_max_for_a_table_of_inputs() {
        let inputs = [
            "中文字中文字",
            "👨\u{200d}👩\u{200d}👧 family",
            "e\u{301}x\u{301}yz",
            "\x1b[31mred\x1b[0m long text here",
            "a\tb\tc\td",
            "⚠\u{fe0f}⚠\u{fe0f}⚠\u{fe0f}",
            "🇧🇷🇺🇸🇯🇵",
            "plain ascii text",
            "",
        ];
        for text in inputs {
            let line = ansi_line(text);
            for (max, ellipsis) in (0..=12usize).flat_map(|max| ["", "…", "..."].into_iter().map(move |e| (max, e))) {
                assert_fits_max(text, &line, max, ellipsis);
            }
        }
    }

    fn wrapped(s: &str, max: usize) -> Vec<String> {
        texts(&wrap(&Line::from(Span::raw(s.to_owned())), max))
    }

    // The fork's `tui_wrap_*` cases and Pi's `wrapTextWithAnsi` rules.
    #[test]
    fn wrap_breaks_by_columns_and_newlines() {
        assert_eq!(wrapped("中文字中", 4), ["中文", "字中"]);
        assert_eq!(wrapped("hello world", 5), ["hello", "world"]);
        assert_eq!(wrapped("a\r\nb\rc\nd", 5), ["a", "b", "c", "d"]);
        assert_eq!(wrapped("", 5), [""]);
        assert_eq!(wrapped("a\n\nb", 5), ["a", "", "b"]);
        assert_eq!(
            wrapped("ab 中文字", 6),
            ["ab 中", "文字"],
            "CJK breaks between characters"
        );
        assert_eq!(
            wrapped("abcdefghij xy", 4),
            ["abcd", "efgh", "ij", "xy"],
            "long words split"
        );
        assert_eq!(
            wrapped("one   two three", 9),
            ["one   two", "three"],
            "spaces at a break are dropped"
        );
        assert_eq!(
            wrapped("  indented line", 20),
            ["  indented line"],
            "leading spaces stay"
        );
        assert_eq!(wrapped("fits  ", 8), ["fits  "], "a line that fits is unchanged");
        assert_eq!(
            wrapped("a\u{a0}b c", 3),
            ["a\u{a0}b", "c"],
            "no break at a no-break space"
        );
        assert_eq!(wrapped("中x", 1), ["中", "x"], "a too wide grapheme gets its own line");
        assert_eq!(wrapped("ab", 0), ["a", "b"], "width 0 wraps as 1");
        assert_eq!(
            wrapped("👨\u{200d}👩\u{200d}👧👍 ok", 4),
            ["👨\u{200d}👩\u{200d}👧👍", "ok"]
        );
    }

    #[test]
    fn wrap_keeps_styles_across_breaks() {
        let lines = wrap(&ansi_line("\x1b[31mred green blue\x1b[0m end").centered(), 5);
        assert_eq!(texts(&lines), ["red", "green", "blue", "end"]);
        let red = Style::new().fg(Color::Red);
        for line in &lines[..3] {
            assert_eq!(line.spans.iter().map(|s| s.style).collect::<Vec<_>>(), [red]);
            assert_eq!(line.alignment, Some(ratatui::layout::Alignment::Center));
        }
        assert_eq!(lines[3].spans[0].style, Style::new());
        let split = wrap(&Line::from(vec!["ab".red(), "cd".blue()]), 3);
        assert_eq!(texts(&split), ["abc", "d"]);
        assert_eq!(split[0].spans.len(), 2, "a word may change style midway");
    }

    #[test]
    fn hard_wrap_splits_by_grapheme() {
        assert_eq!(hard_wrap("ab 中d", 3), ["ab ", "中d"]);
        assert_eq!(hard_wrap("", 3), [""]);
        assert_eq!(hard_wrap("abc", 0), ["a", "b", "c"]);
        assert_eq!(hard_wrap("中", 1), ["中"]);
    }

    #[test]
    fn hard_wrap_counts_a_tab_3_and_control_chars_0() {
        assert_eq!(hard_wrap("a\tb", 4), ["a\t", "b"]);
        assert_eq!(hard_wrap("a\u{1}bc", 3), ["a\u{1}bc"]);
    }
    #[test]
    fn prefix_within_cuts_between_graphemes_and_keeps_an_exact_fit() {
        assert_eq!(prefix_within("abcdef", 3), "abc");
        assert_eq!(prefix_within("abcdef", 0), "");
        assert_eq!(prefix_within("abc", 3), "abc", "an exact fit is kept whole");
        assert_eq!(prefix_within("abc", 10), "abc");
        assert_eq!(prefix_within("日本語", 4), "日本");
        assert_eq!(
            prefix_within("日本語", 5),
            "日本",
            "a wide grapheme does not fit one column"
        );
        assert_eq!(
            prefix_within("e\u{301}x", 1),
            "e\u{301}",
            "a combining mark stays with its base"
        );
        assert_eq!(prefix_within("", 3), "");
    }

    #[test]
    fn suffix_within_cuts_between_graphemes_and_keeps_an_exact_fit() {
        assert_eq!(suffix_within("abcdef", 3), "def");
        assert_eq!(suffix_within("abcdef", 0), "");
        assert_eq!(suffix_within("abc", 3), "abc", "an exact fit is kept whole");
        assert_eq!(suffix_within("abc", 10), "abc");
        assert_eq!(suffix_within("日本語", 4), "本語");
        assert_eq!(suffix_within("日本語", 5), "本語");
        assert_eq!(
            suffix_within("x\u{1f468}\u{200d}\u{1f469}", 2),
            "\u{1f468}\u{200d}\u{1f469}"
        );
        assert_eq!(suffix_within("", 3), "");
    }

    #[test]
    fn wrap_takes_a_line_that_exactly_fills_the_width_whole() {
        assert_eq!(
            texts(&wrap(&Line::from("ab cd"), 5)),
            ["ab cd"],
            "a line of exactly the width is not wrapped"
        );
        assert_eq!(texts(&wrap(&Line::from("ab cd"), 4)), ["ab", "cd"]);
        assert_eq!(
            texts(&wrap(&Line::from("abcd efg"), 4)),
            ["abcd", "efg"],
            "a word filling the rest of a line stays on it"
        );
    }

    #[test]
    fn wrap_breaks_before_each_cjk_grapheme_after_latin_text() {
        assert_eq!(texts(&wrap(&Line::from("ab日本"), 3)), ["ab", "日", "本"]);
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;

    /// The cells a line's spans take, by the same measure the helpers cut with.
    fn cells(line: &Line<'_>) -> usize {
        line.spans.iter().map(|s| width(&s.content)).sum()
    }

    /// Graphemes that take cells. A line wider than `max` is allowed only when one such grapheme (a wide character in
    /// a one-cell room) is all there is: zero-width ones around it do not count.
    fn fits_or_is_one_wide_grapheme(line: &Line<'_>, max: usize) -> bool {
        cells(line) <= max || wide_graphemes(line.spans.iter().map(|s| s.content.as_ref())) <= 1
    }

    fn wide_graphemes<'a>(parts: impl Iterator<Item = &'a str>) -> usize {
        parts
            .flat_map(|p| p.graphemes(true))
            .filter(|g| grapheme_width(g) > 0)
            .count()
    }

    /// Every line `wrap` gives fits the room (`max` at least 1), except one wide grapheme alone. Each case is a
    /// shrunk seed of `wrap_breaks_within_the_room` (proptest-regressions/text.txt).
    fn assert_wrap_fits(text: &str, max: usize) {
        for line in wrap(&Line::raw(text.to_owned()), max) {
            assert!(
                fits_or_is_one_wide_grapheme(&line, max.max(1)),
                "{text:?} max={max}: line {line:?} is {} cells wide",
                cells(&line)
            );
        }
    }

    #[test]
    fn wrap_fits_a_wide_character_before_a_control_and_an_escape() {
        assert_wrap_fits("\u{4e2d}\u{6587}\u{7f}\u{1b}[31m", 4);
    }

    #[test]
    fn width_of_text_with_an_escape_measures_its_graphemes() {
        assert_eq!(
            width("\u{1f469}\u{200d}\u{1f4bb}\u{1b}[31m"),
            2,
            "the ZWJ sequence is one 2-cell glyph"
        );
    }

    #[test]
    fn wrap_fits_a_zwj_emoji_after_a_control_and_a_variation_selector() {
        assert_wrap_fits("a/\u{2606}\u{fe0e}/\u{7f}\u{1f469}\u{200d}\u{1f4bb}\u{1b}[31m", 3);
    }

    #[test]
    fn wrap_fits_a_long_word_with_a_cjk_tail() {
        assert_wrap_fits(&format!("awordy{}wo\u{4e2d}\u{6587}", "wordy".repeat(9)), 48);
    }

    #[test]
    fn wrap_with_room_zero_breaks_one_grapheme_per_line() {
        for text in ["\u{4e2d}\u{6587}wordywordy", " wordywordywordywo"] {
            assert_wrap_fits(text, 0);
            // Every grapheme but the space at the break gets a line of its own, in order.
            let lines: Vec<String> = wrap(&Line::raw(text), 0)
                .iter()
                .map(ToString::to_string)
                .filter(|line| !line.is_empty())
                .collect();
            let want: Vec<String> = text.chars().filter(|c| *c != ' ').map(String::from).collect();
            assert_eq!(lines, want, "{text:?}");
        }
    }

    proptest! {
        #![proptest_config(cases())]

        /// `truncate` and `clip` never return more cells than the room, with or without an ellipsis.
        #[test]
        fn truncate_and_clip_fit_the_room(text in hostile_text(), max in 0usize..60, ellipsis in prop::sample::select(vec!["", "…", "...", "»»»"])) {
            let line = Line::raw(text);
            prop_assert!(cells(&truncate(&line, max, ellipsis)) <= max);
            prop_assert!(cells(&clip(&line, max)) <= max);
        }

        /// `wrap` and `hard_wrap` break every line within the room, except one wide grapheme that cannot fit at all.
        #[test]
        fn wrap_breaks_within_the_room(text in hostile_text(), max in 0usize..60) {
            let line = Line::raw(text.clone());
            for wrapped in wrap(&line, max) {
                prop_assert!(fits_or_is_one_wide_grapheme(&wrapped, max.max(1)), "{wrapped:?} wider than {max}");
            }
            for piece in hard_wrap(&text, max) {
                prop_assert!(
                    width(&piece) <= max.max(1) || wide_graphemes([piece.as_str()].into_iter()) <= 1,
                    "{piece:?} wider than {max}"
                );
            }
        }
    }
}

#[cfg(test)]
mod slice_or_empty_tests {
    use super::slice_or_empty;

    #[test]
    fn a_cut_on_character_boundaries_is_the_slice() {
        assert_eq!(slice_or_empty("»a", 2..), "a");
        assert_eq!(slice_or_empty("»a", ..=1), "»");
    }

    /// A cut inside a character is a bug: debug builds and tests stop on it (release returns "").
    #[test]
    #[should_panic(expected = "not on a character boundary")]
    fn a_cut_inside_a_character_panics_in_debug() {
        let _ = slice_or_empty("»a", 1..);
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn a_cut_past_the_end_panics_in_debug() {
        let _ = slice_or_empty("ab", 1..9);
    }
}
