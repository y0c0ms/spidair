//! The forms in which a known value can show up in output once a command has encoded or split it: the value itself,
//! base64 of it inside a longer stream, URL and JSON escapes, hex, reversed, and spread out one character at a time.
//! [`Redactor`](crate::Redactor) hides every form of every known value.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};

/// The separators a value may be spread with, one character at a time: `v a l u e`, `v-a-l-u-e` and so on.
const SEPARATORS: [&str; 4] = [" ", "-", ",", "\n"];

/// Every form of `value` to hide, sorted and without duplicates.
pub(crate) fn value_forms(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let mut forms = vec![
        value.to_owned(),
        STANDARD.encode(value),
        URL_SAFE_NO_PAD.encode(value),
        url_encoded(value),
        hex(bytes, false),
        hex(bytes, true),
        value.chars().rev().collect(),
    ];
    if let Ok(json) = serde_json::to_string(value) {
        forms.push(json[1..json.len() - 1].to_owned());
    }
    // In a longer base64 stream the value starts at one of three byte offsets. The base64 characters of its whole
    // 3-byte groups do not depend on the bytes around it, so those characters are a form of their own.
    for offset in 0..3.min(bytes.len()) {
        let whole = (bytes.len() - offset) / 3 * 3;
        if whole > 0 {
            let aligned = &bytes[offset..offset + whole];
            forms.push(STANDARD_NO_PAD.encode(aligned));
            forms.push(URL_SAFE_NO_PAD.encode(aligned));
        }
    }
    for sep in SEPARATORS {
        let chars: Vec<String> = value.chars().map(String::from).collect();
        forms.push(chars.join(sep));
    }
    forms.retain(|f| !f.is_empty());
    forms.sort();
    forms.dedup();
    forms
}

/// The value as a URL component: unreserved characters as they are, every other byte as `%XX`.
/// `value` with each `%40` as the character it stands for; a `%` that starts no byte, or bytes that are no text, stay as written.
pub(crate) fn url_decoded(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let byte = (first == b'%')
            .then(|| after.get(..2))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        bytes.push(byte.unwrap_or(first));
        rest = byte.map_or(after, |_| &after[2..]);
    }
    String::from_utf8(bytes).unwrap_or_else(|_| value.to_owned())
}

fn url_encoded(value: &str) -> String {
    let mut url = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            url.push(char::from(b));
        } else {
            const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
            url.push('%');
            url.push(char::from(HEX_DIGITS[usize::from(b >> 4)]));
            url.push(char::from(HEX_DIGITS[usize::from(b & 15)]));
        }
    }
    url
}

/// The bytes as lower- or upper-case hex, two digits each.
fn hex(bytes: &[u8], upper: bool) -> String {
    bytes
        .iter()
        .map(|b| if upper { format!("{b:02X}") } else { format!("{b:02x}") })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_in_a_longer_base64_stream_is_found_at_each_alignment() {
        // Each offset encodes the value after some leading bytes of the stream: the characters of its whole groups match.
        let value = "Zq9-Kx7_Lm2Vw";
        let forms = value_forms(value);
        for prefix in ["", "a", "ab"] {
            let stream = STANDARD.encode(format!("{prefix}{value}tail"));
            let found = forms.iter().any(|f| stream.contains(f.as_str()));
            assert!(found, "prefix {prefix:?}: {stream}");
        }
        let url = URL_SAFE_NO_PAD.encode(format!("x{value}yy"));
        assert!(forms.iter().any(|f| url.contains(f.as_str())), "url-safe stream {url}");
    }

    #[test]
    fn hex_reversed_and_spread_forms() {
        let forms = value_forms("abc12345");
        // `é` is bytes C3 A9: its hex is written in lower and in upper case.
        let accented = value_forms("pwé9x77k");
        assert!(
            accented.contains(&"7077c3a93978373 76b".replace(' ', "")),
            "lower-case hex"
        );
        assert!(
            accented.contains(&"7077C3A93978373 76B".replace(' ', "")),
            "upper-case hex"
        );
        for want in [
            "6162633132333435",
            "54321cba",
            "a b c 1 2 3 4 5",
            "a-b-c-1-2-3-4-5",
            "a,b,c,1,2,3,4,5",
            "a\nb\nc\n1\n2\n3\n4\n5",
        ] {
            assert!(forms.iter().any(|f| f == want), "missing {want:?}");
        }
    }
}
