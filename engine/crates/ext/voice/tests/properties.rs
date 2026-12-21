//! Property tests of the normalisation and the matcher (design 9.1): idempotence, whole-utterance matching, and no panic
//! on any text (Unicode, Portuguese, punctuation only).

use ext_voice::{Control, PhraseRegistry, Route, match_control, normalise, open_phrase, route};
use proptest::prelude::*;

proptest! {
    #[test]
    fn prop_normalise_is_idempotent(text in ".*") {
        let once = normalise(&text);
        prop_assert_eq!(normalise(&once), once);
    }

    #[test]
    fn prop_a_control_phrase_matches_only_as_the_whole_utterance(before in "[a-z]{0,6}", after in "[a-z]{0,6}") {
        let text = format!("{before} stop {after}");
        if !before.is_empty() || !after.is_empty() {
            prop_assert_eq!(match_control(&text), None);
        } else {
            prop_assert_eq!(match_control(&text), Some(Control::Stop));
        }
    }

    #[test]
    fn prop_stop_the_server_is_never_stop(marks in "[ ,.!?']{0,3}", upper in any::<bool>()) {
        let text = format!("{marks}stop{marks} the server{marks}");
        let text = if upper { text.to_uppercase() } else { text };
        prop_assert_ne!(match_control(&text), Some(Control::Stop));
        prop_assert!(!matches!(route(&text, &PhraseRegistry::new()), Route::Control(_)));
    }

    #[test]
    fn prop_no_text_panics_in_normalise_match_open_or_route(text in "\\PC*") {
        let _ = normalise(&text);
        let _ = match_control(&text);
        let _ = open_phrase(&text);
        let _ = route(&text, &PhraseRegistry::new());
    }
}
