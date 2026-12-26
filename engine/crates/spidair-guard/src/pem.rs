//! The body of a PEM private key, found without its armor. The armor lines (`-----BEGIN ... PRIVATE KEY-----`) can be
//! altered (dashes, spacing, case) so that the exact regex misses them, while the base64 body is still there. A body
//! is at least two consecutive base64 lines of 60 to 76 characters, with a line that says BEGIN and KEY (in any case,
//! spacing or punctuation) at most three lines above them. A public key (`BEGIN PUBLIC KEY`) matches too: a false
//! positive that only hides text.

const LABEL: &str = "pem-private-key-pattern";
/// Body lines are wrapped at 64 (PEM) or 76 (MIME) characters; a shorter line ends the body.
const LINE_MIN: usize = 60;
const LINE_MAX: usize = 76;
/// How far above the first body line the BEGIN line may be.
const BEGIN_WINDOW: usize = 3;

/// The key bodies of `text`: (start, end, label). The span runs from the BEGIN line through the body, and through a
/// short last body line and an END line that follows it when there is one.
pub(crate) fn key_body_hits(text: &str) -> Vec<(usize, usize, &'static str)> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        lines.push((offset, line.trim_end_matches(['\r', '\n'])));
        offset += line.len();
    }
    let mut hits = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let run_end = (i..lines.len()).take_while(|&j| full_line(lines[j].1)).count() + i;
        if run_end - i < 2 {
            i = run_end.max(i + 1);
            continue;
        }
        let begin = (i.saturating_sub(BEGIN_WINDOW)..i).find(|&k| names(lines[k].1, "BEGIN"));
        let Some(begin) = begin else {
            i = run_end;
            continue;
        };
        let mut last = run_end - 1;
        if let Some(&(_, tail)) = lines.get(run_end)
            && !tail.is_empty()
            && tail.len() < LINE_MIN
            && tail.bytes().all(is_base64)
        {
            last = run_end;
        }
        if lines.get(last + 1).is_some_and(|&(_, end)| names(end, "END")) {
            last += 1;
        }
        let (start, end) = (lines[begin].0, lines[last].0 + lines[last].1.len());
        hits.push((start, end, LABEL));
        i = last + 1;
    }
    hits
}

/// A wrapped base64 body line.
fn full_line(line: &str) -> bool {
    (LINE_MIN..=LINE_MAX).contains(&line.len()) && line.bytes().all(is_base64)
}

fn is_base64(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='
}

/// True when the line says `word` and KEY, in any case and with any spacing or punctuation between the letters.
fn names(line: &str, word: &str) -> bool {
    let letters: String = line
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    letters.contains(word) && letters.contains("KEY")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body of `n` lines of `width` characters, built from a fixed alphabet (fake; no key).
    fn body(n: usize, width: usize) -> String {
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let line: String = alphabet.chars().cycle().take(width).collect();
        format!("{line}\n").repeat(n)
    }

    #[test]
    fn an_altered_armor_still_finds_the_body() {
        // `-----` became `~~~~~` and `PRIVATE` became `PRIV ATE`: the exact regex misses it, the body does not.
        let text = format!(
            "~~~~~BEGIN RSA PRIV ATE KEY~~~~~\n{}~~~~~END RSA PRIV ATE KEY~~~~~",
            body(3, 64)
        );
        let hits = key_body_hits(&text);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].0, 0, "from the BEGIN line");
        assert!(
            text[hits[0].0..hits[0].1].ends_with("END RSA PRIV ATE KEY~~~~~"),
            "the END line closes the span"
        );
    }

    #[test]
    fn the_begin_line_may_be_three_lines_up_and_a_short_tail_is_included() {
        let text = format!("-- begin key --\nnote\nnote\n{}MIIBtail", body(2, 60));
        let hits = key_body_hits(&text);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(text[hits[0].0..hits[0].1].ends_with("MIIBtail"));
    }

    #[test]
    fn ordinary_base64_and_hashes_are_not_a_body() {
        for text in [
            // A base64 blob with no BEGIN and KEY line near it.
            format!("data = \"\"\"\n{}\"\"\"", body(3, 64)),
            // BEGIN and KEY too far above the body.
            format!("BEGIN KEY\na\nb\nc\nd\n{}", body(2, 64)),
            // One full-length line is not a body.
            format!("BEGIN KEY\n{}", body(1, 64)),
            // Lines of 40 characters are not wrapped key lines.
            format!("BEGIN KEY\n{}", body(3, 40)),
            // A certificate is not a key.
            format!("-----BEGIN CERTIFICATE-----\n{}-----END CERTIFICATE-----", body(3, 64)),
            // SHA-1 hashes, one per line, are 40 characters: not body lines, even under a BEGIN KEY line.
            "BEGIN KEY\n3f786850e387550fdab836ed7e6dc881de23001b\n4b825dc642cb6eb9a060e54bf8d69288fbee4904\n"
                .to_owned(),
            // SHA-256 sums are as long as a body line, but no BEGIN and KEY line is above them.
            format!("sums:\n{}\n{}\n", "3f786850".repeat(8), "4b825dc6".repeat(8)),
        ] {
            assert!(key_body_hits(&text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_public_key_matches_too_and_that_is_accepted() {
        let text = format!("-----BEGIN PUBLIC KEY-----\n{}-----END PUBLIC KEY-----", body(2, 64));
        assert_eq!(key_body_hits(&text).len(), 1);
    }
}
