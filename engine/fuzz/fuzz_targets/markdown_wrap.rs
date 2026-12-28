#![no_main]
// Markdown renderer and the text wrap/width helpers at widths 0..=16.
use libfuzzer_sys::fuzz_target;
use ratatui::text::Line;
use spidair_text::{clip, hard_wrap, truncate, width, wrap};
use spidair_theme::Theme;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let max = data.first().map_or(0, |b| usize::from(*b % 17));
    let theme = Theme::default();
    let _ = width(&text);
    for w in 0..=16u16 {
        let _ = spidair_tui::markdown::render(&text, w, &theme);
    }
    let line = Line::from(text.to_string());
    let _ = wrap(&line, max);
    let _ = clip(&line, max);
    let _ = truncate(&line, max, "…");
    let _ = hard_wrap(&text, max);
});
