//! Half a surrogate pair in a JSON text. A JavaScript program that cuts a string inside an emoji holds one half of its
//! UTF-16 pair, and `JSON.stringify` writes it as `\ud83d`. That is JSON by the grammar, but no Rust string can hold it, so
//! `serde_json` refuses the whole text.

use std::borrow::Cow;

/// The escape written in the place of each half: U+FFFD, the replacement character.
const REPLACEMENT: &[u8] = br"\ufffd";
/// Bytes of a `\uXXXX` escape.
const ESCAPE: usize = 6;

/// The code unit of the `\uXXXX` escape at the start of `bytes`; `None` when there is none.
fn unit(bytes: &[u8]) -> Option<u16> {
    let digits = bytes.get(..ESCAPE)?.strip_prefix(br"\u")?;
    // `from_str_radix` takes a sign, which is no hex digit.
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// The JSON text `json` with each `\uXXXX` escape that is half a surrogate pair replaced by `\ufffd`. Everything else is
/// kept byte for byte; a text without such a half is borrowed.
pub fn mend_surrogates(json: &[u8]) -> Cow<'_, [u8]> {
    let mut out: Vec<u8> = Vec::new();
    // `json[..kept]` is in `out` already (or nothing was replaced yet).
    let mut kept = 0;
    let mut at = 0;
    while let Some(step) = json.get(at..).and_then(|rest| rest.iter().position(|b| *b == b'\\')) {
        at += step;
        at += match unit(&json[at..]) {
            Some(0xd800..=0xdbff) if matches!(unit(&json[at + ESCAPE..]), Some(0xdc00..=0xdfff)) => 2 * ESCAPE,
            Some(0xd800..=0xdfff) => {
                out.extend_from_slice(&json[kept..at]);
                out.extend_from_slice(REPLACEMENT);
                kept = at + ESCAPE;
                ESCAPE
            }
            Some(_) => ESCAPE,
            // Another escape: the backslash and the byte it escapes (a second backslash starts no escape of its own).
            None => 2,
        };
    }
    if kept == 0 {
        return Cow::Borrowed(json);
    }
    out.extend_from_slice(&json[kept..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn mended(text: &str) -> String {
        String::from_utf8(mend_surrogates(text.as_bytes()).into_owned()).unwrap()
    }

    #[test]
    fn each_half_becomes_the_replacement_character_and_a_pair_stays() {
        assert_eq!(mended(r#""a \ud83d b""#), r#""a \ufffd b""#);
        assert_eq!(mended(r#""\uDE00""#), r#""\ufffd""#, "a low half alone");
        assert_eq!(
            mended(r#""\ude00\ud83d""#),
            r#""\ufffd\ufffd""#,
            "halves in the wrong order"
        );
        assert_eq!(
            mended(r#""\ud83d\ud83d\ude00""#),
            r#""\ufffd\ud83d\ude00""#,
            "a half before a pair"
        );
    }

    #[test]
    fn a_text_without_a_half_is_borrowed_as_it_is() {
        for text in [
            r#""\ud83d\ude00 \u00e9 \n""#,
            r#""\\ud83d""#,
            r#""\\\\ud83d \" x""#,
            "",
            r"\",
            r"\ud83",
        ] {
            assert!(matches!(mend_surrogates(text.as_bytes()), Cow::Borrowed(_)), "{text}");
        }
        assert_eq!(
            mended(r#""\\\ud83d""#),
            r#""\\\ufffd""#,
            "an escaped backslash, then a half"
        );
    }

    proptest! {
        /// Any UTF-16 text written as escapes reads back as the lossy decoding of it: nothing but the halves changes.
        #[test]
        fn escaped_utf16_reads_as_its_lossy_decoding(units in prop::collection::vec(
            prop_oneof![any::<u16>(), 0xd800_u16..0xe000, Just(0x5c), Just(0x75)], 0..24)) {
            let escaped: Vec<String> = units.iter().map(|u| format!("\\u{u:04x}")).collect();
            let read: String = serde_json::from_str(&mended(&format!("\"{}\"", escaped.concat()))).unwrap();
            prop_assert_eq!(read, String::from_utf16_lossy(&units));
        }
    }
}
