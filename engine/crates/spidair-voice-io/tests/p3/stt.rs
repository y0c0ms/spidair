//! VM-20 and the STT answer parser: any bytes never panic; an answer that is empty, null, garbled or not UTF-8 gives an
//! error or an empty transcript.

use proptest::prelude::*;
use spidair_voice_io::stt::parse_text;

#[test]
fn stt_parser_reads_the_text_field_of_a_whisper_answer() {
    assert_eq!(
        parse_text(br#"{"text":" check the pods "}"#).ok().as_deref(),
        Some("check the pods"),
        "VM-20: the transcript is the trimmed text field"
    );
}

#[test]
fn stt_parser_empty_null_garbled_and_non_utf8_answers_give_an_error_or_an_empty_transcript() {
    let bodies: [&[u8]; 7] = [
        b"",
        b"null",
        b"{",
        b"{\"text\":",
        b"[]",
        b"{\"text\":null}",
        b"\xff\xfe{\"text\":\"x\"}",
    ];
    for body in bodies {
        if let Ok(text) = parse_text(body) {
            assert!(
                text.is_empty(),
                "a non-answer {body:?} gives an empty transcript, not {text:?}"
            );
        }
    }
}

proptest! {
    /// Any bytes: the parser returns a value (an error or a transcript) and never panics.
    #[test]
    fn stt_parser_never_panics_on_any_bytes(body in prop::collection::vec(any::<u8>(), 0..512)) {
        let _ = parse_text(&body);
    }
}
