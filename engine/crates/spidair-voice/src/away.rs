//! The away report read aloud (VM-121, proposed; open question 3, design section 11.2): when the report that ends away
//! mode is shown and voice is on, its first two sentences are read. This module picks those sentences.

/// The first two sentences of `report`, as read aloud (VM-121). A sentence ends at `.`, `!` or `?` followed by
/// whitespace or the end of the text, so `3.5` does not end one.
#[must_use]
pub fn spoken_report(report: &str) -> String {
    let mut ends = Vec::new();
    let chars: Vec<(usize, char)> = report.char_indices().collect();
    for (i, &(at, c)) in chars.iter().enumerate() {
        let next_is_break = chars.get(i + 1).is_none_or(|&(_, n)| n.is_whitespace());
        if matches!(c, '.' | '!' | '?') && next_is_break {
            ends.push(at + c.len_utf8());
            if ends.len() == 2 {
                break;
            }
        }
    }
    match ends.last() {
        Some(&end) => report[..end].trim().to_owned(),
        None => report.trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm121_the_first_two_sentences_are_read() {
        let report = "Build passed. Three tests were slow. A fourth note follows.";
        assert_eq!(spoken_report(report), "Build passed. Three tests were slow.");
    }

    #[test]
    fn vm121_a_decimal_point_does_not_end_a_sentence() {
        assert_eq!(spoken_report("Took 3.5 seconds. Done."), "Took 3.5 seconds. Done.");
    }

    #[test]
    fn vm121_a_one_sentence_report_is_read_whole() {
        assert_eq!(spoken_report("  Nothing failed  "), "Nothing failed");
    }
}
