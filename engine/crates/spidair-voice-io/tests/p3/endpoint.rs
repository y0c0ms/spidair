//! VM-12, VM-25 and F5: an utterance with under 500 ms of voiced audio is not sent to recognition; a stock phrase is
//! dropped only for a segment under 800 ms of voiced audio.

use proptest::prelude::*;
use spidair_voice_io::endpoint::{STOCK_PHRASES, keep_transcript, sent_to_stt};

#[test]
fn vm12_under_500ms_of_voiced_audio_is_not_sent_and_500ms_is() {
    assert!(!sent_to_stt(300), "VM-12: 300 ms of voiced audio sends no request");
    assert!(!sent_to_stt(499), "VM-12: 499 ms sends no request");
    assert!(sent_to_stt(500), "VM-12: 500 ms is the least that is sent");
}

#[test]
fn vm25_thank_you_on_a_400ms_segment_sends_no_prompt() {
    assert!(!sent_to_stt(400), "VM-12: the 400 ms segment is not sent");
    assert!(
        !keep_transcript("Thank you.", 400),
        "VM-25: 'Thank you.' on a 400 ms segment is dropped"
    );
}

#[test]
fn f5_stock_phrases_are_dropped_under_800ms_and_kept_from_800ms() {
    assert!(
        !keep_transcript("[BLANK_AUDIO]", 790),
        "F5: [BLANK_AUDIO] under 800 ms is dropped"
    );
    assert!(
        !keep_transcript("Thank you.", 799),
        "F5: 'Thank you.' under 800 ms is dropped"
    );
    assert!(keep_transcript("Thank you.", 800), "F5: at 800 ms the phrase is kept");
    assert!(
        keep_transcript("check the pods", 300),
        "F5: an ordinary transcript is kept under 800 ms"
    );
}

proptest! {
    /// The filter matches the whole transcript only: a stock phrase with more words is kept at any length, and the
    /// phrase alone is dropped exactly under 800 ms.
    #[test]
    fn f5_stock_phrase_filter_is_exact_on_the_phrase_and_the_800ms_line(
        phrase in 0usize..STOCK_PHRASES.len(),
        voiced_ms in 0u64..5_000,
    ) {
        let text = STOCK_PHRASES[phrase];
        prop_assert_eq!(keep_transcript(text, voiced_ms), voiced_ms >= 800, "the phrase {} at {} ms", text, voiced_ms);
        let longer = format!("{text} and then the pods");
        prop_assert!(keep_transcript(&longer, voiced_ms), "a longer transcript is not a stock phrase");
    }
}
