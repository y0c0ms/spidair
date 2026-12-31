//! The user's corrections list (`voice.corrections`): what the recogniser always writes wrong ("Sessing") and what was
//! meant ("sesync"), replaced as whole words in any case. The original is kept to be shown beside the text.
//!
//! The user's words are not sent to the speech server as its prompt: with them the server wrote listed words that were not
//! said ("corpprx, D.C." on hum, 2026-12-30), and a spelling check cannot tell such a word from one that was said
//! ("Then open it." and "Den open it." differ as little as "Sessing" and "sesync").

/// `text` with the entries of `list` (`(heard, meant)`) replaced, as whole words in any case, and the words they replaced
/// as they stood there; `None` when nothing changed. Every entry is matched against `text` as it came: what one wrote is
/// not matched again, and of two that match at one place the longer wins.
#[must_use]
pub fn correct(text: &str, list: &[(String, String)]) -> Option<(String, Vec<String>)> {
    let (mut out, mut was) = (String::new(), Vec::new());
    // `copied`: how far `text` is in `out`; `next`: where the next match may start.
    let (mut copied, mut next) = (0, 0);
    for (at, _) in text.char_indices() {
        if at < next || text[..at].chars().next_back().is_some_and(char::is_alphanumeric) {
            continue;
        }
        let longest = list
            .iter()
            .filter_map(|(heard, meant)| Some((word_at(&text[at..], heard.trim())?, meant)))
            .max_by_key(|(len, _)| *len);
        let Some((len, meant)) = longest else { continue };
        next = at + len;
        let found = &text[at..next];
        if found != meant {
            out.push_str(&text[copied..at]);
            out.push_str(meant);
            copied = next;
            let found = found.to_owned();
            if !was.contains(&found) {
                was.push(found);
            }
        }
    }
    out.push_str(&text[copied..]);
    (!was.is_empty()).then_some((out, was))
}

/// The length in bytes of `needle` at the start of `hay`, in any case, when a whole word ends there.
fn word_at(hay: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut rest = hay.char_indices();
    for want in needle.chars() {
        let (_, got) = rest.next()?;
        if !got.to_lowercase().eq(want.to_lowercase()) {
            return None;
        }
    }
    let len = rest.next().map_or(hay.len(), |(end, _)| end);
    (!hay[len..].chars().next().is_some_and(char::is_alphanumeric)).then_some(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    }

    fn fixed(list: &[(&str, &str)], text: &str) -> Option<String> {
        correct(text, &pairs(list)).map(|(text, _)| text)
    }

    #[test]
    fn corrections_replace_whole_words_in_any_case() {
        let fixes = [("Sessing", "sesync"), ("spy der", "spidair")];
        assert_eq!(
            correct("Restart sessing and Spy der.", &pairs(&fixes)),
            Some((
                "Restart sesync and spidair.".to_owned(),
                vec!["sessing".to_owned(), "Spy der".to_owned()]
            ))
        );
        assert_eq!(fixed(&fixes, "Sessings stay; Assessing too."), None);
        // Said twice, named once.
        assert_eq!(
            correct("Sessing Sessing", &pairs(&fixes)),
            Some(("sesync sesync".to_owned(), vec!["Sessing".to_owned()]))
        );
        assert_eq!(correct("Nothing here.", &[]), None);
        // An entry that changes nothing where it matches is not a correction; a blank one matches nowhere.
        assert_eq!(fixed(&[("sesync", "sesync"), (" ", "z")], "Open sesync now."), None);
        // Letters that change length in lower case do not throw the offsets off.
        assert_eq!(fixed(&[("İx", "y")], "a İx b").as_deref(), Some("a y b"));
        assert_eq!(fixed(&[("dan", "Den")], "é Dan é").as_deref(), Some("é Den é"));
        // Two far apart are two originals, not the stretch between them.
        let apart = correct("Restart Sessing and after that open Spy der.", &pairs(&fixes));
        assert_eq!(
            apart.map(|(_, was)| was),
            Some(vec!["Sessing".to_owned(), "Spy der".to_owned()])
        );
    }

    /// Second review, finding 5: entries were applied one after the other, so they chained and the shorter won.
    #[test]
    fn entries_neither_chain_nor_split_a_longer_one() {
        assert_eq!(
            fixed(&[("Dan", "Den"), ("Den", "then")], "Ask Dan.").as_deref(),
            Some("Ask Den.")
        );
        assert_eq!(
            fixed(&[("spy", "spi"), ("spy der", "spidair")], "Open spy der.").as_deref(),
            Some("Open spidair.")
        );
    }

    /// Second review, finding 3: an entry that only adds words showed `Heard ""`.
    #[test]
    fn an_entry_that_only_adds_words_still_names_its_original() {
        let (text, was) = correct("Run sync now.", &pairs(&[("sync", "the sync")])).expect("changed");
        assert_eq!((text.as_str(), was), ("Run the sync now.", vec!["sync".to_owned()]));
    }
}
