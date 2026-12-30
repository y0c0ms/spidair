//! Golden tests of the prompt frame: every fixture recorded from Node's `status-line/format.ts` (`renderFooter`) must be
//! reproduced segment for segment by [`borders`] plus the frame chrome, which this file rebuilds the way Node does, and
//! by the rows the framed [`Editor`] draws.
//!
//! Fixtures: `tests/golden/prompt_frame/*.json`, `{name, cols, icons, input, top, bottom}`. `input` is Node's
//! `FooterInput` in camelCase; `top` and `bottom` are the rendered lines as `[text, colour, bold?]` segments.

#![expect(
    clippy::expect_used,
    reason = "fixture loading and the mapping of fixtures fail loudly by design"
)]

use std::path::{Path, PathBuf};

use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::Value;
use spidair_tui::Component;
use spidair_tui::editor::{Chrome, Editor, EditorFrame, FrameItem, FrameSegment};
use spidair_tui::prompt_frame::icons::{Glyphs, IconMode, glyphs, parse_icon_mode};
use spidair_tui::prompt_frame::{
    Borders, Context, FrameInput, Hint, LINKS_HINT, Latest, ModelState, QUIT_HINT, SCROLL_HINT, StateName, Swarm,
    Timing, Working, borders,
};
use spidair_tui::theme::{Theme, Token};

const FRAME_COLS: i64 = 5;
const ITEM_SEP_COLS: usize = 3;

fn fixture_dir() -> PathBuf {
    Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
        .join("tests/golden/prompt_frame")
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn f64_of(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn u64_of(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn bool_of(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Node `FooterInput` (camelCase JSON) to [`FrameInput`]. Test-only: the production types have no serde.
fn frame_input(v: &Value) -> FrameInput {
    let git = v.get("git");
    let totals = v.get("totals");
    let context = v.get("context");
    FrameInput {
        model: str_of(v, "model").unwrap_or_default(),
        thinking: str_of(v, "thinking"),
        cwd_label: str_of(v, "cwdLabel").unwrap_or_default(),
        branch: git.and_then(|g| str_of(g, "branch")),
        changed: git
            .and_then(|g| u64_of(g, "changed"))
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
        added: git
            .and_then(|g| u64_of(g, "added"))
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
        deleted: git
            .and_then(|g| u64_of(g, "deleted"))
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
        working: v.get("working").map(|w| Working {
            spinner_frame: u64_of(w, "frame").and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
            elapsed_ms: u64_of(w, "elapsedMs").unwrap_or(0),
        }),
        last_run_ms: u64_of(v, "lastRunMs"),
        elapsed: v.get("elapsed").and_then(Value::as_bool).unwrap_or(true),
        state: v.get("state").map(|s| ModelState {
            state: match str_of(s, "state").as_deref() {
                Some("loading") => StateName::Loading,
                Some("ready") => StateName::Ready,
                Some("swapping") => StateName::Swapping,
                Some("busy") => StateName::Busy,
                other => {
                    assert_eq!(other, Some("blocked"), "unknown model state in fixture");
                    StateName::Blocked
                }
            },
            detail: str_of(s, "detail"),
        }),
        pulse: bool_of(v, "pulse"),
        cost: totals.and_then(|t| f64_of(t, "cost")).unwrap_or(0.0),
        tokens_in: totals.and_then(|t| f64_of(t, "input")).unwrap_or(0.0),
        tokens_out: totals.and_then(|t| f64_of(t, "output")).unwrap_or(0.0),
        local: bool_of(v, "local"),
        latest: v.get("latest").map(|l| Latest {
            input: f64_of(l, "input").unwrap_or(0.0),
            cache_read: f64_of(l, "cacheRead").unwrap_or(0.0),
            cache_write: f64_of(l, "cacheWrite").unwrap_or(0.0),
        }),
        context: Context {
            percent: context.and_then(|c| f64_of(c, "percent")),
        },
        thinking_tokens: f64_of(v, "thinkingTokens"),
        timing: v.get("timing").map(|t| Timing {
            ttft_ms: f64_of(t, "ttftMs"),
            decode_tps: f64_of(t, "decodeTps"),
        }),
        show_ttft: bool_of(v, "showTtft"),
        swarm: v.get("swarm").map(|s| Swarm {
            total: u64_of(s, "total").and_then(|n| usize::try_from(n).ok()).unwrap_or(0),
        }),
        jobs: 0,
        scrolled_up: bool_of(v, "scrolledUp"),
        stop_armed: false,
        in_browser: false,
        keys_owner: match (bool_of(v, "paneKeys"), bool_of(v, "sideKeys")) {
            (true, _) => Some("editor".to_owned()),
            (false, true) => Some("side panel".to_owned()),
            (false, false) => None,
        },
        feedback: false,
        shell: None,
        quit_armed: bool_of(v, "quitArmed"),
        usage: None,
        wait_note: None,
        not_saved: false,
    }
}

/// Colour name of the fixture to its theme token (Pi's token names, the same as the Node `ThemeKey`s).
fn token_of(color: &str) -> Token {
    match Token::from_name(color) {
        Some(t) => t,
        None => panic!("unknown colour `{color}` in fixture"),
    }
}

/// Node's `[text, colour, bold?]` to a segment.
fn expected_segment(seg: &Value) -> FrameSegment {
    let parts = seg.as_array().expect("segment is an array");
    let text = parts[0].as_str().expect("segment text").to_owned();
    let color = parts[1].as_str().expect("segment colour");
    let token = token_of(color);
    let bold = parts.get(2).and_then(Value::as_bool).unwrap_or(false);
    FrameSegment { text, token, bold }
}

fn expected_line(line: &Value) -> Vec<FrameSegment> {
    line.as_array()
        .expect("line is an array")
        .iter()
        .map(expected_segment)
        .collect()
}

/// Code points, the unit Node measures in.
fn cells(text: &str) -> usize {
    text.chars().count()
}

fn item_width(item: &FrameItem) -> usize {
    item.segments.iter().map(|s| cells(&s.text)).sum()
}

fn content_width(items: &[FrameItem]) -> i64 {
    let text: usize = items.iter().map(item_width).sum();
    i64::try_from(text + items.len().saturating_sub(1) * ITEM_SEP_COLS).unwrap_or(i64::MAX)
}

fn seg(text: impl Into<String>, token: Token) -> FrameSegment {
    FrameSegment {
        text: text.into(),
        token,
        bold: false,
    }
}

/// Node's `joinItems`: the items with ` › ` (border) between them.
fn join_items(items: &[FrameItem], g: &Glyphs) -> Vec<FrameSegment> {
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(seg(format!(" {} ", g.separator), Token::Border));
        }
        out.extend(item.segments.iter().cloned());
    }
    out
}

/// Node's `cutLine`: the first `width` code points of the line, segment by segment.
fn cut_line(line: Vec<FrameSegment>, width: usize) -> Vec<FrameSegment> {
    let mut left = width;
    let mut out = Vec::new();
    for s in line {
        if left == 0 {
            break;
        }
        let piece: String = s.text.chars().take(left).collect();
        left = left.saturating_sub(cells(&s.text));
        out.push(FrameSegment { text: piece, ..s });
    }
    out
}

/// Columns left for items on a frame `cols` wide, before the hint.
fn frame_budget(cols: usize) -> i64 {
    i64::try_from(cols).unwrap_or(i64::MAX) - FRAME_COLS
}

fn fill(g: &Glyphs, n: usize) -> String {
    g.fill.repeat(n)
}

/// Node's colour of a border hint.
fn hint_token(h: Hint) -> Token {
    if h.warning { Token::Warning } else { Token::Accent }
}

/// The top border as Node's `renderFooter` builds it, with the hint at its right end when there is one.
fn top_line(cols: usize, b: &Borders, g: &Glyphs) -> Vec<FrameSegment> {
    let hint_len = b.hint.map_or(0, |h: Hint| cells(h.text));
    let budget = frame_budget(cols) - i64::try_from(hint_len).unwrap_or(0);
    let top_fill = usize::try_from((budget - content_width(&b.top)).max(0)).unwrap_or(0);
    let mut line = vec![seg(format!("{} ", g.frame_top), Token::Border)];
    line.extend(join_items(&b.top, g));
    match b.hint {
        Some(h) => {
            line.push(seg(format!(" {}", fill(g, top_fill.saturating_sub(1))), Token::Border));
            line.push(seg(h.text, hint_token(h)));
            line.push(seg(format!("{}{}", g.fill, g.frame_top_end), Token::Border));
        }
        None => line.push(seg(format!(" {}{}", fill(g, top_fill), g.frame_top_end), Token::Border)),
    }
    cut_line(line, cols)
}

/// The bottom border as Node's `renderFooter` builds it.
fn bottom_line(cols: usize, b: &Borders, g: &Glyphs) -> Vec<FrameSegment> {
    let bottom_fill = usize::try_from((frame_budget(cols) - content_width(&b.bottom)).max(0)).unwrap_or(0);
    let mut line = vec![seg(format!("{} ", g.frame_bottom), Token::Border)];
    line.extend(join_items(&b.bottom, g));
    line.push(seg(
        format!(" {}{}", fill(g, bottom_fill), g.frame_bottom_end),
        Token::Border,
    ));
    cut_line(line, cols)
}

struct Fixture {
    name: String,
    file: PathBuf,
    cols: usize,
    icons: String,
    input: Value,
    top: Value,
    bottom: Value,
}

fn load_fixtures() -> Vec<Fixture> {
    let dir = fixture_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no prompt frame fixtures in {}", dir.display());
    paths
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file).expect("fixture is readable");
            let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            let field = |key: &str| {
                v.get(key)
                    .cloned()
                    .unwrap_or_else(|| panic!("{}: no `{key}`", file.display()))
            };
            Fixture {
                name: field("name").as_str().expect("name is a string").to_owned(),
                cols: usize::try_from(field("cols").as_u64().expect("cols is a number")).expect("cols fits usize"),
                icons: field("icons").as_str().expect("icons is a string").to_owned(),
                input: field("input"),
                top: field("top"),
                bottom: field("bottom"),
                file,
            }
        })
        .collect()
}

/// What differs when the framed editor draws `b` from Node's two lines, in text or in the colour of a segment.
fn drawn_differences(b: &Borders, icons: &str, width: u16, want: [&[FrameSegment]; 2]) -> Vec<String> {
    let theme = Theme::default();
    let chrome = match parse_icon_mode(icons) {
        IconMode::Unicode => Chrome::Unicode,
        IconMode::Nerd => Chrome::Nerd,
        IconMode::Ascii => Chrome::Ascii,
    };
    let mut editor = Editor::new();
    editor.set_frame(Some(EditorFrame {
        top: b.top.clone(),
        bottom: b.bottom.clone(),
        hide_footer: true,
        hint: b.hint.map(|h| seg(h.text, hint_token(h))),
        chrome,
    }));
    let area = Rect::new(0, 0, width, editor.height(width));
    let mut buf = Buffer::empty(area);
    editor.render(area, &mut buf, &theme);
    let mut out = Vec::new();
    for (y, line) in [0, area.height - 1].into_iter().zip(want) {
        let want_text: String = line.iter().map(|s| s.text.as_str()).collect();
        let got_text = row_text(&buf, y);
        if got_text != want_text {
            out.push(format!("row {y}\n  got  {got_text:?}\n  want {want_text:?}"));
            continue;
        }
        let mut x = 0_u16;
        for segment in line.iter().filter(|s| !s.text.is_empty()) {
            if buf[(x, y)].fg != theme.color(segment.token) {
                out.push(format!("row {y}: colour of `{}`", segment.text));
            }
            x += u16::try_from(cells(&segment.text)).unwrap_or(0);
        }
    }
    out
}

#[test]
fn every_fixture_matches_node_segment_for_segment() {
    let fixtures = load_fixtures();
    let mut failures = Vec::new();
    for f in &fixtures {
        let g = glyphs(parse_icon_mode(&f.icons));
        let input = frame_input(&f.input);
        let width = u16::try_from(f.cols).expect("fixture width fits u16");
        let b = borders(&input, width, g);
        let top = top_line(f.cols, &b, g);
        let bottom = bottom_line(f.cols, &b, g);
        let want_top = expected_line(&f.top);
        let want_bottom = expected_line(&f.bottom);
        if top != want_top {
            failures.push(format!(
                "{} ({}): top\n  got  {top:?}\n  want {want_top:?}",
                f.name,
                f.file.display()
            ));
        }
        if bottom != want_bottom {
            failures.push(format!(
                "{} ({}): bottom\n  got  {bottom:?}\n  want {want_bottom:?}",
                f.name,
                f.file.display()
            ));
        }
        // The chrome the product draws, not only the one this file rebuilds.
        for difference in drawn_differences(&b, &f.icons, width, [&want_top, &want_bottom]) {
            failures.push(format!("{} ({}): drawn {difference}", f.name, f.file.display()));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} fixtures differ:\n{}",
        failures.len(),
        fixtures.len(),
        failures.join("\n")
    );
}

#[test]
fn fixtures_cover_the_frame_states() {
    // The golden set must reach the layouts that matter, or the test proves little.
    let fixtures = load_fixtures();
    let names: Vec<&str> = fixtures.iter().map(|f| f.name.as_str()).collect();
    assert!(
        fixtures.iter().any(|f| f.icons == "ascii"),
        "no ascii fixture: {names:?}"
    );
    assert!(fixtures.iter().any(|f| f.cols <= 60), "no narrow fixture: {names:?}");
    assert!(fixtures.iter().any(|f| f.cols >= 120), "no wide fixture: {names:?}");
    assert!(fixtures.iter().any(|f| f.icons == "nerd"), "no nerd fixture: {names:?}");
}

fn plain_input(model: &str) -> FrameInput {
    FrameInput {
        model: model.into(),
        thinking: None,
        cwd_label: "~/x".into(),
        branch: None,
        changed: 0,
        added: 0,
        deleted: 0,
        working: None,
        last_run_ms: None,
        elapsed: true,
        state: None,
        pulse: false,
        cost: 0.0,
        tokens_in: 0.0,
        tokens_out: 0.0,
        local: true,
        latest: None,
        context: Context { percent: None },
        thinking_tokens: None,
        timing: None,
        show_ttft: false,
        swarm: None,
        jobs: 0,
        scrolled_up: false,
        stop_armed: false,
        keys_owner: None,
        in_browser: false,
        feedback: false,
        shell: None,
        quit_armed: false,
        usage: None,
        wait_note: None,
        not_saved: false,
    }
}

#[test]
fn quit_hint_needs_a_wide_frame_and_wins_over_scroll() {
    let mut input = plain_input("m");
    input.scrolled_up = true;
    input.quit_armed = true;
    let g = glyphs(parse_icon_mode("unicode"));
    assert!(borders(&input, 20, g).hint.is_none(), "too narrow for a hint");
    assert_eq!(borders(&input, 80, g).hint, Some(QUIT_HINT));
    input.quit_armed = false;
    assert_eq!(borders(&input, 80, g).hint, Some(SCROLL_HINT));
}

#[test]
fn a_long_model_name_is_shortened_when_only_the_model_is_left() {
    let input = plain_input(&"x".repeat(120));
    let g = glyphs(parse_icon_mode("unicode"));
    let b = borders(&input, 30, g);
    let name = &b.top[0].segments[0].text;
    assert!(name.ends_with('…'), "name `{name}` is not shortened");
    assert!(
        content_width(&b.top) <= 30 - FRAME_COLS,
        "the top border still overflows"
    );
}

/// While the keys step through the links of the conversation the frame says what Enter and Esc do; another owner keeps the
/// usual hint.
#[test]
fn stepping_through_links_has_its_own_hint() {
    let g = glyphs(parse_icon_mode("unicode"));
    let mut input = plain_input("m");
    input.keys_owner = Some("links 1/3: open src/a.rs".into());
    assert_eq!(borders(&input, 80, g).hint, Some(LINKS_HINT));
    input.keys_owner = Some("editor".into());
    assert_ne!(borders(&input, 80, g).hint, Some(LINKS_HINT));
}

#[test]
fn usage_and_wait_note_are_hooks_that_stay_out_when_unset() {
    let g = glyphs(parse_icon_mode("unicode"));
    let base = plain_input("m");
    let plain = borders(&base, 120, g);
    let mut input = plain_input("m");
    input.usage = Some("Claude 5h 40%".into());
    input.wait_note = Some("waiting for usage reset 14:05, esc cancels".into());
    let with = borders(&input, 120, g);
    assert_eq!(with.top.len(), plain.top.len() + 1, "the wait note is one top item");
    assert_eq!(
        with.bottom.len(),
        plain.bottom.len() + 1,
        "the usage is one bottom item"
    );
    assert_eq!(
        with.top[1].segments[0].text,
        "waiting for usage reset 14:05, esc cancels"
    );
    assert!(with.bottom.iter().any(|i| i.segments[0].text == "Claude 5h 40%"));
    input.usage = Some(String::new());
    input.wait_note = None;
    assert_eq!(borders(&input, 120, g), plain, "empty and unset text add nothing");
}

#[test]
fn a_session_that_is_not_saved_is_said_first_and_at_any_width() {
    let g = glyphs(parse_icon_mode("unicode"));
    let mut input = plain_input("a-model-with-a-long-name");
    input.not_saved = true;
    for width in [120, 60, 40] {
        let top = borders(&input, width, g).top;
        assert_eq!(top[0].segments[0].text, "NOT SAVED", "at {width} columns");
        assert_eq!(top[0].segments[0].token, Token::Error);
    }
}

#[test]
fn a_wait_note_that_does_not_fit_keeps_its_time() {
    let g = glyphs(parse_icon_mode("unicode"));
    let mut input = plain_input("m");
    input.wait_note = Some("usage limit · resuming 14:05 (in 15m) · esc cancels".into());
    let shown = |width| -> Vec<String> {
        borders(&input, width, g)
            .top
            .iter()
            .flat_map(|item| item.segments.iter().map(|s| s.text.clone()))
            .collect()
    };
    assert!(shown(120).contains(&"usage limit · resuming 14:05 (in 15m) · esc cancels".to_owned()));
    assert!(
        shown(40).contains(&"resuming 14:05 (in 15m)".to_owned()),
        "{:?}",
        shown(40)
    );
}

/// The text of each cell of row `y`, the cell after a wide glyph skipped.
fn row_text(buf: &Buffer, y: u16) -> String {
    let mut text = String::new();
    let mut x = buf.area.x;
    while x < buf.area.right() {
        let symbol = buf[(x, y)].symbol();
        text.push_str(symbol);
        x += u16::try_from(cells(symbol).max(1)).unwrap_or(1);
    }
    text
}

#[test]
fn editor_borders_at_120_match_node_for_operator_200_cols() {
    // The drawn top and bottom border of the framed editor equal Node's rendered borders, colours included.
    let theme = Theme::default();
    for (icons, chrome) in [("unicode", Chrome::Unicode), ("ascii", Chrome::Ascii)] {
        let fixture = load_fixtures()
            .into_iter()
            .find(|f| f.name == "operator 200 cols" && f.cols == 120 && f.icons == icons)
            .expect("the operator 200 cols fixture at 120 columns");
        let input = frame_input(&fixture.input);
        let b = borders(&input, 120, glyphs(parse_icon_mode(icons)));
        let mut editor = Editor::new();
        editor.set_frame(Some(EditorFrame {
            top: b.top,
            bottom: b.bottom,
            hide_footer: true,
            hint: None,
            chrome,
        }));
        let area = Rect::new(0, 0, 120, editor.height(120));
        let mut buf = Buffer::empty(area);
        editor.render(area, &mut buf, &theme);
        let last = area.height - 1;
        for (y, want) in [(0, &fixture.top), (last, &fixture.bottom)] {
            let want_line = expected_line(want);
            let want_text: String = want_line.iter().map(|s| s.text.as_str()).collect();
            assert_eq!(row_text(&buf, y), want_text, "{icons} row {y}");
            let mut x = 0_u16;
            for segment in want_line.iter().filter(|s| !s.text.is_empty()) {
                assert_eq!(
                    buf[(x, y)].fg,
                    theme.color(segment.token),
                    "{icons} colour of `{}`",
                    segment.text
                );
                x += u16::try_from(cells(&segment.text)).unwrap_or(0);
            }
        }
    }
}

#[test]
fn jobs_segment_in_the_bottom_row() {
    for width in [120_u16, 50] {
        for jobs in [0_usize, 1, 5] {
            let input = FrameInput {
                jobs,
                usage: Some("Anthropic 5h window 42%".into()),
                context: Context { percent: Some(47.0) },
                swarm: Some(Swarm { total: 1 }),
                tokens_in: 1200.0,
                tokens_out: 300.0,
                ..plain_input("claude-sonnet-4-5")
            };
            let bottom = borders(&input, width, glyphs(parse_icon_mode("unicode")))
                .bottom
                .iter()
                .map(|item| item.segments.iter().map(|s| s.text.as_str()).collect::<String>())
                .collect::<Vec<_>>()
                .join(" › ");
            assert_snapshot!(format!("jobs-{jobs}-{width}"), bottom);
        }
    }
}

/// The branch item's text, or `None` when the branch item was dropped.
fn branch_text(b: &Borders) -> Option<String> {
    b.top
        .iter()
        .find(|item| item.segments.iter().any(|seg| seg.text == "main"))
        .map(|item| item.segments.iter().map(|seg| seg.text.as_str()).collect())
}

#[test]
fn changed_files_are_marked_changed_added_deleted_in_theme_colours() {
    let mut input = plain_input("m");
    input.branch = Some("main".into());
    input.changed = 2;
    input.added = 1;
    input.deleted = 1;
    for icons in ["nerd", "unicode", "ascii"] {
        let g = glyphs(parse_icon_mode(icons));
        let b = borders(&input, 120, g);
        let item = b
            .top
            .iter()
            .find(|item| item.segments.iter().any(|seg| seg.text == "main"))
            .unwrap_or_else(|| panic!("no branch item in {icons}"));
        let text: String = item.segments.iter().map(|seg| seg.text.as_str()).collect();
        assert!(text.ends_with("main ~2 +1 -1"), "{icons}: {text:?}");
        let colour = |needle: &str| -> Token {
            item.segments
                .iter()
                .find(|seg| seg.text == needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in {icons}"))
                .token
        };
        assert_eq!(colour(" ~2"), Token::Warning, "{icons}");
        assert_eq!(colour(" +1"), Token::ToolDiffAdded, "{icons}");
        assert_eq!(colour(" -1"), Token::ToolDiffRemoved, "{icons}");
    }
}

#[test]
fn a_zero_count_is_left_out_and_a_clean_tree_is_only_the_branch() {
    let g = glyphs(parse_icon_mode("unicode"));
    let mut input = plain_input("m");
    input.branch = Some("main".into());
    input.added = 2;
    assert_eq!(branch_text(&borders(&input, 120, g)).as_deref(), Some("± main +2"));
    input.added = 0;
    input.deleted = 3;
    assert_eq!(branch_text(&borders(&input, 120, g)).as_deref(), Some("± main -3"));
    input.deleted = 0;
    assert_eq!(
        branch_text(&borders(&input, 120, g)).as_deref(),
        Some("± main"),
        "clean shows only the branch"
    );
}

#[test]
fn narrow_frames_drop_marks_with_the_branch_and_keep_the_item_order() {
    let g = glyphs(parse_icon_mode("unicode"));
    let mut input = plain_input("m");
    input.cwd_label = "~/p".into();
    input.branch = Some("main".into());
    input.changed = 2;
    input.added = 1;
    input.deleted = 1;
    for width in 10..=100 {
        let b = borders(&input, width, g);
        let text = branch_text(&b);
        let all: String = b
            .top
            .iter()
            .flat_map(|item| item.segments.iter().map(|seg| seg.text.as_str()))
            .collect();
        if let Some(branch) = text {
            assert_eq!(branch, "± main ~2 +1 -1", "at {width}: the marks go together");
        } else {
            assert!(
                !all.contains("~2") && !all.contains("+1") && !all.contains("-1"),
                "at {width}: {all:?}"
            );
        }
    }
    // The drop order is today's: cost (rank 5), folder (4), then branch (3) with its marks.
    let at_32: String = borders(&input, 32, g)
        .top
        .iter()
        .flat_map(|item| item.segments.iter().map(|seg| seg.text.as_str()))
        .collect();
    assert!(at_32.contains("main ~2 +1 -1"), "branch fits at 32: {at_32:?}");
    assert!(!at_32.contains("local"), "cost went first: {at_32:?}");
    let at_20: String = borders(&input, 20, g)
        .top
        .iter()
        .flat_map(|item| item.segments.iter().map(|seg| seg.text.as_str()))
        .collect();
    assert!(!at_20.contains("main"), "branch went with its marks at 20: {at_20:?}");
}

#[test]
fn the_three_marks_are_distinct_colours_in_every_builtin_theme() {
    use spidair_tui::theme::BUILTIN;
    for (name, json) in BUILTIN {
        let theme = Theme::from_json(json).unwrap_or_else(|err| panic!("{name}: {err}"));
        let changed = theme.color(Token::Warning);
        let added = theme.color(Token::ToolDiffAdded);
        let removed = theme.color(Token::ToolDiffRemoved);
        assert_ne!(changed, added, "{name}: changed and added");
        assert_ne!(changed, removed, "{name}: changed and removed");
        assert_ne!(added, removed, "{name}: added and removed");
    }
}
