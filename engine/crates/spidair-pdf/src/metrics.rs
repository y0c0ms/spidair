//! Helvetica as every PDF reader has it (one of the 14 standard fonts, so it is not put in the file): the widths of its
//! characters and their codes in `WinAnsiEncoding`. A text box is as large as its text, so its size is known without the font.

use crate::annot::LINE_HEIGHT;

/// The widths of the codes 32 to 255, in thousandths of the font size (Adobe's metrics of Helvetica).
#[rustfmt::skip]
const WIDTHS: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 0,
    556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,
    0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667,
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333,
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500,
];

/// The characters of the codes 128 to 159 (`\0` for a code with none); the others above 160 are Latin-1's.
#[rustfmt::skip]
const HIGH: [char; 32] = [
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡',
    'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0',
    '\0', '‘', '’', '“', '”', '•', '–', '—',
    '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

/// The code of `c` in `WinAnsiEncoding`, `None` for a character Helvetica does not have there.
#[must_use]
pub fn code_of(c: char) -> Option<u8> {
    match u32::from(c) {
        n @ (32..=126 | 160..=255) => u8::try_from(n).ok(),
        _ => HIGH
            .iter()
            .position(|h| *h == c && c != '\0')
            .and_then(|i| u8::try_from(128 + i).ok()),
    }
}

/// The width of one line of text, in points. A character the font does not have is as wide as `?`, which stands for it.
#[must_use]
pub fn line_width(line: &str, size: f32) -> f32 {
    let thousandths: u32 = line
        .chars()
        .map(|c| u32::from(WIDTHS[usize::from(code_of(c).unwrap_or(b'?') - 32)]))
        .sum();
    f32::from(u16::try_from(thousandths / 10).unwrap_or(u16::MAX)) * size / 100.0
}

/// The width and height of `text`, a line for each `\n`, in points.
#[must_use]
pub fn text_size(text: &str, size: f32) -> [f32; 2] {
    let lines = u16::try_from(text.split('\n').count()).unwrap_or(u16::MAX);
    let width = text.split('\n').map(|line| line_width(line, size)).fold(0.0, f32::max);
    [width.max(size / 2.0), f32::from(lines) * size * LINE_HEIGHT]
}

/// The characters of `text` that Helvetica does not have: another reader shows `?` for them.
#[must_use]
pub fn missing(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().filter(|c| *c != '\n' && code_of(*c).is_none()) {
        if !out.contains(c) {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_width_of_a_line_is_the_sum_of_its_characters() {
        // H 722, e 556, l 222 twice, o 556.
        assert!(
            (line_width("Hello", 10.0) - 22.7).abs() < 0.02,
            "{}",
            line_width("Hello", 10.0)
        );
        assert_eq!(text_size("Hello\nHi", 10.0), [line_width("Hello", 10.0), 24.0]);
    }

    #[test]
    fn accents_and_the_euro_have_a_code_and_other_scripts_do_not() {
        assert_eq!(code_of('ç'), Some(0xe7));
        assert_eq!(code_of('€'), Some(0x80));
        assert_eq!(code_of('\u{2019}'), Some(0x92));
        assert_eq!(code_of('日'), None);
        assert_eq!(missing("olá 日本 日"), "日本");
    }
}
