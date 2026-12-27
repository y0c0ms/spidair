//! The collapsed thinking block, a port of Node's `extensions/view-mode/thinking-line.ts`. While the model thinks:
//! "thinking•·· 4s · `<latest thought>`", a bright dot travelling across three dots (the three-dot wave). After: "· thought
//! 6s · `<first sentence>` · ctrl+t". Shown while ctrl+t hides thinking; the transcript passes the clock and the time.

use std::time::Instant;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// The three-dot wave: one bright dot moves across the three every [`DOT_STEP_MS`]. The cycle is dot 1, dot 2, dot 3,
/// then none (a pause), so it repeats every four steps.
pub(super) const DOT_STEP_MS: u64 = 300;
/// Dots after the word: always this many cells, so the line does not shift as the wave moves.
const DOTS: usize = 3;
const BRIGHT_DOT_COLOR: Color = Color::Rgb(0xC9, 0xD3, 0xFF);
const IDLE_DOT_COLOR: Color = Color::Rgb(0x4B, 0x51, 0x60);
const TEXT_COLOR: Color = Color::Rgb(0xB7, 0xB0, 0xE8);
const DIM_COLOR: Color = Color::Rgb(0x7C, 0x7F, 0x88);
/// Under a second says nothing useful ("thought 0s" when the text arrived in one burst at the end).
const MIN_SECS_MS: u64 = 1000;

/// How the line draws: the icon set (ASCII dots in ASCII mode), and low motion (three still dim dots, no wave).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThinkingStyle {
    pub(super) icons: IconMode,
    pub(super) low_motion: bool,
}

/// The dot the wave lights `now_ms` into a run: `Some(i)` for dot `i`, `None` in the pause after the third dot.
pub(super) fn lit_dot(now_ms: u64) -> Option<usize> {
    let step = usize::try_from((now_ms / DOT_STEP_MS) % 4).unwrap_or(DOTS);
    (step < DOTS).then_some(step)
}

/// The clock of the next wave step after `now_ms` into a run, in ms.
pub(super) fn next_step_ms(now_ms: u64) -> u64 {
    (now_ms / DOT_STEP_MS + 1) * DOT_STEP_MS
}

/// The three dot cells: the lit dot bright (`•`, `.` in ASCII), the others dim (`·`, a space in ASCII). Low motion
/// keeps all three dim and still (`·`, `.` in ASCII).
fn dot_cells(style: ThinkingStyle, lit: Option<usize>) -> Vec<Span<'static>> {
    let ascii = style.icons == IconMode::Ascii;
    let (bright, idle) = if ascii { (".", " ") } else { ("•", "·") };
    let still = if ascii { "." } else { "·" };
    (0..DOTS)
        .map(|i| {
            let (glyph, color) = if style.low_motion {
                (still, IDLE_DOT_COLOR)
            } else if lit == Some(i) {
                (bright, BRIGHT_DOT_COLOR)
            } else {
                (idle, IDLE_DOT_COLOR)
            };
            Span::styled(glyph, Style::new().fg(color))
        })
        .collect()
}

/// The marker of a finished line: `·` (`.` in ASCII).
fn done_marker(icons: IconMode) -> &'static str {
    if icons == IconMode::Ascii { "." } else { "·" }
}

/// One line with the markdown and the whitespace out, so a thought reads as plain text.
pub(super) fn plain(line: &str) -> String {
    let mut rest = line;
    // At the start of a line one markup prefix goes: a code span, bold or underscores, a heading, a list or quote mark.
    let trimmed = rest.trim_start_matches('`');
    if trimmed.len() < rest.len() {
        rest = trimmed;
    } else if let Some(r) = rest.strip_prefix("**").or_else(|| rest.strip_prefix("__")) {
        rest = r;
    } else if rest.starts_with('#') {
        rest = rest.trim_start_matches('#').trim_start();
    } else if rest.chars().next().is_some_and(|c| matches!(c, '-' | '*' | '>'))
        && rest.chars().nth(1).is_some_and(char::is_whitespace)
    {
        rest = slice_or_empty(rest, 1..).trim_start();
    }
    let body = rest.replace("**", "").replace("__", "").replace('`', "");
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first sentence of `s`: its text up to a `.`, `!` or `?` that ends a word, once 12 characters are in.
fn first_sentence(s: &str) -> &str {
    for (i, c) in s.char_indices() {
        if matches!(c, '.' | '!' | '?') {
            let end = i + c.len_utf8();
            let ends_word = slice_or_empty(s, end..).chars().next().is_none_or(char::is_whitespace);
            if ends_word && slice_or_empty(s, ..i).chars().count() >= 12 {
                return slice_or_empty(s, ..end);
            }
        }
    }
    s
}

/// Active: the last line the model wrote. Done: its first sentence, the gist.
pub(super) fn gist(thinking: &str, active: bool) -> String {
    let lines: Vec<String> = thinking.split('\n').map(plain).filter(|l| !l.is_empty()).collect();
    if active {
        return lines.last().cloned().unwrap_or_default();
    }
    lines
        .first()
        .map_or_else(String::new, |first| first_sentence(first).to_owned())
}

/// `s` cut to at most `max` columns at a word boundary, with `…` when cut. Whole words only: when not even the first word
/// fits, the text is dropped rather than cut mid-word.
pub(super) fn cut_words(s: &str, max: usize) -> String {
    if text::width(s) <= max {
        return s.to_owned();
    }
    let budget = max.saturating_sub(text::width("…"));
    let mut kept = String::new();
    for word in s.split_whitespace() {
        let next = if kept.is_empty() {
            word.to_owned()
        } else {
            format!("{kept} {word}")
        };
        if text::width(&next) > budget {
            break;
        }
        kept = next;
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{kept}…")
    }
}

/// `4s`, `1m15s`.
pub(super) fn fmt_secs(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

/// Time of a thinking run: from its first event to its end (or to `now` while it is still going). None when the run
/// has no start.
pub(super) fn run_elapsed_ms(started: Option<Instant>, ended: Option<Instant>, now: Instant) -> Option<u64> {
    let start = started?;
    let end = ended.unwrap_or(now);
    Some(u64::try_from(end.saturating_duration_since(start).as_millis()).unwrap_or(u64::MAX))
}

/// The one line of a thinking run, `width` columns at most. Active: "thinking•·· 4s · `<latest thought>`", the wave
/// moving across the dots. Done: "· thought 6s · `<first sentence>` · `<hint>`". `elapsed_ms` is the time since the run
/// started (active) or how long it took (done; None when unknown). `now_ms` is the same clock as `elapsed_ms` for the
/// active wave.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's state, its clock, the hint, the style and the width"
)]
pub(super) fn thinking_line(
    thinking: &str,
    active: bool,
    now_ms: u64,
    elapsed_ms: Option<u64>,
    hint: &str,
    style: ThinkingStyle,
    width: usize,
) -> Line<'static> {
    let elapsed = if active {
        elapsed_ms
    } else {
        elapsed_ms.filter(|e| *e >= MIN_SECS_MS)
    };
    let secs = elapsed.map(|e| format!(" {}", fmt_secs(e))).unwrap_or_default();
    let text = gist(thinking, active);
    let word = if active { "thinking" } else { "thought" };
    let head = format!("{word}{secs}");
    // The active line starts with its three dots; the done line with its marker and a space.
    let lead: i64 = if active { 3 } else { 2 };
    let tail = if !active && !hint.is_empty() {
        format!(" · {hint}")
    } else {
        String::new()
    };
    let room = i64::try_from(width).unwrap_or(i64::MAX)
        - lead
        - i64::try_from(text::width(&head) + text::width(&tail)).unwrap_or(i64::MAX)
        - 3;
    let kept = match usize::try_from(room) {
        Ok(room) if room >= 8 && !text.is_empty() => cut_words(&text, room),
        _ => String::new(),
    };
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!(" · {kept}")
    };
    let italic = Modifier::ITALIC;
    let mut spans = Vec::new();
    if active {
        spans.push(Span::styled(word, Style::new().fg(TEXT_COLOR)));
        spans.extend(dot_cells(style, lit_dot(now_ms)));
        spans.push(Span::styled(secs, Style::new().fg(TEXT_COLOR)));
    } else {
        spans.push(Span::styled(
            format!("{} ", done_marker(style.icons)),
            Style::new().fg(DIM_COLOR),
        ));
        spans.push(Span::styled(head, Style::new().fg(TEXT_COLOR)));
    }
    spans.push(Span::styled(body, Style::new().fg(TEXT_COLOR).add_modifier(italic)));
    spans.push(Span::styled(tail, Style::new().fg(DIM_COLOR)));
    text::truncate(&Line::from(spans), width, "")
}

/// `line` in the colours of a light `theme`: the lavender and the dim dots above are for a dark terminal and fade on a
/// white one. A dark theme's line stays as it is.
pub(super) fn in_theme(mut line: Line<'static>, theme: &Theme) -> Line<'static> {
    if theme.light {
        for span in &mut line.spans {
            span.style.fg = span.style.fg.map(|colour| match colour {
                BRIGHT_DOT_COLOR => theme.color(Token::Accent),
                TEXT_COLOR => theme.color(Token::ThinkingText),
                _ => theme.color(Token::Dim),
            });
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_types::{AgentEvent, AssistantEvent};

    use super::*;
    use crate::component::Component;
    use crate::transcript::Transcript;

    fn strip(line: &Line<'_>) -> String {
        line.to_string()
    }

    const UNICODE: ThinkingStyle = ThinkingStyle {
        icons: IconMode::Unicode,
        low_motion: false,
    };
    const ASCII: ThinkingStyle = ThinkingStyle {
        icons: IconMode::Ascii,
        low_motion: false,
    };
    const STILL: ThinkingStyle = ThinkingStyle {
        icons: IconMode::Unicode,
        low_motion: true,
    };

    /// The text of the bright dot's span, when a dot is bright.
    fn bright_of(line: &Line<'_>) -> Option<String> {
        line.spans
            .iter()
            .find(|s| s.style.fg == Some(BRIGHT_DOT_COLOR))
            .map(|s| s.content.to_string())
    }

    // The wave: a bright dot moves across the three every DOT_STEP_MS, then pauses; the line keeps three dot cells.
    #[test]
    fn the_wave_moves_one_bright_dot_per_step_then_pauses() {
        assert_eq!(lit_dot(0), Some(0));
        assert_eq!(lit_dot(DOT_STEP_MS - 1), Some(0));
        assert_eq!(lit_dot(DOT_STEP_MS), Some(1));
        assert_eq!(lit_dot(DOT_STEP_MS * 2), Some(2));
        assert_eq!(lit_dot(DOT_STEP_MS * 3), None);
        assert_eq!(lit_dot(DOT_STEP_MS * 4), Some(0));
        assert_eq!(next_step_ms(0), DOT_STEP_MS);
        assert_eq!(next_step_ms(DOT_STEP_MS - 1), DOT_STEP_MS);
        assert_eq!(next_step_ms(DOT_STEP_MS), DOT_STEP_MS * 2);
        for (now, cells, bright) in [
            (0, "•··", Some("•")),
            (300, "·•·", Some("•")),
            (600, "··•", Some("•")),
            (900, "···", None),
        ] {
            let line = thinking_line("ok", true, now, Some(6_200), "ctrl+t", UNICODE, 100);
            assert_eq!(strip(&line), format!("thinking{cells} 6s · ok"), "at {now} ms");
            assert_eq!(bright_of(&line).as_deref(), bright, "at {now} ms");
        }
    }

    // The width does not change between frames: the wave moves within its three cells.
    #[test]
    fn the_width_does_not_change_between_frames() {
        let widths: Vec<usize> = (0..12u64)
            .map(|i| {
                text::width(&strip(&thinking_line(
                    "Plan",
                    true,
                    i * 100,
                    Some(6_200),
                    "ctrl+t",
                    UNICODE,
                    60,
                )))
            })
            .collect();
        assert!(widths.iter().all(|w| *w == widths[0]), "{widths:?}");
    }

    // ASCII: a `.` on a space travels across the three; the finished marker is `.`.
    #[test]
    fn ascii_draws_a_dot_on_a_space_and_a_dot_marker() {
        assert_eq!(
            strip(&thinking_line("ok", true, 0, Some(6_200), "", ASCII, 100)),
            "thinking.   6s · ok"
        );
        assert_eq!(
            strip(&thinking_line("ok", true, 300, Some(6_200), "", ASCII, 100)),
            "thinking .  6s · ok"
        );
        assert_eq!(
            strip(&thinking_line("ok", true, 900, Some(6_200), "", ASCII, 100)),
            "thinking    6s · ok"
        );
        assert_eq!(
            strip(&thinking_line(
                "The hook calls kubectl with no timeout. It waits.",
                false,
                0,
                Some(6_200),
                "ctrl+t",
                ASCII,
                100
            )),
            ". thought 6s · The hook calls kubectl with no timeout. · ctrl+t"
        );
    }

    // Low motion: three still dim dots, no bright one at any time.
    #[test]
    fn low_motion_keeps_three_still_dim_dots() {
        for now in [0, 300, 600, 900] {
            let line = thinking_line("ok", true, now, Some(6_200), "ctrl+t", STILL, 100);
            assert_eq!(strip(&line), "thinking··· 6s · ok");
            assert_eq!(bright_of(&line), None, "at {now} ms");
        }
    }

    // Port of thinking-line.test.ts: "active: one line with the wave; done: one line, the gist and the hint".
    #[test]
    fn active_is_one_line_with_the_wave_and_done_has_the_gist_and_the_hint() {
        let thinking =
            "The hook calls kubectl with no timeout. It waits forever.\n\n**Plan:** commit on node00main instead";
        assert_eq!(
            strip(&thinking_line(thinking, true, 0, Some(6_200), "ctrl+t", UNICODE, 100)),
            "thinking•·· 6s · Plan: commit on node00main instead"
        );
        assert_eq!(
            strip(&thinking_line(thinking, false, 0, Some(6_200), "ctrl+t", UNICODE, 100)),
            "· thought 6s · The hook calls kubectl with no timeout. · ctrl+t"
        );
        // Under a second, or unknown (a resumed session): no time.
        assert_eq!(
            strip(&thinking_line("ok then", false, 0, Some(400), "", UNICODE, 100)),
            "· thought · ok then"
        );
        assert_eq!(
            strip(&thinking_line("ok then", false, 0, None, "", UNICODE, 100)),
            "· thought · ok then"
        );
    }

    // Port of thinking-line.test.ts: "never wider than the width; the thought is cut first".
    #[test]
    fn never_wider_than_the_width_and_the_thought_is_cut_first() {
        let long = "word ".repeat(60);
        let widths = [10usize, 24, 40, 80];
        let cases = [UNICODE, ASCII, STILL]
            .into_iter()
            .flat_map(|style| widths.map(|w| (style, w)));
        for (style, w) in cases {
            for active in [true, false] {
                let line = thinking_line(&long, active, 0, Some(1000), "ctrl+t", style, w);
                assert!(text::width(&strip(&line)) <= w, "{w} {active}");
            }
        }
        assert_eq!(
            strip(&thinking_line(&long, false, 0, Some(1000), "ctrl+t", UNICODE, 40)),
            "· thought 1s · word word word… · ctrl+t"
        );
    }

    // A cut thought ends after a whole word and `…`; a first word that does not fit drops the thought.
    #[test]
    fn a_cut_thought_is_cut_at_a_word_boundary() {
        assert_eq!(cut_words("The quick brown fox", 20), "The quick brown fox");
        assert_eq!(cut_words("The quick brown fox", 12), "The quick…");
        assert_eq!(cut_words("The quick brown fox", 9), "The…");
        assert_eq!(cut_words("Supercalifragilistic word", 8), "");
        let line = strip(&thinking_line(
            "The \"p\" seems to have done nothing visible, so it may have gone into a search box",
            false,
            0,
            Some(3000),
            "ctrl+t",
            UNICODE,
            40,
        ));
        assert_eq!(line, "· thought 3s · The \"p\" seems… · ctrl+t");
    }

    // Port of thinking-line.test.ts: "gist: markdown out; active is the last line, done the first sentence".
    #[test]
    fn gist_takes_markdown_out_and_the_last_line_when_active_or_the_first_sentence_when_done() {
        assert_eq!(gist("- `npm ci` failed.\nThen retry", true), "Then retry");
        assert_eq!(
            gist("- `npm ci` failed on a locked file. Then retry", false),
            "npm ci failed on a locked file."
        );
        assert_eq!(gist("   \n", false), "");
        assert_eq!(fmt_secs(75_000), "1m15s");
    }

    // Port of thinking-line.test.ts: "the clock starts on the first active frame and freezes when the run ends". The
    // run starts at its first event (the transcript's clock), so the Node frames map to Instants here.
    #[test]
    fn the_clock_starts_at_the_first_event_and_freezes_when_the_run_ends() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert_eq!(run_elapsed_ms(None, None, at(100)), None);
        assert_eq!(run_elapsed_ms(Some(at(1000)), None, at(1000)), Some(0));
        assert_eq!(run_elapsed_ms(Some(at(1000)), None, at(4000)), Some(3000));
        assert_eq!(run_elapsed_ms(Some(at(1000)), Some(at(5000)), at(5000)), Some(4000));
        assert_eq!(run_elapsed_ms(Some(at(1000)), Some(at(5000)), at(9000)), Some(4000));

        // The transcript sets both ends: a run from 1 s to 5 s still says 4 s when drawn at 15 s.
        let event = |e| AgentEvent::MessageUpdate {
            assistant_message_event: e,
        };
        let mut transcript = Transcript::new();
        transcript.push(&event(AssistantEvent::ThinkingStart { content_index: 0 }), at(1000));
        let delta = AssistantEvent::ThinkingDelta {
            content_index: 0,
            delta: "Plan the work".into(),
        };
        transcript.push(&event(delta), at(1000));
        let end = AssistantEvent::ThinkingEnd {
            content_index: 0,
            thinking_signature: None,
            redacted: None,
        };
        transcript.push(&event(end), at(5000));
        transcript.tick(at(15_000));
        let area = Rect::new(0, 0, 80, 6);
        let mut buf = Buffer::empty(area);
        transcript.render(area, &mut buf, &Theme::default());
        let shown: String = buf.content.iter().map(ratatui::buffer::Cell::symbol).collect();
        assert!(shown.contains("· thought 4s · Plan the work · ctrl+t"), "{shown:?}");
    }
}
