#![no_main]
// Voice phrase matcher: any utterance must normalise idempotently, route without a panic, and a control phrase must
// match only as the whole utterance (VM-60).
use ext_voice::{PhraseRegistry, match_control, normalise, open_phrase, route};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data).into_owned();
    let once = normalise(&text);
    assert_eq!(normalise(&once), once, "normalisation is idempotent");
    let _ = match_control(&text);
    let _ = open_phrase(&text);
    let phrases = PhraseRegistry::new();
    let _ = route(&text, &phrases);
    // A phrase followed by a word is not a control phrase (no control phrase has the shape "<words> stop").
    if !once.is_empty() {
        assert!(match_control(&format!("{text} stop")).is_none(), "a control phrase is the whole utterance");
    }
});
